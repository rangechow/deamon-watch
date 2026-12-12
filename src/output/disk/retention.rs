//! Operation log sources are short-lived. Rotate each as usual, then reclaim
//! complete sources in the disk writer, where no append can race the sweep.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(super) const MAX_FILES: usize = 4096;
pub(super) const MAX_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// A manager snapshot authorizes deletion only up to its current operation
/// watermark. Newer operations can appear while this request is queued.
pub(super) struct Sweep {
    pub through: u64,
    pub keep: BTreeSet<String>,
}

#[derive(Default)]
pub(super) struct Report {
    pub files: usize,
    pub bytes: u64,
    pub removed: u64,
}

struct Source {
    latest: SystemTime,
    files: Vec<(PathBuf, u64)>,
}

/// Only filenames made by sanitize("op:op-N") and their numbered rotations.
fn operation(name: &str) -> Option<(&str, &str)> {
    let (stem, suffix) = name.split_once(".ndjson")?;
    if !suffix.is_empty() {
        let index = suffix.strip_prefix('.')?.parse::<usize>().ok()?;
        if index == 0 || suffix != format!(".{index}") {
            return None;
        }
    }
    let id = stem.strip_prefix("op_")?;
    let digits = id.strip_prefix("op-")?;
    (!digits.is_empty() && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())).then_some((stem, id))
}

impl Sweep {
    /// Files and loss markers share the same eligibility test.
    pub fn eligible(&self, id: &str) -> bool {
        id.strip_prefix("op-")
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n <= self.through && !self.keep.contains(id))
    }

    pub fn run(&self, dir: &Path, max_age_secs: u64, close: impl FnMut(&str)) -> io::Result<Report> {
        self.collect(dir, max_age_secs, MAX_FILES, MAX_BYTES, close)
    }

    fn collect(&self, dir: &Path, max_age_secs: u64, max_files: usize, max_bytes: u64, mut close: impl FnMut(&str)) -> io::Result<Report> {
        let mut report = Report::default();
        let mut sources: HashMap<String, Source> = HashMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((stem, id)) = name.to_str().and_then(operation) else { continue };
            let md = entry.metadata()?;
            if !md.is_file() {
                continue;
            }
            report.files += 1;
            report.bytes = report.bytes.saturating_add(md.len());
            if !self.eligible(id) {
                continue;
            }
            let modified = md.modified()?;
            let source = sources.entry(stem.into()).or_insert_with(|| Source {
                latest: modified,
                files: vec![],
            });
            source.latest = source.latest.max(modified);
            source.files.push((entry.path(), md.len()));
        }

        // If quotas are exceeded, evict oldest completed sources first, even
        // before expiry. Protected files still count, but cannot be reclaimed.
        let cutoff = (max_age_secs > 0)
            .then(|| SystemTime::now().checked_sub(Duration::from_secs(max_age_secs)))
            .flatten();
        let mut ordered: Vec<_> = sources.into_iter().collect();
        ordered.sort_unstable_by(|(a, left), (b, right)| left.latest.cmp(&right.latest).then_with(|| a.cmp(b)));
        let mut error = None;
        for (stem, source) in ordered {
            if report.files <= max_files && report.bytes <= max_bytes && cutoff.is_none_or(|t| source.latest >= t) {
                break;
            }
            close(&stem);
            for (path, len) in source.files {
                match fs::remove_file(path) {
                    Ok(()) => {
                        report.files -= 1;
                        report.bytes = report.bytes.saturating_sub(len);
                        report.removed += 1;
                    }
                    Err(e) => error = Some(e),
                }
            }
        }
        error.map_or(Ok(report), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn file(dir: &Path, name: &str, age: u64) {
        let f = fs::File::create(dir.join(name)).unwrap();
        f.set_len(10).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
    }

    #[test]
    fn age_limit_protects_newer_operations_unresolved_sources_and_non_operation_files() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let keep = [
            "op_op-1.ndjson",
            "op_op-1.ndjson.1",
            "op_op-9.ndjson",
            "svc_a.ndjson",
            "events.ndjson",
            "op_op-2.ndjson.bak",
        ];
        for name in keep {
            file(dir, name, 100);
        }
        file(dir, "op_op-2.ndjson", 100);
        file(dir, "op_op-2.ndjson.1", 105);
        file(dir, "op_op-3.ndjson", 1);
        file(dir, "op_op-3.ndjson.1", 100);
        symlink(dir.join("svc_a.ndjson"), dir.join("op_op-4.ndjson")).unwrap();
        let sweep = Sweep {
            through: 8,
            keep: BTreeSet::from(["op-1".into()]),
        };
        let mut closed = vec![];
        let report = sweep.run(dir, 50, |stem| closed.push(stem.to_owned())).unwrap();
        assert_eq!(closed, ["op_op-2"]);
        assert_eq!((report.removed, report.files, report.bytes), (2, 5, 50));
        for name in keep {
            assert!(dir.join(name).exists());
        }
        assert!(dir.join("op_op-3.ndjson.1").exists());
        assert!(dir.join("op_op-4.ndjson").is_symlink());
        assert!(!dir.join("op_op-2.ndjson").exists());
        assert!(!dir.join("op_op-2.ndjson.1").exists());
    }

    #[test]
    fn file_and_byte_limits_evict_oldest_complete_sources_as_a_unit() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        for (age, name) in [
            (100, "op_op-1.ndjson"),
            (80, "op_op-2.ndjson"),
            (90, "op_op-2.ndjson.1"),
            (60, "op_op-3.ndjson"),
            (40, "op_op-4.ndjson"),
        ] {
            file(dir, name, age);
        }
        let sweep = Sweep {
            through: 4,
            keep: BTreeSet::from(["op-1".into()]),
        };
        let first = sweep.collect(dir, 0, 4, 1000, |_| {}).unwrap();
        assert_eq!((first.removed, first.files, first.bytes), (2, 3, 30));
        assert!(!dir.join("op_op-2.ndjson").exists());
        let second = sweep.collect(dir, 0, 4, 20, |_| {}).unwrap();
        assert_eq!((second.removed, second.files, second.bytes), (1, 2, 20));
        assert!(!dir.join("op_op-3.ndjson").exists());
        assert!(dir.join("op_op-1.ndjson").exists());
        assert!(dir.join("op_op-4.ndjson").exists());
    }
}
