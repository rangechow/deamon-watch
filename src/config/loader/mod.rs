//! Explicit file list → presence-aware merge → resolve env/paths → typed validation.

mod action_template;
mod checks;
mod command;
mod configs;
mod daemon;
mod defaults;
mod diagnostics;
mod environment;
mod fields;
mod load;
mod logs;
mod merge;
mod paths;
mod pid_file;
mod project;
mod sequences;
mod service;
mod service_template;
mod state_hooks;
mod tools_and_actions;
mod validate;

pub use diagnostics::{ConfigError, ConfigErrors, MAX_ERRORS};
pub use environment::{interpolate, parse_env_file};
pub(crate) use load::inherited_environment;
pub use load::{LoadOptions, MAX_FILE_BYTES, MAX_FILES, load};
pub use merge::merge;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod logs_tests;

#[cfg(test)]
mod configs_tests;

#[cfg(test)]
mod log_defaults_tests;

#[cfg(test)]
mod command_schema_tests;

#[cfg(test)]
mod defaults_tests;

#[cfg(test)]
mod service_template_tests;

#[cfg(test)]
mod service_context_tests;

#[cfg(test)]
mod state_hooks_tests;

#[cfg(test)]
mod pid_glob_tests;

#[cfg(test)]
mod sidecar_tests;
