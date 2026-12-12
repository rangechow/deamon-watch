//! A remembered diagnosis remains visible during an inconclusive probe. Only a current
//! failed streak can authorize stopping the exact instance which produced it.

use crate::app::{Core, HangState, HangStatus, Live, ops::Internal};
use crate::config::OnHang;
use crate::store::model::{Action, Desired, Source};
use crate::util::now_ms;
use serde_json::{Value, json};

pub(super) fn failed_streak(h: &HangState, instance: &str, threshold: u32) -> bool {
    h.status == HangStatus::Fail && h.fail_streak >= threshold && h.confirmed_instance_id.as_deref() == Some(instance) && h.confirmed_hung == Some(true)
}

pub(super) fn evidence(c: &Core, sid: &str) -> Option<Value> {
    let service = c.cfg.services.get(sid)?;
    let check = service.hang_check.as_ref()?;
    let record = c.state.services.get(sid)?;
    let instance = record.instance.as_ref()?;
    let rt = c.rt.get(sid)?;
    let hang = rt.hang.as_ref()?;
    if service.recovery.on_hang != OnHang::Restart
        || rt.obs.liveness != Live::Alive
        || rt.obs.instance_id.as_deref() != Some(&instance.instance_id)
        || !failed_streak(hang, &instance.instance_id, check.failure_threshold)
        || now_ms() - rt.started_at_ms < check.startup_grace.0 as i64
    {
        return None;
    }
    Some(json!({
        "instance_id": instance.instance_id,
        "instance_generation": instance.generation,
        "check_generation": hang.generation,
        "checked_ms": hang.last_at_ms,
        "intent_revision": record.intent_revision,
        "epoch": rt.epoch
    }))
}

fn still_current(c: &Core, sid: &str, expected: &Value) -> bool {
    c.state.services.get(sid).is_some_and(|s| {
        s.included
            && s.desired == Desired::Running
            && !c.state.suppressions.iter().any(|p| p.targets.contains(&s.uid))
            && !c.state.safety_blocks.iter().any(|b| b.service_uid == s.uid)
    }) && evidence(c, sid).as_ref() == Some(expected)
}

/// Check the watcher's snapshot under the same lock as the recovery reservation.
pub(crate) fn hang_admissible(c: &Core, request: &Internal) -> bool {
    let Some(expected) = request.extra.get("hang_evidence") else { return true };
    let [sid] = request.targets.as_slice() else { return false };
    request.action == Action::Restart
        && still_current(c, sid, expected)
        && c.state
            .services
            .get(sid)
            .is_some_and(|s| !s.budget.exhausted() && s.budget.next_allowed_ms <= now_ms())
}

/// Recheck after a queued operation, before hooks, and after any daemon inspection.
/// A different instance must never inherit a previous instance's stop permission.
pub(crate) fn hang_stop_allowed(c: &Core, op_id: &str, sid: &str) -> bool {
    let Some(op) = c.state.op(op_id) else { return false };
    let Some(expected) = op.extra.get("hang_evidence") else { return true };
    op.source == Source::Recovery
        && !op.cancel_requested
        && !c.reloading
        && c.exiting.is_none()
        && c.restricted.is_none()
        && c.rt.get(sid).is_some_and(|rt| rt.claim.as_deref() == Some(op_id))
        && still_current(c, sid, expected)
        && c.state
            .services
            .get(sid)
            .and_then(|r| r.instance.as_ref())
            .is_some_and(|i| matches!(crate::platform::verify(i.pid, &i.os_identity), crate::platform::ProcLookup::Found(p) if !p.zombie && p.uid == i.uid))
}
