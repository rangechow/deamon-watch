use crate::config::yaml::Loc;
use serde::Serialize;
use std::fmt;

pub const MAX_ERRORS: usize = 50;

#[derive(Debug, Clone, Serialize)]
pub struct ConfigError {
    pub code: &'static str,
    pub location: Option<String>,
    pub field: String,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(l) = &self.location {
            write!(f, "{l}: ")?;
        }
        if !self.field.is_empty() {
            write!(f, "{}: ", self.field)?;
        }
        write!(f, "{} [{}]", self.message, self.code)
    }
}

#[derive(Debug)]
pub struct ConfigErrors(pub Vec<ConfigError>);

impl fmt::Display for ConfigErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, e) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigErrors {}

pub(super) struct Ctx {
    pub(super) errors: Vec<ConfigError>,
    /// partial mode: a single layer, missing required fields are allowed
    pub(super) partial: bool,
}

impl Ctx {
    pub(super) fn err(&mut self, code: &'static str, loc: Option<&Loc>, field: &str, msg: impl Into<String>) {
        if self.errors.len() >= MAX_ERRORS {
            return;
        }
        self.errors.push(ConfigError {
            code,
            location: loc.map(|l| l.to_string()),
            field: field.to_string(),
            message: msg.into(),
        });
    }
}
