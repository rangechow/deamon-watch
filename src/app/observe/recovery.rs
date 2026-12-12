//! Automatic recovery eligibility, retries, and stable-window budget resets.

use crate::app::ops::{Admission, Internal, admit};
use crate::app::{Live, M};
use crate::config::{Coupling, Management};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeMap;
use std::time::Duration;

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
pub(super) async fn maybe_reset_stable_window(m: &M, sid: &str) {
    let now = now_ms();
    let decision = {
        let c = m.lock();
        if c.reloading || crate::app::ops::blocking_drain(&c, &[sid.into()]).is_some() {
            return;
        }
        let Some(s) = c.cfg.services.get(sid) else { return };
        let Some(window) = s.recovery.stable_reset else { return };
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
            if c.reloading || crate::app::ops::blocking_drain(c, &[sid.into()]).is_some() {
                return false;
            }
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
    let cfg;
    let config_revision;
    let hang_evidence;
    let decision: Result<Source, Vec<String>> = {
        let c = m.lock();
        cfg = c.cfg.clone();
        config_revision = c.candidate.config_revision.clone();
        hang_evidence = if hang {
            let Some(proof) = super::hang::evidence(&c, sid) else { return };
            Some(proof)
        } else {
            None
        };
        let Some(s) = cfg.services.get(sid) else { return };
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
        if c.reloading {
            why.push("configuration reload in progress".into());
        }
        if let Some(owner) = crate::app::ops::blocking_drain(&c, &[sid.into()]) {
            why.push(format!("budget reset {owner} draining"));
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
        let resume = !hang
            && r.resume
                .as_ref()
                .is_some_and(|ticket| ticket.intent_revision == r.intent_revision && ticket.instance_generation == r.instance_generation);
        let planned = r.planned.as_ref().map(|t| t.state == TicketState::Available).unwrap_or(false) && !hang;
        if !s.recovery.enabled {
            why.push("recovery disabled".into());
        }
        if resume {
            if !r.budget.reserved.is_empty() {
                why.push("recovery attempt still reserved".into());
            }
        } else if !planned {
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
            Ok(if resume {
                Source::Resume
            } else if planned {
                Source::PlannedStart
            } else {
                Source::Recovery
            })
        } else {
            Err(why)
        }
    };
    let Some(s) = cfg.services.get(sid) else { return };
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
            let resume_stop = if source == Source::Resume {
                m.lock()
                    .state
                    .services
                    .get(sid)
                    .and_then(|r| r.resume.as_ref())
                    .map(|t| t.stop_operation_id.clone())
            } else {
                None
            };
            let mut extra = serde_json::json!({"trigger": if hang {"hang"} else {"absent"}, "recovery_config_revision": config_revision, "resume_stop_operation_id": resume_stop});
            if let Some(proof) = hang_evidence {
                extra["hang_evidence"] = proof;
            }
            let int = Internal {
                action,
                source,
                targets: vec![sid.to_string()],
                attempt: source != Source::Resume,
                params: BTreeMap::new(),
                extra,
            };
            match admit(m, int, None, None, Some(s.recovery.confirm_timeout.0 + 120_000)).await {
                Admission::Accepted { operation_id } => m.event("recovery", &format!("{sid}: {:?} operation {operation_id} accepted", source)),
                other => {
                    let reconsider = matches!(&other, Admission::Rejected { code, .. } if code == "superseded");
                    m.event("recovery", &format!("{sid}: recovery not admitted: {other:?}"));
                    if reconsider {
                        crate::app::ops::spawn_reconsider(m.clone());
                    }
                }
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
