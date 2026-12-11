//! Configuration: explicit YAML layers, presence-aware merge, strict validation, frozen candidates.

pub mod loader;
pub mod model;
pub(crate) mod runtime_template;
mod selection;
mod view;
pub mod yaml;

#[cfg(test)]
mod compatibility_tests;

#[cfg(test)]
mod selection_tests;

pub use loader::{ConfigError, ConfigErrors, LoadOptions, load};
pub use model::*;
