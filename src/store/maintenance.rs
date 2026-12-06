use super::snapshot::{LoadResult, ProjectMarker, Store};
use crate::util::{atomic_write, now_rfc3339};
use serde::Serialize;
use std::path::{Path, PathBuf};

// Offline repair (run without a manager, under both locks)

#[derive(Debug, Serialize)]
pub struct CheckReport {
    pub state_dir: PathBuf,
    pub marker: Option<ProjectMarker>,
    pub state: String,
    pub revision: Option<u64>,
    pub backups: Vec<BackupInfo>,
    pub temp_files: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct BackupInfo {
    pub file: String,
    pub revision: Option<u64>,
    pub valid: bool,
    pub error: Option<String>,
}

impl Store {
    /// Read-only diagnosis of a project state directory.
    pub fn check(dir: &Path, project_id: &str) -> CheckReport {
        let marker: Option<ProjectMarker> = std::fs::read(Self::marker_path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let (state, revision) = match Self::load(dir, project_id) {
            LoadResult::New => ("new (no state yet)".to_string(), None),
            LoadResult::Loaded { revision, .. } => ("ok".to_string(), Some(revision)),
            LoadResult::NeedsMigration { from, revision, .. } => (format!("older format {from}; migration pending"), Some(revision)),
            LoadResult::Restricted(r) => (format!("unusable: {r}"), None),
        };
        let mut backups = vec![];
        if let (Ok(rd), Some(mk)) = (std::fs::read_dir(dir.join("backups")), &marker) {
            let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            files.sort();
            for f in files {
                let r = Self::read_state(&f, mk);
                backups.push(BackupInfo {
                    file: f.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    revision: r.as_ref().ok().map(|x| x.1),
                    valid: r.is_ok(),
                    error: r.err(),
                });
            }
        }
        let temp_files = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with(".state.json.tmp-"))
                    .collect()
            })
            .unwrap_or_default();
        CheckReport {
            state_dir: dir.to_path_buf(),
            marker,
            state,
            revision,
            backups,
            temp_files,
        }
    }

    /// Explicitly promote a validated backup to the authoritative state.json. The current
    /// (damaged or not) state.json is preserved next to it. Never automatic.
    pub fn restore_backup(dir: &Path, project_id: &str, backup_file: &str) -> Result<String, String> {
        let marker: ProjectMarker = serde_json::from_slice(&std::fs::read(Self::marker_path(dir)).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if marker.project_id != project_id {
            return Err("project mismatch".into());
        }
        let src = dir.join("backups").join(backup_file);
        let (_, rev, _) = Self::read_state(&src, &marker).map_err(|e| format!("backup invalid: {e}"))?;
        let cur = Self::state_path(dir);
        let kept = if cur.exists() {
            let k = dir.join(format!("state.json.replaced-{}", now_rfc3339().replace(':', "")));
            std::fs::rename(&cur, &k).map_err(|e| e.to_string())?;
            Some(k)
        } else {
            None
        };
        let bytes = std::fs::read(&src).map_err(|e| e.to_string())?;
        atomic_write(&cur, &bytes, 0o600).map_err(|e| e.to_string())?;
        Ok(format!(
            "restored revision {rev} from {backup_file}{}",
            kept.map(|k| format!("; previous state.json kept as {}", k.display())).unwrap_or_default()
        ))
    }

    /// Explicitly discard all control state of a project and start from an empty state on
    /// the next start. The old directory is moved aside, not deleted.
    pub fn reinit(dir: &Path) -> Result<PathBuf, String> {
        let aside = dir.with_file_name(format!(
            "{}.discarded-{}",
            dir.file_name().unwrap_or_default().to_string_lossy(),
            now_rfc3339().replace(':', "")
        ));
        std::fs::rename(dir, &aside).map_err(|e| e.to_string())?;
        Ok(aside)
    }
}
