use std::path::{Path, PathBuf};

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
