use super::auth::{Cap, Peer, authorize};
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::ops::{self, Admission, SubmitReq};
use crate::app::{M, op_view};
use crate::store::model::*;
use axum::Json;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlanReq {
    #[serde(default, deserialize_with = "ops::decode_request_args")]
    runtime_args: Option<Vec<String>>,
    action: String,
    stop_mode: Option<StopMode>,
    targets: Vec<String>,
}

pub(super) async fn plans(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap, Json(r): Json<PlanReq>) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let action = match r.stop_mode {
        Some(_) if r.action != "stop" => return Err(err("invalid_request", "stop_mode requires action=stop")),
        Some(StopMode::UntilRecovery) => "stop_until_recovery",
        _ => &r.action,
    };
    let p = ops::plan_for_args(&ctx.m, action, &r.targets, peer.uid, r.runtime_args.as_deref()).map_err(|e| err("invalid_request", e))?;
    let mut j = envelope(&ctx.m, None, "success", vec![]);
    j.0["plan"] = p;
    Ok(j)
}

pub(super) fn admission_response(m: &M, a: Admission) -> Result<Response, ApiError> {
    match a {
        Admission::Accepted { operation_id } => Ok((StatusCode::ACCEPTED, envelope(m, Some(&operation_id), "accepted", vec![])).into_response()),
        Admission::Existing { operation_id } => Ok((StatusCode::ACCEPTED, envelope(m, Some(&operation_id), "accepted_existing", vec![])).into_response()),
        Admission::MergedInto { operation_id } => Ok((StatusCode::ACCEPTED, envelope(m, Some(&operation_id), "merged_into", vec![])).into_response()),
        Admission::Rejected {
            code,
            message,
            blocking_operation,
        } => {
            let mut e = err(&code, message);
            if let Some(b) = blocking_operation {
                e.2 = format!("{} (blocking operation {b})", e.2);
            }
            Err(e)
        }
    }
}

pub(super) async fn submit(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap, Json(r): Json<SubmitReq>) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    if let Some(s) = &r.origin_session_id {
        let ok = ctx.m.sessions.lock().unwrap().can_control(s, peer.uid.unwrap_or(u32::MAX));
        if !ok {
            return Err(err("forbidden", "origin session is unknown, ended or read-only"));
        }
    }
    let a = ops::submit(&ctx.m, r, Source::Manual).await;
    admission_response(&ctx.m, a)
}

#[derive(Deserialize)]
pub(super) struct ListQ {
    limit: Option<usize>,
    active: Option<bool>,
}

pub(super) async fn list_ops(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Query(q): Query<ListQ>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let lim = q.limit.unwrap_or(50).min(500);
    let selected: Vec<_> = {
        let c = ctx.m.lock();
        c.state
            .operations
            .iter()
            .rev()
            .filter(|o| (!q.active.unwrap_or(false) || !o.is_terminal()) && !ctx.m.admission_pending(&o.id))
            .take(lim)
            .cloned()
            .collect()
    };
    let items = selected.iter().map(op_view).collect();
    Ok(envelope(&ctx.m, None, "success", items))
}

#[derive(Deserialize)]
pub(super) struct WaitQ {
    wait_ms: Option<u64>,
}

pub(super) async fn get_op(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<WaitQ>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let m = &ctx.m;
    let mut rx = m.view_tx.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(q.wait_ms.unwrap_or(0).min(300_000));
    loop {
        {
            let c = m.lock();
            let Some(o) = c.state.op(&id) else {
                return Err(err("not_found", format!("unknown operation '{id}'")));
            };
            let expired = tokio::time::Instant::now() >= deadline;
            if m.admission_pending(&id) && expired {
                return Err(err("busy", "operation admission is awaiting storage confirmation"));
            }
            if o.is_terminal() || expired {
                let o = o.clone();
                drop(c);
                let v = op_view(&o);
                let outcome = (if o.result_pending { None } else { o.outcome })
                    .map(|x| serde_json::to_value(x).unwrap().as_str().unwrap_or("").to_string())
                    .unwrap_or_else(|| "in_progress".into());
                return Ok(envelope(m, Some(&id), &outcome, vec![v]));
            }
            rx.borrow_and_update();
        }
        let _ = tokio::time::timeout_at(deadline, rx.changed()).await;
    }
}

pub(super) async fn cancel_op(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    ops::cancel(&ctx.m, &id).await.map_err(|(c, m)| err(&c, m))?;
    Ok((StatusCode::ACCEPTED, envelope(&ctx.m, Some(&id), "cancel_accepted", vec![])).into_response())
}

pub(super) async fn get_request(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let c = ctx.m.lock();
    match c.state.requests.get(&id) {
        Some(r) if c.restricted.is_some() && c.state.op(&r.operation_id).is_some_and(|o| o.outcome == Some(Outcome::Unknown)) => {
            Err(err("storage_unavailable", "request outcome is awaiting storage verification"))
        }
        Some(r) if ctx.m.admission_pending(&r.operation_id) => Err(err("busy", "request admission is awaiting storage confirmation")),
        Some(r) => Ok(envelope(
            &ctx.m,
            Some(&r.operation_id),
            "accepted",
            vec![json!({"kind": "request", "request_id": id, "operation_id": r.operation_id, "accepted_ms": r.accepted_ms})],
        )),
        None => {
            let genr = id.split(':').next().and_then(|g| g.parse::<u64>().ok());
            if genr.map(|g| g < c.state.request_generation).unwrap_or(false) {
                Err(err("request_expired", "request generation expired; result cannot be confirmed"))
            } else {
                Err(err("not_found", "request was not accepted"))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetsReq {
    #[serde(default)]
    targets: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecoveryReq {
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    drain: bool,
    timeout_ms: Option<u64>,
    request_id: Option<String>,
}

pub(super) async fn recovery(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(verb): Path<String>,
    Json(r): Json<RecoveryReq>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    if r.drain {
        if verb != "reset" {
            return Err(err("invalid_request", "drain is only valid for reset"));
        }
        return admission_response(
            &ctx.m,
            ops::submit(
                &ctx.m,
                SubmitReq {
                    action: "recovery_reset".into(),
                    targets: r.targets,
                    timeout_ms: r.timeout_ms,
                    request_id: r.request_id,
                    ..Default::default()
                },
                Source::Manual,
            )
            .await,
        );
    }
    if r.timeout_ms.is_some() || r.request_id.is_some() {
        return Err(err("invalid_request", "timeout_ms and request_id require drain"));
    }
    let v = match verb.as_str() {
        "pause" | "resume" | "reset" | "retry-cleanup" => ops::recovery_control(&ctx.m, &verb, &r.targets).await,
        "reverify" => ops::reverify(&ctx.m, &r.targets).await,
        _ => return Err(err("not_found", "unknown recovery verb")),
    }
    .map_err(|(c, m)| err(&c, m))?;
    Ok(envelope(&ctx.m, None, "success", vec![v]).into_response())
}

pub(super) async fn list_suppressions(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let c = ctx.m.lock();
    let mut items: Vec<Value> = c.state.suppressions.iter().map(|s| json!({"kind": "suppression", "detail": s})).collect();
    items.extend(c.state.safety_blocks.iter().map(|b| json!({"kind": "safety_block", "detail": b})));
    Ok(envelope(&ctx.m, None, "success", items))
}

pub(super) async fn release_suppression(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(r): Json<TargetsReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let v = ops::release_suppression(&ctx.m, &id, &r.targets).await.map_err(|(c, m)| err(&c, m))?;
    Ok(envelope(&ctx.m, None, "success", vec![v]))
}
