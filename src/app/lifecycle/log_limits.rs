//! Estimate logging demand without opening files or traversing users' directories.

use crate::app::Core;
use crate::config::ProjectConfig;
use crate::output::fd_budget::{self, MAX_OPEN_PER_SOURCE};

#[derive(serde::Serialize)]
pub(super) struct LogFdPlan {
    #[serde(flatten)]
    limits: fd_budget::Limits,
    fixed_paths: usize,
    file_sets: usize,
    pub warning: Option<String>,
}

pub(super) fn preflight(c: &Core, cfg: &ProjectConfig) -> LogFdPlan {
    let limits = fd_budget::limits();
    // Sidecars join the management scope on configuration publication.
    let mut fixed_paths = 0;
    let mut file_sets = 0;
    for service in cfg.services.values().filter(|s| s.sidecar || c.svc(&s.id).is_some_and(|r| r.included)) {
        for log in &service.logs {
            if log.path.is_some() {
                fixed_paths += 1;
            } else {
                file_sets += 1;
            }
        }
    }
    let warning = (fixed_paths + file_sets * MAX_OPEN_PER_SOURCE > limits.reader_limit).then(|| {
        format!(
            "log sources may exceed the shared reader limit of {} (RLIMIT_NOFILE {}); excess reads will be deferred",
            limits.reader_limit, limits.soft_limit
        )
    });
    LogFdPlan {
        limits,
        fixed_paths,
        file_sets,
        warning,
    }
}
