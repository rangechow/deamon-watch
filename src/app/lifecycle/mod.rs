//! Manager lifecycle: bootstrap (deployment lease → project lease → state), reconciliation
//! of the previous run, normal exit, config apply handoff (detached helper / foreground exec).

mod apply;
mod deployment;
mod handoff;
mod reconcile;
mod shutdown;
mod startup;
mod tools;

pub use apply::{preview_apply, submit_apply};
pub use deployment::{DeploymentRecord, Discovery, Paths, ensure_deployment, init_deployment, read_discovery, scope};
pub use handoff::handoff_helper_main;
pub use shutdown::{begin_exit, recover_from_failed_exit, run_apply, run_exit};
pub use startup::{BootError, BootOpts, Handoff, serve, spawn_detached_manager};
pub(crate) use tools::reverify_tools;
pub use tools::{finish_tool_record, start_tool, tool_housekeeping};
