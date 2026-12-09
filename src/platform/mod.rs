//! Platform adapters: process birth identity, signals, locks, deployment root.

mod deployment;
mod domain;
mod domain_discovery;
#[cfg(target_os = "linux")]
mod linux_proc;
mod lock;
#[cfg(target_os = "macos")]
mod macos_proc;
mod process;
mod resources;

pub use deployment::{DEFAULT_ROOT_LINUX, DEFAULT_ROOT_MACOS, DeploymentRoot, EXECUTABLE_CONF, INSTALL_CONF, deployment_root};
pub use domain::{DomainLease, DomainOwner, domain_lock_path, domain_owner};
pub use domain_discovery::{DomainDiscovery, PeerIdentity, domain_discovery_path, socket_peer};
pub use lock::{FileLock, lock_held, set_cloexec};
#[cfg(target_os = "macos")]
pub use process::boot_time;
pub use process::{
    OsIdentity, ProcInfo, ProcLookup, boot_generation, current_uid, escaped_descendants, group_alive, list_processes, proc_lookup, self_identity, signal_group,
    signal_verified, verify,
};
pub use resources::{ProcessSample, process_uptime_ms, sample_process};

#[cfg(test)]
mod tests;
