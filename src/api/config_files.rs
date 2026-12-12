//! Read an explicitly declared service config source at the displayed revision.
use super::auth::{Cap, Peer, authorize};
use super::config_reader;
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use axum::Json;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigQuery {
    service: String,
    source: String,
    revision: String,
    #[serde(default)]
    path: String,
}

pub(super) async fn config_files(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Query(q): Query<ConfigQuery>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    // Sharing status and logs with another account must not implicitly grant
    // access to unredacted credentials readable by the manager.
    if peer.uid != Some(ctx.m.ident.uid) && peer.uid != Some(0) {
        return Err(err("forbidden", "only the manager owner or root can view service config files"));
    }
    let changed = || err("conflict", "configuration changed; reopen the config viewer");
    let root = {
        let core = ctx.m.lock();
        if core.candidate.config_revision != q.revision {
            return Err(changed());
        }
        core.cfg
            .services
            .get(&q.service)
            .and_then(|s| s.configs.iter().find(|source| source.id == q.source))
            .ok_or_else(|| err("not_found", "unknown service config source"))?
            .path
            .clone()
    };
    // Slow mounts should neither occupy the control-plane configuration workers
    // nor allow an unbounded queue of blocking jobs after clients disconnect.
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let slot = READERS
        .try_acquire()
        .map_err(|_| err("capacity_exceeded", "config readers busy; refresh to retry"))?;
    let item = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let mut item = config_reader::read(&root, &q.path)?;
        item["root"] = Value::String(root.display().to_string());
        Ok::<_, String>(item)
    })
    .await
    .map_err(|_| err("internal_error", "config reader failed"))?
    .map_err(|message| err("invalid_request", message))?;
    if ctx.m.lock().candidate.config_revision != q.revision {
        return Err(changed());
    }
    Ok(envelope(&ctx.m, None, "success", vec![item]))
}
