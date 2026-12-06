use super::auth::{Cap, Peer, authorize};
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use axum::Json;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;

// Frontend sessions

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionReq {
    context: Option<Value>,
}

pub(super) async fn list_sessions(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let uid = peer.uid.unwrap_or(u32::MAX);
    let mut reg = ctx.m.sessions.lock().unwrap();
    reg.expire();
    let items = reg
        .sessions
        .values()
        .filter(|s| s.principal_uid == uid)
        .map(|s| serde_json::to_value(s).unwrap())
        .collect();
    Ok(envelope(&ctx.m, None, "success", items))
}

pub(super) async fn create_session(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    let cap = authorize(&ctx, &peer, &h, Cap::Read)?;
    let s = ctx
        .m
        .sessions
        .lock()
        .unwrap()
        .create(&ctx.m.ident.manager_run_id, peer.uid.unwrap_or(u32::MAX), cap != Cap::Control)
        .map_err(|e| err("capacity_exceeded", e))?;
    Ok(envelope(&ctx.m, None, "success", vec![serde_json::to_value(s).unwrap()]))
}

pub(super) async fn resume_session(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let cap = authorize(&ctx, &peer, &h, Cap::Read)?;
    let s = ctx
        .m
        .sessions
        .lock()
        .unwrap()
        .resume(&id, peer.uid.unwrap_or(u32::MAX), cap != Cap::Control)
        .map_err(|e| err("not_found", e))?;
    Ok(envelope(&ctx.m, None, "success", vec![serde_json::to_value(s).unwrap()]))
}

pub(super) async fn session_activity(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
    Json(r): Json<SessionReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let s = ctx
        .m
        .sessions
        .lock()
        .unwrap()
        .activity(&id, peer.uid.unwrap_or(u32::MAX), r.context)
        .map_err(|e| err("not_found", e))?;
    Ok(envelope(&ctx.m, None, "success", vec![serde_json::to_value(s).unwrap()]))
}

pub(super) async fn end_session(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    ctx.m
        .sessions
        .lock()
        .unwrap()
        .end(&id, peer.uid.unwrap_or(u32::MAX))
        .map_err(|e| err("not_found", e))?;
    // revoke input leases owned by that session
    for t in ctx.m.tools.lock().unwrap().values() {
        if t.lease_holder().map(|l| l.session_id == id).unwrap_or(false)
            && let Some(l) = t.lease_holder()
        {
            t.release_lease(&l);
        }
    }
    Ok(envelope(&ctx.m, None, "success", vec![]))
}
