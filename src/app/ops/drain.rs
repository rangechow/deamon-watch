//! A durable reset barrier coexists with old claims, so draining never steals their owner.
use crate::{
    app::{Core, M},
    store::model::*,
    util::now_ms,
};
use serde_json::{Value, json};

pub(crate) fn blocking_drain(c: &Core, targets: &[String]) -> Option<String> {
    c.state
        .operations
        .iter()
        .find(|o| o.action == Action::RecoveryReset && !o.is_terminal() && o.targets.iter().any(|t| targets.contains(&t.service_id)))
        .map(|o| o.id.clone())
}
pub(super) fn blockers(c: &Core, op: &Operation) -> Vec<String> {
    let mut blocked = vec![];
    for target in &op.targets {
        let Some(r) = c.state.services.get(&target.service_id).filter(|r| r.uid == target.uid && r.included) else {
            blocked.push(format!("{}: registration changed", target.service_id));
            continue;
        };
        if !r.budget.reserved.is_empty() {
            blocked.push(format!("{}: reserved {:?}", target.service_id, r.budget.reserved));
        }
        for other in &c.state.operations {
            if other.id != op.id && !other.is_terminal() && other.targets.iter().any(|t| t.uid == target.uid) {
                blocked.push(format!("operation {}", other.id));
            }
        }
        for task in &c.state.tasks {
            if task.ended_ms.is_none() && task.targets.contains(&target.service_id) {
                blocked.push(format!("tool {}", task.task_id));
            }
        }
        for b in &c.state.safety_blocks {
            if b.service_uid == target.uid {
                blocked.push(format!("safety block {}", b.id));
            }
        }
        for p in &c.state.pending_cleanups {
            if p.service_uid == target.uid {
                blocked.push(format!("cleanup {}", p.block_id));
            }
        }
    }
    blocked.sort();
    blocked.dedup();
    blocked
}
pub(super) fn accounts(c: &Core, targets: &[String]) -> Vec<Value> {
    targets.iter().filter_map(|sid| c.state.services.get(sid).map(|r| json!({"service_id":sid,"service_uid":r.uid,"epoch":r.budget.epoch,"used":r.budget.used,"reserved":r.budget.reserved,"next_allowed_ms":r.budget.next_allowed_ms}))).collect()
}
pub(super) fn reset(c: &mut Core, targets: &[String]) {
    for sid in targets {
        if let Some(r) = c.state.services.get_mut(sid) {
            r.budget.epoch += 1;
            r.budget.used = 0;
            r.budget.next_allowed_ms = 0;
            r.budget.last_reset_source = Some(ResetSource::Explicit);
            r.budget.last_reset_ms = Some(now_ms());
        }
    }
}
pub(super) async fn run(m: &M, op: &Operation) {
    loop {
        let (cancelled, blocked, restricted) = {
            let c = m.lock();
            (c.state.op(&op.id).is_none_or(|o| o.cancel_requested), blockers(&c, op), c.restricted.clone())
        };
        let result = if cancelled {
            Some((Outcome::Cancelled, "reset cancelled before commit".into()))
        } else if let Some(reason) = restricted {
            Some((Outcome::Unknown, reason))
        } else if now_ms() >= op.deadline_ms {
            Some((Outcome::TimedOut, format!("drain deadline reached; blocked by {blocked:?}")))
        } else if blocked.is_empty() {
            Some((Outcome::Success, String::new()))
        } else {
            None
        };
        if let Some((outcome, message)) = result {
            super::completion::finalize(m, &op.id, Some(outcome), (!message.is_empty()).then_some(message)).await;
            return;
        }
        super::execution::wait_view(m, op.deadline_ms).await;
    }
}

/// The final eligibility check, budget change and operation result share one commit.
pub(super) fn finish(c: &mut Core, op: &Operation, mut outcome: Outcome) -> Outcome {
    let blocked = blockers(c, op);
    if outcome == Outcome::Success {
        if op.cancel_requested {
            outcome = Outcome::Cancelled;
        } else if now_ms() >= op.deadline_ms {
            outcome = Outcome::TimedOut;
        } else if c.restricted.is_some() || !blocked.is_empty() {
            outcome = Outcome::Unknown;
        }
    }
    let applied = outcome == Outcome::Success;
    let targets: Vec<_> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    if applied {
        reset(c, &targets);
    }
    let accounts = accounts(c, &targets);
    if let Some(record) = c.state.op_mut(&op.id) {
        record.extra = json!({"reset_applied":applied,"drained":applied,"accounts":accounts,"blocked_by":blocked});
        for item in &mut record.items {
            item.outcome = Some(outcome);
        }
    }
    outcome
}
