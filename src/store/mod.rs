//! Local file store: project.json marker, state.json snapshots (single writer, temp file +
//! fsync + rename + dir fsync), bounded backups, content-addressed configs, receipts.

mod launch_args;
mod maintenance;
pub mod model;
mod snapshot;
mod writer;

pub use maintenance::{BackupInfo, CheckReport};
pub use snapshot::{CommitAck, CommitError, FORMAT_VERSION, LoadResult, MAX_BACKUPS, Migrated, ProjectMarker, Store};
pub(crate) use writer::WRITER_CAPACITY;
pub use writer::{CommitRequest, spawn_writer};

#[cfg(test)]
mod tests;
