//! One-level command steps shared by lifecycle commands and maintenance commands.

use super::gate::{GateAction, run_gated_action, run_steps};
use super::request::build_request;
use super::service::{item, uid_of};
use crate::app::M;
use crate::config::CommandSpec;
use crate::protocol::script::ScriptAction;
use crate::store::model::{Outcome, TargetResult};
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct CleanupFailure {
    pub label: String,
    pub command: CommandSpec,
    pub reason: String,
}

pub(crate) fn append_message(it: &mut TargetResult, message: impl AsRef<str>) {
    it.message = Some(match it.message.take().filter(|s| !s.is_empty()) {
        Some(old) => format!("{old}; {}", message.as_ref()),
        None => message.as_ref().to_string(),
    });
}

/// The main command's result chooses the after-list. Cancellation skips pending ordinary
/// steps; cleanup always runs, and each cleanup is attempted even if an earlier one fails.
pub(crate) async fn closing_steps(
    m: &M,
    op_id: &str,
    sid: &str,
    label: &str,
    command: &CommandSpec,
    it: &mut TargetResult,
    allow_cancelled: bool,
) -> Vec<CleanupFailure> {
    let success = it.outcome == Some(Outcome::Success);
    let after_label = if success { "after_success" } else { "after_failure" };
    let after = if success { &command.after_success } else { &command.after_failure };
    if let Err(e) = run_steps(m, op_id, Some(sid), after_label, after, allow_cancelled).await {
        append_message(it, e);
    }
    let mut failed = vec![];
    if !command.cleanup.is_empty() {
        m.record_hook(op_id, sid, "cleanup");
    }
    for (i, cleanup) in command.cleanup.iter().enumerate() {
        let step_label = format!("{label}.cleanup[{i}]");
        let result = run_plain_step(m, op_id, sid, &step_label, cleanup, cleanup.timeout_or(60_000).dur(), GateAction::Cleanup).await;
        if result.outcome != Some(Outcome::Success) || result.cleanup.as_deref() == Some("incomplete") {
            let reason = result
                .message
                .unwrap_or_else(|| result.action_result.unwrap_or_else(|| "cleanup failed".into()));
            append_message(it, format!("{step_label}: {reason}"));
            failed.push(CleanupFailure {
                label: step_label,
                command: cleanup.clone(),
                reason,
            });
        }
    }
    if !failed.is_empty() {
        it.cleanup = Some("incomplete".into());
    }
    failed
}

/// Execute a finite command and its own four step lists exactly once. Nested step lists
/// have already been rejected by configuration validation.
pub(crate) async fn run_command(
    m: &M,
    op_id: &str,
    sid: &str,
    label: &str,
    command: &CommandSpec,
    timeout: Duration,
    allow_cancelled: bool,
) -> (TargetResult, Vec<CleanupFailure>) {
    let mut it = match run_steps(m, op_id, Some(sid), "before", &command.before, allow_cancelled).await {
        Ok(()) => run_plain_step(m, op_id, sid, label, command, timeout, GateAction::Command { allow_cancelled }).await,
        Err(e) => {
            let mut it = item(sid, &uid_of(m, sid));
            it.outcome = Some(if !allow_cancelled && m.lock().state.op(op_id).is_some_and(|o| o.cancel_requested) {
                Outcome::Cancelled
            } else if e.contains("deadline reached") || e.ends_with(": timed_out") {
                Outcome::TimedOut
            } else {
                Outcome::Failed
            });
            it.action_result = Some("not_executed".into());
            it.message = Some(e);
            it
        }
    };
    let failures = closing_steps(m, op_id, sid, label, command, &mut it, allow_cancelled).await;
    (it, failures)
}

async fn run_plain_step(m: &M, op_id: &str, sid: &str, label: &str, command: &CommandSpec, timeout: Duration, action: GateAction) -> TargetResult {
    let req = command.response.is_structured().then(|| {
        let c = m.lock();
        build_request(m, &c, sid, ScriptAction::Restart, Some(op_id), Some(label), None, timeout, command.response)
    });
    let g = run_gated_action(m, op_id, Some(sid), label, command, req.as_ref(), None, timeout, action).await;
    let allow_cancelled = action.allow_cancelled();
    let ok = g.ok(&command.success_exit_codes);
    let mut it = item(sid, &uid_of(m, sid));
    let cancelled = g.res.as_ref().is_some_and(|r| r.cancelled) || (!allow_cancelled && m.lock().state.op(op_id).is_some_and(|o| o.cancel_requested));
    it.outcome = Some(if ok {
        Outcome::Success
    } else if cancelled {
        Outcome::Cancelled
    } else if g.res.as_ref().is_some_and(|r| r.timed_out) || g.not_released_reason.as_deref().is_some_and(|r| r.contains("deadline reached")) {
        Outcome::TimedOut
    } else {
        Outcome::Failed
    });
    it.action_result = Some(g.describe());
    it.cleanup = Some(
        if g.res.as_ref().is_some_and(|r| !r.cleaned) {
            "incomplete"
        } else {
            "confirmed"
        }
        .into(),
    );
    if !ok {
        it.message = Some(format!("{label}: {}", g.describe()));
    }
    it
}

/// Service adapters retain their own post-condition checks but share closing-step semantics.
pub(crate) async fn finish_command(m: &M, op_id: &str, sid: &str, label: &str, command: &CommandSpec, it: &mut TargetResult) {
    let failures = closing_steps(m, op_id, sid, label, command, it, false).await;
    super::cleanup::remember_failures(m, op_id, sid, failures).await;
    if it.cleanup.as_deref() == Some("incomplete") && it.outcome == Some(Outcome::Success) {
        it.outcome = Some(Outcome::Failed);
    }
}
