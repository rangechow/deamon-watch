use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::output::{LogSource, StreamKind};

use super::scan::Selection;
use super::state::{Identity, Reader};

const IDLE_CLOSE: Duration = Duration::from_secs(5);
const MAX_OPEN_FILES: usize = 128;
const MAX_TRACKED_FILES: usize = 1_024;

/// Follow one literal pathname, retaining a replaced file's open handle for
/// five seconds without new data. Existing files initially start at EOF;
/// files created later, including replacements, start at the beginning.
pub fn spawn_file_tailer(src: Arc<LogSource>, path: PathBuf, max_line_bytes: usize, poll: Duration, cancel: CancellationToken) -> JoinHandle<()> {
    spawn(src, Selection::Exact(path), max_line_bytes, poll, cancel, IDLE_CLOSE)
}

/// Collect a set of glob paths into one logical source. Each file identity
/// owns its decoder and offset, shared by renamed files and overlapping paths.
/// Idle files release descriptors after five seconds; their in-memory progress
/// is retained while they match. This does not persist cursors across restarts.
pub fn spawn_file_set_tailer(
    src: Arc<LogSource>,
    paths: Vec<PathBuf>,
    exclude: Vec<PathBuf>,
    max_line_bytes: usize,
    poll: Duration,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    match Selection::patterns(paths, exclude) {
        Ok(selection) => spawn(src, selection, max_line_bytes, poll, cancel, IDLE_CLOSE),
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
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut readers: Vec<Reader> = Vec::new();
        let mut initial = true;
        let mut next_generation = 0;
        let mut previous: Option<(Identity, u64)> = None;
        let mut last_problem: Option<String> = None;
        let mut buf = vec![0; 64 * 1024];
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let discovery = selection.clone();
            let token = cancel.clone();
            let scan = match tokio::task::spawn_blocking(move || discovery.scan(&token)).await {
                Ok(scan) => scan,
                Err(error) => {
                    src.set_status("read_failed");
                    src.push(StreamKind::Event, None, &format!("[dw] file discovery failed: {error}"), false);
                    break;
                }
            };
            let mut problem = scan.error;
            if scan.limited {
                problem = Some(("resource_limit".into(), "file scan limit reached (16384 entries / 4096 candidates)".into()));
            }
            // An incomplete scan cannot prove a previously followed file vanished.
            if problem.is_none() {
                for reader in &mut readers {
                    reader.matched = false;
                }
            }
            let mut index: BTreeMap<Identity, usize> = readers.iter().enumerate().map(|(i, r)| (r.identity.clone(), i)).collect();
            let mut rotation = None;
            for candidate in scan.candidates {
                if cancel.is_cancelled() {
                    break;
                }
                let identity = candidate.identity.clone();
                let generation = if let Some(&i) = index.get(&identity) {
                    readers[i].observe(candidate);
                    readers[i].generation
                } else if readers.len() < MAX_TRACKED_FILES {
                    index.insert(identity.clone(), readers.len());
                    next_generation += 1;
                    readers.push(Reader::new(candidate, initial, next_generation, max_line_bytes));
                    next_generation
                } else {
                    problem = Some(("resource_limit".into(), "tracked file limit reached (1024 files)".into()));
                    continue;
                };
                if selection.exact() {
                    if previous.as_ref().is_some_and(|(id, _)| id != &identity) {
                        rotation = previous.clone();
                    }
                    previous = Some((identity, generation));
                }
            }
            initial = false;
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
            let mut open = readers.iter().filter(|r| r.file.is_some()).count();
            for reader in &mut readers {
                if cancel.is_cancelled() {
                    break;
                }
                if !reader.matched && reader.missing_since.is_none() {
                    reader.missing_since = Some(Instant::now());
                }
                if reader.file.is_none() && reader.matched && reader.pending {
                    if open >= MAX_OPEN_FILES {
                        problem = Some(("resource_limit".into(), "open file limit reached (128 files); waiting for idle readers".into()));
                    } else {
                        match reader.open(&src, &mut next_generation).await {
                            Ok(true) => open += 1,
                            Ok(false) => {}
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
                    }
                }
                if let Err(e) = reader.read(&src, &mut buf, &cancel).await {
                    problem = Some(("read_failed".into(), format!("{}: {e}", reader.path.display())));
                    if reader.file.take().is_some() {
                        open -= 1;
                    }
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
                if reader.file.is_some() && (!selection.exact() || !reader.matched) && reader.idle(idle_close) {
                    reader.file = None;
                    open -= 1;
                    if !reader.matched {
                        reader.finish(&src);
                    }
                }
            }
            // A matching idle file can already have released its handle while
            // retaining an incomplete line. Flush it before forgetting a file
            // that later leaves the set (not only at descriptor close time).
            for reader in &mut readers {
                if !reader.matched && reader.file.is_none() {
                    reader.finish(&src);
                }
            }
            readers.retain(|r| r.matched || r.file.is_some());
            if let Some((status, message)) = problem {
                src.set_status(&status);
                if last_problem.as_ref() != Some(&message) {
                    src.push(StreamKind::Event, None, &format!("[dw] {message}"), false);
                }
                last_problem = Some(message);
            } else {
                last_problem = None;
                src.set_status(if readers.is_empty() { "waiting_for_file" } else { "open" });
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(poll) => {}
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
