//! Tool PTY task: spawn, reader/parser, writer, leases, termination.

#[cfg(test)]
use super::screen::{Cell, ScreenSnapshot, build_snapshot_with_scrollback};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::watch;

mod input;
mod parser;
mod projection;

/// Max bytes of human input waiting in the writer queue.
const INPUT_QUEUE_BYTES: usize = 64 * 1024;

/// Bound on waiting for the reader to drain PTY output during terminate.
const DRAIN_DEADLINE: Duration = Duration::from_millis(1000);

/// Bound on waiting for exit after SIGKILL.
const KILL_WAIT: Duration = Duration::from_secs(3);

/// How to launch a tool in a PTY.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// Complete environment (the manager's own env is NOT inherited).
    /// `TERM=xterm-256color` is added if absent.
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    /// If false, attach handles never reveal pre-attach screen content.
    pub retain_output: bool,
    /// vt100 scrollback lines kept by the parser (not exposed in snapshots).
    pub scrollback: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Exited { code: Option<i32>, signal: Option<i32> },
    CleanupIncomplete { reason: String },
}

/// Exclusive input right: `task_id + session_id + conn_id + generation`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputLease {
    pub task_id: String,
    pub session_id: String,
    pub conn_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseError {
    Busy { owner_session: String },
    NotInteractive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    StaleLease,
    OutOfOrder,
    QueueFull,
    NotInteractive,
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LeaseError::Busy { owner_session } => write!(f, "input lease held by {owner_session}"),
            LeaseError::NotInteractive => write!(f, "terminal is not interactive"),
        }
    }
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            InputError::StaleLease => "stale input lease",
            InputError::OutOfOrder => "input out of order",
            InputError::QueueFull => "input queue full",
            InputError::NotInteractive => "terminal is not interactive",
        };
        f.write_str(s)
    }
}

/// A client's view binding.
///
/// With `retain_output=false`, at attach time the hashes of all non-blank
/// rows visible on the screen are recorded; in this handle's snapshots and
/// deltas, rows whose current text hashes to one of those values are
/// rendered blank and `retained=false` is reported.
///
/// Limitations of this projection: (1) a post-attach row whose text is
/// identical to a pre-attach row is also hidden; (2) a row partially
/// overwritten after attach (text changed) becomes visible including any
/// remaining old characters; (3) content on the inactive (main/alternate)
/// screen at attach time is not hashed and may appear when the program
/// switches screens. Scrollback is never exposed by snapshots.
#[derive(Clone, Debug)]
pub struct AttachHandle {
    pub attach_id: String,
    /// `screen_revision` at attach time.
    pub attach_output_seq: u64,
    hidden: Option<Arc<HashSet<u64>>>,
}

enum WItem {
    Input { generation: u64, data: Vec<u8> },
    Reply(Vec<u8>),
}

struct WQueue {
    items: VecDeque<WItem>,
    input_bytes: usize,
    closed: bool,
}

struct ParserState {
    parser: vt100::Parser,
    revision: u64,
    /// Partial escape sequence for query detection.
    esc: Vec<u8>,
    /// Terminal state is no longer trustworthy: bytes were dropped or the parser gave up on
    /// an over-long/partial sequence. Clients must resync or the task must be recreated; a
    /// full snapshot taken in this state is *not* a valid screen (TECHNICAL-DESIGN §12.2).
    invalid: bool,
    /// Per-cell output provenance for the `retain_output=false` projection.
    provenance: crate::terminal::screen::Provenance,
}

/// State shared with the reader / writer / waiter threads.
pub(crate) struct Shared {
    task_id: String,
    parser: Mutex<ParserState>,
    rev_tx: watch::Sender<u64>,
    queue: Mutex<WQueue>,
    queue_cv: Condvar,
    /// Current lease generation; writer drops input with other generations.
    lease_gen: AtomicU64,
    status: Mutex<TaskStatus>,
    /// Preserve the child's actual exit result while cleanup has a separate outcome.
    exit_result: Mutex<Option<TaskStatus>>,
    exit_tx: watch::Sender<bool>,
    reader_done_tx: watch::Sender<bool>,
    /// Set once the terminal state became unreliable (never cleared).
    invalid_tx: watch::Sender<bool>,
}

/// Test helper: apply the `retain_output=false` projection at `attach_seq`.
#[cfg(test)]
pub(crate) fn project_for_test(shared: &Shared, attach_seq: u64) -> ScreenSnapshot {
    let st = shared.parser.lock().unwrap();
    let mut snap = build_snapshot_with_scrollback(&shared.task_id, st.revision, st.parser.screen(), None, st.invalid, 0);
    for (r, line) in snap.lines.iter_mut().enumerate() {
        for (c, cell) in line.iter_mut().enumerate() {
            if !st.provenance.visible(r as u16, c as u16, attach_seq) {
                *cell = Cell::blank();
            }
        }
    }
    snap.retained = false;
    snap
}

#[cfg(test)]
impl Shared {
    /// Parser-only instance (no process): lets tests drive `feed` directly, which a PTY cannot
    /// do faithfully because termios rewrites control bytes.
    pub(crate) fn for_test(task_id: &str, rows: u16, cols: u16, scrollback: usize) -> Arc<Shared> {
        let (rev_tx, _) = watch::channel(0u64);
        let (exit_tx, _) = watch::channel(false);
        let (reader_done_tx, _) = watch::channel(false);
        let (invalid_tx, _) = watch::channel(false);
        Arc::new(Shared {
            task_id: task_id.to_string(),
            parser: Mutex::new(ParserState {
                parser: vt100::Parser::new(nz(rows), nz(cols), scrollback),
                revision: 0,
                esc: Vec::new(),
                invalid: false,
                provenance: crate::terminal::screen::Provenance::new(rows, cols),
            }),
            rev_tx,
            queue: Mutex::new(WQueue {
                items: VecDeque::new(),
                input_bytes: 0,
                closed: false,
            }),
            queue_cv: Condvar::new(),
            lease_gen: AtomicU64::new(0),
            status: Mutex::new(TaskStatus::Running),
            exit_result: Mutex::new(None),
            exit_tx,
            reader_done_tx,
            invalid_tx,
        })
    }

    pub(crate) fn is_invalid_for_test(&self) -> bool {
        self.parser.lock().unwrap().invalid
    }

    pub(crate) fn invalid_guard_for_test(&self) -> watch::Receiver<bool> {
        self.invalid_tx.subscribe()
    }

    pub(crate) fn revision_for_test(&self) -> u64 {
        self.parser.lock().unwrap().revision
    }

    pub(crate) fn cell_visible_for_test(&self, row: u16, col: u16, attach_seq: u64) -> bool {
        self.parser.lock().unwrap().provenance.visible(row, col, attach_seq)
    }

    pub(crate) fn snapshot_for_test(&self, hidden: Option<&HashSet<u64>>, rows: usize) -> ScreenSnapshot {
        let st = self.parser.lock().unwrap();
        build_snapshot_with_scrollback(&self.task_id, st.revision, st.parser.screen(), hidden, st.invalid, rows)
    }
}

struct LeaseState {
    holder: Option<InputLease>,
    generation: u64,
    last_seq: u64,
}

/// A tool running in a manager-owned PTY.
pub struct TerminalTask {
    shared: Arc<Shared>,
    pid: Option<i32>,
    retain_output: bool,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    lease: Mutex<LeaseState>,
    terminating: AtomicBool,
    last_input_ms: AtomicI64,
    escaped: Mutex<BTreeMap<i32, crate::platform::OsIdentity>>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn nz(v: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(v.max(1)).unwrap_or(std::num::NonZeroU16::MIN)
}

/// Spawn `spec.argv` in a fresh PTY (the child is a session leader, so its
/// process group id equals its pid).
pub fn spawn_tool(task_id: &str, spec: ToolSpec) -> Result<Arc<TerminalTask>, String> {
    if spec.argv.is_empty() {
        return Err("empty argv".into());
    }
    let (cols, rows) = (spec.cols.max(1), spec.rows.max(1));
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("openpty: {e}"))?;
    let mut cmd = CommandBuilder::from_argv(spec.argv.iter().map(Into::into).collect());
    cmd.env_clear();
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    if !spec.env.contains_key("TERM") {
        cmd.env("TERM", "xterm-256color");
    }
    cmd.cwd(&spec.cwd);
    if !spec.cwd.is_dir() {
        return Err(format!("cwd is not a directory: {}", spec.cwd.display()));
    }
    let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("spawn {:?}: {e}", spec.argv[0]))?;
    // Close our copy of the slave so the reader sees EOF once the tool
    // (and its descendants) close the terminal.
    drop(pair.slave);
    let pid = child.process_id().map(|p| p as i32);

    let reader = pair.master.try_clone_reader();
    let writer = pair.master.take_writer();
    let (reader, writer) = match (reader, writer) {
        (Ok(r), Ok(w)) => (r, w),
        (r, w) => {
            let _ = child.kill();
            let _ = child.wait();
            let e = r.err().or(w.err()).map(|e| e.to_string()).unwrap_or_default();
            return Err(format!("pty io: {e}"));
        }
    };
    start(task_id, &spec, pid, reader, writer, child, Some(pair.master))
}

/// Wire up reader/writer/waiter threads around an already spawned child.
/// `master` is `None` only for the test-only pipe backend (no resize).
fn start(
    task_id: &str,
    spec: &ToolSpec,
    pid: Option<i32>,
    mut reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Option<Box<dyn MasterPty + Send>>,
) -> Result<Arc<TerminalTask>, String> {
    let (cols, rows) = (spec.cols.max(1), spec.rows.max(1));
    let (rev_tx, _) = watch::channel(0u64);
    let (exit_tx, _) = watch::channel(false);
    let (reader_done_tx, _) = watch::channel(false);
    let (invalid_tx, _) = watch::channel(false);
    let shared = Arc::new(Shared {
        task_id: task_id.to_string(),
        parser: Mutex::new(ParserState {
            parser: vt100::Parser::new(nz(rows), nz(cols), spec.scrollback),
            revision: 0,
            esc: Vec::new(),
            invalid: false,
            provenance: crate::terminal::screen::Provenance::new(rows, cols),
        }),
        rev_tx,
        queue: Mutex::new(WQueue {
            items: VecDeque::new(),
            input_bytes: 0,
            closed: false,
        }),
        queue_cv: Condvar::new(),
        lease_gen: AtomicU64::new(0),
        status: Mutex::new(TaskStatus::Running),
        exit_result: Mutex::new(None),
        exit_tx,
        reader_done_tx,
        invalid_tx,
    });

    // Exit waiter: the single waiter for this child.
    let sh = shared.clone();
    std::thread::Builder::new()
        .name(format!("dw-pty-wait-{task_id}"))
        .spawn(move || {
            let st = wait_child(&mut child);
            *sh.exit_result.lock().unwrap() = Some(st.clone());
            *sh.status.lock().unwrap() = st;
            sh.exit_tx.send_replace(true);
        })
        .map_err(|e| format!("thread: {e}"))?;

    // Reader: parse everything, answer terminal queries.
    let sh = shared.clone();
    std::thread::Builder::new()
        .name(format!("dw-pty-read-{task_id}"))
        .spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => sh.feed(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break, // EIO once the slave side is closed
                }
            }
            sh.reader_done_tx.send_replace(true);
        })
        .map_err(|e| format!("thread: {e}"))?;

    // Writer: the single owner of the PTY write handle.
    let sh = shared.clone();
    std::thread::Builder::new()
        .name(format!("dw-pty-write-{task_id}"))
        .spawn(move || writer_loop(sh, writer))
        .map_err(|e| format!("thread: {e}"))?;

    Ok(Arc::new(TerminalTask {
        shared,
        pid,
        retain_output: spec.retain_output,
        master: Mutex::new(master),
        lease: Mutex::new(LeaseState {
            holder: None,
            generation: 0,
            last_seq: 0,
        }),
        terminating: AtomicBool::new(false),
        last_input_ms: AtomicI64::new(now_ms()),
        escaped: Mutex::new(BTreeMap::new()),
    }))
}

fn wait_child(child: &mut Box<dyn portable_pty::Child + Send + Sync>) -> TaskStatus {
    #[cfg(unix)]
    {
        let c: &mut dyn portable_pty::Child = &mut **child;
        if let Some(std_child) = c.downcast_mut::<std::process::Child>() {
            use std::os::unix::process::ExitStatusExt;
            return match std_child.wait() {
                Ok(st) => TaskStatus::Exited {
                    code: st.code(),
                    signal: st.signal(),
                },
                Err(e) => TaskStatus::CleanupIncomplete {
                    reason: format!("wait failed: {e}"),
                },
            };
        }
    }
    match child.wait() {
        Ok(st) => TaskStatus::Exited {
            code: if st.signal().is_some() { None } else { Some(st.exit_code() as i32) },
            signal: None,
        },
        Err(e) => TaskStatus::CleanupIncomplete {
            reason: format!("wait failed: {e}"),
        },
    }
}

fn writer_loop(sh: Arc<Shared>, mut writer: Box<dyn Write + Send>) {
    loop {
        let item = {
            let mut q = sh.queue.lock().unwrap();
            loop {
                if let Some(it) = q.items.pop_front() {
                    if let WItem::Input { data, .. } = &it {
                        q.input_bytes -= data.len();
                    }
                    break Some(it);
                }
                if q.closed {
                    break None;
                }
                q = sh.queue_cv.wait(q).unwrap();
            }
        };
        let data = match item {
            None => break,
            Some(WItem::Reply(d)) => d,
            Some(WItem::Input { generation, data }) => {
                if generation != sh.lease_gen.load(Ordering::SeqCst) {
                    continue; // lease revoked before this was written
                }
                data
            }
        };
        if writer.write_all(&data).and_then(|_| writer.flush()).is_err() {
            // PTY gone; keep draining the queue so producers never block.
            continue;
        }
    }
    // Dropping the writer may send EOF to the tool; that's fine at close.
    drop(writer);
}

impl TerminalTask {
    pub fn task_id(&self) -> &str {
        &self.shared.task_id
    }

    pub fn pid(&self) -> Option<i32> {
        self.pid
    }

    pub fn status(&self) -> TaskStatus {
        self.shared.status.lock().unwrap().clone()
    }

    /// Becomes `true` once the child has been reaped.
    pub fn exited(&self) -> watch::Receiver<bool> {
        self.shared.exit_tx.subscribe()
    }

    /// `screen_revision`, bumped on every parsed chunk and resize.
    pub fn revision(&self) -> watch::Receiver<u64> {
        self.shared.rev_tx.subscribe()
    }

    /// Becomes `true` once the PTY reader hit EOF (all output parsed).
    /// Becomes true once the terminal state is known to be unreliable (bytes were dropped or a
    /// partial sequence exceeded its bound). Clients must resync from a new snapshot/baseline.
    pub fn invalid_guard(&self) -> watch::Receiver<bool> {
        self.shared.invalid_tx.subscribe()
    }

    /// Is the terminal state currently known to be unreliable?
    pub fn is_invalid(&self) -> bool {
        self.shared.parser.lock().unwrap().invalid
    }

    pub fn output_drained(&self) -> watch::Receiver<bool> {
        self.shared.reader_done_tx.subscribe()
    }

    pub fn cleanup_confirmed(&self) -> bool {
        *self.shared.exit_tx.borrow() && *self.shared.reader_done_tx.borrow() && !self.group_alive() && !self.escaped_alive()
    }

    pub fn escaped_processes(&self) -> Vec<(i32, crate::platform::OsIdentity)> {
        self.escaped.lock().unwrap().iter().map(|(pid, birth)| (*pid, birth.clone())).collect()
    }

    fn escaped_alive(&self) -> bool {
        self.escaped_processes()
            .iter()
            .any(|(pid, birth)| !matches!(crate::platform::verify(*pid, birth), crate::platform::ProcLookup::Absent))
    }

    /// A read-only OS/PTY recheck may resolve an earlier cleanup failure. It sends
    /// no signals and preserves the original child exit code when one was observed.
    pub fn reverify_cleanup(&self) -> Option<TaskStatus> {
        if !self.cleanup_confirmed() {
            return None;
        }
        let exit = self.shared.exit_result.lock().unwrap().clone();
        let mut status = self.shared.status.lock().unwrap();
        if matches!(*status, TaskStatus::CleanupIncomplete { .. }) {
            *status = match exit {
                Some(result @ TaskStatus::Exited { .. }) => result,
                _ => TaskStatus::Exited { code: None, signal: None },
            };
        }
        Some(status.clone())
    }

    fn signal_group(&self, sig: i32) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.filter(|p| *p > 0) {
            // SAFETY: plain syscalls; errors (ESRCH) are ignored.
            unsafe {
                libc::kill(-pid, sig);
                libc::kill(pid, sig);
            }
        }
        #[cfg(not(unix))]
        let _ = sig;
    }

    #[cfg(unix)]
    fn group_alive(&self) -> bool {
        match self.pid.filter(|p| *p > 0) {
            Some(pid) => crate::platform::group_alive(pid),
            None => false,
        }
    }

    async fn wait_flag(mut rx: watch::Receiver<bool>, dur: Duration) -> bool {
        tokio::time::timeout(dur, rx.wait_for(|v| *v)).await.is_ok_and(|r| r.is_ok())
    }

    /// Stop the tool: revoke leases (input becomes `NotInteractive`),
    /// SIGHUP+SIGTERM the process group, SIGKILL after `grace`, wait for
    /// exit, kill leftover group members, then drain PTY output with a
    /// bounded deadline. Returns the final status; `CleanupIncomplete` if
    /// exit cannot be confirmed.
    pub async fn terminate(&self, grace: Duration) -> TaskStatus {
        self.terminating.store(true, Ordering::SeqCst);
        self.revoke_all_leases();
        let mut exited = *self.shared.exit_tx.borrow();
        if !exited {
            // Capture ancestry while the leader still exists; after it exits an
            // escaped child may be reparented and the PTY may already report EOF.
            if let Some(pid) = self.pid {
                for child in crate::platform::escaped_descendants(&[pid], &[pid], &[pid]) {
                    if let crate::platform::ProcLookup::Found(process) = crate::platform::proc_lookup(child) {
                        self.escaped.lock().unwrap().insert(child, process.identity);
                    }
                }
            }
            self.signal_group(libc::SIGHUP);
            self.signal_group(libc::SIGTERM);
            exited = Self::wait_flag(self.exited(), grace).await;
            if !exited {
                self.signal_group(libc::SIGKILL);
                exited = Self::wait_flag(self.exited(), KILL_WAIT).await;
            }
        }
        #[cfg(unix)]
        if exited && self.group_alive() {
            // Leader reaped but descendants still hold the group.
            self.signal_group(libc::SIGKILL);
        }
        // Exit is confirmed independently of draining; if a descendant in
        // another group still holds the PTY the drain may time out, which
        // callers can observe via `output_drained()`.
        let drained = Self::wait_flag(self.output_drained(), DRAIN_DEADLINE).await;
        self.shared.close_queue();
        let group_deadline = tokio::time::Instant::now() + KILL_WAIT;
        while exited && self.group_alive() && tokio::time::Instant::now() < group_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !exited || self.group_alive() || !drained || self.escaped_alive() {
            let st = TaskStatus::CleanupIncomplete {
                reason: if !exited {
                    "process exit not confirmed after SIGKILL"
                } else if self.group_alive() {
                    "tool process-group members remain after SIGKILL"
                } else if self.escaped_alive() {
                    "observed tool descendants escaped its process group; end them and reverify"
                } else {
                    "tool descendants still hold the terminal output open"
                }
                .into(),
            };
            *self.shared.status.lock().unwrap() = st.clone();
            return st;
        }

        self.reverify_cleanup().unwrap_or_else(|| self.status())
    }
}

/// Test-only backend: run `spec.argv` with stdin/stdout pipes (stderr
/// merged into stdout via the shell is up to the caller) in its own process
/// group. Used where the environment forbids opening PTYs.
#[cfg(all(test, unix))]
pub(crate) fn spawn_piped(task_id: &str, spec: ToolSpec) -> Result<Arc<TerminalTask>, String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..])
        .env_clear()
        .envs(&spec.env)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let pid = Some(child.id() as i32);
    start(task_id, &spec, pid, Box::new(stdout), Box::new(stdin), Box::new(child), None)
}

impl Drop for TerminalTask {
    fn drop(&mut self) {
        self.shared.close_queue();
        if !*self.shared.exit_tx.borrow() {
            // Safety net: the manager should have called terminate().
            self.signal_group(libc::SIGKILL);
        }
    }
}

impl Shared {
    fn close_queue(&self) {
        self.queue.lock().unwrap().closed = true;
        self.queue_cv.notify_all();
    }

    fn bump_revision(&self) {
        let mut st = self.parser.lock().unwrap();
        st.revision += 1;
        let rev = st.revision;
        drop(st);
        self.rev_tx.send_replace(rev);
    }
}
