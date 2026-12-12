use super::auth::{Cap, Entry, Peer, authorize};
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::{Live, PROTOCOL_VERSION, op_view};
use crate::util::now_ms;
use axum::Json;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

// Handlers

pub(super) async fn hello(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    let cap = authorize(&ctx, &peer, &h, Cap::Read)?;
    let m = &ctx.m;
    let c = m.lock();
    let status = if let Some(r) = &c.restricted {
        format!("restricted: {r}")
    } else if c.exiting.is_some() {
        "exiting".into()
    } else {
        "serving".into()
    };
    Ok(Json(json!({
        "deployment_id": m.ident.deployment_id,
        "deployment_scope": m.ident.deployment_scope,
        "project_id": m.ident.project_id,
        "store_id": m.ident.store_id,
        "manager_run_id": m.ident.manager_run_id,
        "launch_mode": m.ident.launch_mode,
        "manager_process_identity": {"pid": m.ident.pid, "os_identity": m.ident.process_identity, "uid": m.ident.uid},
        "protocol_range": [PROTOCOL_VERSION, PROTOCOL_VERSION],
        "selected_protocol": PROTOCOL_VERSION,
        "output_version": 1,
        "build_version": m.ident.build_version,
        "config_revision": c.candidate.config_revision,
        "candidate_digest": c.candidate.candidate_digest,
        "capabilities": if cap == Cap::Control { vec!["read", "control"] } else { vec!["read"] },
        "entry": if ctx.entry == Entry::Control { "control" } else { "read" },
        "request_generation": c.state.request_generation.to_string(),
        "state_revision": c.state_revision.to_string(),
        "view_revision": c.view_rev.to_string(),
        "manager_status": status,
        "exiting_operation": c.exiting,
        "peer_uid": peer.uid,
        "started_ms": m.ident.started_ms,
        "config_sources": c.candidate.sources,
        "limits": {"max_wait_ms": 300000, "log_page": 5000},
    })))
}

pub(super) async fn health(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let m = &ctx.m;
    // a response requires the core lock: proves the control state is responsive
    let t0 = std::time::Instant::now();
    let (restricted, commits) = {
        let c = m.lock();
        (c.restricted.clone(), m.commit_stats(&c))
    };
    Ok(Json(json!({
        "ok": restricted.is_none(),
        "commits": commits,
        "log_fds": crate::output::fd_budget::status(),
        "restricted": restricted,
        "core_lock_ms": t0.elapsed().as_millis(),
        "loop_progress_age_ms": now_ms() - m.loop_progress_ms.load(std::sync::atomic::Ordering::Relaxed),
        "last_commit_ms": m.last_commit_ms.load(std::sync::atomic::Ordering::Relaxed),
    })))
}

#[derive(Deserialize)]
pub(super) struct ViewQ {
    after_view_revision: Option<u64>,
    wait_ms: Option<u64>,
}

pub(super) async fn services(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Query(q): Query<ViewQ>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let m = &ctx.m;
    if let (Some(after), Some(w)) = (q.after_view_revision, q.wait_ms) {
        let mut rx = m.view_tx.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(w.min(60_000));
        while *rx.borrow_and_update() <= after {
            if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
                break;
            }
        }
    }
    let c = m.service_snapshot();
    let views = c.views();
    let ops: Vec<Value> = c.operations.iter().map(op_view).collect();
    let mut j = envelope(m, None, "success", views.into_iter().map(|v| serde_json::to_value(v).unwrap()).collect());
    j.0["view_revision"] = json!(c.view_rev.to_string());
    j.0["state_revision"] = json!(c.state_revision.to_string());
    j.0["config_revision"] = json!(c.revision);
    j.0["observed_at_ms"] = json!(c.observed_at_ms);
    j.0["message_budget"] = json!(m.budget.report());
    j.0["manager_status"] = json!(if let Some(r) = &c.restricted {
        format!("restricted: {r}")
    } else if c.exiting.is_some() {
        "exiting".into()
    } else {
        "serving".to_string()
    });
    j.0["active_operations"] = Value::Array(ops);
    j.0["exiting_operation"] = json!(c.exiting);
    j.0["groups"] = json!(c.cfg.groups);
    j.0["tools_declared"] = json!(c.cfg.tools.keys().collect::<Vec<_>>());
    j.0["tasks_declared"] = json!(c.cfg.actions.keys().collect::<Vec<_>>());
    let live = m.tools.lock().unwrap().clone();
    j.0["running_tools"] = json!(
        c.tasks
            .iter()
            .rev()
            .take(50)
            .filter_map(|t| {
                live.get(&t.task_id)
                    .map(|x| json!({"task_id": t.task_id, "tool": t.name, "pid": t.pid, "status": serde_json::to_value(x.status()).unwrap_or(Value::Null)}))
            })
            .collect::<Vec<_>>()
    );
    j.0["launch_mode"] = json!(m.ident.launch_mode);
    Ok(j)
}

pub(super) async fn dependencies(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let c = ctx.m.lock();
    let items: Vec<Value> = c
        .cfg
        .services
        .values()
        .flat_map(|s| {
            s.depends_on.iter().map(|(d, cp)| {
                let dl = c.rt.get(d).map(|r| r.obs.liveness).unwrap_or(Live::NotObserved);
                json!({"kind": "dependency", "service_id": s.id, "depends_on": d, "coupling": cp, "dependency_liveness": dl, "satisfied": dl == Live::Alive})
            })
        })
        .collect();
    Ok(envelope(&ctx.m, None, "success", items))
}

#[derive(Deserialize)]
pub(super) struct CondQ {
    services: String,
    condition: String,
    wait_ms: Option<u64>,
}

pub(super) async fn conditions(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Query(q): Query<CondQ>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let m = &ctx.m;
    let names: Vec<String> = q.services.split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    let sel = m.lock().resolve_included_selection(&names).map_err(|e| err("invalid_request", e))?;
    if q.condition != "alive" && q.condition != "stopped" {
        return Err(err("invalid_request", "condition must be 'alive' or 'stopped' (no 'ready' condition exists)"));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(q.wait_ms.unwrap_or(0).min(300_000));
    let mut rx = m.view_tx.subscribe();
    loop {
        let (all, items) = {
            let c = m.lock();
            let mut all = true;
            let mut items = vec![];
            for s in &sel {
                let rec = c.state.services.get(s).filter(|r| r.included);
                let rt = c.rt.get(s).cloned().unwrap_or_default();
                let blocks = rec.map(|r| c.state.safety_blocks.iter().any(|b| b.service_uid == r.uid)).unwrap_or(false);
                let busy = rt.claim.is_some();
                let (ok, why) = match (rec, q.condition.as_str()) {
                    (None, _) => (false, "not included in management".to_string()),
                    (_, "alive") => (rt.obs.liveness == Live::Alive, format!("liveness {}", rt.obs.liveness.as_str())),
                    (_, _) => (
                        rt.obs.liveness == Live::Absent && !blocks && !busy,
                        if blocks {
                            "unresolved safety block".into()
                        } else if busy {
                            "an operation is in progress".into()
                        } else {
                            format!("liveness {}", rt.obs.liveness.as_str())
                        },
                    ),
                };
                all &= ok;
                items.push(json!({"kind": "condition", "service_id": s, "satisfied": ok, "reason": why}));
            }
            rx.borrow_and_update();
            (all, items)
        };
        if all || tokio::time::Instant::now() >= deadline {
            return Ok(envelope(m, None, if all { "satisfied" } else { "not_satisfied" }, items));
        }
        let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
    }
}

pub(super) async fn verbs(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    Ok(envelope(&ctx.m, None, "success", crate::app::ops::verb_catalog(&ctx.m.cfg())))
}
