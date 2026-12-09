//! Tool terminal (PTY) owned by the manager.
//!
//! One [`TerminalTask`] owns: the PTY master, a single blocking reader
//! thread that parses every byte into one `vt100::Parser` (whether or not
//! any client is attached), a single writer thread that serializes human
//! input (guarded by an input lease) and terminal-query replies, and a
//! single exit-waiter thread.
//!
//! Clients get [`ScreenSnapshot`] / [`ScreenDelta`] projections via an
//! [`AttachHandle`], which also implements the `retain_output=false`
//! projection (see [`TerminalTask::attach`]).

mod b64;
mod frame;
mod gate;
mod screen;
mod task;

pub use b64::{decode_b64, encode_b64};
pub use frame::{TermClientFrame, TermFrame};
pub use gate::{PreparedTool, TOOL_GATE_SUBCOMMAND, prepare_tool, tool_gate_main};
pub use screen::{Cell, ScreenDelta, ScreenSnapshot};
pub use task::{AttachHandle, InputError, InputLease, LeaseError, TaskStatus, TerminalTask, ToolSpec, spawn_tool};

#[cfg(test)]
mod tests;
