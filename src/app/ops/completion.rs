use super::recovery::spawn_reconsider;
use crate::app::svc::bump_fence;
use crate::app::{Live, M};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeSet;

/// Finalize: aggregate outcome, release claims, budgets, suppressions for cancel.
pub async fn finalize(m: &M, op_id: &str, forced: Option<Outcome>, error: Option<String>) {
    let cfg = m.cfg();
    let _ = m
        .persist(|c| {
            let Some(o) = c.state.op(op_id).cloned() else { return };
            let outcomes: Vec<Outcome> = o.items.iter().map(|i| i.outcome.unwrap_or(Outcome::Unknown)).collect();
            let agg = forced.unwrap_or_else(|| {
                if o.cancel_requested && outcomes.iter().any(|x| *x != Outcome::Success) {
                    Outcome::Cancelled
                } else if outcomes.is_empty() || outcomes.iter().all(|x| *x == Outcome::Success) {
                    Outcome::Success
                } else if outcomes.contains(&Outcome::Success) {
                    Outcome::Partial
                } else if outcomes.contains(&Outcome::Unknown) {
                    Outcome::Unknown
                } else if outcomes.iter().all(|x| *x == Outcome::TimedOut) {
                    Outcome::TimedOut
                } else {
                    Outcome::Failed
                }
            });
            let now = now_ms();
            // cancellation suppressions
            if o.cancel_requested {
                let not_running: BTreeSet<String> = o
                    .targets
                    .iter()
                    .filter(|t| c.rt.get(&t.service_id).map(|r| r.obs.liveness != Live::Alive).unwrap_or(true))
                    .map(|t| t.uid.clone())
                    .collect();
                let kind = match o.source {
                    Source::Recovery | Source::PlannedStart => Some(SuppressionKind::RecoveryCancel),
                    Source::Manual if matches!(o.action, Action::Start | Action::Restart) => Some(SuppressionKind::Cancel),
                    _ => None,
                };
                if let Some(k) = kind {
                    let targets = if k == SuppressionKind::RecoveryCancel {
                        o.targets.iter().map(|t| t.uid.clone()).collect()
                    } else {
                        not_running
                    };
                    if !targets.is_empty() {
                        let id = c.state.next_id("sup");
                        c.state.suppressions.push(Suppression {
                            id,
                            kind: k,
                            root_operation_id: Some(o.id.clone()),
                            targets,
                            reason: format!("operation {} was cancelled", o.id),
                            created_ms: now,
                        });
                    }
                }
            }
            // budget: release reservations that provably never executed; schedule next retry
            if let Some(att) = &o.attempt_id {
                let any_released = o
                    .steps
                    .iter()
                    .any(|s| matches!(s.state, StepState::Released | StepState::Finished | StepState::Unknown));
                let unknown = o.steps.iter().any(|s| s.state == StepState::Unknown);
                for t in &o.targets {
                    let interval = cfg.services.get(&t.service_id).map(|s| s.recovery.interval.0 as i64).unwrap_or(5000);
                    if let Some(r) = c.state.services.get_mut(&t.service_id) {
                        if !unknown && let Some(p) = r.budget.reserved.iter().position(|a| a == att) {
                            r.budget.reserved.remove(p);
                            if any_released && o.source == Source::Recovery {
                                r.budget.used += 1;
                            }
                        }
                        if o.source == Source::Recovery {
                            r.budget.next_allowed_ms = now + interval;
                        }
                        if let Some(tk) = r.planned.as_mut()
                            && tk.attempt_id.as_deref() == Some(att.as_str())
                            && tk.state == TicketState::Reserved
                            && !unknown
                        {
                            tk.state = if any_released { TicketState::Consumed } else { TicketState::Available };
                        }
                    }
                }
            }
            // clear expected-end markers left by this op
            for t in &o.targets {
                if let Some(i) = c.state.services.get_mut(&t.service_id).and_then(|r| r.instance.as_mut())
                    && i.expected_end.as_deref() == Some(op_id)
                {
                    i.expected_end = None;
                }
            }
            if let Some(op) = c.state.op_mut(op_id) {
                op.phase = Phase::Terminal;
                op.outcome = Some(agg);
                op.ended_ms = Some(now);
                if error.is_some() {
                    op.error = error.clone();
                }
                for it in op.items.iter_mut() {
                    if it.outcome.is_none() {
                        it.outcome = Some(if op.cancel_requested {
                            Outcome::Cancelled
                        } else {
                            forced.unwrap_or(Outcome::Unknown)
                        });
                    }
                    it.phase = Some(Phase::Terminal);
                }
            }
            for t in &o.targets {
                if c.rt.get(&t.service_id).and_then(|r| r.claim.as_deref()) == Some(op_id) {
                    c.rt(&t.service_id).claim = None;
                }
            }
        })
        .await;
    m.op_cancel.lock().unwrap().remove(op_id);
    m.budget.finish(crate::app::budget::Class::Completion, op_id);
    let (out, act) = { m.lock().state.op(op_id).map(|o| (o.outcome, o.action.name())).unwrap_or((None, String::new())) };
    m.event("operation", &format!("{op_id} {act} finished: {:?}", out));
    spawn_reconsider(m.clone());
}

/// Cancel an operation: fence first, then durable cancel request.
pub async fn cancel(m: &M, op_id: &str) -> Result<(), (String, String)> {
    let targets = {
        let mut c = m.lock();
        let Some(o) = c.state.op(op_id) else {
            return Err(("not_found".into(), "unknown operation".into()));
        };
        if o.is_terminal() {
            return Err(("conflict".into(), "operation already finished".into()));
        }
        if matches!(o.action, Action::Exit | Action::Apply) {
            return Err((
                "unsupported".into(),
                "manager exit/apply cannot be cancelled; retry or recover explicitly".into(),
            ));
        }
        let t: Vec<String> = o.targets.iter().map(|t| t.service_id.clone()).collect();
        bump_fence(&mut c, &t);
        t
    };
    let _ = targets;
    m.persist(|c| {
        if let Some(o) = c.state.op_mut(op_id) {
            o.cancel_requested = true;
        }
    })
    .await
    .map_err(|e| ("storage_unavailable".to_string(), e))?;
    m.op_token(op_id).cancel();
    Ok(())
}
