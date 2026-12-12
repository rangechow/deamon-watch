use super::auth::{Entry, Peer};
use super::config::{config, config_apply, config_preview, config_reload, config_reload_preview};
use super::config_files::config_files;
use super::logs::{events, log_sources, logs};
use super::manager::{manager_recover, shutdown, storage_retry};
use super::operations::{cancel_op, get_op, get_request, list_ops, list_suppressions, plans, recovery, release_suppression, submit};
use super::sessions::{create_session, end_session, list_sessions, resume_session, session_activity};
use super::status::{conditions, dependencies, health, hello, services, verbs};
use super::tools::{attach_tool, get_tool, list_tools, start_tool, stop_tool};
use crate::app::M;
use axum::Router;
use axum::routing::{get, post};
use std::time::Duration;

#[derive(Clone)]
pub struct Ctx {
    pub m: M,
    pub entry: Entry,
}

pub struct ApiHandle {
    tasks: Vec<tokio::task::JoinHandle<()>>,
    stop: tokio_util::sync::CancellationToken,
}

impl ApiHandle {
    pub async fn stop(self) {
        self.stop.cancel();
        for t in self.tasks {
            let _ = tokio::time::timeout(Duration::from_secs(3), t).await;
        }
    }
}

pub async fn start(m: M) -> Result<ApiHandle, String> {
    let stop = tokio_util::sync::CancellationToken::new();
    let mut tasks = vec![];
    for (entry, path) in [(Entry::Read, m.ident.read_socket.clone()), (Entry::Control, m.ident.control_socket.clone())] {
        let l = tokio::net::UnixListener::bind(&path).map_err(|e| format!("bind {}: {e}", path.display()))?;
        use std::os::unix::fs::PermissionsExt;
        // Access is decided per request from peer credentials; the socket files are
        // world-connectable so that authorized other users can reach them.
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
        let app = router(Ctx { m: m.clone(), entry });
        let st = stop.clone();
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(l, app.into_make_service_with_connect_info::<Peer>())
                .with_graceful_shutdown(async move { st.cancelled().await })
                .await;
        }));
    }
    Ok(ApiHandle { tasks, stop })
}

fn router(ctx: Ctx) -> Router {
    Router::new()
        .route("/v1/hello", get(hello))
        .route("/v1/health", get(health))
        .route("/v1/services", get(services))
        .route("/v1/service-verbs", get(verbs))
        .route("/v1/dependencies", get(dependencies))
        .route("/v1/config", get(config))
        .route("/v1/config-files", get(config_files))
        .route("/v1/config/preview", post(config_preview))
        .route("/v1/config/apply", post(config_apply))
        .route("/v1/config/reload-preview", post(config_reload_preview))
        .route("/v1/config/reload", post(config_reload))
        .route("/v1/plans", post(plans))
        .route("/v1/operations", get(list_ops).post(submit))
        .route("/v1/operations/{id}", get(get_op))
        .route("/v1/operations/{id}/cancel", post(cancel_op))
        .route("/v1/requests/{id}", get(get_request))
        .route("/v1/conditions", get(conditions))
        .route("/v1/recovery/{verb}", post(recovery))
        .route("/v1/suppressions", get(list_suppressions))
        .route("/v1/suppressions/{id}/release", post(release_suppression))
        .route("/v1/logs", get(log_sources))
        .route("/v1/logs/{source}", get(logs))
        .route("/v1/events", get(events))
        .route("/v1/tools", get(list_tools).post(start_tool))
        .route("/v1/tools/{id}", get(get_tool))
        .route("/v1/tools/{id}/stop", post(stop_tool))
        .route("/v1/tools/{id}/attach", get(attach_tool))
        .route("/v1/frontend-sessions", get(list_sessions).post(create_session))
        .route("/v1/frontend-sessions/{id}", get(resume_session).delete(end_session))
        .route("/v1/frontend-sessions/{id}/activity", post(session_activity))
        .route("/v1/manager/shutdown", post(shutdown))
        .route("/v1/manager/storage/retry", post(storage_retry))
        .route("/v1/manager/recover", post(manager_recover))
        .with_state(ctx)
}
