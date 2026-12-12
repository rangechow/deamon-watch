//! Command line interface (clap). All business control goes through the local API.

mod args;
mod diagnostics;
mod dispatch;
mod entry;
mod local;
mod logs;
mod manager;
mod reload;
mod render;
mod request;
mod service_verb;
mod sessions;
mod startup;
mod task_params;
mod tools;

pub use args::{
    Cli, Cmd, Common, CommonOnly, ConfigCmd, DeploymentCmd, DiagCmd, InstancesCmd, InternalHandoff, InternalServe, LaunchArgs, LaunchTarget, LogsArgs,
    ManagerCmd, OpCmd, RecoveryCmd, ServiceCmd, SessionCmd, StartArgs, StateCmd, SupCmd, TargetArgs, TaskCmd, ToolCmd, TuiArgs, WaitArgs,
};
pub use entry::main;
pub use logs::escape_ctrl;
pub use render::{Out, render_services};
pub use request::urlencode;
