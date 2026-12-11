use std::path::{Component, Path, PathBuf};

// Resolution context

pub(super) struct Res {
    pub(super) root: PathBuf,
}

impl Res {
    pub(super) fn path(&self, base: &Path, p: &str) -> PathBuf {
        let pb = PathBuf::from(p);
        if pb.is_absolute() { pb } else { normalize(&base.join(pb)) }
    }
}

pub(super) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn has_glob(value: &str) -> bool {
    value.contains(['*', '?', '[', ']'])
}

/// Resolve a validated glob without turning the literal working directory into a pattern
/// or normalizing away wildcard directory constraints.
pub(super) fn resolve_glob(cwd: &Path, value: &str) -> Result<PathBuf, String> {
    glob::Pattern::new(value).map_err(|error| format!("invalid glob pattern: {error}"))?;
    let path = Path::new(value);
    let mut glob_seen = false;
    for component in path.components() {
        match component {
            Component::ParentDir if glob_seen => return Err("'..' is only allowed before the first glob component".into()),
            Component::Normal(name) if has_glob(&name.to_string_lossy()) => glob_seen = true,
            _ => {}
        }
    }
    if path.is_absolute() {
        Ok(normalize(path))
    } else {
        let cwd = cwd.to_str().ok_or("glob patterns require a UTF-8 service working directory")?;
        Ok(normalize(&PathBuf::from(glob::Pattern::escape(cwd)).join(value)))
    }
}
