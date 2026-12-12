use super::model::State;
use crate::util::{atomic_write, full_sync, now_rfc3339, random_hex128, sha256_hex, sync_dir};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FORMAT_VERSION: u32 = 4;

pub const MAX_BACKUPS: usize = 5;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectMarker {
    pub format_version: u32,
    pub project_id: String,
    pub store_id: String,
    pub deployment_id: String,
    pub created_at: String,
}

#[derive(Serialize)]
struct EnvelopeOut<'a> {
    format_version: u32,
    project_id: &'a str,
    store_id: &'a str,
    revision: String,
    previous_revision: String,
    commit_id: &'a str,
    saved_at: String,
    payload_bytes: u64,
    payload_sha256: String,
    payload: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeIn<'a> {
    format_version: u32,
    project_id: String,
    store_id: String,
    revision: String,
    previous_revision: String,
    commit_id: String,
    #[allow(dead_code)]
    saved_at: String,
    payload_bytes: u64,
    payload_sha256: String,
    #[serde(borrow)]
    payload: &'a RawValue,
}

#[derive(Debug, Clone)]
pub struct CommitAck {
    pub revision: u64,
    pub commit_id: String,
    /// Serialized payload size, so the coordinator can track the snapshot budget.
    pub payload_bytes: u64,
}

struct PendingCommit {
    reason: String,
    ack: CommitAck,
    payload_sha256: String,
}

#[derive(Debug, Clone)]
pub enum CommitError {
    /// The authoritative file was provably not replaced.
    Rejected(String),
    /// Replacement may have happened but durability/notification is unknown.
    Unknown(String),
}

impl std::fmt::Display for CommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommitError::Rejected(s) => write!(f, "commit rejected: {s}"),
            CommitError::Unknown(s) => write!(f, "commit result unknown: {s}"),
        }
    }
}

#[derive(Debug)]
pub enum LoadResult {
    New,
    Loaded {
        state: Box<State>,
        revision: u64,
        commit_id: String,
    },
    /// An older `format_version` that can be upgraded in place (under both locks, before any
    /// business is started). The raw envelope is kept for the migration.
    NeedsMigration {
        from: u32,
        state: Box<State>,
        revision: u64,
    },
    Restricted(String),
}

/// A completed in-place migration.
#[derive(Debug, Clone)]
pub struct Migrated {
    pub from: u32,
    pub to: u32,
    pub backup: PathBuf,
}

/// Project store rooted at a state directory. Only the lease holder may construct a writer.
pub struct Store {
    pub dir: PathBuf,
    pub project_id: String,
    pub store_id: String,
    revision: u64,
    max_bytes: u64,
    /// When set, the last commit's outcome is unknown; further commits are refused.
    unknown: Option<PendingCommit>,
    #[cfg(test)]
    pub(super) fail_directory_syncs: usize,
}

const PROJECT_DIRS: &[&str] = &["backups", "configs", "receipts", "invocations", "output", "events"];

/// Confirm a missing project really is new. Empty scaffolding (including the lock)
/// is expected during first startup. Errors inspecting old data are never absence.
fn has_project_records(dir: &Path) -> std::io::Result<bool> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("state") || name.starts_with(".state.json.tmp-") || name.starts_with(".project.json.tmp-") || name == "project.json" {
            return Ok(true);
        }
        if PROJECT_DIRS.contains(&name.as_ref()) && std::fs::read_dir(entry.path())?.next().transpose()?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Store {
    pub fn state_path(dir: &Path) -> PathBuf {
        dir.join("state.json")
    }
    pub fn marker_path(dir: &Path) -> PathBuf {
        dir.join("project.json")
    }

    pub fn ensure_dirs(dir: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        for sub in std::iter::once("").chain(PROJECT_DIRS.iter().copied()) {
            let p = dir.join(sub);
            if !p.exists() {
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&p)?;
            }
        }
        Ok(())
    }

    /// Load the marker and state. Distinguishes a brand new directory from damaged state.
    pub fn load(dir: &Path, project_id: &str) -> LoadResult {
        let mp = Self::marker_path(dir);
        let sp = Self::state_path(dir);
        let (marker_exists, state_exists) = match (mp.try_exists(), sp.try_exists()) {
            (Ok(marker), Ok(state)) => (marker, state),
            (Err(error), _) | (_, Err(error)) => return LoadResult::Restricted(format!("cannot inspect project state: {error}")),
        };
        if !marker_exists && !state_exists {
            return match has_project_records(dir) {
                Ok(false) => LoadResult::New,
                Ok(true) => LoadResult::Restricted("project marker missing but other state records exist".into()),
                Err(error) => LoadResult::Restricted(format!("cannot rule out prior project state: {error}")),
            };
        }
        if !marker_exists {
            return LoadResult::Restricted("state.json exists without project.json marker".into());
        }
        let marker: ProjectMarker = match std::fs::read(&mp)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
        {
            Ok(m) => m,
            Err(e) => return LoadResult::Restricted(format!("project.json unreadable: {e}")),
        };
        if marker.format_version > FORMAT_VERSION {
            return LoadResult::Restricted(format!("unknown newer store format {}", marker.format_version));
        }
        if marker.project_id != project_id {
            return LoadResult::Restricted(format!("state directory belongs to project '{}', not '{}'", marker.project_id, project_id));
        }
        if !state_exists {
            return LoadResult::Restricted("project.json exists but state.json is missing (interrupted initialization or deleted state)".into());
        }
        // Older formats are parsed leniently enough to be upgraded; a newer one is refused
        // (never written by us) and anything unreadable is restricted.
        match Self::read_state_versioned(&sp, &marker, None) {
            Ok((state, revision, commit_id, ver)) if ver == FORMAT_VERSION => LoadResult::Loaded {
                state: Box::new(state),
                revision,
                commit_id,
            },
            Ok((state, revision, _, ver)) => LoadResult::NeedsMigration {
                from: ver,
                state: Box::new(state),
                revision,
            },
            Err(e) => LoadResult::Restricted(e),
        }
    }

    /// Like [`read_state`](Self::read_state) but accepts older format versions so that the
    /// caller can migrate them. Payload integrity is still enforced.
    fn read_state_versioned(path: &Path, marker: &ProjectMarker, expected: Option<&PendingCommit>) -> Result<(State, u64, String, u32), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("state.json unreadable: {e}"))?;
        let env: EnvelopeIn = serde_json::from_slice(&bytes).map_err(|e| format!("state.json corrupt: {e}"))?;
        if env.format_version > FORMAT_VERSION {
            return Err(format!("unsupported state format {}", env.format_version));
        }
        if env.project_id != marker.project_id || env.store_id != marker.store_id {
            return Err("state.json project/store identity mismatch".into());
        }
        let raw = env.payload.get().as_bytes();
        if raw.len() as u64 != env.payload_bytes || sha256_hex(raw) != env.payload_sha256 {
            return Err("state.json payload integrity check failed".into());
        }
        let revision: u64 = env.revision.parse().map_err(|_| "bad revision")?;
        let prev: u64 = env.previous_revision.parse().map_err(|_| "bad previous_revision")?;
        if revision == 0 || prev.checked_add(1) != Some(revision) {
            return Err("state.json revision chain invalid".into());
        }
        if let Some(pending) = expected
            && (revision != pending.ack.revision
                || env.commit_id != pending.ack.commit_id
                || env.format_version != FORMAT_VERSION
                || env.payload_sha256 != pending.payload_sha256)
        {
            return Err("state.json does not match the unresolved commit".into());
        }
        let state: State = serde_json::from_slice(raw).map_err(|e| format!("state payload invalid: {e}"))?;
        if state.project_id != marker.project_id || state.store_id != marker.store_id {
            return Err("payload identity mismatch".into());
        }
        state.validate()?;
        Ok((state, revision, env.commit_id, env.format_version))
    }

    /// Upgrade an older snapshot in place: keep a copy of the old file, rewrite it in the
    /// current format with the same revision chain, and record the migration.
    pub fn migrate(dir: &Path, project_id: &str, from: u32, state: &State, revision: u64, max_bytes: u64) -> Result<Migrated, String> {
        if from > FORMAT_VERSION {
            return Err(format!("cannot migrate from newer format {from}"));
        }
        let src = Self::state_path(dir);
        let backup = dir.join("backups").join(format!("state.format-{from}.r{revision:012}.json"));
        std::fs::create_dir_all(backup.parent().unwrap()).map_err(|e| e.to_string())?;
        let bytes = std::fs::read(&src).map_err(|e| e.to_string())?;
        atomic_write(&backup, &bytes, 0o600).map_err(|e| format!("cannot back up pre-migration state: {e}"))?;
        let mut store = Store::open(dir, project_id, &state.store_id, revision, max_bytes);
        // write the same logical state in the current format (revision advances by one)
        store.commit(state, revision).map_err(|e| format!("migration commit failed: {e}"))?;
        let marker_path = Self::marker_path(dir);
        if let Ok(b) = std::fs::read(&marker_path)
            && let Ok(mut m) = serde_json::from_slice::<ProjectMarker>(&b)
            && m.format_version != FORMAT_VERSION
        {
            m.format_version = FORMAT_VERSION;
            atomic_write(&marker_path, &serde_json::to_vec_pretty(&m).unwrap(), 0o600).map_err(|e| e.to_string())?;
        }
        Ok(Migrated {
            from,
            to: FORMAT_VERSION,
            backup,
        })
    }

    pub(super) fn read_state(path: &Path, marker: &ProjectMarker) -> Result<(State, u64, String), String> {
        let (state, revision, commit_id, version) = Self::read_state_versioned(path, marker, None)?;
        if version != FORMAT_VERSION {
            return Err(format!("unsupported state format {version}"));
        }
        Ok((state, revision, commit_id))
    }

    /// Initialize a brand-new project directory (caller holds both locks).
    pub fn initialize(dir: &Path, deployment_id: &str, project_id: &str, max_bytes: u64) -> Result<(Store, State), String> {
        Self::ensure_dirs(dir).map_err(|e| e.to_string())?;
        if has_project_records(dir).map_err(|e| format!("cannot rule out prior project state: {e}"))? {
            return Err("refusing to initialize a directory with existing project records".into());
        }
        let store_id = format!("store-{}", &random_hex128()[..16]);
        let marker = ProjectMarker {
            format_version: FORMAT_VERSION,
            project_id: project_id.into(),
            store_id: store_id.clone(),
            deployment_id: deployment_id.into(),
            created_at: now_rfc3339(),
        };
        atomic_write(&Self::marker_path(dir), &serde_json::to_vec_pretty(&marker).unwrap(), 0o600).map_err(|e| format!("cannot write project.json: {e}"))?;
        let state = State::new(deployment_id, project_id, &store_id);
        let mut st = Store::open(dir, project_id, &store_id, 0, max_bytes);
        st.commit(&state, 0).map_err(|e| e.to_string())?;
        Ok((st, state))
    }

    pub fn open(dir: &Path, project_id: &str, store_id: &str, revision: u64, max_bytes: u64) -> Store {
        Store {
            dir: dir.to_path_buf(),
            project_id: project_id.into(),
            store_id: store_id.into(),
            revision,
            max_bytes,
            unknown: None,
            #[cfg(test)]
            fail_directory_syncs: 0,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn unknown(&self) -> Option<&str> {
        self.unknown.as_ref().map(|pending| pending.reason.as_str())
    }

    /// Commit a complete snapshot built from `expected_revision`. Synchronous; called from the
    /// dedicated writer thread, which serialises all commits so `expected_revision` can only
    /// mismatch if a candidate was built from a state that never became authoritative.
    pub fn commit(&mut self, state: &State, expected_revision: u64) -> Result<CommitAck, CommitError> {
        if expected_revision != self.revision {
            return Err(CommitError::Rejected(format!(
                "stale candidate: built from revision {expected_revision}, current is {}",
                self.revision
            )));
        }
        // Fault injection for tests: while the file `<state_dir>/.fail-commits` exists, every
        // commit is rejected before touching state.json (simulates a full / read-only disk).
        if self.dir.join(".fail-commits").exists() {
            return Err(CommitError::Rejected("injected failure (.fail-commits present)".into()));
        }
        if let Some(u) = self.unknown() {
            return Err(CommitError::Unknown(format!("previous commit unresolved: {u}")));
        }
        let payload = serde_json::to_string(state).map_err(|e| CommitError::Rejected(e.to_string()))?;
        if payload.len() as u64 > self.max_bytes {
            return Err(CommitError::Rejected(format!("snapshot too large ({} bytes)", payload.len())));
        }
        let raw = RawValue::from_string(payload).map_err(|e| CommitError::Rejected(e.to_string()))?;
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| CommitError::Rejected("state revision exhausted".into()))?;
        let commit_id = format!("commit-{}", &random_hex128()[..16]);
        let env = EnvelopeOut {
            format_version: FORMAT_VERSION,
            project_id: &self.project_id,
            store_id: &self.store_id,
            revision: revision.to_string(),
            previous_revision: self.revision.to_string(),
            commit_id: &commit_id,
            saved_at: now_rfc3339(),
            payload_bytes: raw.get().len() as u64,
            payload_sha256: sha256_hex(raw.get().as_bytes()),
            payload: &raw,
        };
        let bytes = serde_json::to_vec(&env).map_err(|e| CommitError::Rejected(e.to_string()))?;
        let target = Self::state_path(&self.dir);
        let tmp = self.dir.join(format!(".state.json.tmp-{}", &random_hex128()[..12]));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&tmp)?;
            f.write_all(&bytes)?;
            f.flush()?;
            full_sync(&f)
        };
        if let Err(e) = write() {
            let _ = std::fs::remove_file(&tmp);
            return Err(CommitError::Rejected(format!("temp write failed: {e}")));
        }
        // backup of the previous confirmed snapshot (before replacing it)
        if target.exists()
            && self.revision > 0
            && self.revision.is_multiple_of(10)
            && let Err(e) = self.backup(&target)
        {
            let _ = std::fs::remove_file(&tmp);
            return Err(CommitError::Rejected(format!("backup failed: {e}")));
        }
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(CommitError::Rejected(format!("rename failed: {e}")));
        }
        let ack = CommitAck {
            revision,
            payload_bytes: env.payload_bytes,
            commit_id: commit_id.clone(),
        };
        let payload_sha256 = env.payload_sha256;
        if let Err(e) = self.sync_commit_directory() {
            let msg = format!("directory sync failed after rename: {e}");
            self.unknown = Some(PendingCommit {
                reason: msg.clone(),
                ack,
                payload_sha256,
            });
            return Err(CommitError::Unknown(msg));
        }
        self.revision = revision;
        Ok(ack)
    }

    fn sync_commit_directory(&mut self) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_directory_syncs != 0 {
            self.fail_directory_syncs -= 1;
            return Err(std::io::Error::other("injected directory sync failure"));
        }
        sync_dir(&self.dir)
    }

    /// Attempt to resolve an unknown commit by re-reading state.json.
    pub fn resolve_unknown(&mut self) -> Result<u64, String> {
        if self.unknown.is_none() {
            return Ok(self.revision);
        }
        self.resolve_pending().map(|ack| ack.revision)
    }

    pub(super) fn resolve_pending(&mut self) -> Result<CommitAck, String> {
        let pending = self.unknown.as_ref().ok_or("no unresolved commit")?;
        let marker: ProjectMarker =
            serde_json::from_slice(&std::fs::read(Self::marker_path(&self.dir)).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        if marker.project_id != self.project_id || marker.store_id != self.store_id || marker.format_version > FORMAT_VERSION {
            return Err("project.json changed during unresolved commit".into());
        }
        Self::read_state_versioned(&Self::state_path(&self.dir), &marker, Some(pending))?;
        self.sync_commit_directory().map_err(|e| e.to_string())?;
        let ack = self.unknown.take().expect("checked pending commit").ack;
        self.revision = ack.revision;
        Ok(ack)
    }

    fn backup(&self, target: &Path) -> std::io::Result<()> {
        let bdir = self.dir.join("backups");
        let name = format!("state.{:012}.json", self.revision);
        let bytes = std::fs::read(target)?;
        atomic_write(&bdir.join(name), &bytes, 0o600)?;
        let mut entries: Vec<_> = std::fs::read_dir(&bdir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
            .collect();
        entries.sort();
        while entries.len() > MAX_BACKUPS {
            let p = entries.remove(0);
            let _ = std::fs::remove_file(p);
        }
        Ok(())
    }

    /// Publish an immutable content-addressed object (e.g. frozen config candidate).
    pub fn publish_config(dir: &Path, digest: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
        let p = dir.join("configs").join(format!("{digest}.json"));
        if p.exists() {
            let existing = std::fs::read(&p)?;
            if existing == bytes {
                return Ok(p);
            }
            return Err(std::io::Error::other("content-addressed config exists with different content"));
        }
        atomic_write(&p, bytes, 0o600)?;
        Ok(p)
    }

    pub fn read_config(dir: &Path, digest: &str) -> std::io::Result<Vec<u8>> {
        std::fs::read(dir.join("configs").join(format!("{digest}.json")))
    }

    pub fn publish_receipt(dir: &Path, name: &str, value: &serde_json::Value) -> std::io::Result<PathBuf> {
        let p = dir.join("receipts").join(format!("{name}.json"));
        atomic_write(&p, &serde_json::to_vec_pretty(value).unwrap(), 0o644)?;
        Ok(p)
    }

    pub fn read_receipt(dir: &Path, name: &str) -> Option<serde_json::Value> {
        std::fs::read(dir.join("receipts").join(format!("{name}.json")))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }

    /// Remove stale temp files left by crashes (never promoted).
    pub fn sweep_temp(dir: &Path) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(".state.json.tmp-") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }
}
