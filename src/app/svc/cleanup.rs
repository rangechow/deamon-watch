//! Durable failures of declared cleanup, with an explicit retry that never replays business
//! commands. Executor disappearance alone cannot prove that application cleanup succeeded.

use super::command::{CleanupFailure, run_command};
use crate::app::M;
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) async fn remember_failures(m: &M, op_id: &str, sid: &str, failures: Vec<CleanupFailure>) {
    if failures.is_empty() {
        return;
    }
    let _ = m
        .persist(|c| {
            let Some(uid) = c.state.services.get(sid).map(|s| s.uid.clone()) else {
                return;
            };
            for failure in failures {
                let id = c.state.next_id("block");
                c.state.safety_blocks.push(SafetyBlock {
                    id: id.clone(),
                    service_uid: uid.clone(),
                    kind: BlockKind::DeclaredCleanup,
                    reason: format!(
                        "{} in operation {op_id} failed: {}; retry with 'dw recovery retry-cleanup -s {sid}'",
                        failure.label, failure.reason
                    ),
                    created_ms: now_ms(),
                    executor: None,
                });
                c.state.pending_cleanups.push(PendingCleanup {
                    block_id: id,
                    operation_id: op_id.into(),
                    service_id: sid.into(),
                    service_uid: uid.clone(),
                    label: failure.label,
                    command: failure.command,
                    completed: false,
                });
            }
        })
        .await;
}

/// Accept a retry of only the failed, frozen cleanup commands. The retained operation is
/// temporarily marked Cleaning, so callers can query it while this request runs detached.
/// Its original action outcome remains historical even after cleanup succeeds.
pub async fn retry_cleanup(m: &M, targets: &[String]) -> Result<serde_json::Value, (String, String)> {
    let (cfg, selected) = {
        let c = m.lock();
        let selected = c.resolve_included_selection(targets).map_err(|e| ("invalid_request".to_string(), e))?;
        (c.cfg.clone(), selected)
    };
    let mut activated = BTreeMap::new();
    let accepted = m
        .persist(|c| {
            if c.reloading || !std::sync::Arc::ptr_eq(&cfg, &c.cfg) {
                return Err(("conflict".into(), "configuration is changing; retry cleanup afterwards".into()));
            }
            let pending: Vec<_> = c.state.pending_cleanups.iter().filter(|p| selected.contains(&p.service_id)).cloned().collect();
            if pending.is_empty() {
                return Err(("not_found".into(), "selected services have no failed declared cleanup".into()));
            }
            let ids: BTreeSet<_> = pending.iter().map(|p| p.operation_id.clone()).collect();
            for p in &pending {
                if c.state.services.get(&p.service_id).map(|r| &r.uid) != Some(&p.service_uid) {
                    return Err((
                        "conflict".into(),
                        format!("service '{}' was replaced; cleanup belongs to its previous identity", p.service_id),
                    ));
                }
                if c.rt.get(&p.service_id).and_then(|r| r.claim.as_ref()).is_some() {
                    return Err(("conflict".into(), format!("'{}' is owned by another operation or tool", p.service_id)));
                }
                if c.state
                    .safety_blocks
                    .iter()
                    .any(|b| b.service_uid == p.service_uid && b.kind != BlockKind::DeclaredCleanup)
                {
                    return Err((
                        "conflict".into(),
                        format!("'{}' still has unresolved executor or instance facts; re-verify first", p.service_id),
                    ));
                }
            }
            let mut originals = BTreeMap::new();
            for id in &ids {
                let Some(op) = c.state.op(id).cloned() else {
                    return Err(("not_found".into(), format!("cleanup operation '{id}' is unavailable")));
                };
                if !op.is_terminal() {
                    return Err(("conflict".into(), format!("operation '{id}' is already running")));
                }
                originals.insert(id.clone(), op);
            }
            for id in &ids {
                if let Some(op) = c.state.op_mut(id) {
                    op.phase = Phase::Cleaning;
                }
            }
            activated = originals.clone();
            for p in &pending {
                c.rt(&p.service_id).claim = Some(p.operation_id.clone());
            }
            Ok((pending, originals))
        })
        .await;
    let accepted = match accepted {
        Ok(result) => result?,
        Err(error) => {
            let _ = m
                .persist(|c| {
                    for (id, original) in &activated {
                        if let Some(op) = c.state.op_mut(id) {
                            op.phase = original.phase;
                        }
                        for target in &original.targets {
                            if c.rt.get(&target.service_id).and_then(|r| r.claim.as_ref()) == Some(id) {
                                c.rt(&target.service_id).claim = None;
                            }
                        }
                    }
                })
                .await;
            return Err(("storage_unavailable".into(), error));
        }
    };
    let ids: Vec<_> = accepted.1.keys().cloned().collect();
    let m2 = m.clone();
    tokio::spawn(async move { retry_worker(&m2, accepted.0, accepted.1).await });
    Ok(serde_json::json!({"retry": "accepted", "operation_ids": ids, "targets": selected}))
}

async fn retry_worker(m: &M, pending: Vec<PendingCleanup>, originals: BTreeMap<String, Operation>) {
    for p in &pending {
        if p.completed {
            continue;
        }
        // Re-running a failed cleanup may itself have declared steps; only those that fail
        // remain pending. A successful cleanup main command is never replayed for a failed
        // nested cleanup on a later retry.
        let (result, mut nested) = run_command(
            m,
            &p.operation_id,
            &p.service_id,
            &format!("retry.{}", p.label),
            &p.command,
            p.command.timeout_or(60_000).dur(),
            true,
        )
        .await;
        if result.outcome != Some(Outcome::Success) {
            // The original failed cleanup remains the retry unit; its nested failures are
            // already part of that command and must not be registered twice.
            continue;
        }
        if !nested.is_empty() {
            remember_failures(m, &p.operation_id, &p.service_id, std::mem::take(&mut nested)).await;
        }
        let committed = m
            .persist(|c| {
                if let Some(cleanup) = c.state.pending_cleanups.iter_mut().find(|x| x.block_id == p.block_id) {
                    cleanup.completed = true;
                }
            })
            .await;
        if committed.is_err() {
            break;
        }
    }
    let (releasable, saved_blocks, saved_pauses) = {
        let c = m.lock();
        let completed: Vec<_> = c
            .state
            .pending_cleanups
            .iter()
            .filter(|p| p.completed && pending.iter().any(|old| old.block_id == p.block_id))
            .cloned()
            .collect();
        let blocks: Vec<_> = c
            .state
            .safety_blocks
            .iter()
            .filter(|b| completed.iter().any(|p| p.block_id == b.id))
            .cloned()
            .collect();
        let pauses: Vec<_> = c
            .state
            .suppressions
            .iter()
            .filter(|s| s.kind == SuppressionKind::TaskPause && s.root_operation_id.as_ref().is_some_and(|id| originals.contains_key(id)))
            .cloned()
            .collect();
        (completed, blocks, pauses)
    };
    let released = m
        .persist(|c| {
            // Preserve the blocks if the earlier completion commit failed. A storage retry
            // may later persist the successful fact; explicit cleanup retry then only releases.
            if c.restricted.is_none() {
                c.state.pending_cleanups.retain(|p| !releasable.iter().any(|done| done.block_id == p.block_id));
                c.state.safety_blocks.retain(|b| !releasable.iter().any(|done| done.block_id == b.id));
            }
            for (id, original) in &originals {
                let incomplete: BTreeSet<_> = c
                    .state
                    .pending_cleanups
                    .iter()
                    .filter(|p| &p.operation_id == id)
                    .map(|p| p.service_uid.clone())
                    .collect();
                let affected: BTreeSet<_> = pending.iter().filter(|p| &p.operation_id == id).map(|p| p.service_uid.clone()).collect();
                let executor_blocked: BTreeSet<_> = c
                    .state
                    .safety_blocks
                    .iter()
                    .filter(|b| affected.contains(&b.service_uid))
                    .map(|b| b.service_uid.clone())
                    .collect();
                for suppression in c
                    .state
                    .suppressions
                    .iter_mut()
                    .filter(|s| s.kind == SuppressionKind::TaskPause && s.root_operation_id.as_ref() == Some(id))
                {
                    suppression
                        .targets
                        .retain(|uid| !affected.contains(uid) || incomplete.contains(uid) || executor_blocked.contains(uid));
                }
                if let Some(op) = c.state.op_mut(id) {
                    op.phase = Phase::Terminal;
                    op.outcome = original.outcome;
                    op.ended_ms = original.ended_ms;
                    for item in &mut op.items {
                        if affected.contains(&item.uid) && !incomplete.contains(&item.uid) && !executor_blocked.contains(&item.uid) {
                            item.cleanup = Some("confirmed".into());
                            super::command::append_message(item, "declared cleanup completed by explicit retry; original action result retained");
                        }
                    }
                }
            }
            c.state.suppressions.retain(|s| !s.targets.is_empty());
        })
        .await;
    if released.is_err() {
        // persist keeps mutations in memory on failure. Restore the safety boundary until
        // the recorded completion and release can both be committed; do not replay cleanup.
        let _ = m
            .persist(|c| {
                for p in &releasable {
                    if !c.state.pending_cleanups.iter().any(|x| x.block_id == p.block_id) {
                        c.state.pending_cleanups.push(p.clone());
                    }
                }
                for b in &saved_blocks {
                    if !c.state.safety_blocks.iter().any(|x| x.id == b.id) {
                        c.state.safety_blocks.push(b.clone());
                    }
                }
                for pause in &saved_pauses {
                    if !c.state.suppressions.iter().any(|x| x.id == pause.id) {
                        c.state.suppressions.push(pause.clone());
                    }
                }
                for id in originals.keys() {
                    if let Some(op) = c.state.op_mut(id) {
                        for item in &mut op.items {
                            if pending.iter().any(|p| &p.operation_id == id && p.service_uid == item.uid) {
                                item.cleanup = Some("incomplete".into());
                            }
                        }
                    }
                }
            })
            .await;
    }
    {
        let mut c = m.lock();
        for p in &pending {
            if c.rt.get(&p.service_id).and_then(|r| r.claim.as_deref()) == Some(&p.operation_id) {
                c.rt(&p.service_id).claim = None;
            }
        }
        m.touch(&mut c);
    }
    crate::app::ops::spawn_reconsider(m.clone());
}
