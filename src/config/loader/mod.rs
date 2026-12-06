//! Explicit file list → presence-aware merge → resolve env/paths → typed validation.

mod command;
mod diagnostics;
mod environment;
mod fields;
mod load;
mod merge;
mod paths;
mod project;
mod service;
mod tools_and_actions;
mod validate;

pub use diagnostics::{ConfigError, ConfigErrors, MAX_ERRORS};
pub use environment::{interpolate, parse_env_file};
pub use load::{LoadOptions, MAX_FILE_BYTES, MAX_FILES, load};
pub use merge::merge;

#[cfg(test)]
mod tests;
