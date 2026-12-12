use crate::config::{FrozenCandidate, Mode, ProjectConfig};
use crate::platform::OsIdentity;
use crate::store::model::*;
use crate::util::{new_id, now_ms};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::watch;

pub const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const PROTOCOL_VERSION: &str = "v1";

/// Prefix of a commit-time storage restriction (recoverable in-process by retrying).
pub const RESTRICT_STORAGE: &str = "storage: ";

/// Prefix of a load-time restriction (state unusable; repair offline with `dw state`).
pub const RESTRICT_LOAD: &str = "state_unavailable: ";

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Live {
    NotObserved,
    Alive,
    Absent,
    Zombie,
    Unknown,
}

impl Live {
    pub fn as_str(&self) -> &'static str {
        match self {
            Live::NotObserved => "not_observed",
            Live::Alive => "alive",
            Live::Absent => "absent",
            Live::Zombie => "zombie",
            Live::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Observation {
    pub liveness: Live,
    pub at_ms: i64,
    pub reason: String,
    pub instance_id: Option<String>,
    pub pid: Option<i32>,
    pub source: String,
}

impl Default for Observation {
    fn default() -> Self {
        Observation {
            liveness: Live::NotObserved,
            at_ms: 0,
            reason: "not yet observed".into(),
            instance_id: None,
            pid: None,
            source: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HangStatus {
    NotConfigured,
    Checking,
    Pass,
    Fail,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct HangState {
    pub status: HangStatus,
    /// Threshold-confirmed assessment: Some(true)=hung, Some(false)=not hung.
    pub confirmed_hung: Option<bool>,
    /// The instance whose consecutive checks established `confirmed_hung`. Retained
    /// assessments must not be attributed to a replacement before its own thresholds.
    #[serde(skip)]
    pub confirmed_instance_id: Option<String>,
    pub fail_streak: u32,
    pub success_streak: u32,
    pub last_at_ms: i64,
    pub last_reason: String,
    pub generation: u64,
}

impl HangState {
    pub fn new(configured: bool) -> Self {
        HangState {
            status: if configured { HangStatus::Checking } else { HangStatus::NotConfigured },
            confirmed_hung: None,
            confirmed_instance_id: None,
            fail_streak: 0,
            success_streak: 0,
            last_at_ms: 0,
            last_reason: String::new(),
            generation: 0,
        }
    }
}

/// Runtime handle of a foreground instance owned by this run.
#[derive(Debug, Clone)]
pub struct FgRuntime {
    pub instance_id: String,
    pub pid: i32,
    pub pgid: i32,
    pub identity: Option<OsIdentity>,
    pub exited: watch::Receiver<Option<ExitInfo>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct SvcRt {
    /// In-memory dispatch fence: incremented by stop/cancel/exit/group failure.
    pub epoch: u64,
    /// The failed strong component revoked subsequent business steps of this operation.
    pub failed_group_op: Option<String>,
    /// Operation currently owning the target.
    pub claim: Option<String>,
    pub obs: Observation,
    pub metrics: Option<super::resources::ProcessMetrics>,
    pub hang: Option<HangState>,
    pub fg: Option<FgRuntime>,
    pub last_exit: Option<ExitInfo>,
    pub started_at_ms: i64,
    pub recovery_blockers: Vec<String>,
    pub check_running: bool,
}

pub struct Core {
    /// A configuration transaction is draining observers or awaiting durable publication.
    pub reloading: bool,
    /// Recovery starts only after first-inclusion operations hold durable claims.
    pub bootstrapping: bool,
    pub cfg: Arc<ProjectConfig>,
    pub candidate: Arc<FrozenCandidate>,
    pub state: State,
    pub rt: BTreeMap<String, SvcRt>,
    pub restricted: Option<String>,
    pub view_rev: u64,
    /// In-process mutation counter (one per enqueued complete-snapshot candidate).
    pub mutation_seq: u64,
    /// Complete-snapshot candidates queued but not yet acknowledged.
    pub commits_in_flight: u64,
    /// Estimated bytes the current snapshot serializes to (updated on each commit).
    pub snapshot_bytes: u64,
    pub exiting: Option<String>,
    pub state_revision: u64,
}

impl Core {
    /// Claims cover operations and PTY tasks, including unresolved cleanup. Unknown
    /// owners remain blocking until explicitly reconciled rather than silently stolen.
    pub fn claim_active(&self, owner: &str) -> bool {
        if let Some(op) = self.state.op(owner) {
            return !op.is_terminal();
        }
        if let Some(task) = self.state.tasks.iter().find(|t| t.task_id == owner) {
            return task.ended_ms.is_none() || task.status.contains("CleanupIncomplete");
        }
        true
    }

    pub fn svc(&self, sid: &str) -> Option<&ServiceRecord> {
        self.state.services.get(sid)
    }

    /// Resolve a runtime selection against this snapshot. Only the built-in
    /// @all is scoped by membership, regardless of liveness or startup policy.
    pub(crate) fn resolve_included_selection(&self, names: &[String]) -> Result<Vec<String>, String> {
        self.cfg
            .resolve_selection_with_all_filter(names, |sid| self.svc(sid).is_some_and(|r| r.included))
    }

    pub fn rt(&mut self, sid: &str) -> &mut SvcRt {
        self.rt.entry(sid.to_string()).or_default()
    }
}

/// Register a service the first time it is explicitly included.
pub fn register_service(_state: &mut State, sid: &str, mode: Mode, limit: u32) -> ServiceRecord {
    ServiceRecord {
        service_id: sid.to_string(),
        uid: new_id(&format!("svc-{sid}")),
        included: true,
        desired: Desired::Running,
        intent_revision: 1,
        runtime_args: Vec::new(),
        instance: None,
        instance_generation: 0,
        budget: Budget::new(limit),
        planned: None,
        resume: None,
        registered_ms: now_ms(),
        mode,
    }
}
