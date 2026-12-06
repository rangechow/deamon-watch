use serde_json::Value;

#[derive(Debug)]
pub enum ClientError {
    /// No manager in this deployment.
    NotRunning(String),
    /// Connection / identity / compatibility problems.
    Connect(String),
    /// Server returned an error envelope.
    Api { status: u16, code: String, message: String, body: Value },
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning(s) => write!(f, "no manager running: {s}"),
            ClientError::Connect(s) => write!(f, "connection error: {s}"),
            ClientError::Api { code, message, .. } => write!(f, "{message} ({code})"),
        }
    }
}

impl ClientError {
    pub fn exit_code(&self) -> i32 {
        match self {
            ClientError::NotRunning(_) | ClientError::Connect(_) => 7,
            ClientError::Api { code, .. } => match code.as_str() {
                "invalid_request" | "config_invalid" | "not_found" => 2,
                "forbidden" | "conflict" | "stale_plan" | "stale_run" | "busy" | "capacity_exceeded" => 8,
                "request_expired" | "storage_unavailable" | "manager_restricted" => 6,
                "unsupported" => 1,
                _ => 1,
            },
        }
    }
}
