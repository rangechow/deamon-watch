//! Run task and lifecycle stages without admitting a second operation.

use super::guard::{StageError, check_stage, prepare_stage};
use super::progress::{StageRecord, aggregate, detail, persist_stages};
use crate::app::ops::dag::{Dir, run_dag, run_restart};
use crate::app::ops::tasks::{execute_steps_for_targets, parameter_environment};
use crate::app::{M, svc};
use crate::config::{SeqOperation, StageFailure, StageSpec};
use crate::store::model::{Operation, Outcome, TargetResult};
use std::collections::BTreeMap;

pub(in crate::app::ops) async fn run_sequence(m: &M, op: &Operation, name: &str) -> (Outcome, String) {
    let cfg = m.cfg();
    let Some(seq) = cfg.sequences.get(name) else {
        return (Outcome::Failed, "unknown sequence".into());
    };
    if !op.params.is_empty() {
        return (
            Outcome::Failed,
            "sequences do not accept parameters; use task run for parameterized actions".into(),
        );
    }

    let mut stages = Vec::new();
    let mut stopped: Option<String> = None;
    let mut forced = None;
    for (index, stage) in seq.stages.iter().enumerate() {
        if let Some(reason) = &stopped {
            stages.push(StageRecord::new(index, stage, Outcome::Skipped, Some(reason.clone())));
            continue;
        }
        if let Err(error) = prepare_stage(m, op, index, stage).await {
            forced = Some(error.outcome);
            stopped = Some(error.message.clone());
            stages.push(StageRecord::new(index, stage, Outcome::Skipped, Some(error.message)));
            continue;
        }

        let result = match stage {
            StageSpec::Task { task } => run_task_stage(m, op, task).await,
            StageSpec::Operation { operation } => Ok(run_lifecycle_stage(m, op, *operation).await),
        };
        let (outcome, message) = match result {
            Ok(outcome) => (outcome, None),
            Err(error) => {
                forced = Some(error.outcome);
                stopped = Some(error.message.clone());
                (error.outcome, Some(error.message))
            }
        };
        stages.push(StageRecord::new(index, stage, outcome, message));
        // Save each completed stage before another one can be marked running. A failed commit
        // never allows a later command to execute, including under on_stage_failure=continue.
        if let Err(error) = persist_stages(m, &op.id, &stages).await {
            return (Outcome::Unknown, format!("could not persist completed sequence stage: {error}"));
        }
        if stopped.is_none() {
            if let Err(error) = check_stage(&m.lock(), &op.id) {
                // A completed final stage does not fail just because the deadline elapsed
                // while its result was being saved. Cancellation and safety results still
                // describe why execution must stop when stages remain.
                if index + 1 < seq.stages.len() {
                    forced = Some(error.outcome);
                    stopped = Some(error.message);
                }
            }
            if stopped.is_none() && outcome != Outcome::Success && seq.on_stage_failure == StageFailure::Stop {
                stopped = Some(format!("stage {index} failed"));
            }
        }
    }
    // Persist the skipped tail as well, without erasing any completed-stage results.
    if stopped.is_some()
        && let Err(error) = persist_stages(m, &op.id, &stages).await
    {
        return (Outcome::Unknown, format!("could not persist skipped sequence stages: {error}"));
    }
    let overall = forced.unwrap_or_else(|| aggregate(&stages, seq.on_stage_failure));
    (overall, detail(name, &stages))
}

async fn run_task_stage(m: &M, op: &Operation, name: &str) -> Result<Outcome, StageError> {
    let cfg = m.cfg();
    let action = cfg.actions.get(name).ok_or_else(|| StageError::new(Outcome::Failed, "unknown task"))?;
    // Stage parameters are deliberately absent from the schema. This also protects historical
    // frozen candidates that predate validation of required parameters at load time.
    let env = parameter_environment(action, &BTreeMap::new()).map_err(|error| StageError::new(Outcome::Failed, error))?;
    let mut stage_op = op.clone();
    stage_op.deadline_ms = m
        .lock()
        .state
        .op(&op.id)
        .and_then(|current| current.extra["stage_deadline_ms"].as_i64())
        .map(|deadline| deadline.min(op.deadline_ms))
        .unwrap_or(op.deadline_ms);
    let results = execute_steps_for_targets(m, &stage_op, action, &env).await;
    let outcome = target_outcome(results.values().filter_map(|r| r.outcome));
    merge_stage_results(m, &op.id, &results)
        .await
        .map_err(|error| StageError::new(Outcome::Unknown, format!("could not persist task stage results: {error}")))?;
    Ok(outcome)
}

async fn run_lifecycle_stage(m: &M, op: &Operation, which: SeqOperation) -> Outcome {
    let targets: Vec<String> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    match which {
        SeqOperation::Start => {
            run_dag(m, op, &targets, Dir::Forward).await;
        }
        SeqOperation::Restart => run_restart(m, op, &targets).await,
    }
    let c = m.lock();
    target_outcome(c.state.op(&op.id).into_iter().flat_map(|o| &o.items).filter_map(|i| i.outcome))
}

fn target_outcome(outcomes: impl Iterator<Item = Outcome>) -> Outcome {
    let outcomes: Vec<_> = outcomes.collect();
    if outcomes.is_empty() {
        Outcome::Failed
    } else if outcomes.iter().all(|o| *o == Outcome::Success) {
        Outcome::Success
    } else if outcomes.contains(&Outcome::Unknown) {
        Outcome::Unknown
    } else if outcomes.contains(&Outcome::Cancelled) {
        Outcome::Cancelled
    } else if outcomes.contains(&Outcome::TimedOut) {
        Outcome::TimedOut
    } else {
        Outcome::Failed
    }
}

/// Keep one item per target. A later result replaces the earlier one; a skipped target keeps
/// its previous verdict and records why it was not retried.
async fn merge_stage_results(m: &M, op_id: &str, results: &BTreeMap<String, TargetResult>) -> Result<(), String> {
    m.persist(|c| {
        if let Some(o) = c.state.op_mut(op_id) {
            for item in &mut o.items {
                if let Some(result) = results.get(&item.service_id) {
                    if result.outcome == Some(Outcome::Skipped) && item.outcome.is_some() {
                        svc::append_message(item, result.message.clone().unwrap_or_default());
                    } else {
                        *item = result.clone();
                    }
                }
            }
        }
    })
    .await
}
