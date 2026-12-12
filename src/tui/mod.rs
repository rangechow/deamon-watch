//! Terminal UI (Ratatui/crossterm). All state comes from the manager via the client SDK;
//! the UI never executes business actions locally.
//!
//! Threads: the UI thread owns rendering and input; a background Tokio runtime performs
//! API calls and streams and delivers results over channels.

mod attach;
mod background;
mod inbox;
mod screen;
mod ui;

pub use attach::attach_cli;
pub use ui::{run, run_with_session};
