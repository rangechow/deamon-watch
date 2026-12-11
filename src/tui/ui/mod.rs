//! Frontend display state, keyboard workflows, asynchronous runtime and rendering.
mod input;
mod menu;
mod popup;
mod render;
mod run;
mod services;
mod state;
#[cfg(test)]
mod tests;

use crate::tui::background::Cmd;
pub use run::{run, run_with_session};
use state::{Focus, Ui, live_color};
