use super::request::build_request;
use crate::app::{Core, M, Manager};
use crate::config::CommandSpec;
use crate::exec::{self, FiniteResult, Release, StdioMode};
use crate::output::StreamKind;
use crate::protocol::script as sp;
use crate::protocol::script::ScriptAction;
use crate::store::model::*;
use crate::util::{new_id, now_ms};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Fence captured when a step is planned: release is only allowed if unchanged.
#[derive(Clone, Copy, Debug)]
pub struct Fence {
    pub epoch: u64,
}

pub fn fence_of(m: &Manager, sid: &str) -> Fence {
    let mut c = m.lock();
    Fence { epoch: c.rt(sid).epoch }
}

/// Bump the in-memory dispatch fence of `sids` (stop/cancel/exit/group failure).
pub fn bump_fence(c: &mut Core, sids: &[String]) {
    for s in sids {
        c.rt(s).epoch += 1;
    }
}

#[derive(Debug, Clone)]
pub struct GatedResult {
    pub released: bool,
    pub not_released_reason: Option<String>,
    pub res: Option<FiniteResult>,
    pub step_id: String,
}

impl GatedResult {
    pub fn describe(&self) -> String {
        match (&self.res, &self.not_released_reason) {
            (Some(r), _) => r.describe(),
            (None, Some(n)) => format!("not executed: {n}"),
            _ => "not executed".into(),
        }
    }
    pub fn ok(&self, codes: &[i32]) -> bool {
        self.res.as_ref().map(|r| r.success(codes)).unwrap_or(false)
    }
}

fn op_cancelled(c: &Core, op_id: &str) -> bool {
    c.state.op(op_id).map(|o| o.cancel_requested).unwrap_or(true)
}

pub(crate) fn group_revoked(c: &Core, op_id: &str, sid: &str) -> bool {
    c.rt.get(sid).and_then(|rt| rt.failed_group_op.as_deref()) == Some(op_id)
}

/// A stop may ignore ordinary cancellation, but it is still a new business action.
/// Only mandatory cleanup may run after a strong-group failure.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GateAction {
    Command { allow_cancelled: bool },
    Stop,
    Restart,
    Cleanup,
}

impl GateAction {
    pub(super) fn allow_cancelled(self) -> bool {
        matches!(self, Self::Command { allow_cancelled: true } | Self::Stop | Self::Cleanup)
    }
}

/// A sequence task can have a shorter deadline than the containing operation. The same
/// effective limit applies to its before/after commands and its main command; cleanup retains
/// the existing exemption so a timeout cannot prevent necessary cleanup.
fn operation_deadline(op: &Operation) -> i64 {
    match op.action {
        Action::Sequence(_) => op.extra["stage_deadline_ms"].as_i64().map(|d| d.min(op.deadline_ms)).unwrap_or(op.deadline_ms),
        _ => op.deadline_ms,
    }
}

/// Common permit check performed immediately before releasing a gate.
pub(super) fn permit_ok(c: &Core, op_id: &str, sid: Option<&str>, fence: Option<Fence>, action: GateAction) -> Result<(), String> {
    if let Some(r) = &c.restricted {
        return Err(format!("manager restricted: {r}"));
    }
    if !action.allow_cancelled() && op_cancelled(c, op_id) {
        return Err("operation cancelled".into());
    }
    if !action.allow_cancelled() && c.state.op(op_id).is_some_and(|o| now_ms() >= operation_deadline(o)) {
        return Err("operation deadline reached".into());
    }
    if let Some(s) = sid {
        if action != GateAction::Cleanup && group_revoked(c, op_id, s) {
            return Err("strong group failed; step not executed".into());
        }
        if let Some(f) = fence
            && c.rt.get(s).is_none_or(|rt| rt.epoch != f.epoch)
        {
            return Err("dispatch fence changed (stop/cancel arrived)".into());
        }
        if matches!(action, GateAction::Stop | GateAction::Restart) && !crate::app::observe::hang_stop_allowed(c, op_id, s) {
            return Err("hang evidence no longer current".into());
        }
    }
    if c.state.op(op_id).map(|o| o.is_terminal()).unwrap_or(true) {
        return Err("operation not active".into());
    }
    Ok(())
}

pub fn write_request_file(m: &Manager, req: &sp::Request) -> std::io::Result<PathBuf> {
    let p = m.ident.state_dir.join("invocations").join(format!("{}.json", req.invocation_id));
    crate::util::atomic_write(&p, &serde_json::to_vec(req).unwrap(), 0o600)?;
    Ok(p)
}

fn step_log_sink(m: &M, op_id: &str, sid: Option<&str>, label: &str) -> exec::LineSink {
    let src = m.logs.source(&format!("op:{op_id}"));
    let svc = sid.map(|s| m.logs.source(&format!("svc:{s}:actions")));
    let label = label.to_string();
    Box::new(move |line: &str, is_err: bool| {
        let kind = if is_err { StreamKind::Stderr } else { StreamKind::Stdout };
        let l = format!("[{label}] {line}");
        src.push(kind, None, &l, false);
        if let Some(s) = &svc {
            s.push(kind, None, &l, false);
        }
    })
}

/// Execute a mutating finite command through the gate with a persisted executor record.
#[allow(clippy::too_many_arguments)]
pub async fn run_gated(
    m: &M,
    op_id: &str,
    sid: Option<&str>,
    label: &str,
    spec: &CommandSpec,
    req: Option<&sp::Request>,
    fence: Option<Fence>,
    timeout: Duration,
    allow_cancelled: bool,
) -> GatedResult {
    run_gated_action(m, op_id, sid, label, spec, req, fence, timeout, GateAction::Command { allow_cancelled }).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_gated_action(
    m: &M,
    op_id: &str,
    sid: Option<&str>,
    label: &str,
    spec: &CommandSpec,
    req: Option<&sp::Request>,
    fence: Option<Fence>,
    timeout: Duration,
    action: GateAction,
) -> GatedResult {
    let allow_cancelled = action.allow_cancelled();
    let step_id = { m.lock().state.next_id("step") };
    let inv = req.map(|r| r.invocation_id.clone()).unwrap_or_else(|| new_id("inv"));
    let mut extra = BTreeMap::new();
    let mut req_file = None;
    if let Some(r) = req {
        match write_request_file(m, r) {
            Ok(p) => {
                extra.insert("DW_PROTOCOL".to_string(), r.protocol.clone());
                extra.insert("DW_REQUEST_FILE".to_string(), p.display().to_string());
                req_file = Some(p);
            }
            Err(e) => {
                return GatedResult {
                    released: false,
                    not_released_reason: Some(format!("request file: {e}")),
                    res: None,
                    step_id,
                };
            }
        }
    }
    extra.insert("DW_OPERATION_ID".into(), op_id.into());
    if let Some(s) = sid {
        extra.insert("DW_SERVICE_ID".into(), s.into());
    }
    // Operation context for declared actions (PRD F05, SCRIPT-PROTOCOL §2.1). Taken from the
    // same admission snapshot as the v2 request params below, so both channels always agree.
    // Deliberately *not* written to the business environment or the business log: only the
    // declared command's own environment sees it.
    if let Some(ctx) = operation_context(m, op_id, sid) {
        extra.insert("DW_OPERATION_SOURCE".into(), ctx.source);
        extra.insert("DW_ATTEMPT_USED".into(), ctx.used.to_string());
        extra.insert("DW_ATTEMPT_LIMIT".into(), ctx.limit.to_string());
    }
    let capture = spec.response.is_structured();
    let prepared = match exec::prepare(spec, &extra, StdioMode::Piped) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("spawn_error: {e}");
            let _ = m
                .persist(|c| {
                    if let Some(o) = c.state.op_mut(op_id) {
                        o.steps.push(StepRecord {
                            step_id: step_id.clone(),
                            service_id: sid.map(String::from),
                            action: label.into(),
                            invocation_id: inv.clone(),
                            state: StepState::NotReleased,
                            executor: None,
                            exit_code: None,
                            signal: None,
                            result: Some(msg.clone()),
                            started_ms: Some(now_ms()),
                            ended_ms: Some(now_ms()),
                        });
                    }
                })
                .await;
            return GatedResult {
                released: false,
                not_released_reason: Some(msg),
                res: None,
                step_id,
            };
        }
    };
    let exec_rec = ExecutorRecord {
        pid: prepared.pid,
        pgid: Some(prepared.pid),
        os_identity: prepared.identity.clone(),
        step_id: step_id.clone(),
        operation_id: Some(op_id.to_string()),
    };
    // 1. persist the executor before any business effect
    let persisted = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(op_id) {
                o.steps.push(StepRecord {
                    step_id: step_id.clone(),
                    service_id: sid.map(String::from),
                    action: label.into(),
                    invocation_id: inv.clone(),
                    state: StepState::Planned,
                    executor: Some(exec_rec.clone()),
                    exit_code: None,
                    signal: None,
                    result: None,
                    started_ms: Some(now_ms()),
                    ended_ms: None,
                });
            }
        })
        .await;
    let mut prepared = prepared;
    m.hooks().point(&format!("{}:{}", crate::app::hooks::GATE_RELEASE, sid.unwrap_or("-"))).await;
    // 2. permit check + release (short, synchronous, under the lock)
    let mut release_err = persisted.err();
    let mut released = false;
    if release_err.is_none() {
        for _ in 0..50 {
            let mut c = m.lock();
            if let Err(e) = permit_ok(&c, op_id, sid, fence, action) {
                release_err = Some(e);
                break;
            }
            match prepared.gate.try_release() {
                Release::Released => {
                    released = true;
                    if let Some(o) = c.state.op_mut(op_id)
                        && let Some(s) = o.steps.iter_mut().find(|s| s.step_id == step_id)
                    {
                        s.state = StepState::Released;
                    }
                    // first released step of a recovery attempt: reserved → used
                    consume_attempt(&mut c, op_id);
                    break;
                }
                Release::Deferred => {
                    drop(c);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Release::NotReleased(e) | Release::Unknown(e) => {
                    release_err = Some(e);
                    break;
                }
            }
        }
    }
    if !released {
        prepared.gate.abandon();
        let _ = tokio::time::timeout(Duration::from_secs(3), prepared.child.wait()).await;
        let reason = release_err.unwrap_or_else(|| "gate not released".into());
        let _ = m
            .persist(|c| {
                if let Some(o) = c.state.op_mut(op_id)
                    && let Some(s) = o.steps.iter_mut().find(|s| s.step_id == step_id)
                {
                    s.state = StepState::NotReleased;
                    s.result = Some(reason.clone());
                    s.ended_ms = Some(now_ms());
                }
            })
            .await;
        if let Some(p) = req_file {
            let _ = std::fs::remove_file(p);
        }
        return GatedResult {
            released: false,
            not_released_reason: Some(reason),
            res: None,
            step_id,
        };
    }
    let _ = m.persist(|_| ()).await;
    let token = if allow_cancelled { CancellationToken::new() } else { m.op_token(op_id) };
    let timeout = if allow_cancelled {
        timeout
    } else {
        let remaining = m.lock().state.op(op_id).map(|o| (operation_deadline(o) - now_ms()).max(0) as u64).unwrap_or(0);
        timeout.min(Duration::from_millis(remaining))
    };
    let sink = step_log_sink(m, op_id, sid, label);
    let keep = sid.is_some() && matches!(label, "start" | "restart");
    let res = exec::finish_finite(prepared, timeout, capture, sink, token, keep).await;
    let desc = res.describe();
    let cleaned = res.cleaned;
    let _ = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(op_id)
                && let Some(s) = o.steps.iter_mut().find(|s| s.step_id == step_id)
            {
                s.state = if cleaned { StepState::Finished } else { StepState::Unknown };
                s.exit_code = res.exit_code;
                s.signal = res.signal;
                s.result = Some(desc.clone());
                s.ended_ms = Some(now_ms());
            }
            if !cleaned
                && let Some(sid) = sid
                && let Some(uid) = c.state.services.get(sid).map(|r| r.uid.clone())
            {
                let id = c.state.next_id("block");
                c.state.safety_blocks.push(SafetyBlock {
                    id,
                    service_uid: uid,
                    kind: BlockKind::CleanupIncomplete,
                    reason: format!("executor of step {step_id} could not be confirmed finished"),
                    created_ms: now_ms(),
                    executor: Some(exec_rec.clone()),
                });
            }
        })
        .await;
    if cleaned && let Some(p) = req_file {
        let _ = std::fs::remove_file(p);
    }
    GatedResult {
        released: true,
        not_released_reason: None,
        res: Some(res),
        step_id,
    }
}

/// Move a recovery attempt reservation to used (idempotent).
pub fn consume_attempt(c: &mut Core, op_id: &str) {
    let Some(o) = c.state.op(op_id) else { return };
    let Some(att) = o.attempt_id.clone() else { return };
    let sids: Vec<String> = o.targets.iter().map(|t| t.service_id.clone()).collect();
    let src = o.source;
    for sid in sids {
        if let Some(r) = c.state.services.get_mut(&sid) {
            if let Some(pos) = r.budget.reserved.iter().position(|a| a == &att) {
                r.budget.reserved.remove(pos);
                if src == Source::Recovery {
                    r.budget.used += 1;
                }
            }
            if let Some(t) = r.planned.as_mut()
                && t.attempt_id.as_deref() == Some(att.as_str())
                && t.state == TicketState::Reserved
            {
                t.state = TicketState::Consumed;
            }
        }
    }
}

pub(super) fn finish_step(c: &mut Core, op_id: &str, step_id: &str, result: Option<String>) {
    if let Some(o) = c.state.op_mut(op_id)
        && let Some(st) = o.steps.iter_mut().find(|x| x.step_id == step_id)
    {
        st.state = StepState::Finished;
        st.result = result;
        st.ended_ms = Some(now_ms());
    }
}

/// Run a list of hook commands (exit-code semantics). Returns first failure.
/// Operation context injected into every declared action (PRD F05, SCRIPT-PROTOCOL §2.1).
#[derive(Clone, Debug)]
pub struct OperationContext {
    pub source: String,
    pub used: u32,
    pub limit: u32,
}

/// Snapshot of "where this operation came from" and "how many attempts it has consumed".
///
/// Read once per command from the persisted record, so the environment channel and the v2
/// `params` channel are guaranteed to carry the same values. Returns `None` only when the
/// operation is not in the state (a torn-down operation), in which case nothing is injected
/// and the action must distinguish that case itself rather than assume "manual".
pub fn operation_context(m: &M, op_id: &str, sid: Option<&str>) -> Option<OperationContext> {
    let c = m.lock();
    let op = c.state.op(op_id)?;
    operation_context_locked(&c, op, sid)
}

/// The single place the injected values are computed. Both channels (environment and the v2
/// request `params`) call this with the same snapshot, so they cannot disagree.
pub fn operation_context_locked(c: &Core, op: &Operation, sid: Option<&str>) -> Option<OperationContext> {
    let trigger = op.extra.get("trigger").and_then(|v| v.as_str());
    let source = op.source.injected_token(trigger).to_string();
    let rec = sid.and_then(|s| c.state.services.get(s));
    let limit = rec.map(|r| r.budget.limit).unwrap_or(0);
    // A recovery operation reserves its attempt *before* the first action runs, so report the
    // count that this attempt means, not the pre-reservation value (PRD F05: "恢复来源时为
    // 本次预留后的计次"). Every other source reports the durable count unchanged.
    let mut used = rec.map(|r| r.budget.used).unwrap_or(0);
    if op.source == Source::Recovery
        && let (Some(att), Some(rec)) = (&op.attempt_id, rec)
        && rec.budget.reserved.iter().any(|a| a == att)
    {
        used += 1;
    }
    Some(OperationContext { source, used, limit })
}

/// Build the v2 request used for a declared step. `build_request` already fills the same
/// operation context into `params`, so the step needs no separate assembly.
fn step_request(m: &M, sid: &str, op_id: &str, step: &str, spec: &CommandSpec) -> sp::Request {
    let timeout = spec.timeout_or(60_000).dur();
    let c = m.lock();
    build_request(m, &c, sid, ScriptAction::Restart, Some(op_id), Some(step), None, timeout, spec.response)
}

/// Run one command-level step list (exit-code semantics). Returns the first failure.
///
/// A75: steps belong to the command that declares them; the caller decides which list
/// applies (`before`/`after_success`/`after_failure`/`cleanup`).
pub async fn run_steps(m: &M, op_id: &str, sid: Option<&str>, label: &str, hooks: &[CommandSpec], allow_cancelled: bool) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    // Each declared hook step is recorded once in the root operation (audit trail and a
    // regression guard for "expanded exactly once").
    if let Some(s) = sid {
        m.record_hook(op_id, s, label);
    }
    for (i, h) in hooks.iter().enumerate() {
        if sid.is_some_and(|s| group_revoked(&m.lock(), op_id, s)) {
            return Err("strong group failed; step not executed".into());
        }
        // Hooks receive the operation context through the same two channels as any other
        // declared action (env + v2 params); structured scripts must not fall back to
        // parsing the environment.
        let req = sid.map(|s| step_request(m, s, op_id, &format!("{label}[{i}]"), h));
        let g = run_gated(
            m,
            op_id,
            sid,
            &format!("{label}[{i}]"),
            h,
            req.as_ref(),
            None,
            h.timeout_or(60_000).dur(),
            allow_cancelled,
        )
        .await;
        if !g.ok(&h.success_exit_codes) {
            return Err(format!("{label}[{i}]: {}", g.describe()));
        }
    }
    Ok(())
}
