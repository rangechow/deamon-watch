//! Ordered stages within one admitted operation and one target claim.
//!
//! Stage boundaries enforce cancellation, deadlines and unresolved safety conditions. The
//! admission and terminal paths own recovery pauses; each stage commits its progress before
//! the next stage can begin.

mod guard;
mod progress;
mod runner;

pub(super) use runner::run_sequence;
