use crate::app::M;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

// Errors and authorization

pub struct ApiError(StatusCode, String, pub(super) String, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"output_version": 1, "outcome": "error", "items": [], "operation_id": null, "error": {"code": self.1, "message": self.2, "retry_disposition": self.3}}))).into_response()
    }
}

pub fn err(code: &str, msg: impl Into<String>) -> ApiError {
    let (st, rd) = match code {
        "invalid_request" | "config_invalid" => (StatusCode::BAD_REQUEST, "requires_user_action"),
        "forbidden" => (StatusCode::FORBIDDEN, "none"),
        "not_found" => (StatusCode::NOT_FOUND, "none"),
        "conflict" | "superseded" | "stale_plan" | "stale_run" | "busy" | "confirmation_required" => (StatusCode::CONFLICT, "requires_user_action"),
        "request_expired" | "cursor_expired" => (StatusCode::GONE, "none"),
        "capacity_exceeded" => (StatusCode::TOO_MANY_REQUESTS, "retry_read"),
        "unsupported" => (StatusCode::UNPROCESSABLE_ENTITY, "none"),
        "storage_unavailable" | "manager_restricted" => (StatusCode::SERVICE_UNAVAILABLE, "query_original"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "none"),
    };
    ApiError(st, code.to_string(), msg.into(), rd)
}

pub(super) fn envelope(m: &M, op: Option<&str>, outcome: &str, items: Vec<Value>) -> Json<Value> {
    Json(
        json!({"output_version": 1, "project_id": m.ident.project_id, "manager_run_id": m.ident.manager_run_id, "operation_id": op, "outcome": outcome, "items": items, "error": null}),
    )
}
