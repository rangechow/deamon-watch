//! Business hang checks, instance-bound verdicts, and recovery confirmation.

use super::recovery::consider_recovery;
use crate::app::{HangState, HangStatus, M, svc};
use crate::config::{CheckKind, OnHang};
use crate::protocol::script as sp;
use crate::protocol::script::{ActionResult, ResponseData, ScriptAction, Verdict, WireInstance};
use crate::store::model::*;
use crate::util::{new_id, now_ms};
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) async fn run_check(m: &M, sid: &str, kind: &CheckKind, inst: &InstanceRecord, timeout: Duration) -> (Verdict, String) {
    run_check_cancellable(m, sid, kind, inst, timeout, tokio_util::sync::CancellationToken::new()).await
}

async fn run_check_cancellable(
    m: &M,
    sid: &str,
    kind: &CheckKind,
    inst: &InstanceRecord,
    timeout: Duration,
    cancel: tokio_util::sync::CancellationToken,
) -> (Verdict, String) {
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
            let res = crate::exec::run_readonly_cancellable(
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
                cancel,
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
        } => tokio::select! {
            _ = cancel.cancelled() => (Verdict::Unknown, "check cancelled".into()),
            v = http_check(url, expect_status, body_contains.as_deref(), timeout) => v,
        },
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
            let mut verdict = run_check_cancellable(m, sid, &check.kind, &inst, timeout, token.clone()).await;
            if token.is_cancelled() {
                break Some((Outcome::Cancelled, "cancelled during business-hang confirmation".to_string()));
            }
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
                    fold_instance_verdict(hs, &inst.instance_id, verdict.0, check.failure_threshold, check.success_threshold);
                    hs.confirmed_instance_id.as_deref() == Some(inst.instance_id.as_str()) && hs.confirmed_hung == Some(false) && hs.status == HangStatus::Pass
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

pub(super) async fn apply_verdict(m: &M, sid: &str, inst: &InstanceRecord, genr: u64, v: (Verdict, String), h: &crate::config::HangCheck) {
    let trigger = {
        let mut c = m.lock();
        if c.reloading {
            return;
        }
        let same_instance = c.state.services.get(sid).and_then(|r| r.instance.as_ref()).is_some_and(|current| {
            current.generation == inst.generation
                && current.instance_id == inst.instance_id
                && current.pid == inst.pid
                && current.os_identity == inst.os_identity
        });
        let started = c.rt(sid).started_at_ms;
        let rt = c.rt(sid);
        let Some(hs) = rt.hang.as_mut() else { return };
        if hs.generation != genr || !same_instance {
            return; // stale result: different instance or check generation
        }
        hs.last_at_ms = now_ms();
        hs.last_reason = v.1.clone();
        fold_instance_verdict(hs, &inst.instance_id, v.0, h.failure_threshold, h.success_threshold);
        let in_grace = now_ms() - started < h.startup_grace.0 as i64;
        let t = !in_grace && super::hang::failed_streak(hs, &inst.instance_id, h.failure_threshold);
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

/// Only a threshold-reaching result can transfer the confirmed assessment to an
/// instance. Replacement resets the streaks, while retaining the old assessment for
/// diagnostics until the replacement has supplied enough evidence of its own.
fn fold_instance_verdict(hs: &mut HangState, instance_id: &str, v: Verdict, failure_threshold: u32, success_threshold: u32) {
    fold_verdict(hs, v, failure_threshold, success_threshold);
    let confirmed = match v {
        Verdict::Fail => hs.fail_streak >= failure_threshold,
        Verdict::Pass => hs.success_streak >= success_threshold,
        Verdict::Unknown => false,
    };
    if confirmed {
        hs.confirmed_instance_id = Some(instance_id.into());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn hs() -> HangState {
        HangState::new(true)
    }

    #[test]
    fn historical_hang_cannot_authorize_a_restart_without_a_current_failed_streak() {
        let mut h = hs();
        for (verdict, authorized) in [
            (Verdict::Fail, false),
            (Verdict::Fail, true),
            (Verdict::Pass, false),
            (Verdict::Unknown, false),
            (Verdict::Fail, false),
            (Verdict::Fail, true),
        ] {
            fold_instance_verdict(&mut h, "a", verdict, 2, 2);
            assert_eq!(super::super::hang::failed_streak(&h, "a", 2), authorized);
            assert!(!super::super::hang::failed_streak(&h, "b", 2));
        }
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

    #[test]
    fn replacement_must_reach_its_own_threshold_before_inheriting_a_confirmation() {
        let mut h = hs();
        for _ in 0..3 {
            fold_instance_verdict(&mut h, "old", Verdict::Fail, 3, 2);
        }
        assert_eq!(h.confirmed_hung, Some(true));
        assert_eq!(h.confirmed_instance_id.as_deref(), Some("old"));
        // Replacement resets streaks, retaining the old assessment until the new
        // process supplies a confirmed result of its own.
        h.fail_streak = 0;
        h.success_streak = 0;
        h.status = HangStatus::Checking;
        for _ in 0..2 {
            fold_instance_verdict(&mut h, "new", Verdict::Fail, 3, 2);
            assert_eq!(h.confirmed_instance_id.as_deref(), Some("old"));
        }
        fold_instance_verdict(&mut h, "new", Verdict::Fail, 3, 2);
        assert_eq!(h.confirmed_instance_id.as_deref(), Some("new"));
        fold_instance_verdict(&mut h, "new", Verdict::Pass, 3, 2);
        assert_eq!(h.confirmed_hung, Some(true), "partial recovery retains this instance's confirmed hang");
        assert_eq!(h.confirmed_instance_id.as_deref(), Some("new"));
        fold_instance_verdict(&mut h, "new", Verdict::Pass, 3, 2);
        assert_eq!(h.confirmed_hung, Some(false));
        assert_eq!(h.confirmed_instance_id.as_deref(), Some("new"));
        assert!(serde_json::to_value(&h).unwrap().get("confirmed_instance_id").is_none());
    }

    #[test]
    fn replacement_partial_pass_does_not_transfer_the_old_hang() {
        let mut h = hs();
        fold_instance_verdict(&mut h, "old", Verdict::Fail, 1, 3);
        h.fail_streak = 0;
        h.success_streak = 0;
        for _ in 0..2 {
            fold_instance_verdict(&mut h, "new", Verdict::Pass, 1, 3);
            assert_eq!(h.confirmed_hung, Some(true));
            assert_eq!(h.confirmed_instance_id.as_deref(), Some("old"));
        }
        fold_instance_verdict(&mut h, "new", Verdict::Pass, 1, 3);
        assert_eq!(h.confirmed_hung, Some(false));
        assert_eq!(h.confirmed_instance_id.as_deref(), Some("new"));
    }
}
