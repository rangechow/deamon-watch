//! Observation loops (daemon watch, hang checks) and the recovery decision.

use super::ops::{Internal, admit};
use super::svc;
use crate::app::{ExitInfo, HangState, HangStatus, Live, M, Observation};
use crate::config::{CheckKind, Coupling, Management, OnHang};
use crate::protocol::script as sp;
use crate::protocol::script::{ActionResult, ResponseData, ScriptAction, Verdict, WireInstance};
use crate::store::model::*;
use crate::util::{new_id, now_ms};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Called by the unique exit waiter of a foreground instance.
pub async fn on_foreground_exit(m: &M, sid: &str, instance_id: &str, info: ExitInfo) {
    let expected = {
        let mut c = m.lock();
        let rt = c.rt(sid);
        let is_current = rt.fg.as_ref().map(|f| f.instance_id == instance_id).unwrap_or(false);
        if is_current {
            rt.obs = Observation {
                liveness: Live::Absent,
                at_ms: now_ms(),
                reason: format!("exited (code {:?}, signal {:?})", info.code, info.signal),
                instance_id: Some(instance_id.into()),
                pid: None,
                source: "foreground".into(),
            };
            rt.last_exit = Some(info.clone());
            rt.fg = None;
        }
        m.touch(&mut c);
        c.state
            .services
            .get(sid)
            .and_then(|r| r.instance.as_ref())
            .filter(|i| i.instance_id == instance_id)
            .and_then(|i| i.expected_end.clone())
    };
    m.logs.source(&format!("svc:{sid}")).push(
        crate::output::StreamKind::Event,
        Some(instance_id),
        &format!(
            "[dw] process exited code={:?} signal={:?}{}",
            info.code,
            info.signal,
            if expected.is_some() { " (expected)" } else { "" }
        ),
        false,
    );
    if expected.is_none() {
        m.event(
            "exit",
            &format!("{sid}: unexpected exit of {instance_id} (code {:?}, signal {:?})", info.code, info.signal),
        );
        // Wait until the whole process group we created is gone before clearing.
        let pg = { m.lock().state.services.get(sid).and_then(|r| r.instance.as_ref()).and_then(|i| i.pgid) };
        if let Some(pg) = pg {
            for _ in 0..20 {
                if !crate::platform::group_alive(pg) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if crate::platform::group_alive(pg) {
                // leftover members: the old instance boundary is retained
                let uid = svc::uid_of(m, sid);
                let _ = m
                    .persist(|c| {
                        let id = c.state.next_id("block");
                        c.state.safety_blocks.push(SafetyBlock {
                            id,
                            service_uid: uid.clone(),
                            kind: BlockKind::CleanupIncomplete,
                            reason: "main process exited but process-group members remain".into(),
                            created_ms: now_ms(),
                            executor: Some(ExecutorRecord {
                                pid: 0,
                                pgid: Some(pg),
                                os_identity: None,
                                step_id: String::new(),
                                operation_id: None,
                            }),
                        });
                    })
                    .await;
                return;
            }
        }
        let _ = m
            .persist(|c| {
                if let Some(r) = c.state.services.get_mut(sid)
                    && r.instance.as_ref().map(|i| i.instance_id == instance_id).unwrap_or(false)
                {
                    r.instance = None;
                }
            })
            .await;
        reconsider(m, sid).await;
    }
}

/// Periodic daemon watcher and hang-check scheduler for one service (runs for the whole run).
pub fn spawn_watchers(m: &M) {
    super::resources::spawn_sampler(m);
    let cfg = m.cfg();
    // Stable-window reset ticker: independent of the daemon watch interval and of hang
    // checks, so a service with neither still gets its window honoured, and a manager that
    // has just adopted a long-running instance satisfies it on the first tick.
    {
        let m2 = m.clone();
        let sids: Vec<String> = cfg
            .services
            .iter()
            .filter(|(_, s)| s.recovery.stable_reset.is_some())
            .map(|(sid, _)| sid.clone())
            .collect();
        if !sids.is_empty() {
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                        _ = m2.shutdown.cancelled() => return,
                    }
                    for sid in &sids {
                        maybe_reset_stable_window(&m2, sid).await;
                    }
                }
            });
        }
    }
    // Independent check capacity: a slow script must not consume control resources. The
    // ledger is the accounting side (reported through the API), the semaphore the gate.
    let permits = Arc::new(tokio::sync::Semaphore::new(cfg.limits.check_concurrency.max(1) as usize));
    for (sid, s) in &cfg.services {
        for l in &s.logs {
            let src = m.logs.source(&format!("svc:{sid}:{}", l.id));
            let cancel = m.shutdown.child_token();
            crate::output::spawn_file_tailer(src, l.path.clone(), cfg.limits.max_line_bytes as usize, Duration::from_millis(500), cancel);
        }
    }
    for (sid, s) in &cfg.services {
        if let Some(d) = &s.daemon {
            let (m2, sid2, d2) = (m.clone(), sid.clone(), d.clone());
            tokio::spawn(async move {
                let mut first = true;
                loop {
                    if !first {
                        tokio::select! {
                            _ = tokio::time::sleep(d2.watch_interval.dur()) => {}
                            _ = m2.shutdown.cancelled() => return,
                        }
                    }
                    first = false;
                    let included = m2.lock().state.services.get(&sid2).map(|r| r.included).unwrap_or(false);
                    if !included {
                        // observe-only services still get observed when included; otherwise skip
                        continue;
                    }
                    // do not interfere while an operation owns the target
                    let busy = { m2.lock().rt.get(&sid2).and_then(|r| r.claim.clone()).is_some() };
                    if busy {
                        continue;
                    }
                    let ins = svc::inspect_daemon(&m2, &sid2, &d2, None).await;
                    let prev = { m2.lock().rt.get(&sid2).map(|r| r.obs.liveness).unwrap_or(Live::NotObserved) };
                    svc::record_inspection(&m2, &sid2, &ins, None).await;
                    if prev != ins.live {
                        m2.event("observe", &format!("{sid2}: {} -> {} ({})", prev.as_str(), ins.live.as_str(), ins.reason));
                    }
                    if matches!(ins.live, Live::Absent | Live::Zombie) {
                        reconsider(&m2, &sid2).await;
                    }
                }
            });
        }
        if let Some(h) = &s.hang_check {
            let (m2, sid2, h2) = (m.clone(), sid.clone(), h.clone());
            let tokens = permits.clone();
            {
                let mut c = m.lock();
                c.rt(sid).hang = Some(HangState::new(true));
            }
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(h2.interval.dur()) => {}
                        _ = m2.shutdown.cancelled() => return,
                    }
                    let inst = {
                        let c = m2.lock();
                        let alive = c.rt.get(&sid2).map(|r| r.obs.liveness == Live::Alive).unwrap_or(false);
                        c.state.services.get(&sid2).filter(|r| r.included && alive).and_then(|r| r.instance.clone())
                    };
                    let Some(inst) = inst else {
                        let mut c = m2.lock();
                        if let Some(h) = c.rt(&sid2).hang.as_mut() {
                            h.status = HangStatus::Unknown;
                            h.last_reason = "no live instance".into();
                        }
                        continue;
                    };
                    // A72: a target owned by an in-flight operation must not be judged.
                    // Skipping changes no business verdict: the result is unknown, both
                    // streaks keep their values and `confirmed_hung` is left untouched, so a
                    // manual stop/restart window cannot produce a business conclusion about an
                    // instance that is on its way out.
                    let busy = { m2.lock().rt.get(&sid2).and_then(|r| r.claim.clone()).is_some() };
                    if busy {
                        let mut c = m2.lock();
                        if let Some(hs) = c.rt(&sid2).hang.as_mut() {
                            hs.status = HangStatus::Unknown;
                            hs.last_reason = "target is busy with an operation".into();
                            hs.last_at_ms = now_ms();
                        }
                        continue;
                    }
                    let genr = { m2.lock().rt(&sid2).hang.as_ref().map(|h| h.generation).unwrap_or(0) };
                    // Wait for a check slot; if none frees up quickly the round becomes
                    // "delayed" and produces an unknown observation, never a business verdict.
                    let Ok(_permit) = tokens.try_acquire() else {
                        m2.budget.record_drop(super::budget::Class::Check, 1);
                        let mut c = m2.lock();
                        if let Some(hs) = c.rt(&sid2).hang.as_mut() {
                            hs.status = HangStatus::Unknown;
                            hs.fail_streak = 0;
                            hs.success_streak = 0;
                            hs.last_reason = "check capacity exhausted; observation delayed".into();
                            hs.last_at_ms = now_ms();
                        }
                        continue;
                    };
                    let verdict = run_check(&m2, &sid2, &h2.kind, &inst, h2.timeout.dur()).await;
                    let verdict = if matches!(crate::platform::verify(inst.pid, &inst.os_identity), crate::platform::ProcLookup::Found(p) if !p.zombie && p.uid == inst.uid)
                    {
                        verdict
                    } else {
                        (Verdict::Unknown, "check instance disappeared or changed while the check ran".into())
                    };
                    apply_verdict(&m2, &sid2, &inst, genr, verdict, &h2).await;
                }
            });
        }
    }
}

async fn run_check(m: &M, sid: &str, kind: &CheckKind, inst: &InstanceRecord, timeout: Duration) -> (Verdict, String) {
    match kind {
        CheckKind::Exec { command } => {
            // Bind the entire check window to the captured OS instance, including v2
            // scripts which only return its PID.
            match crate::platform::verify(inst.pid, &inst.os_identity) {
                crate::platform::ProcLookup::Found(p) if !p.zombie && p.uid == inst.uid => {}
                _ => return (Verdict::Unknown, "check instance is no longer verifiable".into()),
            }
            let req = {
                let c = m.lock();
                sp::Request {
                    protocol: command.response.protocol().into(),
                    invocation_id: new_id("inv"),
                    project_id: m.ident.project_id.clone(),
                    service_id: sid.into(),
                    service_uid: c.state.services.get(sid).map(|r| r.uid.clone()).unwrap_or_default(),
                    manager_run_id: m.ident.manager_run_id.clone(),
                    operation_id: None,
                    step_id: None,
                    action: ScriptAction::Check,
                    config_revision: c.candidate.config_revision.clone(),
                    intent_revision: c.state.services.get(sid).map(|r| r.intent_revision.to_string()).unwrap_or_default(),
                    deadline_at: crate::util::ms_to_rfc3339(now_ms() + timeout.as_millis() as i64),
                    timeout_ms: timeout.as_millis() as u64,
                    expected_state: "same_instance".into(),
                    expected_instance: Some(WireInstance::from_record(inst)),
                    params: Default::default(),
                }
            };
            let p = match svc::write_request_file(m, &req) {
                Ok(p) => p,
                Err(e) => return (Verdict::Unknown, format!("request file: {e}")),
            };
            let mut extra = BTreeMap::new();
            extra.insert("DW_PROTOCOL".to_string(), req.protocol.clone());
            extra.insert("DW_REQUEST_FILE".to_string(), p.display().to_string());
            let src = m.logs.source(&format!("svc:{sid}:actions"));
            let res = crate::exec::run_readonly(
                command,
                &extra,
                timeout,
                Box::new(move |l, e| {
                    src.push(
                        if e {
                            crate::output::StreamKind::Stderr
                        } else {
                            crate::output::StreamKind::Stdout
                        },
                        None,
                        &format!("[check] {l}"),
                        false,
                    );
                }),
            )
            .await;
            let _ = std::fs::remove_file(p);
            if !res.success(&command.success_exit_codes) {
                return (Verdict::Unknown, format!("check executor: {}", res.describe()));
            }
            match svc::parse_script_response(&res.stdout, &req, command.response) {
                Ok(r) => match (r.action_result, r.data) {
                    (ActionResult::Success, ResponseData::Check(d)) => {
                        if d.instance_id != inst.instance_id || d.os_identity != inst.os_identity {
                            (Verdict::Unknown, "check result refers to a different instance".into())
                        } else {
                            (d.verdict, format!("{}: {}", d.reason_code, d.reason))
                        }
                    }
                    (ar, _) => (Verdict::Unknown, format!("check {:?}", ar)),
                },
                Err(e) => (Verdict::Unknown, format!("protocol_error: {e}")),
            }
        }
        CheckKind::Http {
            url,
            expect_status,
            body_contains,
        } => http_check(url, expect_status, body_contains.as_deref(), timeout).await,
    }
}

/// A recovery's final confirmation belongs to that operation, so periodic checks
/// remain paused while it runs. A replacement PID alone is never recovery success.
pub async fn confirm_hang_recovery(m: &M, op_id: &str, targets: &[String]) {
    for sid in targets {
        let cfg = m.cfg();
        let Some(service) = cfg.services.get(sid) else { continue };
        let Some(check) = service.hang_check.as_ref() else { continue };
        let successful_start = m
            .lock()
            .state
            .op(op_id)
            .and_then(|o| o.items.iter().find(|i| i.service_id == *sid))
            .is_some_and(|i| i.outcome == Some(Outcome::Success));
        if !successful_start {
            continue;
        }
        let deadline = {
            let mut c = m.lock();
            let Some(op) = c.state.op_mut(op_id) else { return };
            op.phase = Phase::Confirming;
            if let Some(item) = op.item_mut(sid) {
                item.phase = Some(Phase::Confirming);
            }
            op.deadline_ms.min(now_ms() + service.recovery.confirm_timeout.0 as i64)
        };
        let token = m.op_token(op_id);
        let failure = loop {
            if token.is_cancelled() || m.lock().state.op(op_id).is_none_or(|o| o.cancel_requested) {
                break Some((Outcome::Cancelled, "cancelled during business-hang confirmation".to_string()));
            }
            let left = deadline - now_ms();
            if left <= 0 {
                break Some((
                    Outcome::TimedOut,
                    "replacement is running but business hang was not confirmed cleared before the deadline".to_string(),
                ));
            }
            let instance = m.lock().state.services.get(sid).and_then(|r| r.instance.clone());
            let Some(inst) = instance else {
                break Some((Outcome::Failed, "replacement exited before business-hang confirmation".to_string()));
            };
            let timeout = check.timeout.dur().min(Duration::from_millis(left as u64));
            let mut verdict = tokio::select! {
                _ = token.cancelled() => break Some((Outcome::Cancelled, "cancelled during business-hang confirmation".to_string())),
                v = run_check(m, sid, &check.kind, &inst, timeout) => v,
            };
            if !matches!(crate::platform::verify(inst.pid, &inst.os_identity), crate::platform::ProcLookup::Found(p) if !p.zombie && p.uid == inst.uid) {
                verdict = (Verdict::Unknown, "instance disappeared or changed during recovery confirmation".into());
            }
            let healthy = {
                let mut c = m.lock();
                let same = c
                    .state
                    .services
                    .get(sid)
                    .and_then(|r| r.instance.as_ref())
                    .is_some_and(|i| i.instance_id == inst.instance_id);
                let healthy = if same {
                    let hs = c.rt(sid).hang.get_or_insert_with(|| HangState::new(true));
                    hs.last_at_ms = now_ms();
                    hs.last_reason = verdict.1;
                    fold_verdict(hs, verdict.0, check.failure_threshold, check.success_threshold);
                    hs.confirmed_hung == Some(false) && hs.status == HangStatus::Pass
                } else {
                    false
                };
                m.touch(&mut c);
                healthy
            };
            if healthy {
                break None;
            }
            let wait = check.interval.dur().min(Duration::from_millis((deadline - now_ms()).max(0) as u64));
            tokio::select! {
                _ = token.cancelled() => {},
                _ = tokio::time::sleep(wait) => {},
            }
        };
        if let Some((outcome, reason)) = failure {
            let _ = m
                .persist(|c| {
                    if let Some(item) = c.state.op_mut(op_id).and_then(|o| o.item_mut(sid)) {
                        item.outcome = Some(outcome);
                        item.message = Some(reason.clone());
                    }
                })
                .await;
        }
    }
}

async fn http_check(url: &str, expect: &[u16], contains: Option<&str>, timeout: Duration) -> (Verdict, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rest = url.trim_start_matches("http://");
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let fut = async {
        let mut s = tokio::net::TcpStream::connect(hostport).await.map_err(|e| format!("connect: {e}"))?;
        let host = hostport.split(':').next().unwrap_or(hostport);
        s.write_all(format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: dw-check\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = s.read(&mut chunk).await.map_err(|e| e.to_string())?;
            if n == 0 || buf.len() > 64 * 1024 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok::<Vec<u8>, String>(buf)
    };
    match tokio::time::timeout(timeout, fut).await {
        Err(_) => (Verdict::Unknown, "http check timed out".into()),
        Ok(Err(e)) => (Verdict::Unknown, format!("http: {e}")),
        Ok(Ok(buf)) => {
            let text = String::from_utf8_lossy(&buf);
            let status: u16 = text.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            if status == 0 {
                return (Verdict::Unknown, "invalid http response".into());
            }
            let body_ok = contains
                .map(|c| text.split("\r\n\r\n").nth(1).map(|b| b.contains(c)).unwrap_or(false))
                .unwrap_or(true);
            if expect.contains(&status) && body_ok {
                (Verdict::Pass, format!("http {status}"))
            } else {
                (Verdict::Fail, format!("http {status}{}", if body_ok { "" } else { ", body condition not met" }))
            }
        }
    }
}

async fn apply_verdict(m: &M, sid: &str, inst: &InstanceRecord, genr: u64, v: (Verdict, String), h: &crate::config::HangCheck) {
    let trigger = {
        let mut c = m.lock();
        let cur_inst = c.state.services.get(sid).and_then(|r| r.instance.as_ref()).map(|i| i.instance_id.clone());
        let started = c.rt(sid).started_at_ms;
        let rt = c.rt(sid);
        let Some(hs) = rt.hang.as_mut() else { return };
        if hs.generation != genr || cur_inst.as_deref() != Some(inst.instance_id.as_str()) {
            return; // stale result: different instance or check generation
        }
        hs.last_at_ms = now_ms();
        hs.last_reason = v.1.clone();
        fold_verdict(hs, v.0, h.failure_threshold, h.success_threshold);
        let in_grace = now_ms() - started < h.startup_grace.0 as i64;
        let t = hs.confirmed_hung == Some(true) && !in_grace;
        m.touch(&mut c);
        t
    };
    if trigger {
        let on_hang = m.cfg().services.get(sid).map(|s| s.recovery.on_hang).unwrap_or(OnHang::Observe);
        if on_hang == OnHang::Restart {
            m.event("hang", &format!("{sid}: business hang confirmed; considering restart"));
            consider_recovery(m, sid, true).await;
        }
    }
}

/// Pure threshold reduction for one check result (see 01-COORDINATION §8): a fail counts
/// up `failure_streak` and clears successes, a pass the other way round, and `unknown`
/// breaks both streaks without changing the last confirmed assessment.
pub fn fold_verdict(hs: &mut HangState, v: Verdict, failure_threshold: u32, success_threshold: u32) {
    match v {
        Verdict::Fail => {
            hs.fail_streak += 1;
            hs.success_streak = 0;
            hs.status = HangStatus::Fail;
            if hs.fail_streak >= failure_threshold {
                hs.confirmed_hung = Some(true);
            }
        }
        Verdict::Pass => {
            hs.success_streak += 1;
            hs.fail_streak = 0;
            hs.status = HangStatus::Pass;
            if hs.success_streak >= success_threshold {
                hs.confirmed_hung = Some(false);
            }
        }
        Verdict::Unknown => {
            hs.fail_streak = 0;
            hs.success_streak = 0;
            hs.status = HangStatus::Unknown;
        }
    }
}

/// Stable-window reset (PRD F04, TECHNICAL-DESIGN §6.4 and §9.2).
///
/// Decided on the observation side: when the current instance has been alive for at least
/// `recovery.stable_reset` (measured from the *real* process start, not from when this
/// manager noticed it), the used-attempt count and the next-allowed instant are cleared and
/// the epoch advances. Both reset sources share that epoch and differ only in the recorded
/// source, so queries can tell them apart.
///
/// Deliberately narrow: only the budget moves. Suppressions, a user stop intent, reserved
/// attempts and planned-start eligibility are untouched, and a reset is only recorded when
/// there is actually something to clear (otherwise every observation tick would advance the
/// epoch).
async fn maybe_reset_stable_window(m: &M, sid: &str) {
    let now = now_ms();
    let decision = {
        let cfg = m.cfg();
        let Some(s) = cfg.services.get(sid) else { return };
        let Some(window) = s.recovery.stable_reset else { return };
        let c = m.lock();
        let Some(r) = c.state.services.get(sid).filter(|r| r.included) else { return };
        let Some(inst) = r.instance.as_ref() else { return };
        if c.rt.get(sid).map(|rt| rt.obs.liveness) != Some(Live::Alive) {
            return;
        }
        if !r.budget.has_pending_state(now) {
            return;
        }
        let up = crate::platform::process_uptime_ms(inst.pid, &inst.os_identity);
        let Some(up) = up else { return };
        if up < window.0 {
            return;
        }
        Some((up, r.budget.used, r.budget.next_allowed_ms))
    };
    let Some((uptime, used, next)) = decision else { return };
    let applied = m
        .persist(move |c| {
            let Some(r) = c.state.services.get_mut(sid) else { return false };
            // Re-check under the committed candidate: a recovery that consumed an attempt
            // between the observation and this commit must not lose that attempt.
            if r.budget.used != used || r.budget.next_allowed_ms != next {
                return false;
            }
            r.budget.epoch += 1;
            r.budget.used = 0;
            r.budget.next_allowed_ms = 0;
            r.budget.last_reset_source = Some(ResetSource::StableWindow);
            r.budget.last_reset_ms = Some(now_ms());
            true
        })
        .await;
    if applied == Ok(true) {
        m.event(
            "recovery",
            &format!(
                "{sid}: stable window reached (alive {}s >= {}s); budget reset from stable window",
                uptime / 1000,
                m.cfg().services.get(sid).and_then(|s| s.recovery.stable_reset).map(|w| w.0 / 1000).unwrap_or(0)
            ),
        );
    }
}

/// Recompute recovery for every service (after operations / control changes).
pub async fn reconsider_all(m: &M) {
    let sids: Vec<String> = m.lock().state.services.keys().cloned().collect();
    for s in sids {
        reconsider(m, &s).await;
    }
}

pub async fn reconsider(m: &M, sid: &str) {
    consider_recovery(m, sid, false).await;
}

/// The recovery decision: every condition must hold, otherwise record why.
pub async fn consider_recovery(m: &M, sid: &str, hang: bool) {
    let cfg = m.cfg();
    let Some(s) = cfg.services.get(sid) else { return };
    let decision: Result<Source, Vec<String>> = {
        let c = m.lock();
        let mut why = vec![];
        let Some(r) = c.state.services.get(sid).filter(|r| r.included) else { return };
        let rt = c.rt.get(sid).cloned().unwrap_or_default();
        let live = rt.obs.liveness;
        let needs = hang || matches!(live, Live::Absent | Live::Zombie);
        if !needs {
            drop(c);
            let mut c = m.lock();
            if !c.rt(sid).recovery_blockers.is_empty() {
                c.rt(sid).recovery_blockers.clear();
                m.touch(&mut c);
            }
            return;
        }
        if c.exiting.is_some() {
            why.push("manager exiting".into());
        }
        if c.bootstrapping {
            why.push("initial startup admission pending".into());
        }
        if c.restricted.is_some() {
            why.push("manager restricted".into());
        }
        if s.management != Management::Managed {
            why.push("observe-only".into());
        }
        if !s.enabled {
            why.push("disabled".into());
        }
        if r.desired != Desired::Running {
            why.push("user requested stop".into());
        }
        if let Some(cl) = &rt.claim
            && c.claim_active(cl)
        {
            why.push(format!("operation {cl} in progress"));
        }
        if rt.fg.is_some() && !hang {
            why.push("instance running".into());
        }
        for x in c.state.suppressions.iter().filter(|x| x.targets.contains(&r.uid)) {
            why.push(format!("suppressed by {} ({:?})", x.id, x.kind));
        }
        for b in c.state.safety_blocks.iter().filter(|b| b.service_uid == r.uid) {
            why.push(format!("safety block {} ({:?})", b.id, b.kind));
        }
        for (d, coupling) in &s.depends_on {
            // A77: `after` is only a phase boundary inside one operation, so a predecessor that
            // is down must not keep this service from being recovered on its own.
            if *coupling == Coupling::After {
                continue;
            }
            let dl = c.rt.get(d).map(|r| r.obs.liveness).unwrap_or(Live::NotObserved);
            if dl != Live::Alive {
                why.push(format!("waiting for dependency '{d}' ({})", dl.as_str()));
            }
        }
        let planned = r.planned.as_ref().map(|t| t.state == TicketState::Available).unwrap_or(false) && !hang;
        if !s.recovery.enabled {
            why.push("recovery disabled".into());
        }
        if !planned {
            if r.budget.exhausted() {
                why.push(format!(
                    "recovery budget exhausted ({}/{}; reserved {})",
                    r.budget.used,
                    r.budget.limit,
                    r.budget.reserved.len()
                ));
            }
            if r.budget.next_allowed_ms > now_ms() {
                why.push(format!("retry interval until {}", crate::util::ms_to_rfc3339(r.budget.next_allowed_ms)));
            }
        } else if r.budget.exhausted() {
            why.push("recovery budget exhausted".into());
        }
        if why.is_empty() {
            Ok(if planned { Source::PlannedStart } else { Source::Recovery })
        } else {
            Err(why)
        }
    };
    match decision {
        Err(why) => {
            let (wait, only_interval) = {
                let mut c = m.lock();
                if c.rt(sid).recovery_blockers != why {
                    c.rt(sid).recovery_blockers = why;
                    m.touch(&mut c);
                }
                // schedule a retry check when only the interval blocks
                let wait = c.state.services.get(sid).map(|r| r.budget.next_allowed_ms - now_ms()).unwrap_or(0);
                let only = c.rt(sid).recovery_blockers.len() == 1 && c.rt(sid).recovery_blockers[0].starts_with("retry interval");
                (wait, only)
            };
            if only_interval && wait > 0 {
                schedule_retry(m.clone(), sid.to_string(), wait as u64 + 20);
            }
        }
        Ok(source) => {
            {
                let mut c = m.lock();
                c.rt(sid).recovery_blockers.clear();
            }
            let action = if hang || m.lock().rt(sid).obs.liveness == Live::Zombie {
                Action::Restart
            } else {
                Action::Start
            };
            let int = Internal {
                action,
                source,
                targets: vec![sid.to_string()],
                attempt: true,
                params: BTreeMap::new(),
                extra: serde_json::json!({"trigger": if hang {"hang"} else {"absent"}}),
            };
            match admit(m, int, None, None, Some(s.recovery.confirm_timeout.0 + 120_000)).await {
                super::ops::Admission::Accepted { operation_id } => m.event("recovery", &format!("{sid}: {:?} operation {operation_id} accepted", source)),
                other => m.event("recovery", &format!("{sid}: recovery not admitted: {other:?}")),
            }
        }
    }
}

fn schedule_retry(m: M, sid: String, ms: u64) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        let f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(async move { consider_recovery(&m, &sid, false).await });
        f.await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hs() -> HangState {
        HangState::new(true)
    }

    #[test]
    fn thresholds_and_streaks() {
        let mut h = hs();
        // failure needs the configured number of consecutive fails
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        assert_eq!(h.confirmed_hung, None);
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        assert_eq!(h.confirmed_hung, None);
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        assert_eq!(h.confirmed_hung, Some(true));
        assert_eq!(h.status, HangStatus::Fail);
        // recovery needs the success threshold: one pass is not enough
        fold_verdict(&mut h, Verdict::Pass, 3, 2);
        assert_eq!(h.confirmed_hung, Some(true), "not yet confirmed healthy");
        assert_eq!(h.success_streak, 1);
        fold_verdict(&mut h, Verdict::Pass, 3, 2);
        assert_eq!(h.confirmed_hung, Some(false));
    }

    #[test]
    fn unknown_breaks_both_streaks() {
        let mut h = hs();
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        fold_verdict(&mut h, Verdict::Unknown, 3, 2);
        assert_eq!((h.fail_streak, h.success_streak), (0, 0));
        assert_eq!(h.status, HangStatus::Unknown);
        assert_eq!(h.confirmed_hung, None, "unknown must not confirm anything");
        // the streak restarts from zero
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        assert_eq!(h.confirmed_hung, None);
        // a pass after fails clears the fail streak
        fold_verdict(&mut h, Verdict::Fail, 3, 2);
        fold_verdict(&mut h, Verdict::Pass, 3, 2);
        assert_eq!(h.fail_streak, 0);
    }

    #[test]
    fn success_threshold_resets_the_hung_verdict() {
        let mut h = hs();
        for _ in 0..3 {
            fold_verdict(&mut h, Verdict::Fail, 3, 3);
        }
        assert_eq!(h.confirmed_hung, Some(true));
        for i in 1..=3 {
            fold_verdict(&mut h, Verdict::Pass, 3, 3);
            if i < 3 {
                assert_eq!(h.confirmed_hung, Some(true));
            }
        }
        assert_eq!(h.confirmed_hung, Some(false));
    }
}
