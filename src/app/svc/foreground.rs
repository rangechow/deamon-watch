use super::gate::{Fence, GateAction, consume_attempt, finish_step, permit_ok, run_gated_action};
use super::inspection::identity_alive;
use super::service::{fail, svc_uid};
use crate::app::{ExitInfo, FgRuntime, HangStatus, Live, M, Observation};
use crate::config::{Mode, ServiceConfig};
use crate::exec::{self, AttemptResult, Release, StdioMode};
use crate::output::StreamKind;
use crate::platform::{self, ProcLookup};
use crate::store::model::*;
use crate::util::{new_id, now_ms};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::watch;

pub(super) async fn start_foreground(m: &M, op_id: &str, s: &ServiceConfig, mut it: TargetResult, fence: Fence) -> TargetResult {
    let sid = &s.id;
    let f = s.foreground.as_ref().expect("validated");
    // already running?
    {
        let mut c = m.lock();
        if let Some(fg) = c.rt(sid).fg.clone()
            && fg.exited.borrow().is_none()
        {
            if !super::service::accepts_existing(&c, op_id, sid) {
                return fail(it, "already running with different or unverified runtime arguments; use service restart");
            }
            it.outcome = Some(Outcome::Success);
            it.action_result = Some("noop".into());
            it.observed = Some("alive".into());
            it.message = Some("already running".into());
            return it;
        }
        if let Some(inst) = c.state.services.get(sid).and_then(|r| r.instance.as_ref())
            && identity_alive(inst.pid, &inst.os_identity) != Some(false)
        {
            return fail(
                it,
                format!(
                    "previous foreground instance pid {} from run {} is still alive or unverifiable (restricted takeover); stop it first",
                    inst.pid, inst.manager_run_id
                ),
            );
        }
    }
    let mut extra = BTreeMap::new();
    extra.insert("DW_SERVICE_ID".to_string(), sid.clone());
    let (run_command, digest) = super::service::launch_command(m, op_id, sid, &f.run);
    let mut prepared = match exec::prepare(&run_command, &extra, StdioMode::Piped) {
        Ok(p) => p,
        Err(e) => return fail(it, format!("spawn_error: {e}")),
    };
    let pid = prepared.pid;
    let instance_id = new_id(&format!("{sid}-inst"));
    let step_id = m.lock().state.next_id("step");
    let run = m.ident.manager_run_id.clone();
    let identity = prepared.identity.clone();
    let Some(identity) = identity else {
        prepared.gate.abandon();
        let _ = prepared.child.wait().await;
        return fail(it, "cannot read birth identity of prepared process");
    };
    let persisted = m
        .persist(|c| {
            let uid = platform::current_uid();
            if let Some(r) = c.state.services.get_mut(sid) {
                r.instance_generation += 1;
                r.resume = None;
                r.instance = Some(InstanceRecord {
                    instance_id: instance_id.clone(),
                    generation: r.instance_generation,
                    mode: Mode::Foreground,
                    pid,
                    pgid: Some(pid),
                    uid,
                    os_identity: identity.clone(),
                    members: vec![],
                    started_ms: now_ms(),
                    origin_operation: Some(op_id.into()),
                    launch_args_digest: Some(digest),
                    manager_run_id: run.clone(),
                    expected_end: None,
                });
                if let Some(t) = r.planned.as_mut()
                    && t.state == TicketState::Available
                {
                    t.state = TicketState::Superseded;
                }
            }
            if let Some(o) = c.state.op_mut(op_id) {
                o.steps.push(StepRecord {
                    step_id: step_id.clone(),
                    service_id: Some(sid.clone()),
                    action: "foreground.run".into(),
                    invocation_id: instance_id.clone(),
                    state: StepState::Planned,
                    executor: Some(ExecutorRecord {
                        pid,
                        pgid: Some(pid),
                        os_identity: Some(identity.clone()),
                        step_id: step_id.clone(),
                        operation_id: Some(op_id.into()),
                    }),
                    exit_code: None,
                    signal: None,
                    result: None,
                    started_ms: Some(now_ms()),
                    ended_ms: None,
                });
            }
        })
        .await;
    let mut released = false;
    let mut why = persisted.err();
    m.hooks().point(&format!("{}:{sid}", crate::app::hooks::GATE_RELEASE)).await;
    if why.is_none() {
        let mut c = m.lock();
        match permit_ok(&c, op_id, Some(sid), Some(fence), GateAction::Command { allow_cancelled: false }) {
            Err(e) => why = Some(e),
            Ok(()) => match prepared.gate.try_release() {
                Release::Released => {
                    released = true;
                    consume_attempt(&mut c, op_id);
                    if let Some(o) = c.state.op_mut(op_id)
                        && let Some(st) = o.steps.iter_mut().find(|x| x.step_id == step_id)
                    {
                        st.state = StepState::Released;
                    }
                }
                other => why = Some(format!("{other:?}")),
            },
        }
    }
    if !released {
        prepared.gate.abandon();
        let _ = tokio::time::timeout(Duration::from_secs(3), prepared.child.wait()).await;
        let reason = why.unwrap_or_default();
        let _ = m
            .persist(|c| {
                if let Some(r) = c.state.services.get_mut(sid)
                    && r.instance.as_ref().map(|i| i.instance_id == instance_id).unwrap_or(false)
                {
                    r.instance = None;
                }
                if let Some(o) = c.state.op_mut(op_id)
                    && let Some(st) = o.steps.iter_mut().find(|x| x.step_id == step_id)
                {
                    st.state = StepState::NotReleased;
                    st.result = Some(reason.clone());
                    st.ended_ms = Some(now_ms());
                }
            })
            .await;
        it.outcome = Some(if reason.contains("cancel") || reason.contains("fence") {
            Outcome::Cancelled
        } else {
            Outcome::Failed
        });
        it.action_result = Some("not_executed".into());
        it.message = Some(reason);
        return it;
    }
    // attach output and the unique exit waiter
    let src = m.logs.source(&format!("svc:{sid}"));
    let max_line = m.cfg().limits.max_line_bytes as usize;
    if let Some(o) = prepared.child.stdout.take() {
        crate::output::spawn_pipe_reader(src.clone(), o, StreamKind::Stdout, Some(instance_id.clone()), max_line);
    }
    if let Some(e) = prepared.child.stderr.take() {
        crate::output::spawn_pipe_reader(src.clone(), e, StreamKind::Stderr, Some(instance_id.clone()), max_line);
    }
    let began = prepared.attempt_result().await;
    let (etx, erx) = watch::channel(None);
    {
        let mut c = m.lock();
        let rt = c.rt(sid);
        rt.fg = Some(FgRuntime {
            instance_id: instance_id.clone(),
            pid,
            pgid: pid,
            identity: Some(identity.clone()),
            exited: erx.clone(),
        });
        rt.started_at_ms = now_ms();
        if let Some(h) = rt.hang.as_mut().filter(|h| h.status != HangStatus::NotConfigured) {
            h.fail_streak = 0;
            h.success_streak = 0;
            h.generation += 1;
            h.status = HangStatus::Checking;
            // A replacement process does not prove the business hang disappeared.
            // Only successful checks reaching the configured threshold clear it.
        }
    }
    let mut child = prepared.child;
    let m2 = m.clone();
    let sid2 = sid.clone();
    let inst2 = instance_id.clone();
    tokio::spawn(async move {
        use std::os::unix::process::ExitStatusExt;
        let st = child.wait().await;
        let info = ExitInfo {
            code: st.as_ref().ok().and_then(|s| s.code()),
            signal: st.as_ref().ok().and_then(|s| s.signal()),
            at_ms: now_ms(),
        };
        let _ = etx.send(Some(info.clone()));
        crate::app::observe::on_foreground_exit(&m2, &sid2, &inst2, info).await;
    });
    if let AttemptResult::ExecFailed(e) = &began {
        let _ = m.persist(|c| finish_step(c, op_id, &step_id, Some(format!("exec_failed: {e}")))).await;
        return fail(it, format!("exec failed: {e}"));
    }
    // confirm alive and not a zombie after a short settle period
    tokio::time::sleep(Duration::from_millis(250)).await;
    let exited = erx.borrow().clone();
    let observed = match exited {
        Some(x) => {
            it.observed = Some("absent".into());
            Err(format!("process exited during start confirmation (code {:?}, signal {:?})", x.code, x.signal))
        }
        None => match platform::verify(pid, &identity) {
            ProcLookup::Found(p) if !p.zombie => Ok(()),
            ProcLookup::Found(_) => Err("zombie".into()),
            ProcLookup::Absent => Err("process gone".into()),
            ProcLookup::Unknown(e) => Err(e),
        },
    };
    let _ = m
        .persist(|c| finish_step(c, op_id, &step_id, Some(if observed.is_ok() { "running".into() } else { "failed".into() })))
        .await;
    it.action_result = Some("launched".into());
    match observed {
        Ok(()) => {
            {
                let mut c = m.lock();
                c.rt(sid).obs = Observation {
                    liveness: Live::Alive,
                    at_ms: now_ms(),
                    reason: format!("pid {pid} started by dw"),
                    instance_id: Some(instance_id.clone()),
                    pid: Some(pid),
                    source: "foreground".into(),
                };
                m.touch(&mut c);
            }
            it.outcome = Some(Outcome::Success);
            it.observed = Some("alive".into());
            it
        }
        Err(e) => fail(it, e),
    }
}

pub(super) async fn mark_expected_end(m: &M, sid: &str, op_id: &str) {
    let _ = m
        .persist(|c| {
            if let Some(i) = c.state.services.get_mut(sid).and_then(|r| r.instance.as_mut()) {
                i.expected_end = Some(op_id.to_string());
            }
        })
        .await;
}

async fn wait_exit(rx: &mut watch::Receiver<Option<ExitInfo>>, d: Duration) -> bool {
    if rx.borrow().is_some() {
        return true;
    }
    tokio::time::timeout(d, async {
        while rx.changed().await.is_ok() {
            if rx.borrow().is_some() {
                return true;
            }
        }
        rx.borrow().is_some()
    })
    .await
    .unwrap_or(false)
}

pub(super) async fn stop_foreground(m: &M, op_id: &str, s: &ServiceConfig, mut it: TargetResult) -> TargetResult {
    let sid = &s.id;
    let f = s.foreground.as_ref().expect("validated");
    let fg = { m.lock().rt(sid).fg.clone() };
    let Some(fg) = fg.filter(|f| f.exited.borrow().is_none()) else {
        // orphan from a previous run?
        let inst = { m.lock().state.services.get(sid).and_then(|r| r.instance.clone()) };
        return match inst {
            Some(inst) => stop_orphan(m, op_id, sid, inst, f.stop_timeout.dur(), it).await,
            None => {
                it.outcome = Some(Outcome::Success);
                it.action_result = Some("noop".into());
                it.observed = Some("absent".into());
                it.cleanup = Some("not_needed".into());
                it
            }
        };
    };
    mark_expected_end(m, sid, op_id).await;
    // Sample the managed scope *before* signalling: once the leader exits, a child that created
    // its own session is reparented and the OS no longer exposes the ancestry link, so an
    // escape would go unnoticed.
    let escaped_before = crate::platform::escaped_descendants(&[fg.pid], &[fg.pgid], &[fg.pgid]);
    let mut rx = fg.exited.clone();
    let mut action = "signal".to_string();
    if let Some(stop) = &f.stop {
        let g = run_gated_action(
            m,
            op_id,
            Some(sid),
            "stop",
            stop,
            None,
            None,
            stop.timeout_or(f.stop_timeout.0).dur(),
            GateAction::Stop,
        )
        .await;
        if !g.released {
            return fail(it, g.describe());
        }
        action = format!("stop command: {}", g.describe());
    } else {
        let c = m.lock();
        if let Err(e) = permit_ok(&c, op_id, Some(sid), None, GateAction::Stop) {
            return fail(it, e);
        }
        let _ = platform::signal_group(fg.pgid, f.stop_signal);
    }
    let mut exited = wait_exit(&mut rx, f.stop_timeout.dur()).await;
    if !exited {
        it.via_force = true;
        let _ = platform::signal_group(fg.pgid, libc::SIGKILL);
        exited = wait_exit(&mut rx, Duration::from_secs(5)).await;
    }
    // make sure the whole group we created is gone (bounded)
    let mut group_gone = !platform::group_alive(fg.pgid);
    if exited && !group_gone {
        let _ = platform::signal_group(fg.pgid, libc::SIGTERM);
        tokio::time::sleep(Duration::from_millis(300)).await;
        if platform::group_alive(fg.pgid) {
            let _ = platform::signal_group(fg.pgid, libc::SIGKILL);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        group_gone = !platform::group_alive(fg.pgid);
    }
    it.action_result = Some(action);
    // Descendants that moved out of the managed group/session were already recorded before the
    // signal. They are reported, never claimed as cleaned, and never signalled
    // (TECHNICAL-DESIGN §6.3, SCRIPT-PROTOCOL §9).
    let escaped = escaped_before;
    if !escaped.is_empty() {
        it.outcome = Some(Outcome::Failed);
        it.observed = Some("descendants_escaped".into());
        it.cleanup = Some("incomplete".into());
        it.message = Some(format!(
            "the managed process group stopped, but {} descendant(s) left it (pids {:?}); they are not under dw's control — verify and clean them up, then 'dw recovery reverify'",
            escaped.len(),
            escaped
        ));
        let uid = svc_uid(m, sid);
        let why = it.message.clone().unwrap_or_default();
        let _ = m
            .persist(|c| {
                if !c
                    .state
                    .safety_blocks
                    .iter()
                    .any(|b| b.service_uid == uid && b.kind == BlockKind::CleanupIncomplete)
                {
                    let id = c.state.next_id("block");
                    c.state.safety_blocks.push(SafetyBlock {
                        id,
                        service_uid: uid.clone(),
                        kind: BlockKind::CleanupIncomplete,
                        reason: why,
                        created_ms: now_ms(),
                        executor: Some(ExecutorRecord {
                            pid: fg.pid,
                            pgid: Some(fg.pgid),
                            os_identity: fg.identity.clone(),
                            step_id: String::new(),
                            operation_id: Some(op_id.to_string()),
                        }),
                    });
                }
            })
            .await;
        return it;
    }
    if exited && group_gone {
        it.outcome = Some(Outcome::Success);
        it.observed = Some("absent".into());
        it.cleanup = Some("confirmed".into());
        let _ = m
            .persist(|c| {
                if let Some(r) = c.state.services.get_mut(sid)
                    && r.instance.as_ref().map(|i| i.instance_id == fg.instance_id).unwrap_or(false)
                {
                    r.instance = None;
                }
            })
            .await;
    } else {
        it.outcome = Some(Outcome::Failed);
        it.observed = Some(if exited { "members_remaining".into() } else { "alive".into() });
        it.cleanup = Some("incomplete".into());
        it.message = Some("instance did not stop within the stop and kill deadlines".into());
        // Unconfirmed cleanup is a durable SafetyBlock, not just a failed result: it keeps the
        // target occupied so no replacement instance can be started (SCRIPT-PROTOCOL §9).
        let kind = if group_gone {
            BlockKind::ExecutionUnknown
        } else {
            BlockKind::CleanupIncomplete
        };
        let why = if group_gone {
            format!("main process of instance {} did not exit within the stop deadline", fg.instance_id)
        } else {
            format!("process group {} of instance {} still has members after SIGKILL", fg.pgid, fg.instance_id)
        };
        let uid = svc_uid(m, sid);
        let _ = m
            .persist(|c| {
                if !c.state.safety_blocks.iter().any(|b| b.service_uid == uid && b.kind == kind) {
                    let id = c.state.next_id("block");
                    c.state.safety_blocks.push(SafetyBlock {
                        id,
                        service_uid: uid.clone(),
                        kind,
                        reason: why.clone(),
                        created_ms: now_ms(),
                        executor: Some(ExecutorRecord {
                            pid: fg.pid,
                            pgid: Some(fg.pgid),
                            os_identity: fg.identity.clone(),
                            step_id: String::new(),
                            operation_id: Some(op_id.to_string()),
                        }),
                    });
                }
            })
            .await;
    }
    it
}

async fn stop_orphan(m: &M, op_id: &str, sid: &str, inst: InstanceRecord, grace: Duration, mut it: TargetResult) -> TargetResult {
    it.action_result = Some("signal verified orphan".into());
    match platform::verify(inst.pid, &inst.os_identity) {
        ProcLookup::Found(_) => {
            mark_expected_end(m, sid, op_id).await;
            {
                let c = m.lock();
                if let Err(e) = permit_ok(&c, op_id, Some(sid), None, GateAction::Stop) {
                    return fail(it, e);
                }
                let _ = platform::signal_verified(inst.pid, &inst.os_identity, libc::SIGTERM);
            }
            let deadline = tokio::time::Instant::now() + grace;
            while tokio::time::Instant::now() < deadline && matches!(platform::verify(inst.pid, &inst.os_identity), ProcLookup::Found(ref p) if !p.zombie) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if matches!(platform::verify(inst.pid, &inst.os_identity), ProcLookup::Found(ref p) if !p.zombie) {
                it.via_force = true;
                let _ = platform::signal_verified(inst.pid, &inst.os_identity, libc::SIGKILL);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        ProcLookup::Absent => {}
        ProcLookup::Unknown(e) => return fail(it, format!("orphan identity unknown: {e}")),
    }
    let leader_gone = matches!(platform::verify(inst.pid, &inst.os_identity), ProcLookup::Absent);
    if leader_gone {
        if let Some(pg) = inst.pgid {
            // group created by dw for this instance: clean remaining members
            if platform::group_alive(pg) {
                let _ = platform::signal_group(pg, libc::SIGKILL);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            if platform::group_alive(pg) {
                it.cleanup = Some("incomplete".into());
                return fail(it, "orphan members remain in the instance process group");
            }
        }
        let uid = it.uid.clone();
        let _ = m
            .persist(|c| {
                if let Some(r) = c.state.services.get_mut(sid) {
                    r.instance = None;
                }
                c.state
                    .safety_blocks
                    .retain(|b| !(b.service_uid == uid && b.kind == BlockKind::OrphanForeground));
            })
            .await;
        {
            let mut c = m.lock();
            c.rt(sid).obs = Observation {
                liveness: Live::Absent,
                at_ms: now_ms(),
                reason: "orphan stopped".into(),
                ..Default::default()
            };
        }
        it.outcome = Some(Outcome::Success);
        it.observed = Some("absent".into());
        it.cleanup = Some("confirmed".into());
        it
    } else {
        it.observed = Some("alive".into());
        fail(it, "orphan instance still alive (possibly a zombie owned by another parent)")
    }
}
