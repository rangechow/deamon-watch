//! Client SDK: discovery, handshake, HTTP/1.1 over UDS, capability-separated connections.

mod error;
mod http;
mod session;

pub use error::ClientError;
pub use http::raw;
pub use session::{Client, discover};
