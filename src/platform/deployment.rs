use std::path::PathBuf;

// Deployment root

pub const DEFAULT_ROOT_LINUX: &str = "/var/lib/deamon-watch";

pub const DEFAULT_ROOT_MACOS: &str = "/Library/Application Support/deamon-watch";

/// Installation-level configuration file naming the deployment root (optional).
pub const INSTALL_CONF: &str = "/etc/deamon-watch/deployment-root";

#[derive(Clone, Debug)]
pub struct DeploymentRoot {
    pub path: PathBuf,
    /// How the root was chosen (for diagnostics).
    pub source: &'static str,
}

/// Root selection precedence: `--root` (exported as `DW_ROOT` by the CLI) → `DW_ROOT` →
/// legacy `DW_ROOT` → install-level `/etc/deamon-watch/deployment-root` → the
/// platform default. Any directory may be used; uniqueness of the resident manager is
/// enforced by `manager.lock` *inside* the chosen root (one manager per root). Clients must
/// use the same root as the manager. Relative paths are made absolute against the cwd.
pub fn deployment_root() -> DeploymentRoot {
    for (var, src) in [("DW_ROOT", "env:DW_ROOT"), ("DW_ROOT", "env:DW_ROOT")] {
        if let Ok(p) = std::env::var(var)
            && !p.is_empty()
        {
            return DeploymentRoot {
                path: absolutize(&p),
                source: src,
            };
        }
    }
    if let Ok(s) = std::fs::read_to_string(INSTALL_CONF) {
        let s = s.trim();
        if !s.is_empty() {
            return DeploymentRoot {
                path: absolutize(s),
                source: INSTALL_CONF,
            };
        }
    }
    let p = if cfg!(target_os = "macos") { DEFAULT_ROOT_MACOS } else { DEFAULT_ROOT_LINUX };
    DeploymentRoot {
        path: PathBuf::from(p),
        source: "default",
    }
}

fn absolutize(p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        std::env::current_dir().map(|d| d.join(&pb)).unwrap_or(pb)
    }
}
