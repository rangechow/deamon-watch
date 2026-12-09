//! Configuration: explicit YAML layers, presence-aware merge, strict validation, frozen candidates.

pub mod loader;
pub mod model;
mod view;
pub mod yaml;

#[cfg(test)]
mod compatibility_tests;

pub use loader::{ConfigError, ConfigErrors, LoadOptions, load};
pub use model::*;
