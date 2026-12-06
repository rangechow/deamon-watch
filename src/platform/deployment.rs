use std::path::{Path, PathBuf};

// Deployment root

pub const DEFAULT_ROOT_LINUX: &str = "/var/lib/deamon-watch";

pub const DEFAULT_ROOT_MACOS: &str = "/Library/Application Support/deamon-watch";

/// Installation-level configuration file naming the deployment root (optional).
pub const INSTALL_CONF: &str = "/etc/deamon-watch/deployment-root";

/// Optional deployment-root pointer beside the actual executable (symlinks resolved).
pub const EXECUTABLE_CONF: &str = "deployment-root";

#[derive(Clone, Debug)]
pub struct DeploymentRoot {
    pub path: PathBuf,
    /// How the root was chosen (for diagnostics).
    pub source: &'static str,
}

/// Root selection precedence: `--root` (exported as `DW_ROOT` by the CLI) → `DW_ROOT` →
/// executable-local `deployment-root` → install-level `/etc/deamon-watch/deployment-root` → the
/// platform default. Any directory may be used; uniqueness of the resident manager is
/// enforced by `manager.lock` *inside* the chosen root (one manager per root). Clients must
/// use the same root as the manager. Executable-local relative paths are resolved against
/// the executable's directory; other relative paths are made absolute against the cwd.
/// Missing, unreadable or empty pointer files are ignored.
pub fn deployment_root() -> DeploymentRoot {
    if let Ok(p) = std::env::var("DW_ROOT")
        && !p.is_empty()
    {
        return DeploymentRoot {
            path: absolutize(&p),
            source: "env:DW_ROOT",
        };
    }
    if let Ok(exe) = std::env::current_exe().map(|exe| exe.canonicalize().unwrap_or(exe))
        && let Some(dir) = exe.parent()
        && let Some(path) = root_from_file(&dir.join(EXECUTABLE_CONF), dir)
    {
        return DeploymentRoot {
            path,
            source: "exe:deployment-root",
        };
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

fn root_from_file(file: &Path, base: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    let path = text.trim();
    (!path.is_empty()).then(|| base.join(path))
}

fn absolutize(p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        std::env::current_dir().map(|d| d.join(&pb)).unwrap_or(pb)
    }
}
