//! Typed, validated, immutable project configuration.

use crate::util::Millis;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Foreground,
    Daemon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Management {
    Managed,
    Observe,
}

/// How a `depends_on` edge constrains the two directions of an operation.
///
/// | coupling | start: predecessor failed | stop: dependent failed | out-of-scope predecessor |
/// |---|---|---|---|
/// | `order` (default) | blocks | continues | must be alive |
/// | `after` | continues (ordering only) | continues | not consulted |
/// | `strong` | blocks | blocks | must be alive |
///
/// `after` is for callers that only need a phase boundary: the predecessor's attempt must
/// finish, but its result says nothing about whether the next service may start. Use it for
/// script-driven cold starts where one broken service must not stop the rest (A77).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coupling {
    Order,
    After,
    Strong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseKind {
    #[serde(rename = "dw-script-v2")]
    DwScriptV2,
    #[serde(rename = "dw-script-v1")]
    DwScriptV1,
    ExitCode,
}

impl ResponseKind {
    pub fn protocol(self) -> &'static str {
        match self {
            Self::DwScriptV2 => crate::protocol::script::SIMPLE_PROTOCOL,
            _ => crate::protocol::script::PROTOCOL,
        }
    }

    pub fn is_structured(self) -> bool {
        self != Self::ExitCode
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnHang {
    Observe,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Concurrency {
    None,
    Exclusive,
}

/// A fully resolved command: argv, cwd and the final per-action environment.
///
/// A4/A75: steps belong to the command that declares them, not to the service. They are not
/// nested (`CommandSpec` inside `CommandSpec` has no steps of its own), so expansion is one
/// level deep by construction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    /// Compiled service bindings for project actions; absent in older frozen commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_template: Option<super::runtime_template::RuntimeCommand>,
    /// Private wire name retained for frozen-candidate digests and pending cleanups.
    /// YAML and public config views use `command`.
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub response: ResponseKind,
    pub success_exit_codes: Vec<i32>,
    pub timeout: Option<Millis>,
    /// Run before the command; a failure there skips the command and fails the target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<CommandSpec>,
    /// Run after the command succeeded and its post-condition held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_success: Vec<CommandSpec>,
    /// Run after the command failed, timed out or was cancelled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_failure: Vec<CommandSpec>,
    /// Always run last, whatever the command outcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<CommandSpec>,
}

impl CommandSpec {
    pub fn timeout_or(&self, d: u64) -> Millis {
        self.timeout.unwrap_or(Millis(d))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForegroundConfig {
    pub run: CommandSpec,
    pub stop_timeout: Millis,
    pub stop_signal: i32,
    pub stop: Option<CommandSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Inspector {
    Script {
        command: Box<CommandSpec>,
    },
    PidFile {
        path: PathBuf,
        /// Optional executable basename the process must have.
        expect_exe: Option<String>,
        /// The business guarantees "file missing" means not running (see protocol §5.3).
        missing_means_absent: bool,
    },
    /// A glob locator uses the same PID-file identity checks after resolving candidates.
    /// Kept separate so existing literal PID-file candidates retain their wire bytes.
    PidGlob {
        path: PathBuf,
        expect_exe: Option<String>,
        missing_means_absent: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DaemonConfig {
    pub inspect: Inspector,
    /// A71: how a non-success start command is reconciled with an instance that is in fact
    /// alive. `Strict` (default) keeps the historical behaviour: command failure is failure.
    pub alive_overrides_command: AliveOverride,
    /// Mutation capabilities are optional only for an explicitly observe-only service.
    pub start: Option<CommandSpec>,
    pub stop: Option<CommandSpec>,
    pub force_stop: Option<CommandSpec>,
    pub restart: Option<CommandSpec>,
    pub reload: Option<CommandSpec>,
    pub confirm_interval: Millis,
    pub confirm_timeout: Millis,
    pub watch_interval: Millis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CheckKind {
    Exec {
        command: Box<CommandSpec>,
    },
    Http {
        url: String,
        expect_status: Vec<u16>,
        body_contains: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HangCheck {
    pub kind: CheckKind,
    pub interval: Millis,
    pub timeout: Millis,
    pub failure_threshold: u32,
    pub success_threshold: u32,
    pub startup_grace: Millis,
}

/// Optional progressive retry spacing (TECHNICAL-DESIGN §6.4).
///
/// The first `fast_attempts` attempts (1-based, so a value of 3 covers attempts 1-3) are
/// spaced by `fast_interval`; every later attempt uses `slow_interval`. The interval is
/// chosen from the attempt count already used when the retry is scheduled, so it never
/// depends on wall-clock state or on what a client observes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackoffConfig {
    pub fast_attempts: u32,
    pub fast_interval: Millis,
    pub slow_interval: Millis,
}

impl BackoffConfig {
    /// Interval to use after `used` attempts have been consumed.
    pub fn interval_for(&self, used: u32) -> Millis {
        if used <= self.fast_attempts { self.fast_interval } else { self.slow_interval }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryConfig {
    pub enabled: bool,
    pub max_attempts: u32,
    /// Base retry spacing. Used when neither `backoff` nor `stable_reset` narrows it.
    pub interval: Millis,
    /// A service that stays alive this long is considered stably recovered: the used-attempt
    /// count and the next-allowed time are cleared and a source-tagged reset is recorded
    /// (PRD F04). `None` keeps the explicit-reset-only semantics.
    pub stable_reset: Option<Millis>,
    /// Optional fast/slow spacing. `None` keeps a single fixed interval.
    pub backoff: Option<BackoffConfig>,
    pub on_hang: OnHang,
    pub confirm_timeout: Millis,
}

impl RecoveryConfig {
    /// Interval that applies once `used` attempts have been consumed.
    pub fn next_interval(&self, used: u32) -> Millis {
        self.backoff.as_ref().map(|b| b.interval_for(used)).unwrap_or(self.interval)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogSourceConfig {
    pub id: String,
    /// A single literal path; retained for existing configurations and snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Absolute glob patterns, including an escaped literal service working directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<PathBuf>,
}

/// A named directory or file for on-demand browsing. Only the declaration is frozen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSourceConfig {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateHook {
    /// Notification command; the public YAML keeps its fields beside `repeat_interval`.
    pub command: CommandSpec,
    pub repeat_interval: Option<Millis>,
}

/// Optional service-state notifications, independent of command-level lifecycle steps.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_down: Option<StateHook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_up: Option<StateHook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_hang: Option<StateHook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_recovery_exhausted: Option<StateHook>,
}

impl ServiceHooks {
    pub fn is_empty(&self) -> bool {
        self.on_down.is_none() && self.on_up.is_none() && self.on_hang.is_none() && self.on_recovery_exhausted.is_none()
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub id: String,
    pub display_name: String,
    /// Automatically include and start with manager startup/config activation.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sidecar: bool,
    /// Permit explicit, ordered arguments on manual service start/restart.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_runtime_args: bool,
    pub mode: Mode,
    pub enabled: bool,
    pub management: Management,
    pub resource_key: Option<String>,
    pub foreground: Option<ForegroundConfig>,
    pub daemon: Option<DaemonConfig>,
    pub depends_on: BTreeMap<String, Coupling>,
    pub hang_check: Option<HangCheck>,
    pub recovery: RecoveryConfig,
    pub logs: Vec<LogSourceConfig>,
    // Omission preserves the serialized bytes and digests of existing frozen candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configs: Vec<ConfigSourceConfig>,
    #[serde(default, skip_serializing_if = "ServiceHooks::is_empty")]
    pub hooks: ServiceHooks,
}

impl ServiceConfig {
    pub fn can_reload(&self) -> bool {
        self.daemon.as_ref().map(|d| d.reload.is_some()).unwrap_or(false)
    }

    /// The command a given root action runs for this service.
    ///
    /// A75: steps are declared per command, so the executor must know which command it is
    /// about to run before it can expand them. `None` means the action has no single
    /// command (a foreground restart, or a stop that falls back to the default signal).
    pub fn action_command(&self, action: ActionKind) -> Option<&CommandSpec> {
        match action {
            ActionKind::Start => match (self.mode, &self.foreground) {
                (Mode::Foreground, Some(f)) => Some(&f.run),
                _ => self.daemon.as_ref().and_then(|d| d.start.as_ref()),
            },
            ActionKind::Stop => match (self.mode, &self.foreground) {
                (Mode::Foreground, Some(f)) => f.stop.as_ref(),
                _ => self.daemon.as_ref().and_then(|d| d.stop.as_ref()),
            },
            ActionKind::ForceStop => self.daemon.as_ref().and_then(|d| d.force_stop.as_ref()),
            ActionKind::Restart => self.daemon.as_ref().and_then(|d| d.restart.as_ref()),
            ActionKind::Reload => self.daemon.as_ref().and_then(|d| d.reload.as_ref()),
        }
    }
}

/// The root action whose declared command owns a set of steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Start,
    Stop,
    ForceStop,
    Restart,
    Reload,
}

/// A named set of services plus its place in the phase order.
///
/// Members start in parallel with each other; a group declared `after: [other]` starts only
/// once every member of `other` (that is part of the same operation) has finished its attempt.
/// Group phases are *ordering only*: a failure inside `other` does not stop this group, matching
/// `Coupling::After`. Hard gating stays on `depends_on` (`order`/`strong`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupConfig {
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolConfig {
    pub id: String,
    /// Private wire name; YAML and public config views use `command`.
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub targets: Vec<String>,
    pub concurrency: Concurrency,
    pub pause_recovery: bool,
    pub idle_timeout: Millis,
    pub max_runtime: Millis,
    pub retain_output: bool,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParamType {
    String,
    Integer,
    Bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub ty: ParamType,
    pub required: bool,
    pub allowed: Vec<String>,
    /// Environment variable name the value is passed as (DW_PARAM_<NAME> by default).
    pub env: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionConfig {
    pub id: String,
    pub steps: Vec<CommandSpec>,
    pub cleanup: Vec<CommandSpec>,
    /// Static targets, used when `targets_from` is `Config`.
    pub targets: Vec<String>,
    /// A74: where the target list comes from.
    pub targets_from: TargetsFrom,
    /// A74: keep going after a target failed (default: stop and mark the rest skipped).
    pub continue_on_failure: bool,
    pub concurrency: Concurrency,
    pub pause_recovery: bool,
    pub params: BTreeMap<String, ParamSpec>,
    pub timeout: Millis,
}

/// How to reconcile "the start command failed" with "the instance is alive anyway" (A71).
///
/// Only meaningful when the instance was verified alive and not a zombie; a zombie, a missing
/// instance or an unverifiable identity is always a failure regardless of this setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AliveOverride {
    /// The command decides. A failure stays a failure and blocks downstream starts.
    #[default]
    Strict,
    /// An alive instance wins: the action is a success and downstream starts proceed. The raw
    /// exit code and failure reason are still recorded.
    Lax,
    /// The action still fails, but downstream is not blocked; the event notes the difference.
    Error,
}

/// One ordered stage of a `sequences.<name>` operation.
///
/// A stage either delegates to a declared `actions.<name>` (command semantics) or to a built-in
/// lifecycle action. Stages never nest, and a sequence is not a scheduler: there is no
/// conditional or data flow between stages beyond the shared target set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum StageSpec {
    Task { task: String },
    Operation { operation: SeqOperation },
}

/// Lifecycle actions a sequence stage may invoke.
///
/// `Stop` is deliberately absent: stop ordering is derived from the reverse dependency DAG and
/// group phases, which a flat stage list cannot express without contradicting that model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeqOperation {
    Start,
    Restart,
}

/// What to do with the remaining stages when one stage fails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageFailure {
    /// Skip the rest and mark them `skipped` (default).
    #[default]
    Stop,
    /// Run the rest anyway; the operation aggregates to `partial` when outcomes differ.
    Continue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceConfig {
    pub id: String,
    pub stages: Vec<StageSpec>,
    /// Pause automatic recovery for the whole operation (a `TaskPause` bound to this operation).
    pub pause_recovery: bool,
    pub on_stage_failure: StageFailure,
    /// Stages share one target set, so only `runtime` is meaningful.
    pub targets_from: TargetsFrom,
    pub timeout: Millis,
}

/// Maximum stages in one sequence: a guard against turning a sequence into a scheduler.
pub const MAX_SEQUENCE_STAGES: usize = 8;

/// Where a maintenance command takes its targets from (A74).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TargetsFrom {
    /// The statically declared `targets` list.
    #[default]
    Config,
    /// The targets supplied by the caller; declaring `targets` as well is an error.
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionLimits {
    pub idle_timeout: Millis,
    pub max_lifetime: Millis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct AccessConfig {
    pub read_uids: Vec<u32>,
    pub control_uids: Vec<u32>,
    /// Local groups granted read-only access (the peer's supplementary groups are checked).
    pub read_gids: Vec<u32>,
    /// Local groups granted control access.
    pub control_gids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub log_history_bytes: u64,
    pub log_history_records: u64,
    pub max_line_bytes: u64,
    pub max_operations_in_flight: u64,
    /// Reserved capacity for stop/cancel so they are never queued behind ordinary starts.
    pub stop_reserve: u64,
    pub max_tools: u64,
    pub max_sessions: u64,
    pub check_concurrency: u64,
    pub max_state_bytes: u64,
    /// Bytes of snapshot growth an admitted operation may need for its terminal/cleanup
    /// records (steps, results, suppression). Admission refuses an operation that would not
    /// fit even after all in-flight operations are accounted for (§6.1).
    pub operation_state_bytes: u64,
    pub request_retention: u64,
    pub operation_history: u64,
    /// Capacity of the manager's own diagnostic log (`manager.log`) before rotation
    /// (TECHNICAL-DESIGN §13.4). Rotated by the writer side only.
    pub manager_log_bytes: u64,
    /// Rotated copies to keep (`manager.log.1`, ...). Zero keeps none.
    pub manager_log_keep: u64,
    /// Upper bound on service commands executed concurrently by one scheduling pass (a start,
    /// a stop or one phase of a restart). `None` keeps the historical unbounded behaviour.
    /// Declaring it is an overload guard for hosts that start dozens of services at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_starts: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            log_history_bytes: 4 * 1024 * 1024,
            log_history_records: 20_000,
            max_line_bytes: 16 * 1024,
            max_operations_in_flight: 256,
            stop_reserve: 16,
            max_tools: 16,
            max_sessions: 64,
            check_concurrency: 16,
            max_state_bytes: 64 * 1024 * 1024,
            operation_state_bytes: 64 * 1024,
            request_retention: 5000,
            operation_history: 500,
            manager_log_bytes: 8 * 1024 * 1024,
            manager_log_keep: 1,
            max_parallel_starts: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub schema_version: u32,
    pub project_id: String,
    pub root_dir: PathBuf,
    pub services: BTreeMap<String, ServiceConfig>,
    /// Declaration order is observable in status and initial operation target lists.
    /// Omit an absent legacy order so old frozen candidates retain their digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_order: Vec<String>,
    pub groups: BTreeMap<String, GroupConfig>,
    pub tools: BTreeMap<String, ToolConfig>,
    pub actions: BTreeMap<String, ActionConfig>,
    /// Ordered multi-stage operations (0.7.0). Absent in older frozen candidates.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sequences: BTreeMap<String, SequenceConfig>,
    pub frontend_sessions: SessionLimits,
    pub access: AccessConfig,
    pub limits: Limits,
}

impl ProjectConfig {
    pub fn ordered_services(&self) -> impl Iterator<Item = &ServiceConfig> {
        self.service_order.iter().filter_map(|id| self.services.get(id)).chain(
            self.services
                .iter()
                .filter(|(id, _)| !self.service_order.contains(id))
                .map(|(_, service)| service),
        )
    }

    /// Effective-behaviour digest (independent of the source file manifest).
    pub fn revision(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("config serializes");
        format!("cfg-{}", &crate::util::sha256_hex(&bytes)[..16])
    }
}

/// A frozen, content-addressed candidate: the config plus its sources manifest.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrozenCandidate {
    pub format: u32,
    pub config: ProjectConfig,
    pub config_revision: String,
    pub sources: Vec<SourceEntry>,
    pub candidate_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SourceEntry {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
}

impl FrozenCandidate {
    pub fn new(config: ProjectConfig, sources: Vec<SourceEntry>) -> Self {
        let config_revision = config.revision();
        let body = serde_json::to_vec(&(&config, &sources)).expect("serialize");
        let candidate_digest = crate::util::sha256_hex(&body);
        FrozenCandidate {
            format: if config.services.values().any(|service| !service.configs.is_empty()) {
                5
            } else if config.services.values().any(|service| service.allow_runtime_args) {
                4
            } else if config.services.values().any(|service| service.sidecar) {
                3
            } else if config
                .actions
                .values()
                .any(|a| a.steps.iter().chain(&a.cleanup).any(CommandSpec::has_runtime_template))
            {
                2
            } else {
                1
            },
            config,
            config_revision,
            sources,
            candidate_digest,
        }
    }

    pub fn verify(&self) -> Result<(), String> {
        if !matches!(self.format, 1..=5) {
            return Err(format!("unsupported candidate format {}", self.format));
        }
        let body = serde_json::to_vec(&(&self.config, &self.sources)).map_err(|e| e.to_string())?;
        if crate::util::sha256_hex(&body) != self.candidate_digest {
            return Err("candidate digest mismatch".into());
        }
        if self.config.revision() != self.config_revision {
            return Err("config revision mismatch".into());
        }
        Ok(())
    }
}

// Preserve both config::redacted and config::model::redacted for callers.
pub use super::view::redacted;
