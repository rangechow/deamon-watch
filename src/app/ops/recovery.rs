use crate::app::{Core, M};
use crate::config::{Concurrency, Mode, ProjectConfig};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeSet;

// Recovery controls

pub async fn recovery_control(m: &M, verb: &str, targets: &[String]) -> Result<serde_json::Value, (String, String)> {
    if verb == "retry-cleanup" {
        return crate::app::svc::retry_cleanup(m, targets).await;
    }
    let sel = m.lock().cfg.resolve_selection(targets).map_err(|e| ("invalid_request".to_string(), e))?;
    let uids: Vec<(String, String)> = {
        let c = m.lock();
        let mut v = vec![];
        for s in &sel {
            match c.state.services.get(s).filter(|r| r.included) {
                Some(r) => v.push((s.clone(), r.uid.clone())),
                None => return Err(("invalid_request".into(), format!("'{s}' is not included"))),
            }
        }
        v
    };
    let verb = verb.to_string();
    let r = m
        .persist(|c| {
            if verb == "reset" && super::drain::blocking_drain(c, &sel).is_some() { return Err(("conflict".into(), "a draining reset is active".into())); }
            let set: BTreeSet<String> = uids.iter().map(|(_, u)| u.clone()).collect();
            Ok(match verb.as_str() {
                "pause" => {
                    let id = c.state.next_id("sup");
                    c.state.suppressions.push(Suppression {
                        id: id.clone(),
                        kind: SuppressionKind::UserPause,
                        root_operation_id: None,
                        targets: set,
                        reason: "automatic recovery paused by user".into(),
                        created_ms: now_ms(),
                    });
                    serde_json::json!({"suppression_id": id})
                }
                "resume" => {
                    for s in c.state.suppressions.iter_mut() {
                        if matches!(s.kind, SuppressionKind::UserPause | SuppressionKind::RecoveryCancel) {
                            for u in &set {
                                s.targets.remove(u);
                            }
                        }
                    }
                    c.state.suppressions.retain(|s| !s.targets.is_empty());
                    serde_json::json!({"resumed": uids.iter().map(|(s, _)| s).collect::<Vec<_>>()})
                }
                _ => {
                    let targets: Vec<_> = uids.iter().map(|(sid, _)| sid.clone()).collect();
                    super::drain::reset(c, &targets);
                    serde_json::json!({"reset": targets, "reset_applied":true,"drained":false,"accounts":super::drain::accounts(c,&targets),"pending_operations":c.state.operations.iter().filter(|op| !op.is_terminal() && op.targets.iter().any(|t| targets.contains(&t.service_id))).map(|op| op.id.clone()).collect::<Vec<_>>()})
                }
            })
        })
        .await
        .map_err(|e| ("storage_unavailable".to_string(), e))??;
    spawn_reconsider(m.clone());
    Ok(r)
}

/// Release a specific suppression source, optionally only for selected targets.
pub async fn release_suppression(m: &M, id: &str, targets: &[String]) -> Result<serde_json::Value, (String, String)> {
    let sel: Option<BTreeSet<String>> = if targets.is_empty() {
        None
    } else {
        let c = m.lock();
        let s = c.cfg.resolve_selection(targets).map_err(|e| ("invalid_request".to_string(), e))?;
        Some(s.iter().filter_map(|x| c.state.services.get(x).map(|r| r.uid.clone())).collect())
    };
    {
        let c = m.lock();
        if !c.state.suppressions.iter().any(|s| s.id == id) {
            return Err(("not_found".into(), format!("no suppression '{id}'")));
        }
        if let Some(suppression) = c.state.suppressions.iter().find(|s| s.id == id && s.kind == SuppressionKind::TaskPause)
            && (suppression.root_operation_id.as_ref().is_some_and(|owner| c.claim_active(owner))
                || c.state.safety_blocks.iter().any(|b| suppression.targets.contains(&b.service_uid)))
        {
            return Err((
                "conflict".into(),
                "task is still active or cleanup remains unconfirmed; finish or reverify its cleanup before releasing its pause".into(),
            ));
        }
    }
    let r = m
        .persist(|c| {
            for s in c.state.suppressions.iter_mut().filter(|s| s.id == id) {
                match &sel {
                    Some(set) => s.targets.retain(|u| !set.contains(u)),
                    None => s.targets.clear(),
                }
            }
            c.state.suppressions.retain(|s| !s.targets.is_empty());
            let remaining: Vec<_> = c
                .state
                .suppressions
                .iter()
                .map(|s| serde_json::json!({"id": s.id, "kind": s.kind, "targets": s.targets}))
                .collect();
            serde_json::json!({"released": id, "still_active": remaining})
        })
        .await
        .map_err(|e| ("storage_unavailable".to_string(), e))?;
    spawn_reconsider(m.clone());
    Ok(r)
}

/// Re-verify and clear safety blocks whose recorded executor is gone.
pub async fn reverify(m: &M, targets: &[String]) -> Result<serde_json::Value, (String, String)> {
    let sel = m.lock().cfg.resolve_selection(targets).map_err(|e| ("invalid_request".to_string(), e))?;
    let uids: BTreeSet<String> = {
        let c = m.lock();
        sel.iter().filter_map(|s| c.state.services.get(s).map(|r| r.uid.clone())).collect()
    };
    let blocks: Vec<SafetyBlock> = m.lock().state.safety_blocks.iter().filter(|b| uids.contains(&b.service_uid)).cloned().collect();
    let mut cleared = vec![];
    let mut kept = vec![];
    for b in blocks {
        if b.kind == BlockKind::DeclaredCleanup {
            kept.push(b.id.clone());
            continue;
        }
        let gone = match &b.executor {
            Some(e) => {
                let leader_gone = match &e.os_identity {
                    Some(id) => matches!(crate::platform::verify(e.pid, id), crate::platform::ProcLookup::Absent),
                    None => matches!(crate::platform::proc_lookup(e.pid), crate::platform::ProcLookup::Absent),
                };
                leader_gone && e.pgid.map(|g| !crate::platform::group_alive(g)).unwrap_or(true)
            }
            None => {
                // orphan/identity blocks: check the recorded instance
                let sid = m.lock().state.services.values().find(|r| r.uid == b.service_uid).map(|r| r.service_id.clone());
                match sid.and_then(|s| m.lock().state.services.get(&s).and_then(|r| r.instance.clone())) {
                    Some(i) => {
                        matches!(crate::platform::verify(i.pid, &i.os_identity), crate::platform::ProcLookup::Absent)
                            && i.pgid.map(|g| !crate::platform::group_alive(g)).unwrap_or(true)
                    }
                    None => true,
                }
            }
        };
        if gone { cleared.push(b.id.clone()) } else { kept.push(b.id.clone()) }
    }
    let cl = cleared.clone();
    m.persist(|c| {
        c.state.safety_blocks.retain(|b| !cl.contains(&b.id));
        for sid in &sel {
            let gone = c
                .state
                .services
                .get(sid)
                .and_then(|r| r.instance.as_ref())
                .map(|i| matches!(crate::platform::verify(i.pid, &i.os_identity), crate::platform::ProcLookup::Absent))
                .unwrap_or(false);
            if gone
                && c.state.services[sid].mode == Mode::Foreground
                && c.rt.get(sid).and_then(|r| r.fg.as_ref()).is_none()
                && let Some(r) = c.state.services.get_mut(sid)
            {
                r.instance = None;
            }
        }
        let releasable: BTreeSet<_> = uids
            .iter()
            .filter(|uid| !c.state.safety_blocks.iter().any(|b| &b.service_uid == *uid) && !c.state.pending_cleanups.iter().any(|p| &p.service_uid == *uid))
            .cloned()
            .collect();
        let finished_ops: BTreeSet<_> = c.state.operations.iter().filter(|o| o.is_terminal()).map(|o| o.id.clone()).collect();
        for suppression in &mut c.state.suppressions {
            if suppression.kind == SuppressionKind::TaskPause && suppression.root_operation_id.as_ref().is_some_and(|id| finished_ops.contains(id)) {
                suppression.targets.retain(|uid| !releasable.contains(uid));
            }
        }
        c.state.suppressions.retain(|s| !s.targets.is_empty());
    })
    .await
    .map_err(|e| ("storage_unavailable".to_string(), e))?;
    let (tools_cleared, tools_kept) = crate::app::lifecycle::reverify_tools(m, &sel).await;
    spawn_reconsider(m.clone());
    Ok(serde_json::json!({"cleared": cleared, "still_blocked": kept, "tools_cleared": tools_cleared, "tools_still_blocked": tools_kept}))
}

pub fn tool_concurrency_claim(cfg: &ProjectConfig, tool: &str) -> Vec<String> {
    cfg.tools
        .get(tool)
        .filter(|t| t.concurrency == Concurrency::Exclusive)
        .map(|t| t.targets.clone())
        .unwrap_or_default()
}

pub fn spawn_reconsider(m: M) {
    let f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(async move { crate::app::observe::reconsider_all(&m).await });
    tokio::spawn(f);
}

/// Undo exactly the changes made by one admission (other concurrent mutations are kept).
pub(super) fn undo_admission(c: &mut Core, before: &State, op_id: &str, targets: &[String], request_id: Option<&str>) {
    let attempt = c.state.op(op_id).and_then(|o| o.attempt_id.clone());
    c.state.operations.retain(|o| o.id != op_id);
    // A refused sequence must not leave the pause installed in its admission snapshot.
    c.state
        .suppressions
        .retain(|s| s.kind != SuppressionKind::TaskPause || s.root_operation_id.as_deref() != Some(op_id));
    if let Some(rid) = request_id
        && !before.requests.contains_key(rid)
    {
        c.state.requests.remove(rid);
    }
    for t in targets {
        match (before.services.get(t), c.state.services.get_mut(t)) {
            (Some(b), Some(r)) => {
                r.desired = b.desired;
                r.intent_revision = b.intent_revision;
                r.runtime_args.clone_from(&b.runtime_args);
                r.resume = b.resume.clone();
                if let Some(a) = &attempt {
                    r.budget.reserved.retain(|x| x != a);
                    if let Some(tk) = r.planned.as_mut()
                        && tk.attempt_id.as_deref() == Some(a.as_str())
                    {
                        *tk = b.planned.clone().unwrap_or(tk.clone());
                    }
                }
            }
            (None, Some(_)) => {
                // registered by this (include) admission
                c.state.services.remove(t);
            }
            _ => {}
        }
    }
    // suppressions released by a manual start: restore only this admission's targets
    let uids: Vec<String> = targets.iter().filter_map(|t| before.services.get(t).map(|r| r.uid.clone())).collect();
    for b in before
        .suppressions
        .iter()
        .filter(|b| matches!(b.kind, SuppressionKind::Cancel | SuppressionKind::GroupFailure | SuppressionKind::ManagerExit))
    {
        let ours: Vec<&String> = b.targets.iter().filter(|u| uids.contains(u)).collect();
        if ours.is_empty() {
            continue;
        }
        match c.state.suppressions.iter_mut().find(|s| s.id == b.id) {
            Some(s) => s.targets.extend(ours.into_iter().cloned()),
            None => {
                let mut x = b.clone();
                x.targets = ours.into_iter().cloned().collect();
                c.state.suppressions.push(x);
            }
        }
    }
}
