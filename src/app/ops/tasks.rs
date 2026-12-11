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
    let env = match parameter_environment(&a, &op.params) {
        Ok(env) => env,
        Err(error) => return (Outcome::Failed, error),
    };
    // A74: the frozen expansion, in order. `config` uses the static list; `runtime` uses what
    // admission already resolved from the caller's selection.
    let uids: BTreeSet<String> = op.targets.iter().map(|t| t.uid.clone()).filter(|u| !u.is_empty()).collect();
    if a.pause_recovery && !uids.is_empty() {
        let installed = m
            .persist(|c| {
                let id = c.state.next_id("sup");
                c.state.suppressions.push(Suppression {
                    id,
                    kind: SuppressionKind::TaskPause,
                    root_operation_id: Some(op.id.clone()),
                    targets: uids.clone(),
                    reason: format!("maintenance task '{name}' running"),
                    created_ms: now_ms(),
                });
            })
            .await;
        if let Err(error) = installed {
            return (Outcome::Unknown, format!("could not persist task pause: {error}"));
        }
    }

    // One target at a time, in the frozen order. Each command expands its own steps.
    let results = execute_steps_for_targets(m, op, &a, &env).await;
    let outcomes: Vec<_> = results.values().filter_map(|r| r.outcome).collect();
    let overall = if outcomes.iter().all(|x| *x == Outcome::Success) {
        Outcome::Success
    } else if outcomes.contains(&Outcome::Success) {
        Outcome::Partial
    } else if outcomes.contains(&Outcome::Cancelled) {
        Outcome::Cancelled
    } else if outcomes.contains(&Outcome::TimedOut) {
        Outcome::TimedOut
    } else {
        Outcome::Failed
    };
    let message = results
        .values()
        .filter(|r| r.outcome != Some(Outcome::Success))
        .filter_map(|r| r.message.clone())
        .collect::<Vec<_>>()
        .join("; ");
    let saved = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(&op.id) {
                for it in &mut o.items {
                    if let Some(result) = results.get(&it.service_id) {
                        *it = result.clone();
                    }
                }
            }
            // The terminal commit releases the pause together with the claim. If cleanup
            // remains unresolved, it retains the affected targets' pause.
        })
        .await;
    match saved {
        Ok(()) => (overall, message),
        Err(error) => (Outcome::Unknown, format!("could not persist task results: {error}")),
    }
}

/// Validate every declared parameter before executing any command and map it to its declared
/// environment name. Sequence stages use the same validation even for frozen older configs.
pub(super) fn parameter_environment(action: &crate::config::ActionConfig, params: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for (k, spec) in &action.params {
        match params.get(k) {
            None if spec.required => return Err(format!("missing required parameter '{k}'")),
            None => {}
            Some(v) => {
                if !spec.allowed.is_empty() && !spec.allowed.contains(v) {
                    return Err(format!("parameter '{k}' value not allowed"));
                }
                let ok = match spec.ty {
                    crate::config::ParamType::Integer => v.parse::<i64>().is_ok(),
                    crate::config::ParamType::Bool => v == "true" || v == "false",
                    crate::config::ParamType::String => true,
                };
                if !ok {
                    return Err(format!("parameter '{k}' has the wrong type"));
                }
                env.insert(spec.env.clone(), v.clone());
            }
        }
    }
    for k in params.keys() {
        if !action.params.contains_key(k) {
            return Err(format!("undeclared parameter '{k}'"));
        }
    }
    Ok(env)
}

fn with_params(command: &crate::config::CommandSpec, params: &BTreeMap<String, String>) -> crate::config::CommandSpec {
    let mut command = command.clone();
    command.env.extend(params.clone());
    for step in command
        .before
        .iter_mut()
        .chain(&mut command.after_success)
        .chain(&mut command.after_failure)
        .chain(&mut command.cleanup)
    {
        step.env.extend(params.clone());
    }
    command
}

/// Run a maintenance action's declared steps against the operation's targets, one target at a
/// time in the frozen order.
///
/// Extracted from `run_task` so a sequence stage can reuse exactly the same command semantics
/// without taking ownership of the operation's pause or outcome aggregation.
pub(super) async fn execute_steps_for_targets(
    m: &M,
    op: &Operation,
    action: &crate::config::ActionConfig,
    env: &BTreeMap<String, String>,
) -> BTreeMap<String, TargetResult> {
    let targets: Vec<String> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    let mut results = BTreeMap::<String, TargetResult>::new();
    for target in &targets {
        let cancelled = m.lock().state.op(&op.id).is_some_and(|o| o.cancel_requested);
        if cancelled {
            results.insert(
                target.clone(),
                TargetResult {
                    service_id: target.clone(),
                    uid: svc::uid_of(m, target),
                    outcome: Some(Outcome::Cancelled),
                    cleanup: Some("not_needed".into()),
                    message: Some("cancelled before start".into()),
                    ..Default::default()
                },
            );
            continue;
        }
        let result = run_target(m, op, action, target, env).await;
        let failed = result.outcome != Some(Outcome::Success);
        results.insert(target.clone(), result);
        if failed && !action.continue_on_failure {
            for rest in targets.iter().skip_while(|t| *t != target).skip(1) {
                results.insert(
                    rest.clone(),
                    TargetResult {
                        service_id: rest.clone(),
                        uid: svc::uid_of(m, rest),
                        outcome: Some(Outcome::Skipped),
                        cleanup: Some("not_needed".into()),
                        message: Some(format!("skipped after '{target}' failed")),
                        ..Default::default()
                    },
                );
            }
            break;
        }
    }
    results
}

async fn run_target(m: &M, op: &Operation, action: &crate::config::ActionConfig, target: &str, env: &BTreeMap<String, String>) -> TargetResult {
    let mut result = TargetResult {
        service_id: target.into(),
        uid: svc::uid_of(m, target),
        outcome: Some(Outcome::Success),
        cleanup: Some("confirmed".into()),
        ..Default::default()
    };
    for (i, step) in action.steps.iter().enumerate() {
        let left = op.deadline_ms - now_ms();
        if left <= 0 {
            result.outcome = Some(Outcome::TimedOut);
            svc::append_message(&mut result, "task deadline reached before the next command");
            break;
        }
        let spec = with_params(&step.for_service(target), env);
        let (mut main, failures) = svc::run_command(
            m,
            &op.id,
            target,
            &format!("step[{i}]"),
            &spec,
            Duration::from_millis(step.timeout.map(|t| t.0).unwrap_or(left as u64).min(left as u64)),
            false,
        )
        .await;
        svc::remember_failures(m, &op.id, target, failures).await;
        if main.cleanup.as_deref() == Some("incomplete") && main.outcome == Some(Outcome::Success) {
            main.outcome = Some(Outcome::Failed);
        }
        result.action_result = main.action_result;
        if let Some(message) = main.message {
            svc::append_message(&mut result, message);
        }
        if main.cleanup.as_deref() == Some("incomplete") {
            result.cleanup = main.cleanup;
        }
        if main.outcome != Some(Outcome::Success) {
            result.outcome = main.outcome;
            break;
        }
    }
    for (i, step) in action.cleanup.iter().enumerate() {
        let label = format!("cleanup[{i}]");
        let spec = with_params(&step.for_service(target), env);
        let (clean, mut failures) = svc::run_command(m, &op.id, target, &label, &spec, spec.timeout_or(60_000).dur(), true).await;
        if clean.outcome != Some(Outcome::Success) {
            // Retry the failed cleanup command, never an already successful business step.
            failures.clear();
            failures.push(svc::CleanupFailure {
                label: label.clone(),
                command: spec,
                reason: clean.message.clone().unwrap_or_else(|| "cleanup failed".into()),
            });
        }
        if clean.outcome != Some(Outcome::Success) || clean.cleanup.as_deref() == Some("incomplete") {
            result.cleanup = Some("incomplete".into());
            if result.outcome == Some(Outcome::Success) {
                result.outcome = Some(Outcome::Failed);
            }
            svc::append_message(&mut result, clean.message.unwrap_or_else(|| format!("{label}: cleanup incomplete")));
        }
        svc::remember_failures(m, &op.id, target, failures).await;
    }
    result
}
