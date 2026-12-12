use super::auth::{Cap, Peer, authorize};
use super::operations::admission_response;
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::lifecycle;
use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn config(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let candidate = ctx.m.lock().candidate.clone();
    let mut j = envelope(&ctx.m, None, "success", vec![]);
    j.0["config"] = crate::config::redacted(&candidate.config);
    j.0["config_revision"] = json!(candidate.config_revision);
    j.0["candidate_digest"] = json!(candidate.candidate_digest);
    j.0["sources"] = json!(candidate.sources);
    Ok(j)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApplyReq {
    files: Vec<String>,
    confirm_digest: Option<String>,
    request_id: Option<String>,
}

pub(super) async fn config_preview(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ApplyReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let files: Vec<_> = r.files.iter().map(std::path::PathBuf::from).collect();
    let manager = ctx.m.clone();
    let (_, p) = lifecycle::config_worker(move || lifecycle::preview_apply(&manager, &files))
        .await
        .map_err(|(c, m)| err(&c, m))?;
    let mut j = envelope(&ctx.m, None, "success", vec![]);
    j.0["preview"] = p;
    Ok(j)
}

pub(super) async fn config_apply(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ApplyReq>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let files: Vec<_> = r.files.iter().map(std::path::PathBuf::from).collect();
    let digest = r
        .confirm_digest
        .ok_or_else(|| err("invalid_request", "confirm_digest (from preview) is required"))?;
    let a = lifecycle::submit_apply(&ctx.m, &files, &digest, r.request_id)
        .await
        .map_err(|(c, m)| err(&c, m))?;
    admission_response(&ctx.m, a)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReloadReq {
    files: Vec<String>,
    confirm_digest: Option<String>,
    expected_config_revision: Option<String>,
}

pub(super) async fn config_reload_preview(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ReloadReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let files: Vec<_> = r.files.iter().map(std::path::PathBuf::from).collect();
    let manager = ctx.m.clone();
    let (_, preview) = lifecycle::config_worker(move || lifecycle::preview_reload(&manager, &files))
        .await
        .map_err(|(c, m)| err(&c, m))?;
    let mut response = envelope(&ctx.m, None, "success", vec![]);
    response.0["preview"] = preview;
    Ok(response)
}

pub(super) async fn config_reload(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ReloadReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let files: Vec<_> = r.files.iter().map(std::path::PathBuf::from).collect();
    let digest = r
        .confirm_digest
        .ok_or_else(|| err("invalid_request", "confirm_digest (from reload preview) is required"))?;
    let revision = r
        .expected_config_revision
        .ok_or_else(|| err("invalid_request", "expected_config_revision (from reload preview) is required"))?;
    let reloaded = lifecycle::submit_reload(&ctx.m, &files, &digest, &revision)
        .await
        .map_err(|(c, m)| err(&c, m))?;
    let mut response = envelope(&ctx.m, None, "success", vec![]);
    response.0["reload"] = reloaded;
    Ok(response)
}
