use super::state::{Core, RESTRICT_LOAD, RESTRICT_STORAGE};
use super::{budget, hooks, ops, sessions};
use crate::config::ProjectConfig;
use crate::output::{LogHub, LogLimits, StreamKind};
use crate::platform::OsIdentity;
use crate::store::model::*;
use crate::store::{CommitAck, CommitError, CommitRequest};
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
    writer: std::sync::mpsc::Sender<CommitRequest>,
    /// Writer FIFO revision, independent of the order async waiters observe their ACKs.
    next_commit_revision: std::sync::atomic::AtomicU64,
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
            writer,
            next_commit_revision: std::sync::atomic::AtomicU64::new(revision),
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
        core.view_rev += 1;
        self.view_tx.send_replace(core.view_rev);
    }

    /// Enqueue one complete-snapshot candidate.
    ///
    /// The writer serialises commits in FIFO order and the domain lock makes the enqueue order
    /// equal to the mutation order. ACK futures may resume out of order: the highest observed
    /// revision plus the number of pending waiters is therefore NOT the writer's next revision.
    fn enqueue(self: &Arc<Self>, core: &mut Core, recovering: bool) -> tokio::sync::oneshot::Receiver<Result<CommitAck, CommitError>> {
        core.mutation_seq += 1;
        let sequence = core.mutation_seq;
        let expected_revision = self.next_commit_revision.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        core.commits_in_flight += 1;
        let (writer_reply, writer_ack) = tokio::sync::oneshot::channel();
        let (reply, ack) = tokio::sync::oneshot::channel();
        let _ = self.writer.send(CommitRequest {
            mutation_seq: sequence,
            expected_revision,
            state: core.state.clone(),
            reply: writer_reply,
        });
        // Accounting belongs to the manager, not to the lifetime of an API/worker waiter.
        // Dropping a waiting future must not leave a phantom in-flight commit forever.
        let manager = self.clone();
        tokio::spawn(async move {
            manager.hooks().point(hooks::COMMIT).await;
            manager.hooks().point(&format!("commit_ack:{sequence}")).await;
            let result = writer_ack.await.unwrap_or_else(|_| Err(CommitError::Rejected("state writer stopped".into())));
            manager.commit_acknowledged(&result, recovering);
            let _ = reply.send(result);
        });
        ack
    }

    fn commit_acknowledged(&self, result: &Result<CommitAck, CommitError>, recovering: bool) {
        let first_failure = {
            let mut c = self.lock();
            c.commits_in_flight = c.commits_in_flight.saturating_sub(1);
            match result {
                Ok(ack) => {
                    if ack.revision >= c.state_revision {
                        c.state_revision = ack.revision;
                        if ack.payload_bytes > 0 {
                            c.snapshot_bytes = ack.payload_bytes;
                        }
                    }
                    if recovering {
                        c.restricted = None;
                        self.touch(&mut c);
                    }
                    false
                }
                Err(error) => {
                    // Publish failure atomically with draining this ACK, so a retry cannot
                    // see zero pending ACKs and then be restricted again by this old error.
                    let first = c.restricted.is_none();
                    c.restricted = Some(format!("{RESTRICT_STORAGE}{error}"));
                    self.touch(&mut c);
                    first
                }
            }
        };
        match result {
            Ok(_) => self.last_commit_ms.store(now_ms(), std::sync::atomic::Ordering::Relaxed),
            Err(error) => {
                self.event(
                    "storage",
                    &format!("state commit failed: {error}; new dispatch suspended until a full snapshot commits"),
                );
                if first_failure {
                    self.storage_retry_wake.notify_one();
                }
            }
        }
    }

    /// Apply a durable mutation and wait until it is committed. Side effects belonging to
    /// the mutation may only happen after this returns Ok.
    ///
    /// While storage is restricted the mutation is still applied in memory (facts such as
    /// "this instance stopped" must not be lost), but nothing is enqueued and Err is returned,
    /// so callers do not proceed to new side effects. The next successful full-snapshot
    /// commit (automatic retry or `dw manager storage-retry`) persists everything at once;
    /// no rollback is needed because each commit is a complete snapshot.
    pub async fn persist<R>(self: &Arc<Self>, f: impl FnOnce(&mut Core) -> R) -> Result<R, String> {
        let (r, rx) = {
            let mut c = self.lock();
            let r = f(&mut c);
            self.touch(&mut c);
            if let Some(reason) = &c.restricted {
                return Err(format!("storage unavailable ({reason}); change kept in memory, pending commit"));
            }
            (r, self.enqueue(&mut c, false))
        };
        match rx.await {
            Ok(Ok(_)) => Ok(r),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("commit acknowledgement task stopped".into()),
        }
    }

    /// Commit the complete current in-memory snapshot again; clears a commit-time storage
    /// restriction on success. Load-time restrictions are never cleared here.
    pub async fn storage_retry(self: &Arc<Self>) -> Result<u64, String> {
        let rx = {
            let mut c = self.lock();
            if c.reloading {
                return Err("configuration reload is still settling; retry storage afterwards".into());
            }
            match &c.restricted {
                None => return Ok(c.state_revision),
                Some(r) if r.starts_with(RESTRICT_LOAD) => return Err(format!("state could not be loaded at startup ({r}); stop the manager and use 'dw state check/restore/reinit'")),
                Some(r) if r.contains("writer stopped") => return Err("the state writer thread has stopped; restart the manager (dw manager shutdown is blocked; use SIGKILL and start again — the next run reconciles)".into()),
                _ => {}
            }
            if c.commits_in_flight != 0 {
                return Err("waiting for all previous commit acknowledgements before retrying storage".into());
            }
            self.next_commit_revision.store(c.state_revision, std::sync::atomic::Ordering::Relaxed);
            self.enqueue(&mut c, true)
        };
        match rx.await {
            Ok(Ok(ack)) => {
                self.event(
                    "storage",
                    &format!("state committed at revision {}; restriction cleared, dispatch resumed", ack.revision),
                );
                Ok(ack.revision)
            }
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("commit acknowledgement task stopped".into()),
        }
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
        let retained: std::collections::BTreeSet<String> = self.lock().state.operations.iter().map(|o| o.id.clone()).collect();
        for source in self.logs.list() {
            if let Some(op) = source.source_id.strip_prefix("op:")
                && !retained.contains(op)
            {
                self.logs.remove(&source.source_id);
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
