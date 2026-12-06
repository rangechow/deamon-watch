//! Service adapters: foreground (direct child) and daemon (dw-script-v1 / pid file),
//! gated execution of mutating commands, instance identity cross-checks.

mod daemon;
mod foreground;
mod gate;
mod inspection;
mod request;
mod service;
mod simple;

pub use daemon::daemon_simple_action;
pub use gate::{Fence, GatedResult, bump_fence, consume_attempt, fence_of, run_gated, run_hooks, write_request_file};
pub use inspection::{Inspected, inspect_daemon, record_inspection};
pub use service::{start_blockers, start_service, stop_service, uid_of};
pub(crate) use simple::parse_script_response;
