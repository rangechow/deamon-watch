//! Manager lifecycle: bootstrap (deployment lease → project lease → state), reconciliation
//! of the previous run, normal exit, config apply handoff (detached helper / foreground exec).

mod apply;
mod config_io;
mod deployment;
mod handoff;
mod log_limits;
mod reconcile;
mod reload;
mod shutdown;
mod sidecars;
mod signals;
mod startup;
mod tools;

pub use apply::{preview_apply, submit_apply};
pub(crate) use config_io::blocking as config_worker;
pub use deployment::{DeploymentRecord, Discovery, Paths, ensure_deployment, init_deployment, read_discovery, scope};
pub use handoff::handoff_helper_main;
pub use reload::{preview_reload, submit_reload};
pub use shutdown::{begin_exit, recover_from_failed_exit, run_apply, run_exit};
pub(crate) use sidecars::initial_allowed as sidecar_initial_allowed;
pub use signals::begin_signal_exit;
pub use startup::{BootError, BootOpts, Handoff, serve, spawn_detached_manager};
pub(crate) use tools::reverify_tools;
pub use tools::{finish_tool_record, start_tool, tool_housekeeping};
