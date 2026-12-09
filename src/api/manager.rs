use super::auth::{Cap, Peer, authorize};
use super::operations::admission_response;
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::lifecycle;
use crate::output::StreamKind;
use axum::Json;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RecoverReq {
    /// Resume even though unresolved executor/cleanup facts remain (targets stay blocked).
    #[serde(default)]
    force: bool,
}

pub(super) async fn manager_recover(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<RecoverReq>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let v = lifecycle::recover_from_failed_exit(&ctx.m, r.force).await.map_err(|(c, m)| err(&c, m))?;
    Ok(envelope(&ctx.m, None, "success", vec![v]))
}

pub(super) async fn storage_retry(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let rev = ctx.m.storage_retry().await.map_err(|e| err("storage_unavailable", e))?;
    crate::app::ops::spawn_reconsider(ctx.m.clone());
    Ok(envelope(
        &ctx.m,
        None,
        "success",
        vec![json!({"kind": "storage", "state_revision": rev.to_string()})],
    ))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct ShutdownReq {
    /// Stable ids and/or `@group` names of background services to stop as well.
    #[serde(default)]
    stop_daemons: Vec<String>,
    /// Stop every included background service as well. Mutually exclusive with `stop_daemons`.
    #[serde(default)]
    all_daemons: bool,
    request_id: Option<String>,
}

pub(super) async fn shutdown(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ShutdownReq>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    // A manager whose state could not be loaded never started any business process and has
    // no control state to commit: it just closes its diagnostic entry points.
    let load_restricted = ctx.m.is_restricted().map(|r| r.starts_with(crate::app::RESTRICT_LOAD)).unwrap_or(false);
    if load_restricted {
        let op = format!("diag-exit-{}", ctx.m.ident.manager_run_id);
        let receipt = json!({"kind": "exit", "format": 1, "deployment_id": ctx.m.ident.deployment_id, "project_id": ctx.m.ident.project_id, "manager_run_id": ctx.m.ident.manager_run_id, "operation_id": op, "pid": ctx.m.ident.pid, "result": "success", "note": "restricted diagnostic manager closed; no business state touched", "at": crate::util::now_rfc3339()});
        let _ = crate::util::atomic_write(
            &ctx.m
                .ident
                .deployment_root
                .join("receipts")
                .join(format!("exit-{}.json", ctx.m.ident.manager_run_id)),
            &serde_json::to_vec_pretty(&receipt).unwrap(),
            0o644,
        );
        let m = ctx.m.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            m.request_shutdown(crate::app::ServeOutcome::Exit(0));
        });
        return Ok((StatusCode::ACCEPTED, envelope(&ctx.m, Some(&op), "accepted", vec![])).into_response());
    }
    let a = lifecycle::begin_exit(&ctx.m, r.stop_daemons, r.all_daemons, None, r.request_id).await;
    admission_response(&ctx.m, a)
}

#[allow(dead_code)]
fn _unused(_: BTreeMap<String, String>, _: StreamKind) {}
