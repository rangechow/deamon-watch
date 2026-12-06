use serde::{Deserialize, Serialize};

/// Kind of stream a record came from.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Stdout,
    Stderr,
    Merged,
    File,
    Event,
}

/// One retained output record (one line or one chunk of an over-long line).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogRecord {
    pub source_id: String,
    /// Monotonic within the source, starting at 1.
    pub seq: u64,
    /// Manager receive time (unix ms).
    pub ts_ms: i64,
    pub stream: StreamKind,
    /// Optional generation (instance / file generation) tag.
    pub generation: Option<String>,
    pub text: String,
    /// True when this record is a chunk of a line longer than `max_line_bytes`.
    pub truncated: bool,
}

/// Frames delivered to a subscriber.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogFrame {
    Record {
        record: LogRecord,
    },
    /// Records `from_seq..=to_seq` will never be delivered to this subscriber.
    /// `reason` is `"evicted"` (history no longer retained) or `"overflow"`
    /// (subscriber queue full).
    Gap {
        source_id: String,
        from_seq: u64,
        to_seq: u64,
        reason: String,
    },
    /// The source was closed; no more frames follow.
    End {
        source_id: String,
        last_seq: u64,
    },
    Error {
        message: String,
    },
}

/// Approximate per-record overhead used for history byte accounting.
pub(crate) const RECORD_OVERHEAD: u64 = 64;

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
