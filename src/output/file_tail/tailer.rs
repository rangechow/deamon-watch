use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::output::{LogSource, StreamKind, fd_budget};

use super::scan::{MAX_CANDIDATES, Selection};
use super::state::{Checkpoint, Cursor, Identity, Reader};

const IDLE_CLOSE: Duration = Duration::from_secs(5);

pub(super) struct ReaderLimits {
    pub(super) open: usize,
    pub(super) tracked: usize,
}

pub(super) const LIMITS: ReaderLimits = ReaderLimits {
    open: fd_budget::MAX_OPEN_PER_SOURCE,
    tracked: 1_024,
};

/// Follow one literal pathname, retaining a replaced file's open handle for
/// five seconds without new data. Existing files initially start at EOF;
/// files created later, including replacements, start at the beginning.
pub fn spawn_file_tailer(src: Arc<LogSource>, path: PathBuf, max_line_bytes: usize, poll: Duration, cancel: CancellationToken) -> JoinHandle<()> {
    spawn(src, Selection::Exact(path), max_line_bytes, poll, cancel, IDLE_CLOSE, LIMITS)
}

/// Collect a set of glob paths into one logical source. Each file identity
/// owns its decoder and offset, shared by renamed files and overlapping paths.
/// Existing files start with only an EOF cursor. Idle readers release their
/// descriptors after five seconds, or sooner under descriptor pressure.
pub fn spawn_file_set_tailer(
    src: Arc<LogSource>,
    paths: Vec<PathBuf>,
    exclude: Vec<PathBuf>,
    max_line_bytes: usize,
    poll: Duration,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    match Selection::patterns(paths, exclude) {
        Ok(selection) => spawn(src, selection, max_line_bytes, poll, cancel, IDLE_CLOSE, LIMITS),
        Err(error) => tokio::spawn(async move {
            src.set_status("read_failed");
            src.push(StreamKind::Event, None, &format!("[dw] invalid log pattern: {error}"), false);
        }),
    }
}

pub(super) fn spawn(
    src: Arc<LogSource>,
    selection: Selection,
    max_line_bytes: usize,
    poll: Duration,
    cancel: CancellationToken,
    idle_close: Duration,
    limits: ReaderLimits,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut readers: Vec<Reader> = Vec::new();
        let mut history = BTreeMap::<Identity, Checkpoint>::new();
        let mut initial = true;
        let mut next_generation = 0;
        let mut previous: Option<(Identity, u64)> = None;
        let mut last_problem: Option<String> = None;
        let mut buf = vec![0; 64 * 1024];
        let mut backoff = Duration::ZERO;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let scan = match selection.discover(&cancel).await {
                Ok(scan) => scan,
                Err(error) => {
                    src.set_status("read_failed");
                    src.push(StreamKind::Event, None, &format!("[dw] file discovery failed: {error}"), false);
                    break;
                }
            };
            if cancel.is_cancelled() {
                break;
            }
            let mut problem = scan.error;
            if scan.limited {
                problem = Some(("resource_limit".into(), "file scan limit reached (16384 entries / 4096 candidates)".into()));
            }
            // An incomplete scan cannot prove a previously followed file vanished.
            let complete = problem.is_none();
            if complete {
                for reader in &mut readers {
                    reader.matched = false;
                }
                if !history.is_empty() {
                    let matched: BTreeSet<_> = scan.candidates.iter().map(|c| &c.identity).collect();
                    history.retain(|id, _| matched.contains(id));
                }
            }
            let mut index: BTreeMap<Identity, usize> = readers.iter().enumerate().map(|(i, r)| (r.identity.clone(), i)).collect();
            let mut rotation = None;
            let mut tracked_limit = false;
            for candidate in scan.candidates {
                if cancel.is_cancelled() {
                    break;
                }
                let identity = candidate.identity.clone();
                let generation = if let Some(&i) = index.get(&identity) {
                    readers[i].observe(candidate);
                    readers[i].generation
                } else {
                    // Do not let archives occupy active reader slots. An interrupted
                    // first scan may discover more historical files on its retry.
                    let end = Cursor::at_end(&candidate);
                    if let Some(checkpoint) = history.get(&identity) {
                        if checkpoint.cursor == end {
                            continue;
                        }
                    } else if initial && !selection.exact() {
                        if history.len() < MAX_CANDIDATES {
                            history.insert(identity, Checkpoint::initial(end));
                        }
                        continue;
                    }
                    if readers.len() >= limits.tracked {
                        tracked_limit = true;
                        problem = Some(("resource_limit".into(), format!("tracked file limit reached ({} files)", limits.tracked)));
                        continue;
                    }
                    let start = if initial && selection.exact() {
                        Some(Checkpoint::initial(end))
                    } else {
                        history.remove(&identity)
                    };
                    index.insert(identity.clone(), readers.len());
                    let reader = Reader::new(candidate, start, &mut next_generation, max_line_bytes);
                    let generation = reader.generation;
                    readers.push(reader);
                    generation
                };
                if selection.exact() {
                    if previous.as_ref().is_some_and(|(id, _)| id != &identity) {
                        rotation = previous.clone();
                    }
                    previous = Some((identity, generation));
                }
            }
            // Retry initialization after descriptor exhaustion. A persistent
            // error on another candidate (e.g. a FIFO) must never turn future
            // files into historical ones.
            initial &= scan.exhausted;
            // A fixed path can switch back to an inode still retained from an
            // earlier rotation. Drain the file being replaced first even then.
            if let Some((identity, _)) = &rotation
                && let Some(position) = readers.iter().position(|r| &r.identity == identity)
            {
                readers[..=position].rotate_right(1);
            }
            // A previous file may already have expired while the exact path
            // was missing. Preserve its generation even without an old reader.
            if rotation.as_ref().is_some_and(|(id, _)| !readers.iter().any(|r| &r.identity == id)) {
                let (_, generation) = rotation.take().unwrap();
                rotation_event(&src, generation);
            }
            let mut open = readers.iter().filter(|r| r.is_open()).count();
            let mut exhausted = scan.exhausted;
            let mut deferred = None;
            let pin = selection.exact() && !fd_budget::under_pressure();
            for (position, reader) in readers.iter_mut().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                if !reader.matched && reader.missing_since.is_none() {
                    reader.missing_since = Some(Instant::now());
                }
                if !exhausted && deferred.is_none() && !reader.is_open() && reader.matched && (reader.pending || pin) {
                    let permit = if open < limits.open { fd_budget::try_acquire() } else { None };
                    if let Some(permit) = permit {
                        match reader.open(&src, &mut next_generation, permit).await {
                            Ok(true) => open += 1,
                            Ok(false) => {}
                            Err(e) if fd_budget::exhausted(&e) => {
                                exhausted = true;
                                deferred = Some(position);
                            }
                            Err(e) => {
                                if e.kind() != std::io::ErrorKind::NotFound {
                                    let status = if e.kind() == std::io::ErrorKind::PermissionDenied {
                                        "permission_denied"
                                    } else {
                                        "read_failed"
                                    };
                                    problem = Some((status.into(), format!("{}: {e}", reader.path.display())));
                                }
                            }
                        }
                    } else {
                        deferred = Some(position);
                    }
                }
                if let Err(e) = reader.read(&src, &mut buf, &cancel).await {
                    exhausted |= fd_budget::exhausted(&e);
                    problem = Some(("read_failed".into(), format!("{}: {e}", reader.path.display())));
                    reader.close();
                    open -= 1;
                    reader.pending = true;
                }
                // Keep the existing event's old-file generation and emit it
                // after this turn's old-file drain, before the new reader. Late
                // writes and partial lines still stay with the retained reader.
                if rotation.as_ref().is_some_and(|(id, _)| id == &reader.identity) {
                    let (_, generation) = rotation.take().unwrap();
                    rotation_event(&src, generation);
                }
                if let Some((identity, generation)) = &mut previous
                    && identity == &reader.identity
                {
                    *generation = reader.generation;
                }
                // The exact current pathname keeps its descriptor: it may be
                // renamed between scans. Glob sources can rediscover idle files.
                if reader.is_open() && (!selection.exact() || !reader.matched) && reader.idle(idle_close) {
                    reader.close();
                    open -= 1;
                }
            }
            // Resume with the first waiting file after yielding the occupied
            // slots. Even writers that never reach EOF get only one quantum.
            if let Some(position) = deferred {
                readers.rotate_left(position);
            }
            if deferred.is_some() || exhausted {
                problem = Some(("resource_limit".into(), "log file descriptor limit reached; retrying".into()));
            }
            let yield_handles = deferred.is_some() || exhausted || fd_budget::under_pressure();
            // A matching idle file can already have released its handle while
            // retaining an incomplete line. Flush it before forgetting a file
            // that later leaves the set (not only at descriptor close time).
            for reader in &mut readers {
                if yield_handles && reader.matched && reader.is_open() {
                    reader.close();
                }
                if !reader.matched && !reader.is_open() {
                    reader.finish(&src);
                }
            }
            readers.retain_mut(|r| {
                if !r.matched {
                    return r.is_open();
                }
                // Cold readers still matching a glob must not permanently block
                // new files after a long run. Never evict an unfinished line.
                if tracked_limit
                    && !selection.exact()
                    && history.len() < MAX_CANDIDATES
                    && let Some(checkpoint) = r.suspend()
                {
                    history.insert(r.identity.clone(), checkpoint);
                    return false;
                }
                true
            });
            if let Some((status, message)) = problem {
                src.set_status(&status);
                if last_problem.as_ref() != Some(&message) {
                    src.push(StreamKind::Event, None, &format!("[dw] {message}"), false);
                }
                last_problem = Some(message);
            } else {
                last_problem = None;
                src.set_status(if readers.is_empty() && history.is_empty() {
                    "waiting_for_file"
                } else {
                    "open"
                });
            }
            // An OS-level failure is distinct from a busy reader cache.
            // Back off the whole source, including its directory scan.
            backoff = if exhausted {
                (backoff * 2).clamp(Duration::from_millis(500), Duration::from_secs(4))
            } else {
                Duration::ZERO
            };
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(poll.max(backoff)) => {}
            }
        }
        for reader in &mut readers {
            reader.finish(&src);
        }
    })
}

fn rotation_event(src: &LogSource, generation: u64) {
    src.push(StreamKind::Event, Some(&generation.to_string()), "[dw] file rotated", false);
}
