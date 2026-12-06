use crate::platform::OsIdentity;
use crate::store::model::{InstanceRecord, Member};
use serde::{Deserialize, Serialize};

pub const PROTOCOL: &str = "dw-script-v1";
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScriptAction {
    Inspect,
    Start,
    Stop,
    ForceStop,
    Restart,
    Reload,
    Check,
}

impl ScriptAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScriptAction::Inspect => "inspect",
            ScriptAction::Start => "start",
            ScriptAction::Stop => "stop",
            ScriptAction::ForceStop => "force_stop",
            ScriptAction::Restart => "restart",
            ScriptAction::Reload => "reload",
            ScriptAction::Check => "check",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WireInstance {
    pub instance_id: String,
    pub pid: i32,
    pub uid: u32,
    pub os_identity: OsIdentity,
    pub members: Vec<WireMember>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WireMember {
    pub pid: i32,
    pub uid: u32,
    pub os_identity: OsIdentity,
}

impl WireInstance {
    pub fn from_record(r: &InstanceRecord) -> WireInstance {
        WireInstance {
            instance_id: r.instance_id.clone(),
            pid: r.pid,
            uid: r.uid,
            os_identity: r.os_identity.clone(),
            members: r
                .members
                .iter()
                .map(|m| WireMember {
                    pid: m.pid,
                    uid: m.uid,
                    os_identity: m.os_identity.clone(),
                })
                .collect(),
        }
    }
    pub fn members(&self) -> Vec<Member> {
        self.members
            .iter()
            .map(|m| Member {
                pid: m.pid,
                uid: m.uid,
                os_identity: m.os_identity.clone(),
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol: String,
    pub invocation_id: String,
    pub project_id: String,
    pub service_id: String,
    pub service_uid: String,
    pub manager_run_id: String,
    pub operation_id: Option<String>,
    pub step_id: Option<String>,
    pub action: ScriptAction,
    pub config_revision: String,
    pub intent_revision: String,
    pub deadline_at: String,
    pub timeout_ms: u64,
    pub expected_state: String,
    pub expected_instance: Option<WireInstance>,
    pub params: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WireError {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub source: String,
    pub reference: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    Alive,
    Absent,
    Zombie,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InspectData {
    pub liveness: Liveness,
    pub instance: Option<WireInstance>,
    pub reason_code: String,
    pub reason: String,
    pub evidence: Evidence,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CheckData {
    pub verdict: Verdict,
    pub instance_id: String,
    pub os_identity: OsIdentity,
    pub reason_code: String,
    pub reason: String,
    pub evidence: Evidence,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Changed,
    Noop,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ActionData {
    pub effect: Effect,
    pub instance: Option<WireInstance>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActionResult {
    Success,
    Failure,
    PreconditionFailed,
    Unsupported,
    Unknown,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawResponse {
    pub(super) protocol: String,
    pub(super) invocation_id: String,
    pub(super) project_id: String,
    pub(super) service_id: String,
    pub(super) service_uid: String,
    pub(super) action: ScriptAction,
    pub(super) action_result: ActionResult,
    pub(super) data: Option<serde_json::Value>,
    pub(super) error: Option<WireError>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ResponseData {
    Inspect(InspectData),
    Check(CheckData),
    Action(ActionData),
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub action_result: ActionResult,
    pub data: ResponseData,
    pub error: Option<WireError>,
}
