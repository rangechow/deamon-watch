//! Output module: business logs, action output and manager events.
//!
//! * [`LogHub`] owns a set of [`LogSource`]s keyed by `source_id`.
//! * Each [`LogSource`] keeps a bounded history (bytes + records) with a
//!   monotonic `seq` (starting at 1) and fans out live records to bounded
//!   per-subscriber queues.  Producers are never blocked by slow readers:
//!   overflow drops records for that subscriber only and is reported to it
//!   as a [`LogFrame::Gap`] before any later data.
//! * [`spawn_pipe_reader`] drains an `AsyncRead` (stdout/stderr pipes).
//! * [`spawn_file_tailer`] follows a log file by identity across rename
//!   rotation and truncation.

mod decode;
pub mod diag;
pub mod disk;
pub(crate) mod fd_budget;
mod file_tail;
mod reader;
mod record;
mod source;

pub use decode::{DecodedLine, LineDecoder};
pub use diag::{DiagLimits, DiagState, rotate_if_needed};
pub use file_tail::{spawn_file_set_tailer, spawn_file_tailer};
pub use reader::{PipeReadResult, spawn_pipe_reader};
pub use record::{LogFrame, LogRecord, StreamKind};
pub(crate) use record::{RECORD_OVERHEAD, now_ms};
pub use source::{HistoryPage, LogHub, LogLimits, LogSource, LogSubscription, SourceInfo};

#[cfg(test)]
mod tests;
