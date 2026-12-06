use crate::app::{M, svc};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// Maintenance task: declared steps with exit-code semantics, cleanup always.
pub(super) async fn run_task(m: &M, op: &Operation, name: &str) -> (Outcome, String) {
    let cfg = m.cfg();
    let Some(a) = cfg.actions.get(name).cloned() else {
        return (Outcome::Failed, "unknown task".into());
    };
    // validate params
    let mut env = BTreeMap::new();
    for (k, spec) in &a.params {
        match op.params.get(k) {
            None if spec.required => return (Outcome::Failed, format!("missing required parameter '{k}'")),
            None => {}
            Some(v) => {
                if !spec.allowed.is_empty() && !spec.allowed.contains(v) {
                    return (Outcome::Failed, format!("parameter '{k}' value not allowed"));
                }
                let ok = match spec.ty {
                    crate::config::ParamType::Integer => v.parse::<i64>().is_ok(),
                    crate::config::ParamType::Bool => v == "true" || v == "false",
                    crate::config::ParamType::String => true,
                };
                if !ok {
                    return (Outcome::Failed, format!("parameter '{k}' has the wrong type"));
                }
                env.insert(spec.env.clone(), v.clone());
            }
        }
    }
    for k in op.params.keys() {
        if !a.params.contains_key(k) {
            return (Outcome::Failed, format!("undeclared parameter '{k}'"));
        }
    }
    let uids: BTreeSet<String> = a.targets.iter().filter_map(|t| m.lock().state.services.get(t).map(|r| r.uid.clone())).collect();
    let pause_id = if a.pause_recovery && !uids.is_empty() {
        m.persist(|c| {
            let id = c.state.next_id("sup");
            c.state.suppressions.push(Suppression {
                id: id.clone(),
                kind: SuppressionKind::TaskPause,
                root_operation_id: Some(op.id.clone()),
                targets: uids.clone(),
                reason: format!("maintenance task '{name}' running"),
                created_ms: now_ms(),
            });
            id
        })
        .await
        .ok()
    } else {
        None
    };
    let mut outcome = (Outcome::Success, "completed".to_string());
    for (i, step) in a.steps.iter().enumerate() {
        let mut spec = step.clone();
        spec.env.extend(env.clone());
        let left = (op.deadline_ms - now_ms()).max(1000) as u64;
        let g = svc::run_gated(
            m,
            &op.id,
            None,
            &format!("step[{i}]"),
            &spec,
            None,
            None,
            Duration::from_millis(step.timeout.map(|t| t.0).unwrap_or(left).min(left)),
            false,
        )
        .await;
        if !g.ok(&step.success_exit_codes) {
            let cancelled = m.lock().state.op(&op.id).map(|o| o.cancel_requested).unwrap_or(false);
            outcome = (
                if cancelled {
                    Outcome::Cancelled
                } else if g.res.as_ref().map(|r| r.timed_out).unwrap_or(false) {
                    Outcome::TimedOut
                } else {
                    Outcome::Failed
                },
                format!("step[{i}]: {}", g.describe()),
            );
            break;
        }
    }
    let mut cleanup_ok = true;
    for (i, step) in a.cleanup.iter().enumerate() {
        let mut spec = step.clone();
        spec.env.extend(env.clone());
        let g = svc::run_gated(
            m,
            &op.id,
            None,
            &format!("cleanup[{i}]"),
            &spec,
            None,
            None,
            step.timeout_or(60_000).dur(),
            true,
        )
        .await;
        if !g.ok(&step.success_exit_codes) {
            cleanup_ok = false;
            outcome.1 = format!("{}; cleanup[{i}]: {}", outcome.1, g.describe());
        }
    }
    let all_clean = m
        .lock()
        .state
        .op(&op.id)
        .map(|o| o.steps.iter().all(|s| s.state != StepState::Unknown))
        .unwrap_or(true);
    if let Some(pid) = pause_id
        && all_clean
    {
        let _ = m.persist(|c| c.state.suppressions.retain(|s| s.id != pid)).await;
    }
    {
        let mut c = m.lock();
        if let Some(o) = c.state.op_mut(&op.id) {
            for it in o.items.iter_mut() {
                it.outcome = Some(outcome.0);
                it.cleanup = Some(if cleanup_ok && all_clean { "confirmed".into() } else { "incomplete".into() });
            }
        }
    }
    outcome
}
