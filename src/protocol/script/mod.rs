//! Versioned script requests and strict response parsing.

mod response;
mod simple;
mod types;

pub use response::parse_response;
pub use simple::{SimpleResponse, parse_simple_response};
pub use types::{
    ActionData, ActionResult, CheckData, Effect, Evidence, InspectData, Liveness, MAX_RESPONSE_BYTES, PROTOCOL, Request, Response, ResponseData, ScriptAction,
    Verdict, WireError, WireInstance, WireMember,
};

pub const SIMPLE_PROTOCOL: &str = "dw-script-v2";

#[cfg(test)]
mod tests;
