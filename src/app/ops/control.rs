//! Control-state transitions shared by operation admission, stages and reconciliation.

use crate::app::{Core, Live};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeSet;

/// An explicit lifecycle start changes intent only when that lifecycle action is admitted.
/// Sequences call this at the stage boundary, so a failed earlier task cannot request a start.
pub(super) fn apply_manual_start_intent(state: &mut State, targets: &[TargetRef]) {
    for target in targets {
        if let Some(service) = state.services.get_mut(&target.service_id) {
            service.resume = None;
            service.desired = Desired::Running;
            service.intent_revision += 1;
        }
        for suppression in &mut state.suppressions {
            if matches!(
                suppression.kind,
                SuppressionKind::Cancel | SuppressionKind::GroupFailure | SuppressionKind::ManagerExit
            ) {
                suppression.targets.remove(&target.uid);
            }
        }
    }
    state.suppressions.retain(|s| !s.targets.is_empty());
}

fn has_started_lifecycle(op: &Operation) -> bool {
    matches!(op.action, Action::Start | Action::Restart)
        || (matches!(op.action, Action::Sequence(_))
            && (op.extra["lifecycle_started"] == true
                // Compatibility with interrupted 0.7.0 sequences, which had no marker.
                || op.extra["stage_running"]["kind"] == "operation"
                || op.extra["stages"].as_array().is_some_and(|stages| {
                    stages.iter().any(|stage| stage["kind"] == "operation" && stage["outcome"] != "skipped")
                })))
}

/// Preserve cancellation across the release of a sequence's pause and target claims.
/// During startup observations are not established yet, so retain all cancelled targets.
pub(crate) fn record_cancellation(c: &mut Core, op: &Operation, reconciling: bool) {
    if !op.cancel_requested {
        return;
    }
    let kind = match op.source {
        Source::Recovery | Source::Resume | Source::PlannedStart => SuppressionKind::RecoveryCancel,
        Source::Manual if has_started_lifecycle(op) => SuppressionKind::Cancel,
        Source::Initial if has_started_lifecycle(op) && op.extra["sidecar_intent_revisions"].as_object().is_some_and(|intents| !intents.is_empty()) => {
            SuppressionKind::Cancel
        }
        _ => return,
    };
    let targets: BTreeSet<String> = op
        .targets
        .iter()
        .filter(|t| {
            !op.extra["replaced_by_until_recovery"]["targets"]
                .as_array()
                .is_some_and(|targets| targets.iter().any(|uid| uid.as_str() == Some(&t.uid)))
        })
        .filter(|t| reconciling || kind == SuppressionKind::RecoveryCancel || c.rt.get(&t.service_id).map(|r| r.obs.liveness != Live::Alive).unwrap_or(true))
        .map(|t| t.uid.clone())
        .collect();
    if targets.is_empty() {
        return;
    }
    if let Some(existing) = c
        .state
        .suppressions
        .iter_mut()
        .find(|s| s.kind == kind && s.root_operation_id.as_deref() == Some(&op.id))
    {
        existing.targets.extend(targets);
    } else {
        let id = c.state.next_id("sup");
        c.state.suppressions.push(Suppression {
            id,
            kind,
            root_operation_id: Some(op.id.clone()),
            targets,
            reason: format!("operation {} was cancelled", op.id),
            created_ms: now_ms(),
        });
    }
}

/// Release operation-owned pauses in the same snapshot as terminal state. Unresolved
/// executors and declared cleanups keep their targets paused until explicit re-verification.
/// Tool pauses have separate task records and are left to the tool lifecycle.
pub(crate) fn release_finished_task_pauses(state: &mut State) {
    let finished: BTreeSet<_> = state.operations.iter().filter(|o| o.phase == Phase::Terminal).map(|o| o.id.clone()).collect();
    let drains: BTreeSet<_> = state
        .operations
        .iter()
        .filter(|o| o.action == Action::RecoveryReset)
        .map(|o| o.id.clone())
        .collect();
    let unresolved: BTreeSet<_> = state
        .safety_blocks
        .iter()
        .map(|b| b.service_uid.clone())
        .chain(state.pending_cleanups.iter().map(|p| p.service_uid.clone()))
        .collect();
    for suppression in &mut state.suppressions {
        if suppression.kind == SuppressionKind::TaskPause && suppression.root_operation_id.as_ref().is_some_and(|id| finished.contains(id)) {
            suppression
                .targets
                .retain(|uid| unresolved.contains(uid) && !suppression.root_operation_id.as_ref().is_some_and(|id| drains.contains(id)));
        }
    }
    state.suppressions.retain(|s| !s.targets.is_empty());
}

/// Keep completed stage history after a crash, and close only the stage known to be running.
/// The new configuration may differ, so never reconstruct future stages from it.
pub(crate) fn interrupt_sequence_progress(op: &mut Operation) {
    if !matches!(op.action, Action::Sequence(_)) {
        return;
    }
    let Some(extra) = op.extra.as_object_mut() else { return };
    extra.remove("stage_deadline_ms");
    let Some(mut stage) = extra.remove("stage_running") else { return };
    let Some(record) = stage.as_object_mut() else { return };
    record.insert("outcome".into(), serde_json::json!("unknown"));
    record.insert("message".into(), serde_json::json!("manager run ended before the stage finished"));
    let stages = extra.entry("stages").or_insert_with(|| serde_json::json!([]));
    if let Some(stages) = stages.as_array_mut() {
        stages.push(stage);
    }
}
