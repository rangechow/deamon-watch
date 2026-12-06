//! Configuration: explicit YAML layers, presence-aware merge, strict validation, frozen candidates.

pub mod loader;
pub mod model;
pub mod yaml;

pub use loader::{ConfigError, ConfigErrors, LoadOptions, load};
pub use model::*;
