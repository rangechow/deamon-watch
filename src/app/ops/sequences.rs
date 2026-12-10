//! Ordered multi-stage operations (0.7.0).
//!
//! A sequence is one operation: one admission, one claim, one cancellation surface, one record.
//! Each stage runs inside that operation — a `task` stage reuses the maintenance command
//! semantics, an `operation` stage reuses the lifecycle DAG. Neither re-admits, so a stage can
//! never collide with its own operation's claim.
//!
//! Recovery is paused for the whole operation when `pause_recovery` is set. The suppression is
//! bound to this operation id, so it survives a manager restart and is released only once the
//! operation reaches a terminal state — exactly covering the gap between a `cleartsm` stage and
//! the `start` that follows it.

use super::dag::{Dir, run_dag, run_restart};
use super::tasks::execute_steps_for_targets;
use crate::app::{M, svc};
use crate::config::{SeqOperation, SequenceConfig, StageFailure, StageSpec};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::{BTreeMap, BTreeSet};

/// Per-stage record, persisted in `Operation.extra.stages` so `dw operation get` can show where
/// a sequence stopped without changing the durable `Operation`/`TargetResult` shapes.
#[derive(Clone, Debug)]
struct StageRecord {
    index: usize,
    kind: &'static str,
    name: String,
    outcome: Outcome,
}

impl StageRecord {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "index": self.index,
            "kind": self.kind,
            "name": self.name,
            "outcome": self.outcome,
        })
    }
}

fn stage_label(stage: &StageSpec) -> (&'static str, String) {
    match stage {
        StageSpec::Task { task } => ("task", task.clone()),
        StageSpec::Operation { operation } => (
            "operation",
            match operation {
                SeqOperation::Start => "start".into(),
                SeqOperation::Restart => "restart".into(),
            },
        ),
    }
}

pub(super) async fn run_sequence(m: &M, op: &Operation, name: &str) -> (Outcome, String) {
    let cfg = m.cfg();
    let Some(seq) = cfg.sequences.get(name).cloned() else {
        return (Outcome::Failed, "unknown sequence".into());
    };

    let pause_id = install_pause(m, op, &seq, name).await;

    let mut stages: Vec<StageRecord> = Vec::new();
    let mut stopped = false;

    for (index, stage) in seq.stages.iter().enumerate() {
        let (kind, sname) = stage_label(stage);
        if stopped {
            stages.push(StageRecord {
                index,
                kind,
                name: sname,
                outcome: Outcome::Skipped,
            });
            continue;
        }
        if m.lock().state.op(&op.id).is_some_and(|o| o.cancel_requested) {
            stages.push(StageRecord {
                index,
                kind,
                name: sname,
                outcome: Outcome::Cancelled,
            });
            stopped = true;
            continue;
        }
        // Give the stage a visible boundary before it starts, so `dw operation get` shows which
        // stage is in flight rather than jumping straight from idle to a terminal result.
        mark_stage_running(m, &op.id, index, kind, &sname).await;

        let outcome = match stage {
            StageSpec::Task { task } => run_task_stage(m, op, task).await,
            StageSpec::Operation { operation } => run_lifecycle_stage(m, op, *operation).await,
        };
        let failed = outcome != Outcome::Success;
        stages.push(StageRecord {
            index,
            kind,
            name: sname,
            outcome,
        });
        if failed && seq.on_stage_failure == StageFailure::Stop {
            stopped = true;
        }
    }

    persist_stages(m, &op.id, &stages).await;
    release_pause(m, &op.id, pause_id).await;

    let overall = aggregate(&stages, &seq);
    let detail = stages
        .iter()
        .map(|s| format!("{}:{}={}", s.index, s.name, outcome_str(s.outcome)))
        .collect::<Vec<_>>()
        .join(", ");
    (overall, format!("sequence '{name}' [{detail}]"))
}

fn outcome_str(o: Outcome) -> &'static str {
    match o {
        Outcome::Success => "success",
        Outcome::Failed => "failed",
        Outcome::Partial => "partial",
        Outcome::Cancelled => "cancelled",
        Outcome::TimedOut => "timed_out",
        Outcome::Skipped => "skipped",
        Outcome::Unknown => "unknown",
        Outcome::Abandoned => "abandoned",
    }
}

fn aggregate(stages: &[StageRecord], seq: &SequenceConfig) -> Outcome {
    let ran: Vec<Outcome> = stages.iter().map(|s| s.outcome).filter(|o| *o != Outcome::Skipped).collect();
    if ran.is_empty() {
        return Outcome::Failed;
    }
    if ran.iter().all(|o| *o == Outcome::Success) {
        return Outcome::Success;
    }
    if ran.contains(&Outcome::Cancelled) {
        return Outcome::Cancelled;
    }
    if ran.contains(&Outcome::TimedOut) {
        return Outcome::TimedOut;
    }
    // With `continue`, mixed outcomes are a partial run; with `stop` the operation failed at the
    // stage that stopped it, which is exactly what the caller needs to see.
    if seq.on_stage_failure == StageFailure::Continue && ran.contains(&Outcome::Success) {
        return Outcome::Partial;
    }
    Outcome::Failed
}

async fn install_pause(m: &M, op: &Operation, seq: &SequenceConfig, name: &str) -> Option<String> {
    let uids: BTreeSet<String> = op.targets.iter().map(|t| t.uid.clone()).filter(|u| !u.is_empty()).collect();
    if !seq.pause_recovery || uids.is_empty() {
        return None;
    }
    let op_id = op.id.clone();
    let reason = format!("sequence '{name}' running");
    m.persist(move |c| {
        let id = c.state.next_id("sup");
        c.state.suppressions.push(Suppression {
            id: id.clone(),
            kind: SuppressionKind::TaskPause,
            root_operation_id: Some(op_id),
            targets: uids,
            reason,
            created_ms: now_ms(),
        });
        id
    })
    .await
    .ok()
}

/// Drop the pause unless a stage left a durable safety block: an unresolved block is the real
/// reason recovery must stay blocked, and it outlives this operation.
async fn release_pause(m: &M, op_id: &str, pause_id: Option<String>) {
    let Some(pid) = pause_id else { return };
    m.persist(move |c| {
        let unresolved: BTreeSet<String> = c
            .state
            .safety_blocks
            .iter()
            .map(|b| b.service_uid.clone())
            .chain(c.state.pending_cleanups.iter().map(|p| p.service_uid.clone()))
            .collect();
        for pause in c.state.suppressions.iter_mut().filter(|s| s.id == pid) {
            pause.targets.retain(|uid| unresolved.contains(uid));
        }
        c.state.suppressions.retain(|s| !s.targets.is_empty());
    })
    .await
    .ok();
    let _ = op_id;
}

async fn mark_stage_running(m: &M, op_id: &str, index: usize, kind: &'static str, name: &str) {
    let extra = serde_json::json!({"running": {"index": index, "kind": kind, "name": name}});
    m.persist(|c| {
        if let Some(o) = c.state.op_mut(op_id) {
            if let Some(obj) = o.extra.as_object_mut() {
                obj.insert("stage_running".into(), extra["running"].clone());
            } else {
                o.extra = serde_json::json!({"stage_running": extra["running"].clone()});
            }
        }
    })
    .await
    .ok();
}

async fn persist_stages(m: &M, op_id: &str, stages: &[StageRecord]) {
    let list: Vec<serde_json::Value> = stages.iter().map(StageRecord::to_json).collect();
    let list_for_closure = list.clone();
    m.persist(move |c| {
        if let Some(o) = c.state.op_mut(op_id) {
            if let Some(obj) = o.extra.as_object_mut() {
                obj.insert("stages".into(), serde_json::Value::Array(list_for_closure));
                obj.remove("stage_running");
            } else {
                o.extra = serde_json::json!({"stages": list_for_closure});
            }
        }
    })
    .await
    .ok();
}

/// A `task` stage: the declared action's steps, with its own targets and continue_on_failure.
async fn run_task_stage(m: &M, op: &Operation, name: &str) -> Outcome {
    let cfg = m.cfg();
    let Some(action) = cfg.actions.get(name).cloned() else {
        return Outcome::Failed;
    };
    // Sequence stages carry no per-stage parameters: a stage is a fixed declaration.
    let env = BTreeMap::new();
    let results = execute_steps_for_targets(m, op, &action, &env).await;
    merge_stage_results(m, &op.id, &results).await;
    let outcomes: Vec<Outcome> = results.values().filter_map(|r| r.outcome).collect();
    if outcomes.is_empty() {
        return Outcome::Failed;
    }
    if outcomes.iter().all(|o| *o == Outcome::Success) {
        Outcome::Success
    } else if outcomes.contains(&Outcome::Cancelled) {
        Outcome::Cancelled
    } else if outcomes.contains(&Outcome::TimedOut) {
        Outcome::TimedOut
    } else {
        Outcome::Failed
    }
}

/// An `operation` stage: reuse the lifecycle DAG without re-admitting the operation.
async fn run_lifecycle_stage(m: &M, op: &Operation, which: SeqOperation) -> Outcome {
    let targets: Vec<String> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    match which {
        SeqOperation::Start => {
            run_dag(m, op, &targets, Dir::Forward).await;
        }
        SeqOperation::Restart => run_restart(m, op, &targets).await,
    }
    let outcomes: Vec<Outcome> = {
        let c = m.lock();
        c.state
            .op(&op.id)
            .map(|o| o.items.iter().filter_map(|i| i.outcome).collect())
            .unwrap_or_default()
    };
    if outcomes.is_empty() {
        return Outcome::Failed;
    }
    if outcomes.iter().all(|o| *o == Outcome::Success) {
        Outcome::Success
    } else if outcomes.contains(&Outcome::Cancelled) {
        Outcome::Cancelled
    } else if outcomes.contains(&Outcome::TimedOut) {
        Outcome::TimedOut
    } else {
        Outcome::Failed
    }
}

/// Fold a task stage's per-target results into the operation item, keeping one row per target.
/// A later stage overwrites the earlier verdict; a skipped target keeps the earlier verdict and
/// records why it was not retried.
async fn merge_stage_results(m: &M, op_id: &str, results: &BTreeMap<String, TargetResult>) {
    let results = results.clone();
    m.persist(move |c| {
        if let Some(o) = c.state.op_mut(op_id) {
            for it in &mut o.items {
                if let Some(r) = results.get(&it.service_id) {
                    if r.outcome == Some(Outcome::Skipped) && it.outcome.is_some() {
                        let reason = r.message.clone().unwrap_or_default();
                        svc::append_message(it, reason);
                    } else {
                        *it = r.clone();
                    }
                }
            }
        }
    })
    .await
    .ok();
}
