//! Local HTTP/JSON API over two Unix domain sockets (read / control), with per-request
//! capability checks based on the peer's OS credentials.

mod auth;
mod config;
mod config_files;
mod config_reader;
mod logs;
mod manager;
mod operations;
mod response;
mod server;
mod sessions;
mod status;
mod tools;

pub use auth::{Cap, Entry, Peer};
pub use response::{ApiError, err};
pub use server::{ApiHandle, Ctx, start};
