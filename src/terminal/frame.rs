use super::{ScreenDelta, ScreenSnapshot};
use serde::{Deserialize, Serialize};

/// Server → client frames.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermFrame {
    Snapshot { snapshot: ScreenSnapshot },
    Delta { delta: ScreenDelta },
    Status { status: String, code: Option<i32> },
    Lease { granted: bool, owner: Option<String>, generation: u64 },
    Error { message: String },
}

/// Client → server frames. `data_b64` is standard base64 (see [`super::decode_b64`]).
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TermClientFrame {
    AcquireLease,
    ReleaseLease,
    Input { seq: u64, data_b64: String },
    Resize { cols: u16, rows: u16 },
    Resync,
}
