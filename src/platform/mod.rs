//! Platform adapters: process birth identity, signals, locks, deployment root.

mod deployment;
mod lock;
mod process;
mod resources;

pub use deployment::{DEFAULT_ROOT_LINUX, DEFAULT_ROOT_MACOS, DeploymentRoot, EXECUTABLE_CONF, INSTALL_CONF, deployment_root};
pub use lock::{FileLock, lock_held, set_cloexec};
#[cfg(target_os = "macos")]
pub use process::boot_time;
pub use process::{
    OsIdentity, ProcInfo, ProcLookup, current_uid, escaped_descendants, group_alive, list_processes, proc_lookup, self_identity, signal_group, signal_verified,
    verify,
};
pub use resources::{ProcessSample, sample_process};

#[cfg(test)]
mod tests;
