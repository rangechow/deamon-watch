use super::startup::{BootError, berr};
use crate::platform::{self, FileLock, OsIdentity};
use crate::store::model::*;
use crate::util::{atomic_write, now_rfc3339, random_hex128};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeploymentRecord {
    pub deployment_id: String,
    pub scope: String,
    pub created_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Discovery {
    pub deployment_id: String,
    pub deployment_scope: String,
    pub project_id: String,
    pub store_id: String,
    pub manager_run_id: String,
    pub launch_mode: LaunchMode,
    pub pid: i32,
    pub process_identity: Option<OsIdentity>,
    pub read_socket: PathBuf,
    pub control_socket: PathBuf,
    pub build_version: String,
    pub config_revision: String,
    pub state_dir: PathBuf,
    pub diagnostics: PathBuf,
    pub published_at: String,
}

pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(root: &Path) -> Paths {
        Paths { root: root.to_path_buf() }
    }
    pub fn deployment(&self) -> PathBuf {
        self.root.join("deployment.json")
    }
    pub fn manager_lock(&self) -> PathBuf {
        self.root.join("manager.lock")
    }
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn discovery(&self) -> PathBuf {
        self.run_dir().join("discovery.json")
    }
    pub fn read_sock(&self) -> PathBuf {
        self.run_dir().join("read.sock")
    }
    pub fn control_sock(&self) -> PathBuf {
        self.run_dir().join("control.sock")
    }
    pub fn receipts(&self) -> PathBuf {
        self.root.join("receipts")
    }
    pub fn diag_log(&self) -> PathBuf {
        self.root.join("manager.log")
    }
    pub fn project_dir(&self, project: &str) -> PathBuf {
        self.root.join("projects").join(project)
    }
}

pub fn scope() -> String {
    if Path::new("/.dockerenv").exists() || std::env::var("container").is_ok() {
        "container".into()
    } else {
        "machine".into()
    }
}

/// Prepare (or verify) the deployment root. Never falls back to user/temp dirs.
pub fn ensure_deployment(paths: &Paths) -> Result<DeploymentRecord, BootError> {
    if !paths.root.is_dir() {
        return Err(berr(
            7,
            "deployment_not_ready",
            format!(
                "deployment root {} does not exist; run 'dw deployment init' with sufficient privileges (or pass --root / set DW_ROOT)",
                paths.root.display()
            ),
        ));
    }
    let probe = paths.root.join(format!(".w-{}", &random_hex128()[..8]));
    if std::fs::write(&probe, b"").is_err() {
        return Err(berr(
            8,
            "permission_denied",
            format!("deployment root {} is not writable by uid {}", paths.root.display(), platform::current_uid()),
        ));
    }
    let _ = std::fs::remove_file(&probe);
    if let Ok(b) = std::fs::read(paths.deployment()) {
        return serde_json::from_slice(&b).map_err(|e| berr(7, "deployment_corrupt", format!("deployment.json: {e}")));
    }
    Err(berr(
        7,
        "deployment_not_ready",
        format!("{} missing; run 'dw deployment init'", paths.deployment().display()),
    ))
}

pub fn init_deployment(paths: &Paths) -> Result<DeploymentRecord, String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&paths.root)
        .map_err(|e| format!("{}: {e}", paths.root.display()))?;
    for d in [paths.run_dir(), paths.receipts(), paths.root.join("projects")] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&d)
            .map_err(|e| format!("{}: {e}", d.display()))?;
    }
    if let Ok(b) = std::fs::read(paths.deployment()) {
        return serde_json::from_slice(&b).map_err(|e| e.to_string());
    }
    let rec = DeploymentRecord {
        deployment_id: format!("dep-{}", &random_hex128()[..16]),
        scope: scope(),
        created_at: now_rfc3339(),
    };
    atomic_write(&paths.deployment(), &serde_json::to_vec_pretty(&rec).unwrap(), 0o644).map_err(|e| e.to_string())?;
    // stable lock anchor
    let _ = FileLock::try_acquire(&paths.manager_lock());
    Ok(rec)
}

pub fn read_discovery(paths: &Paths) -> Option<Discovery> {
    std::fs::read(paths.discovery()).ok().and_then(|b| serde_json::from_slice(&b).ok())
}
