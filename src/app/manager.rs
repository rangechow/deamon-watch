use super::commits::{Commits, Writer};
use super::state::Core;
use super::{budget, hooks, ops, sessions};
use crate::config::ProjectConfig;
use crate::output::{LogHub, LogLimits, StreamKind};
use crate::platform::OsIdentity;
use crate::store::CommitRequest;
use crate::store::model::*;
use crate::terminal::TerminalTask;
use crate::util::now_ms;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize)]
pub struct ManagerIdent {
    pub deployment_id: String,
    pub deployment_scope: String,
    pub project_id: String,
    pub store_id: String,
    pub manager_run_id: String,
    pub launch_mode: LaunchMode,
    pub pid: i32,
    pub process_identity: Option<OsIdentity>,
    pub build_version: String,
    pub state_dir: PathBuf,
    pub deployment_root: PathBuf,
    pub read_socket: PathBuf,
    pub control_socket: PathBuf,
    pub uid: u32,
    pub started_ms: i64,
}

/// What `serve` asks `main` to do after the runtime has shut down.
#[derive(Debug)]
pub enum ServeOutcome {
    Exit(i32),
    /// Controlled exec handoff (foreground config apply).
    Exec {
        argv: Vec<String>,
        keep_fds: Vec<i32>,
    },
}

pub struct Manager {
    pub core: Mutex<Core>,
    pub watchers: Mutex<Option<super::observe::Watchers>>,
    pub(super) commits: Commits,
    pub(super) admissions: ops::PendingAdmissions,
    pub ident: ManagerIdent,
    pub logs: LogHub,
    pub view_tx: watch::Sender<u64>,
    pub shutdown: CancellationToken,
    pub outcome: Mutex<Option<ServeOutcome>>,
    pub tools: Mutex<BTreeMap<String, Arc<TerminalTask>>>,
    pub sessions: Mutex<sessions::Registry>,
    pub op_cancel: Mutex<BTreeMap<String, CancellationToken>>,
    pub loop_progress_ms: std::sync::atomic::AtomicI64,
    pub last_commit_ms: std::sync::atomic::AtomicI64,
    pub lock_fds: Mutex<Vec<i32>>,
    pub storage_retry_wake: tokio::sync::Notify,
    pub plans: Mutex<BTreeMap<String, ops::StoredPlan>>,
    /// Independent message-budget pools (control / completion / output / check).
    pub budget: budget::Ledger,
    /// Hook expansions observed in this run (op:service:label), for diagnostics and tests.
    pub hook_log: Mutex<Vec<String>>,
    /// Test pause points (inactive unless armed).
    hooks_arc: Arc<hooks::Hooks>,
    /// Service-state notifications, separate from command steps and test pause points.
    pub(crate) state_hooks: super::state_hooks::Dispatcher,
    pub launch_env: BTreeMap<String, String>,
    /// Rotation bookkeeping for `manager.log` (TECHNICAL-DESIGN §13.4). Only the writer side
    /// (the periodic task below) mutates it; readers of the log never rotate it.
    pub diag: Mutex<crate::output::DiagState>,
}

pub type M = Arc<Manager>;

/// Snapshot-budget check for callers that already hold the domain lock (admitting a request
/// happens under it, so taking the lock again would deadlock).
pub fn capacity_error_locked(c: &Core) -> Option<String> {
    capacity_error_for_locked(c, false)
}

/// Ordinary work leaves one operation's growth budget for stopping/exiting under pressure.
pub(crate) fn capacity_error_for_locked(c: &Core, stopping: bool) -> Option<String> {
    let limits = &c.cfg.limits;
    let in_flight = c.state.operations.iter().filter(|o| !o.is_terminal()).count() as u64 + 1;
    let slots = in_flight + u64::from(!stopping);
    let need = c.snapshot_bytes.saturating_add(slots.saturating_mul(limits.operation_state_bytes));
    if need > limits.max_state_bytes {
        return Some(format!(
            "state snapshot budget would be exceeded: about {need} bytes for {slots} operation slot(s), including stop headroom when applicable (current {} + {} reserved each) against a limit of {}",
            c.snapshot_bytes, limits.operation_state_bytes, limits.max_state_bytes
        ));
    }
    None
}

impl Manager {
    pub fn new(core: Core, writer: std::sync::mpsc::Sender<CommitRequest>, ident: ManagerIdent, launch_env: BTreeMap<String, String>) -> M {
        Self::with_writer(core, Writer::Embedded(writer), ident, launch_env)
    }

    pub(super) fn with_writer(core: Core, writer: Writer, ident: ManagerIdent, launch_env: BTreeMap<String, String>) -> M {
        let limits = core.cfg.limits.clone();
        let revision = core.state_revision;
        let logs = LogHub::new(LogLimits {
            history_bytes: limits.log_history_bytes,
            history_records: limits.log_history_records,
            max_line_bytes: limits.max_line_bytes,
            subscriber_queue: limits.log_history_records.clamp(64, 8192) as usize,
        });
        let sessions = sessions::Registry::new(core.cfg.frontend_sessions.clone(), limits.max_sessions as usize);
        let (view_tx, _) = watch::channel(0);
        Arc::new(Manager {
            core: Mutex::new(core),
            watchers: Mutex::new(None),
            commits: Commits::new(writer, revision),
            admissions: ops::PendingAdmissions::default(),
            ident,
            logs,
            view_tx,
            shutdown: CancellationToken::new(),
            outcome: Mutex::new(None),
            tools: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(sessions),
            op_cancel: Mutex::new(BTreeMap::new()),
            loop_progress_ms: std::sync::atomic::AtomicI64::new(now_ms()),
            last_commit_ms: std::sync::atomic::AtomicI64::new(0),
            lock_fds: Mutex::new(vec![]),
            storage_retry_wake: tokio::sync::Notify::new(),
            plans: Mutex::new(BTreeMap::new()),
            budget: budget::Ledger::new(&[
                (budget::Class::Control, limits.max_operations_in_flight),
                (budget::Class::Completion, limits.max_operations_in_flight.saturating_mul(4).max(64)),
                (budget::Class::Output, limits.log_history_records.max(1024)),
                (budget::Class::Check, limits.check_concurrency),
            ]),
            hook_log: Mutex::new(Vec::new()),
            hooks_arc: Arc::new(hooks::Hooks::default()),
            state_hooks: super::state_hooks::Dispatcher::default(),
            launch_env: crate::config::loader::inherited_environment(launch_env),
            diag: Mutex::new(crate::output::DiagState::default()),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn cfg(&self) -> Arc<ProjectConfig> {
        self.lock().cfg.clone()
    }

    /// Bump the view revision (observation or state change) and wake waiters.
    pub fn touch(&self, core: &mut Core) {
        self.state_hooks.record(core);
        self.notify_view(core);
    }

    /// Process metrics and query visibility do not change business hook conditions.
    pub(super) fn notify_view(&self, core: &mut Core) {
        core.view_rev += 1;
        self.view_tx.send_replace(core.view_rev);
    }

    /// Manager event (also mirrored to the diagnostic log).
    pub fn event(&self, kind: &str, msg: &str) {
        let line = format!("[{kind}] {msg}");
        self.logs.source("events").push(StreamKind::Event, None, &line, false);
        eprintln!("{} {}", crate::util::now_rfc3339(), line);
    }

    pub fn op_token(&self, op_id: &str) -> CancellationToken {
        self.op_cancel.lock().unwrap().entry(op_id.to_string()).or_default().clone()
    }

    /// Test-only access to the pause-point registry (shared with the manager's own state).
    /// Pause points used by production code (one shared registry).
    pub fn hooks(&self) -> &hooks::Hooks {
        &self.hooks_arc
    }

    /// How many times a hook label was expanded for one (operation, service).
    pub fn hook_expansions(&self, op_id: &str, sid: &str, label: &str) -> usize {
        let want = format!("{op_id}:{sid}:{label}");
        self.hook_log.lock().unwrap().iter().filter(|x| **x == want).count()
    }

    /// Bounded diagnostic history; recording hook execution must not grow for the lifetime
    /// of a resident manager. Business audit results remain in the retained operations.
    pub(crate) fn record_hook(&self, op_id: &str, sid: &str, label: &str) {
        let mut history = self.hook_log.lock().unwrap();
        if history.len() >= 4096 {
            history.drain(..1024);
        }
        history.push(format!("{op_id}:{sid}:{label}"));
    }

    pub(crate) fn prune_output_history(&self) {
        // List sources first so an operation registered after the control
        // snapshot can never be mistaken for an expired one.
        let sources = self.logs.operation_ids();
        let disk = self.logs.disk().filter(|d| d.prune_due());
        if sources.is_empty() && disk.is_none() {
            return;
        }
        let c = self.lock();
        let retained: std::collections::BTreeSet<String> = c.state.operations.iter().map(|o| o.id.clone()).collect();
        let sweep = disk
            .filter(|_| c.restricted.is_none())
            .map(|d| (d, c.state.id_seq, ops::protected_operations(&c.state)));
        drop(c);
        if let Some((disk, through, keep)) = sweep {
            disk.prune_operations(through, keep);
        }
        for id in sources {
            if !retained.contains(&id) {
                self.logs.remove(&format!("op:{id}"));
            }
        }
    }

    pub fn test_hooks(&self) -> Arc<hooks::Hooks> {
        self.hooks_arc.clone()
    }

    /// Would admitting one more operation fit within the snapshot budget?
    ///
    /// The reserved size is per in-flight operation: every admitted operation may write its
    /// terminal/cleanup records. Refusing here keeps the failure at admission time instead of
    /// turning it into a failed commit later (§6.1).
    pub fn capacity_error(&self) -> Option<String> {
        let c = self.lock();
        capacity_error_locked(&c)
    }

    pub fn is_restricted(&self) -> Option<String> {
        self.lock().restricted.clone()
    }

    pub fn request_shutdown(&self, outcome: ServeOutcome) {
        *self.outcome.lock().unwrap() = Some(outcome);
        self.shutdown.cancel();
    }
}
