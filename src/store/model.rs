//! Persistent control state (the payload of state.json).
//!
//! Every field that must survive a manager restart lives here; observations, fences and
//! process handles are runtime-only and live in the coordinator.

pub use super::launch_args::LaunchArgs;
use crate::config::Mode;
use crate::platform::OsIdentity;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub deployment_id: String,
    pub project_id: String,
    pub store_id: String,
    pub runs: Vec<RunRecord>,
    pub current_config: Option<ConfigRef>,
    /// Published request-acceptance generation (decimal string on the wire).
    pub request_generation: u64,
    /// Highest generation whose request records may have been reclaimed. A request from a
    /// generation at or below this watermark without a retained record is definitively
    /// `expired`; a *newer* generation is always still retained (§6.2).
    #[serde(default)]
    pub request_generation_watermark: u64,
    pub requests: BTreeMap<String, RequestRecord>,
    pub services: BTreeMap<String, ServiceRecord>,
    pub retired_services: Vec<ServiceRecord>,
    pub suppressions: Vec<Suppression>,
    pub safety_blocks: Vec<SafetyBlock>,
    /// Frozen declared cleanup commands that failed. They are retried only by an explicit
    /// request, independently of the already completed main command.
    #[serde(default)]
    pub pending_cleanups: Vec<PendingCleanup>,
    pub operations: Vec<Operation>,
    pub tasks: Vec<TaskRecord>,
    pub id_seq: u64,
    /// OS boot generation (Linux boot_id, macOS boot time) this state was written in.
    /// External identity evidence recorded on disk is only comparable within the same boot;
    /// after a reboot or container recreation a numeric mismatch proves nothing.
    #[serde(default)]
    pub boot_generation: Option<String>,
}

impl State {
    pub fn new(deployment_id: &str, project_id: &str, store_id: &str) -> State {
        State {
            deployment_id: deployment_id.into(),
            project_id: project_id.into(),
            store_id: store_id.into(),
            runs: vec![],
            current_config: None,
            request_generation: 1,
            request_generation_watermark: 0,
            requests: BTreeMap::new(),
            services: BTreeMap::new(),
            retired_services: vec![],
            suppressions: vec![],
            safety_blocks: vec![],
            pending_cleanups: vec![],
            operations: vec![],
            tasks: vec![],
            id_seq: 0,
            boot_generation: None,
        }
    }

    pub fn next_id(&mut self, prefix: &str) -> String {
        self.id_seq += 1;
        format!("{prefix}-{}", self.id_seq)
    }

    pub fn op(&self, id: &str) -> Option<&Operation> {
        self.operations.iter().rev().find(|o| o.id == id)
    }
    pub fn op_mut(&mut self, id: &str) -> Option<&mut Operation> {
        self.operations.iter_mut().rev().find(|o| o.id == id)
    }
    pub fn svc_by_uid(&self, uid: &str) -> Option<&ServiceRecord> {
        self.services.values().find(|s| s.uid == uid)
    }

    /// Check structural invariants after load.
    pub fn validate(&self) -> Result<(), String> {
        let mut uids = BTreeSet::new();
        for (k, s) in &self.services {
            if &s.service_id != k {
                return Err(format!("service key mismatch for {k}"));
            }
            if !uids.insert(&s.uid) {
                return Err(format!("duplicate service uid {}", s.uid));
            }
            if s.budget.reserved.len() as u64 > 1000 {
                return Err("implausible reservation count".into());
            }
        }
        let mut ids = BTreeSet::new();
        for o in &self.operations {
            if !ids.insert(&o.id) {
                return Err(format!("duplicate operation id {}", o.id));
            }
        }
        for (rid, r) in &self.requests {
            if !ids.contains(&r.operation_id) && r.operation_id.is_empty() {
                return Err(format!("request {rid} without operation"));
            }
        }
        let mut sids = BTreeSet::new();
        for s in &self.suppressions {
            if !sids.insert(&s.id) {
                return Err(format!("duplicate suppression id {}", s.id));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    Detached,
    Foreground,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunRecord {
    pub run_id: String,
    pub launch_mode: LaunchMode,
    pub pid: i32,
    pub identity: Option<OsIdentity>,
    pub startup_nonce: String,
    pub config_digest: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub end_reason: Option<String>,
    /// How this run came to be: "start", "run", "apply:<operation_id>".
    pub origin: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConfigRef {
    pub candidate_digest: String,
    pub config_revision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RequestRecord {
    pub digest: String,
    pub operation_id: String,
    pub accepted_ms: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Desired {
    Running,
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServiceRecord {
    pub service_id: String,
    pub uid: String,
    pub included: bool,
    pub desired: Desired,
    pub intent_revision: u64,
    /// Private arguments bound to this service registration's running intent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime_args: Vec<String>,
    pub instance: Option<InstanceRecord>,
    pub instance_generation: u64,
    pub budget: Budget,
    pub planned: Option<PlannedTicket>,
    /// One explicit start authorized by a successful temporary stop; not failure recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<ResumeTicket>,
    pub registered_ms: i64,
    pub mode: Mode,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ResumeTicket {
    pub stop_operation_id: String,
    pub intent_revision: u64,
    pub instance_generation: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub pid: i32,
    pub uid: u32,
    pub os_identity: OsIdentity,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub generation: u64,
    pub mode: Mode,
    pub pid: i32,
    /// Process group created by dw for foreground instances.
    pub pgid: Option<i32>,
    pub uid: u32,
    pub os_identity: OsIdentity,
    pub members: Vec<Member>,
    pub started_ms: i64,
    pub origin_operation: Option<String>,
    /// None for an externally adopted instance or an unconfirmed launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_args_digest: Option<String>,
    pub manager_run_id: String,
    /// Set while a dw operation intends this instance to end (stop/restart/exit).
    pub expected_end: Option<String>,
}

/// Where the most recent budget reset came from (PRD F04: both sources exist and are
/// separately visible; the epoch advances either way).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResetSource {
    /// An operator ran `dw recovery reset`.
    Explicit,
    /// The instance stayed alive past `recovery.stable_reset`.
    StableWindow,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub epoch: u64,
    pub limit: u32,
    pub used: u32,
    pub reserved: Vec<String>,
    pub next_allowed_ms: i64,
    /// Source and time of the last reset, kept distinct so queries can tell an operator
    /// reset from a stable-window reset.
    #[serde(default)]
    pub last_reset_source: Option<ResetSource>,
    #[serde(default)]
    pub last_reset_ms: Option<i64>,
}

impl Budget {
    pub fn new(limit: u32) -> Budget {
        Budget {
            epoch: 1,
            limit,
            used: 0,
            reserved: vec![],
            next_allowed_ms: 0,
            last_reset_source: None,
            last_reset_ms: None,
        }
    }
    pub fn available(&self) -> bool {
        (self.used as u64 + self.reserved.len() as u64) < self.limit as u64
    }
    pub fn exhausted(&self) -> bool {
        !self.available()
    }

    /// True when something was consumed or a retry is pending, i.e. a reset would actually
    /// change the record. Guards the stable window against advancing the epoch on every
    /// observation tick.
    pub fn has_pending_state(&self, now_ms: i64) -> bool {
        self.used > 0 || self.next_allowed_ms > now_ms
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Available,
    Reserved,
    Consumed,
    Superseded,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlannedTicket {
    pub exit_operation_id: String,
    pub instance_generation: u64,
    pub state: TicketState,
    pub attempt_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SuppressionKind {
    /// Cancelled manual start/restart left targets not running.
    Cancel,
    /// Strong group failure in an operation.
    GroupFailure,
    /// A manager exit operation is (or was) stopping things.
    ManagerExit,
    /// User paused automatic recovery.
    UserPause,
    /// Cancelled recovery operation pauses further recovery.
    RecoveryCancel,
    /// A maintenance/tool task declared a recovery pause.
    TaskPause,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Suppression {
    pub id: String,
    pub kind: SuppressionKind,
    pub root_operation_id: Option<String>,
    /// Remaining target service uids.
    pub targets: BTreeSet<String>,
    pub reason: String,
    pub created_ms: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    ExecutionUnknown,
    CleanupIncomplete,
    DeclaredCleanup,
    IdentityUnknown,
    OrphanForeground,
    Zombie,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PendingCleanup {
    pub block_id: String,
    pub operation_id: String,
    pub service_id: String,
    pub service_uid: String,
    pub label: String,
    pub command: crate::config::CommandSpec,
    /// Successful execution is committed before its block is released, preventing a retry
    /// of the command merely because committing the release failed.
    #[serde(default)]
    pub completed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExecutorRecord {
    pub pid: i32,
    pub pgid: Option<i32>,
    pub os_identity: Option<OsIdentity>,
    pub step_id: String,
    pub operation_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SafetyBlock {
    pub id: String,
    pub service_uid: String,
    pub kind: BlockKind,
    pub reason: String,
    pub created_ms: i64,
    pub executor: Option<ExecutorRecord>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Manual,
    Initial,
    Recovery,
    Resume,
    PlannedStart,
    Maintenance,
    ManagerExit,
    ConfigApply,
    Tool,
}

impl Source {
    /// Token exposed to declared actions as `DW_OPERATION_SOURCE` and as the `source` key in
    /// a v2 request's `params` (SCRIPT-PROTOCOL §2.1). It mirrors the persisted [`Source`]
    /// exactly, so an action can never invent a different origin.
    pub fn wire_token(self) -> &'static str {
        match self {
            Source::Manual => "manual",
            Source::Initial => "initial",
            Source::Recovery => "recovery",
            Source::Resume => "resume",
            Source::PlannedStart => "planned",
            Source::Maintenance => "maintenance",
            Source::ManagerExit => "exit",
            Source::ConfigApply => "config_apply",
            Source::Tool => "task",
        }
    }

    /// Token actually injected: the PRD lists a check-driven restart ("hang") separately
    /// from an absence-driven recovery, so the trigger refines it.
    pub fn injected_token(self, trigger: Option<&str>) -> &'static str {
        match (self, trigger) {
            (Source::Recovery, Some("hang")) => "hang",
            _ => self.wire_token(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    Persistent,
    UntilRecovery,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Stop,
    StopUntilRecovery,
    RecoveryReset,
    Restart,
    Reload,
    Include,
    Exclude,
    Exit,
    Apply,
    Task(String),
    /// A declared `sequences.<name>`: ordered stages executed as one operation (0.7.0).
    Sequence(String),
    Tool(String),
}

impl Action {
    pub fn name(&self) -> String {
        match self {
            Action::Task(n) => format!("task:{n}"),
            Action::Sequence(n) => format!("sequence:{n}"),
            Action::Tool(n) => format!("tool:{n}"),
            other => serde_json::to_value(other).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default(),
        }
    }
    pub fn is_mutation(&self) -> bool {
        !matches!(self, Action::Include | Action::Exclude)
    }
    /// Maintenance-class work (tasks, sequences, tools) shares one capacity pool and the same
    /// target-inclusion rules; lifecycle actions keep their own reserved pools.
    pub fn is_maintenance(&self) -> bool {
        matches!(self, Action::Task(_) | Action::Sequence(_) | Action::Tool(_))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    WaitingDependencies,
    Executing,
    Confirming,
    Cleaning,
    Terminal,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Failed,
    Partial,
    Cancelled,
    TimedOut,
    Unknown,
    Abandoned,
    Skipped,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TargetRef {
    pub service_id: String,
    pub uid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct TargetResult {
    pub service_id: String,
    pub uid: String,
    pub phase: Option<Phase>,
    pub outcome: Option<Outcome>,
    /// Action (script) result layer, e.g. "success", "failure", "noop", "timed_out".
    pub action_result: Option<String>,
    /// Business post-condition, e.g. "alive", "absent", "zombie", "unknown".
    pub observed: Option<String>,
    /// Cleanup layer: "not_needed", "confirmed", "incomplete".
    pub cleanup: Option<String>,
    pub message: Option<String>,
    pub via_force: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Planned,
    Released,
    Finished,
    NotReleased,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StepRecord {
    pub step_id: String,
    pub service_id: Option<String>,
    pub action: String,
    pub invocation_id: String,
    pub state: StepState,
    pub executor: Option<ExecutorRecord>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub result: Option<String>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub id: String,
    pub request_id: Option<String>,
    pub source: Source,
    pub action: Action,
    pub targets: Vec<TargetRef>,
    pub groups: Vec<Vec<String>>,
    pub config_revision: String,
    pub run_id: String,
    pub created_ms: i64,
    pub deadline_ms: i64,
    pub ended_ms: Option<i64>,
    pub phase: Phase,
    pub outcome: Option<Outcome>,
    /// The terminal snapshot is being committed/published. Never persist this local
    /// visibility guard: a loaded terminal snapshot has already crossed the writer boundary.
    #[serde(skip)]
    pub result_pending: bool,
    pub items: Vec<TargetResult>,
    pub steps: Vec<StepRecord>,
    pub cancel_requested: bool,
    pub attempt_id: Option<String>,
    pub origin_session_id: Option<String>,
    pub params: BTreeMap<String, String>,
    /// Never placed in public operation extras. Empty when the default launch is used.
    #[serde(default, skip_serializing_if = "LaunchArgs::is_empty")]
    pub launch_args: LaunchArgs,
    pub error: Option<String>,
    /// Operation-specific data (exit scope, apply candidate, …).
    pub extra: serde_json::Value,
}

impl Operation {
    pub fn is_terminal(&self) -> bool {
        self.phase == Phase::Terminal && !self.result_pending
    }
    pub fn item_mut(&mut self, sid: &str) -> Option<&mut TargetResult> {
        self.items.iter_mut().find(|i| i.service_id == sid)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TaskRecord {
    pub task_id: String,
    pub kind: String,
    pub name: String,
    pub operation_id: String,
    pub run_id: String,
    pub pid: Option<i32>,
    pub os_identity: Option<OsIdentity>,
    pub targets: Vec<String>,
    pub created_ms: i64,
    pub ended_ms: Option<i64>,
    pub status: String,
}
