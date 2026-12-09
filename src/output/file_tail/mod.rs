//! File discovery and bounded, identity-based readers for one logical log source.

mod scan;
mod state;
mod tailer;

pub use tailer::{spawn_file_set_tailer, spawn_file_tailer};

#[cfg(test)]
mod tests;
