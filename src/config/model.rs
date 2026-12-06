//! Typed, validated, immutable project configuration.

use crate::util::Millis;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const SCHEMA_VERSION: u32 = 1;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coupling {
    Order,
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub response: ResponseKind,
    pub success_exit_codes: Vec<i32>,
    pub timeout: Option<Millis>,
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
        command: CommandSpec,
    },
    PidFile {
        path: PathBuf,
        /// Optional executable basename the process must have.
        expect_exe: Option<String>,
        /// The business guarantees "file missing" means not running (see protocol §5.3).
        missing_means_absent: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DaemonConfig {
    pub inspect: Inspector,
    pub start: CommandSpec,
    pub stop: CommandSpec,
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
        command: CommandSpec,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryConfig {
    pub enabled: bool,
    pub max_attempts: u32,
    pub interval: Millis,
    pub on_hang: OnHang,
    pub confirm_timeout: Millis,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogSourceConfig {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct Hooks {
    pub prepare: Vec<CommandSpec>,
    pub after_success: Vec<CommandSpec>,
    pub on_failure: Vec<CommandSpec>,
    pub cleanup: Vec<CommandSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub id: String,
    pub display_name: String,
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
    pub hooks: Hooks,
}

impl ServiceConfig {
    pub fn can_reload(&self) -> bool {
        self.daemon.as_ref().map(|d| d.reload.is_some()).unwrap_or(false)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolConfig {
    pub id: String,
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
    pub targets: Vec<String>,
    pub concurrency: Concurrency,
    pub pause_recovery: bool,
    pub params: BTreeMap<String, ParamSpec>,
    pub timeout: Millis,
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
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub schema_version: u32,
    pub project_id: String,
    pub root_dir: PathBuf,
    pub services: BTreeMap<String, ServiceConfig>,
    pub groups: BTreeMap<String, Vec<String>>,
    pub tools: BTreeMap<String, ToolConfig>,
    pub actions: BTreeMap<String, ActionConfig>,
    pub frontend_sessions: SessionLimits,
    pub access: AccessConfig,
    pub limits: Limits,
}

impl ProjectConfig {
    /// Effective-behaviour digest (independent of the source file manifest).
    pub fn revision(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("config serializes");
        format!("cfg-{}", &crate::util::sha256_hex(&bytes)[..16])
    }

    /// Resolve a selection of services and groups to a sorted, de-duplicated set.
    /// Unknown names and empty matches are errors; an empty selection is never "all".
    pub fn resolve_selection(&self, names: &[String]) -> Result<Vec<String>, String> {
        if names.is_empty() {
            return Err("empty selection".into());
        }
        let mut out = std::collections::BTreeSet::new();
        for n in names {
            if let Some(g) = n.strip_prefix('@').or_else(|| n.strip_prefix("group:")) {
                match self.groups.get(g) {
                    Some(m) if !m.is_empty() => out.extend(m.iter().cloned()),
                    Some(_) => return Err(format!("group '{g}' is empty")),
                    None => return Err(format!("unknown group '{g}'")),
                }
            } else if self.services.contains_key(n) {
                out.insert(n.clone());
            } else if let Some(m) = self.groups.get(n) {
                if m.is_empty() {
                    return Err(format!("group '{n}' is empty"));
                }
                out.extend(m.iter().cloned());
            } else {
                return Err(format!("unknown service or group '{n}'"));
            }
        }
        Ok(out.into_iter().collect())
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
            format: 1,
            config,
            config_revision,
            sources,
            candidate_digest,
        }
    }

    pub fn verify(&self) -> Result<(), String> {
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

/// Redacted view of the effective config for queries: environment values are masked.
pub fn redacted(cfg: &ProjectConfig) -> serde_json::Value {
    let mut v = serde_json::to_value(cfg).unwrap_or_default();
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                for (k, val) in m.iter_mut() {
                    if k == "env" {
                        if let serde_json::Value::Object(env) = val {
                            for (_, ev) in env.iter_mut() {
                                *ev = serde_json::Value::String("***".into());
                            }
                        }
                    } else {
                        walk(val);
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v
}
