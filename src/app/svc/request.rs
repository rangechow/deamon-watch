use crate::app::{Core, Manager};
use crate::protocol::script as sp;
use crate::protocol::script::{ScriptAction, WireInstance};
use crate::util::{new_id, now_ms};
use std::time::Duration;

#[allow(clippy::too_many_arguments)]
pub(super) fn build_request(
    m: &Manager,
    c: &Core,
    sid: &str,
    action: ScriptAction,
    op_id: Option<&str>,
    step: Option<&str>,
    expected: Option<WireInstance>,
    timeout: Duration,
    response: crate::config::ResponseKind,
) -> sp::Request {
    let rec = c.state.services.get(sid);
    let expected_state = match action {
        ScriptAction::Inspect => "observe",
        ScriptAction::Start => "absent",
        _ => "same_instance",
    };
    sp::Request {
        protocol: response.protocol().into(),
        invocation_id: new_id("inv"),
        project_id: m.ident.project_id.clone(),
        service_id: sid.into(),
        service_uid: rec.map(|r| r.uid.clone()).unwrap_or_default(),
        manager_run_id: m.ident.manager_run_id.clone(),
        operation_id: op_id.map(String::from),
        step_id: step.map(String::from),
        action,
        config_revision: c.candidate.config_revision.clone(),
        intent_revision: rec.map(|r| r.intent_revision.to_string()).unwrap_or_else(|| "0".into()),
        deadline_at: crate::util::ms_to_rfc3339(now_ms() + timeout.as_millis() as i64),
        timeout_ms: timeout.as_millis().max(1) as u64,
        expected_state: expected_state.into(),
        expected_instance: expected,
        params: operation_params(c, op_id, sid),
    }
}

/// Operation context in the v2 request's `params` (SCRIPT-PROTOCOL §2.1): the same values
/// the environment channel carries, taken from the same persisted snapshot so the two can
/// never disagree. Periodic read-only checks have no operation and get no context.
fn operation_params(c: &Core, op_id: Option<&str>, sid: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut params = serde_json::Map::new();
    let Some(op) = op_id.and_then(|id| c.state.op(id)) else {
        return params;
    };
    // Same computation as the environment channel (one snapshot, one rule).
    let Some(ctx) = super::gate::operation_context_locked(c, op, Some(sid)) else {
        return params;
    };
    params.insert("source".into(), serde_json::Value::String(ctx.source));
    params.insert("attempt_used".into(), serde_json::json!(ctx.used));
    params.insert("attempt_limit".into(), serde_json::json!(ctx.limit));
    params
}
