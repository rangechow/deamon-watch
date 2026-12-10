//! Checks and persisted intent changes at a sequence's stage boundary.

use super::progress::stage_label;
use crate::app::ops::control::apply_manual_start_intent;
use crate::app::{Core, M};
use crate::config::StageSpec;
use crate::store::model::{Desired, Operation, Outcome, Source, State, StepState, Suppression, SuppressionKind};
use crate::util::now_ms;
use std::collections::BTreeSet;

/// Only the intent changes of an uncommitted stage are rolled back. Revisions protect a
/// newer explicit control request while the writer acknowledgement is in flight.
struct IntentUndo {
    services: Vec<(String, String, Desired, u64)>,
    suppressions: Vec<Suppression>,
    lifecycle_started: Option<serde_json::Value>,
}

impl IntentUndo {
    fn capture(state: &State, op: &Operation) -> Self {
        let uids: BTreeSet<_> = op.targets.iter().map(|t| &t.uid).collect();
        Self {
            services: op
                .targets
                .iter()
                .filter_map(|t| state.services.get(&t.service_id))
                .map(|s| (s.service_id.clone(), s.uid.clone(), s.desired, s.intent_revision))
                .collect(),
            suppressions: state
                .suppressions
                .iter()
                .filter(|s| {
                    matches!(s.kind, SuppressionKind::Cancel | SuppressionKind::GroupFailure | SuppressionKind::ManagerExit)
                        && s.targets.iter().any(|uid| uids.contains(uid))
                })
                .cloned()
                .collect(),
            lifecycle_started: state.op(&op.id).and_then(|o| o.extra.get("lifecycle_started")).cloned(),
        }
    }

    fn restore(self, state: &mut State, op_id: &str) {
        let mut restored = BTreeSet::new();
        for (sid, uid, desired, revision) in self.services {
            if let Some(service) = state.services.get_mut(&sid)
                && service.uid == uid
                && service.intent_revision == revision + 1
            {
                service.desired = desired;
                service.intent_revision = revision;
                restored.insert(uid);
            }
        }
        for mut previous in self.suppressions {
            previous.targets.retain(|uid| restored.contains(uid));
            if previous.targets.is_empty() {
                continue;
            }
            if let Some(current) = state.suppressions.iter_mut().find(|s| s.id == previous.id) {
                current.targets.extend(previous.targets);
            } else {
                state.suppressions.push(previous);
            }
        }
        if let Some(extra) = state.op_mut(op_id).and_then(|o| o.extra.as_object_mut()) {
            match self.lifecycle_started {
                Some(value) => {
                    extra.insert("lifecycle_started".into(), value);
                }
                None => {
                    extra.remove("lifecycle_started");
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct StageError {
    pub outcome: Outcome,
    pub message: String,
}

impl StageError {
    pub fn new(outcome: Outcome, message: impl Into<String>) -> Self {
        Self {
            outcome,
            message: message.into(),
        }
    }
}

/// A permissive stage-failure policy never permits new work after cancellation, the overall
/// deadline or an unresolved executor/cleanup result. Cleanup itself remains allowed below
/// this boundary in the existing command executor.
pub(super) fn check_stage(c: &Core, op_id: &str) -> Result<(), StageError> {
    if let Some(reason) = &c.restricted {
        return Err(StageError::new(Outcome::Unknown, format!("manager restricted: {reason}")));
    }
    let Some(op) = c.state.op(op_id).filter(|o| !o.is_terminal()) else {
        return Err(StageError::new(Outcome::Unknown, "operation is no longer active"));
    };
    if op.cancel_requested {
        return Err(StageError::new(Outcome::Cancelled, "operation cancelled before the next stage"));
    }
    if c.exiting.is_some() {
        return Err(StageError::new(Outcome::Cancelled, "manager exiting before the next stage"));
    }
    if now_ms() >= op.deadline_ms {
        return Err(StageError::new(Outcome::TimedOut, "operation deadline reached before the next stage"));
    }
    if let Some(target) = op.targets.iter().find(|t| {
        c.state.safety_blocks.iter().any(|b| b.service_uid == t.uid)
            || c.state.pending_cleanups.iter().any(|p| p.service_uid == t.uid)
            || op.items.iter().any(|i| i.uid == t.uid && i.cleanup.as_deref() == Some("incomplete"))
            || op
                .steps
                .iter()
                .any(|s| s.service_id.as_deref() == Some(t.service_id.as_str()) && s.state == StepState::Unknown)
    }) {
        return Err(StageError::new(
            Outcome::Failed,
            format!("'{}' has unresolved safety or cleanup state; later stages were not executed", target.service_id),
        ));
    }
    Ok(())
}

pub(super) async fn prepare_stage(m: &M, op: &Operation, index: usize, stage: &StageSpec) -> Result<(), StageError> {
    // Avoid a commit when the boundary is already known to be closed. Check again in the
    // committed mutation and after its ACK, since either cancellation or expiry can intervene.
    check_stage(&m.lock(), &op.id)?;
    let (kind, name) = stage_label(stage);
    let mut undo = None;
    let saved = m
        .persist(|c| {
            check_stage(c, &op.id)?;
            if matches!(stage, StageSpec::Operation { .. }) && op.source == Source::Manual {
                undo = Some(IntentUndo::capture(&c.state, op));
                apply_manual_start_intent(&mut c.state, &op.targets);
            }
            let deadline = match stage {
                StageSpec::Task { task } => c
                    .cfg
                    .actions
                    .get(task)
                    .map(|a| now_ms().saturating_add(i64::try_from(a.timeout.0).unwrap_or(i64::MAX)).min(op.deadline_ms)),
                StageSpec::Operation { .. } => None,
            };
            let current = c.state.op_mut(&op.id).unwrap();
            if !current.extra.is_object() {
                current.extra = serde_json::json!({});
            }
            current.extra["stage_running"] = serde_json::json!({"index": index, "kind": kind, "name": name});
            if let Some(deadline) = deadline {
                current.extra["stage_deadline_ms"] = serde_json::json!(deadline);
            } else {
                current.extra.as_object_mut().unwrap().remove("stage_deadline_ms");
            }
            if matches!(stage, StageSpec::Operation { .. }) {
                current.extra["lifecycle_started"] = serde_json::json!(true);
            }
            Ok(())
        })
        .await;
    let saved = match saved {
        Ok(saved) => saved,
        Err(error) => {
            let mut c = m.lock();
            if let Some(undo) = undo {
                undo.restore(&mut c.state, &op.id);
            }
            if let Some(extra) = c.state.op_mut(&op.id).and_then(|o| o.extra.as_object_mut()) {
                extra.remove("stage_running");
                extra.remove("stage_deadline_ms");
            }
            m.touch(&mut c);
            return Err(StageError::new(Outcome::Unknown, format!("could not persist stage boundary: {error}")));
        }
    };
    saved?;
    check_stage(&m.lock(), &op.id)
}
