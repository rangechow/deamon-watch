use crate::app::{Core, M, Manager};
use crate::config::CommandSpec;
use crate::exec::{self, FiniteResult, Release, StdioMode};
use crate::output::StreamKind;
use crate::protocol::script as sp;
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

/// Common permit check performed immediately before releasing a gate.
pub(super) fn permit_ok(c: &mut Core, op_id: &str, sid: Option<&str>, fence: Option<Fence>, allow_cancelled: bool) -> Result<(), String> {
    if let Some(r) = &c.restricted {
        return Err(format!("manager restricted: {r}"));
    }
    if !allow_cancelled && op_cancelled(c, op_id) {
        return Err("operation cancelled".into());
    }
    if let (Some(s), Some(f)) = (sid, fence)
        && c.rt(s).epoch != f.epoch
    {
        return Err("dispatch fence changed (stop/cancel arrived)".into());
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
            if let Err(e) = permit_ok(&mut c, op_id, sid, fence, allow_cancelled) {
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
pub async fn run_hooks(m: &M, op_id: &str, sid: Option<&str>, label: &str, hooks: &[CommandSpec], allow_cancelled: bool) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    // Each declared hook step is recorded once in the root operation (audit trail and a
    // regression guard for "expanded exactly once").
    if let Some(s) = sid {
        m.hook_log.lock().unwrap().push(format!("{}:{}:{}", op_id, s, label));
    }
    for (i, h) in hooks.iter().enumerate() {
        let g = run_gated(
            m,
            op_id,
            sid,
            &format!("{label}[{i}]"),
            h,
            None,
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
