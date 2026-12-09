//! Durable output: an append-only NDJSON copy of selected log sources on disk.
//!
//! * One dedicated writer thread; producers enqueue into a bounded channel and are never
//!   blocked (a full channel drops the record and counts it; the next written record of
//!   that source is preceded by a `gap` line so readers see the loss).
//! * Files: `<dir>/<sanitised source id>.ndjson`, rotated at `max_file_bytes` into `.1`,
//!   `.2`, … keeping `keep_files` rotations. Records carry `run` so histories from different
//!   manager runs (seq restarts at 1) stay distinguishable.
//! * Persistence failures (disk full, permissions) are reported through the status callback
//!   and never affect business control.

use super::{LogRecord, StreamKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod read;
pub use read::{read_persisted, read_persisted_at, read_persisted_page};

const MAX_OPEN_FILES: usize = 64;
const IDLE_CLOSE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DiskLine {
    pub run: String,
    pub source_id: String,
    pub seq: u64,
    pub ts_ms: i64,
    pub stream: StreamKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Set on a synthetic line reporting records lost before reaching the disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct DiskLimits {
    pub max_file_bytes: u64,
    pub keep_files: usize,
    pub queue: usize,
    /// Delete rotated files older than this many seconds (0 = keep by count only).
    pub max_age_secs: u64,
    /// Stop writing when free space on the filesystem falls below this (0 = never check).
    /// Control state keeps working: only output persistence degrades, and it says so
    /// (TECHNICAL-DESIGN §13.3: "日志磁盘满和控制状态不可写分别报告").
    pub low_water_bytes: u64,
}

impl Default for DiskLimits {
    fn default() -> Self {
        DiskLimits {
            max_file_bytes: 8 * 1024 * 1024,
            keep_files: 3,
            queue: 16_384,
            max_age_secs: 7 * 24 * 3_600,
            low_water_bytes: 64 * 1024 * 1024,
        }
    }
}

struct Msg {
    line: DiskLine,
}

#[derive(Default)]
struct Stats {
    dropped: AtomicU64,
    written: AtomicU64,
    errors: AtomicU64,
    /// Blocks skipped because free space fell below the low-water mark.
    low_space_skips: AtomicU64,
    open_files: AtomicU64,
}

/// Free bytes on the filesystem holding `path` (best effort; None when unknown).
pub fn free_bytes(path: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let bytes = u128::from(st.f_bavail) * u128::from(st.f_frsize);
    Some(u64::try_from(bytes).unwrap_or(u64::MAX))
}

/// Handle used by log sources to persist records.
#[derive(Clone)]
pub struct DiskSink {
    tx: SyncSender<Msg>,
    run: Arc<str>,
    stats: Arc<Stats>,
    pending_loss: Arc<Mutex<HashMap<String, u64>>>,
    last_error: Arc<Mutex<Option<String>>>,
    pub dir: PathBuf,
}

pub fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl DiskSink {
    pub fn start(dir: &Path, run_id: &str, limits: DiskLimits) -> std::io::Result<DiskSink> {
        std::fs::create_dir_all(dir)?;
        let (tx, rx) = sync_channel::<Msg>(limits.queue.max(1));
        let stats = Arc::new(Stats::default());
        let last_error = Arc::new(Mutex::new(None));
        let (st, le, d) = (stats.clone(), last_error.clone(), dir.to_path_buf());
        std::thread::Builder::new().name("dw-output-disk".into()).spawn(move || {
            let mut files: HashMap<String, (std::fs::File, u64, Instant)> = HashMap::new();
            loop {
                files.retain(|_, (_, _, used)| used.elapsed() < IDLE_CLOSE);
                st.open_files.store(files.len() as u64, Ordering::Relaxed);
                let m = match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(m) => m,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                // Low-water protection: once the disk is nearly full, stop persisting output
                // (control state is written elsewhere and keeps working). The skip is counted
                // and reported, never silent.
                if limits.low_water_bytes > 0
                    && let Some(free) = free_bytes(&d)
                    && free < limits.low_water_bytes
                {
                    st.low_space_skips.fetch_add(1, Ordering::Relaxed);
                    st.dropped.fetch_add(1, Ordering::Relaxed);
                    let _ = le.lock().map(|mut g| {
                        if g.is_none() {
                            *g = Some(format!(
                                "free space below low-water mark ({free} < {}); output persistence paused",
                                limits.low_water_bytes
                            ));
                        }
                    });
                    continue;
                }
                let name = sanitize(&m.line.source_id);
                let mut bytes = serde_json::to_vec(&m.line).unwrap_or_default();
                bytes.push(b'\n');
                let r = (|| -> std::io::Result<()> {
                    let path = d.join(format!("{name}.ndjson"));
                    if !files.contains_key(&name) {
                        if files.len() >= MAX_OPEN_FILES
                            && let Some(oldest) = files.iter().min_by_key(|(_, (_, _, used))| *used).map(|(name, _)| name.clone())
                        {
                            files.remove(&oldest);
                        }
                        let f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
                        let len = f.metadata()?.len();
                        files.insert(name.clone(), (f, len, Instant::now()));
                    }
                    let needs_rotate = files
                        .get(&name)
                        .map(|(_, len, _)| *len + bytes.len() as u64 > limits.max_file_bytes)
                        .unwrap_or(false);
                    if needs_rotate {
                        files.remove(&name);
                        rotate(&d, &name, limits.keep_files)?;
                        prune_by_age(&d, limits.max_age_secs);
                        let f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
                        files.insert(name.clone(), (f, 0, Instant::now()));
                    }
                    let (f, len, used) = files.get_mut(&name).expect("open");
                    f.write_all(&bytes)?;
                    *len += bytes.len() as u64;
                    *used = Instant::now();
                    Ok(())
                })();
                match r {
                    Ok(()) => {
                        st.written.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        st.errors.fetch_add(1, Ordering::Relaxed);
                        *le.lock().unwrap() = Some(e.to_string());
                        files.remove(&name);
                    }
                }
            }
            st.open_files.store(0, Ordering::Relaxed);
        })?;
        Ok(DiskSink {
            tx,
            run: Arc::from(run_id),
            stats,
            pending_loss: Arc::new(Mutex::new(HashMap::new())),
            last_error,
            dir: dir.to_path_buf(),
        })
    }

    /// Enqueue without blocking.
    pub fn record(&self, r: &LogRecord) {
        // report earlier losses for this source first
        let lost = self.pending_loss.lock().unwrap().remove(&r.source_id);
        if let Some(n) = lost {
            let gap = DiskLine {
                run: self.run.to_string(),
                source_id: r.source_id.clone(),
                seq: r.seq,
                ts_ms: r.ts_ms,
                stream: StreamKind::Event,
                generation: None,
                text: format!("[dw] {n} record(s) were not persisted (disk writer overloaded)"),
                truncated: false,
                lost: Some(n),
            };
            if self.tx.try_send(Msg { line: gap }).is_err() {
                *self.pending_loss.lock().unwrap().entry(r.source_id.clone()).or_default() += n;
            }
        }
        let line = DiskLine {
            run: self.run.to_string(),
            source_id: r.source_id.clone(),
            seq: r.seq,
            ts_ms: r.ts_ms,
            stream: r.stream,
            generation: r.generation.clone(),
            text: r.text.clone(),
            truncated: r.truncated,
            lost: None,
        };
        match self.tx.try_send(Msg { line }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                *self.pending_loss.lock().unwrap().entry(r.source_id.clone()).or_default() += 1;
            }
        }
    }

    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({
            "dir": self.dir,
            "written": self.stats.written.load(Ordering::Relaxed),
            "dropped": self.stats.dropped.load(Ordering::Relaxed),
            "errors": self.stats.errors.load(Ordering::Relaxed),
            "low_space_skips": self.stats.low_space_skips.load(Ordering::Relaxed),
            "open_files": self.stats.open_files.load(Ordering::Relaxed),
            "free_bytes": free_bytes(&self.dir),
            "last_error": self.last_error.lock().unwrap().clone(),
        })
    }
}

fn rotate(dir: &Path, name: &str, keep: usize) -> std::io::Result<()> {
    let p = |i: usize| {
        if i == 0 {
            dir.join(format!("{name}.ndjson"))
        } else {
            dir.join(format!("{name}.ndjson.{i}"))
        }
    };
    if keep == 0 {
        return std::fs::remove_file(p(0)).or(Ok(()));
    }
    let _ = std::fs::remove_file(p(keep));
    for i in (0..keep).rev() {
        if p(i).exists() {
            std::fs::rename(p(i), p(i + 1))?;
        }
    }
    Ok(())
}

/// Drop rotated files of any source older than `max_age_secs` (retention by time).
pub fn prune_by_age(dir: &Path, max_age_secs: u64) -> usize {
    if max_age_secs == 0 {
        return 0;
    }
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(max_age_secs)) else {
        return 0;
    };
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            // never delete the file currently being written
            if !name.ends_with(".ndjson")
                && name.contains(".ndjson.")
                && let Ok(md) = e.metadata()
                && md.modified().map(|m| m < cutoff).unwrap_or(false)
            {
                let _ = std::fs::remove_file(&p);
                n += 1;
            }
        }
    }
    n
}

/// List persisted sources (by file name).
pub fn list_persisted(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".ndjson")).map(String::from))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(seq: u64, src: &str) -> LogRecord {
        LogRecord {
            source_id: src.into(),
            seq,
            ts_ms: 0,
            stream: StreamKind::Stdout,
            generation: None,
            text: format!("line {seq} 中文"),
            truncated: false,
        }
    }

    #[test]
    fn historical_sources_have_bounded_handles_and_reopen_without_losing_output() {
        let d = tempfile::tempdir().unwrap();
        let sink = DiskSink::start(
            d.path(),
            "r",
            DiskLimits {
                low_water_bytes: 0,
                queue: 1024,
                ..Default::default()
            },
        )
        .unwrap();
        for i in 0..256 {
            sink.record(&rec(1, &format!("op:{i}")));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while sink.stats.written.load(Ordering::Relaxed) < 256 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sink.stats.open_files.load(Ordering::Relaxed) <= MAX_OPEN_FILES as u64);
        // The oldest source was evicted. Reopening must append to its existing file.
        sink.record(&rec(2, "op:0"));
        let deadline = Instant::now() + Duration::from_secs(8);
        while sink.stats.written.load(Ordering::Relaxed) < 257 || sink.stats.open_files.load(Ordering::Relaxed) != 0 {
            assert!(Instant::now() < deadline, "idle descriptors were not closed");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            read_persisted(d.path(), "op:0", 10, None).unwrap().iter().map(|r| r.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(sink.stats.errors.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn write_rotate_read() {
        let d = tempfile::tempdir().unwrap();
        let s = DiskSink::start(
            d.path(),
            "run-1",
            DiskLimits {
                max_file_bytes: 2000,
                keep_files: 2,
                queue: 1000,
                max_age_secs: 0,
                low_water_bytes: 0,
            },
        )
        .unwrap();
        for i in 1..=100 {
            s.record(&rec(i, "svc:a"));
        }
        s.record(&rec(1, "events"));
        let t = std::time::Instant::now();
        while s.stats.written.load(Ordering::Relaxed) < 101 && t.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let lines = read_persisted(d.path(), "svc:a", 1000, None).unwrap();
        // rotation keeps only the newest files: the tail is intact and ordered
        assert!(!lines.is_empty() && lines.len() < 100);
        assert_eq!(lines.last().unwrap().seq, 100);
        assert!(lines.windows(2).all(|w| w[0].seq + 1 == w[1].seq));
        assert!(d.path().join("svc_a.ndjson.2").exists());
        assert!(!d.path().join("svc_a.ndjson.3").exists());
        assert_eq!(read_persisted(d.path(), "events", 10, Some("run-1")).unwrap().len(), 1);
        assert_eq!(read_persisted(d.path(), "events", 10, Some("run-2")).unwrap().len(), 0);
        assert!(list_persisted(d.path()).contains(&"svc_a".to_string()));
    }

    #[test]
    fn overload_reports_loss() {
        let d = tempfile::tempdir().unwrap();
        // queue of 1 with a burst: some records are dropped and the loss is reported later
        let s = DiskSink::start(
            d.path(),
            "r",
            DiskLimits {
                max_file_bytes: 1 << 20,
                keep_files: 1,
                queue: 1,
                max_age_secs: 0,
                low_water_bytes: 0,
            },
        )
        .unwrap();
        for i in 1..=2000 {
            s.record(&rec(i, "x"));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        s.record(&rec(2001, "x"));
        std::thread::sleep(std::time::Duration::from_millis(200));
        let st = s.status();
        let lines = read_persisted(d.path(), "x", 100_000, None).unwrap();
        if st["dropped"].as_u64().unwrap() > 0 {
            assert!(lines.iter().any(|l| l.lost.is_some()), "loss must be visible on disk");
        }
    }
}

#[cfg(test)]
mod low_water_tests {
    use super::*;

    /// A low-water mark above the actual free space pauses persistence, keeps the reason
    /// visible, and does not affect anything else (control state is a different path).
    #[test]
    fn low_water_pauses_persistence_visibly() {
        let d = tempfile::tempdir().unwrap();
        let free = free_bytes(d.path()).expect("free space is measurable");
        let sink = DiskSink::start(
            d.path(),
            "run-lw",
            DiskLimits {
                max_file_bytes: 1 << 20,
                keep_files: 1,
                queue: 100,
                max_age_secs: 0,
                // demand more free space than there is
                low_water_bytes: free.saturating_add(1 << 30),
            },
        )
        .unwrap();
        let r = LogRecord {
            source_id: "svc:x".into(),
            seq: 1,
            ts_ms: 0,
            stream: StreamKind::Stdout,
            generation: None,
            text: "hello".into(),
            truncated: false,
        };
        sink.record(&r);
        let t = std::time::Instant::now();
        while sink.status()["dropped"].as_u64().unwrap() == 0 && t.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let st = sink.status();
        assert_eq!(st["dropped"], 1, "{st}");
        assert_eq!(st["low_space_skips"], 1, "{st}");
        assert!(st["last_error"].as_str().unwrap_or("").contains("low-water"), "{st}");
        // nothing was written
        assert!(read_persisted(d.path(), "svc:x", 10, None).unwrap().is_empty());
    }

    /// The prune-by-age pass never removes the file currently being written.
    #[test]
    fn age_pruning_keeps_the_active_file() {
        let d = tempfile::tempdir().unwrap();
        let active = d.path().join("svc_a.ndjson");
        let rotated = d.path().join("svc_a.ndjson.1");
        std::fs::write(&active, b"{}\n").unwrap();
        std::fs::write(&rotated, b"{}\n").unwrap();
        // make the rotated file look old
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 3600);
        filetime(&rotated, old);
        let n = prune_by_age(d.path(), 7 * 24 * 3600);
        assert_eq!(n, 1);
        assert!(active.exists(), "the file being appended must survive");
        assert!(!rotated.exists());
    }

    fn filetime(p: &Path, t: std::time::SystemTime) {
        let secs = t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let tv = [libc::timeval { tv_sec: secs, tv_usec: 0 }, libc::timeval { tv_sec: secs, tv_usec: 0 }];
        let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
        unsafe {
            libc::utimes(c.as_ptr(), tv.as_ptr());
        }
    }
}
