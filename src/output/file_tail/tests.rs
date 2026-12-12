use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::scan::Selection;
use super::tailer::{LIMITS, ReaderLimits, spawn};
use crate::output::{LogLimits, LogRecord, LogSource, StreamKind};

const POLL: Duration = Duration::from_millis(10);
const GRACE: Duration = Duration::from_millis(100);

fn pattern(dir: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}/{suffix}", glob::Pattern::escape(dir.to_str().unwrap())))
}

fn records(source: &LogSource) -> Vec<LogRecord> {
    source.history(None, None, 10000).records
}

async fn wait(source: &LogSource, pred: impl Fn(&[LogRecord]) -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if pred(&records(source)) {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("status={}, records={:?}", source.status(), records(source)));
}

async fn wait_status(source: &LogSource, expected: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while source.status() != expected {
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap();
}

fn start(selection: Selection) -> (Arc<LogSource>, CancellationToken, tokio::task::JoinHandle<()>) {
    start_with_limit(selection, LIMITS, GRACE)
}

fn start_with_limit(selection: Selection, limit: ReaderLimits, grace: Duration) -> (Arc<LogSource>, CancellationToken, tokio::task::JoinHandle<()>) {
    let source = LogSource::new("files", LogLimits::default());
    // LogSource defaults to `open`; use a distinct test-only state so waiting
    // for `open` actually waits for the initial discovery pass to finish.
    source.set_status("starting");
    let cancel = CancellationToken::new();
    let handle = spawn(source.clone(), selection, 1024, POLL, cancel.clone(), grace, limit);
    (source, cancel, handle)
}

fn append(path: &Path, text: &str) {
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

#[tokio::test]
async fn archives_do_not_take_reader_slots_and_older_files_can_resume() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..1_025 {
        std::fs::write(dir.path().join(format!("{i:04}.log")), "historical\n").unwrap();
    }
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "open").await;
    assert!(records(&source).is_empty());
    append(&dir.path().join("1024.log"), "late-append\n");
    std::fs::write(dir.path().join("0001.log"), "short\n").unwrap();
    std::fs::write(dir.path().join("latest.log"), "new\n").unwrap();
    wait(&source, |rows| {
        ["late-append", "short", "new"].iter().all(|text| rows.iter().any(|r| r.text == *text))
    })
    .await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    assert_eq!(rows.iter().filter(|r| r.stream == StreamKind::File).count(), 3);
    assert!(!rows.iter().any(|r| r.text == "historical" || r.text.contains("limit reached")));
}

#[tokio::test]
async fn a_single_slot_rotates_between_pending_readers_and_preserves_fragments() {
    let dir = tempfile::tempdir().unwrap();
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start_with_limit(selection, ReaderLimits { open: 1, ..LIMITS }, Duration::from_secs(60));
    wait_status(&source, "waiting_for_file").await;
    for i in 0..3 {
        std::fs::write(dir.path().join(format!("{i}.log")), format!("start{i}\npart{i}")).unwrap();
    }
    wait(&source, |rows| rows.iter().filter(|r| r.text.starts_with("start")).count() == 3).await;
    for i in 0..3 {
        append(&dir.path().join(format!("{i}.log")), "-end\n");
    }
    wait(&source, |rows| (0..3).all(|i| rows.iter().any(|r| r.text == format!("part{i}-end")))).await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    assert!(rows.iter().any(|r| r.text.contains("descriptor limit")));
    assert_eq!(rows.iter().filter(|r| r.stream == StreamKind::File).count(), 6);
}

#[cfg(unix)]
#[tokio::test]
async fn one_invalid_candidate_does_not_hide_the_start_of_later_files() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("skip.log");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "read_failed").await;
    std::fs::write(dir.path().join("later.log"), "first-line\n").unwrap();
    wait(&source, |rows| rows.iter().any(|r| r.text == "first-line")).await;
    cancel.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn tracked_limit_reclaims_idle_slots_without_forgetting_generations_or_fragments() {
    let dir = tempfile::tempdir().unwrap();
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start_with_limit(selection, ReaderLimits { tracked: 3, ..LIMITS }, GRACE);
    wait_status(&source, "waiting_for_file").await;
    let a = dir.path().join("a.log");
    let b = dir.path().join("b.log");
    let c = dir.path().join("c.log");
    std::fs::write(&a, "original\n").unwrap();
    std::fs::write(&b, "old\n").unwrap();
    std::fs::write(&c, "first\npart").unwrap();
    wait(&source, |rows| rows.iter().filter(|r| r.stream == StreamKind::File).count() == 3).await;
    tokio::time::sleep(GRACE * 2).await;
    std::fs::write(dir.path().join("d.log"), "fourth\n").unwrap();
    wait(&source, |rows| rows.iter().any(|r| r.text == "fourth")).await;
    append(&a, "continuation\n");
    std::fs::write(&b, "new\n").unwrap();
    append(&c, "ial\n");
    wait(&source, |rows| {
        ["continuation", "new", "partial"].iter().all(|text| rows.iter().any(|r| r.text == *text))
    })
    .await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    let generation = |text: &str| rows.iter().find(|r| r.text == text).unwrap().generation.clone();
    assert_eq!(generation("original"), generation("continuation"));
    assert_ne!(generation("old"), generation("new"));
    assert_eq!(generation("first"), generation("partial"));
    assert_eq!(rows.iter().filter(|r| r.stream == StreamKind::File).count(), 7);
}

#[tokio::test]
async fn date_files_overlapping_patterns_and_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let selection = Selection::patterns(
        vec![
            pattern(dir.path(), "db-*.log"),
            pattern(dir.path(), "db-*.log*"),
            pattern(dir.path(), "db.log.*"),
        ],
        vec![pattern(dir.path(), "**/*.gz")],
    )
    .unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(dir.path().join("db-01.log"), "day-one\n").unwrap();
    std::fs::write(dir.path().join("db-02.log"), "day-two\n").unwrap();
    std::fs::write(dir.path().join("db.log.1"), "numbered\n").unwrap();
    std::fs::write(dir.path().join("db-00.log.gz"), "excluded\n").unwrap();
    wait(&source, |r| {
        ["day-one", "day-two", "numbered"].iter().all(|text| r.iter().any(|r| r.text == *text))
    })
    .await;
    tokio::time::sleep(GRACE * 2).await;
    cancel.cancel();
    handle.await.unwrap();
    let data: Vec<_> = records(&source).into_iter().filter(|r| r.stream == StreamKind::File).collect();
    assert_eq!(data.len(), 3, "overlapping globs must not duplicate records: {data:?}");
    assert!(!data.iter().any(|r| r.text == "excluded"));
    assert_eq!(data.iter().map(|r| r.generation.clone()).collect::<std::collections::BTreeSet<_>>().len(), 3);
}

#[tokio::test]
async fn rename_keeps_old_writer_and_decoder_until_idle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let (source, cancel, handle) = start(Selection::Exact(path.clone()));
    wait_status(&source, "waiting_for_file").await;
    let mut old = std::fs::File::create(&path).unwrap();
    old.write_all(b"old-first\npart").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "old-first")).await;
    std::fs::rename(&path, dir.path().join("db.log.1")).unwrap();
    std::fs::write(&path, "new-first\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "new-first")).await;
    old.write_all(b"ial-old\nlate-old\nlast-fragment").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "late-old")).await;
    wait(&source, |r| r.iter().any(|r| r.text == "last-fragment")).await;
    let rows = records(&source);
    let old_gen = &rows.iter().find(|r| r.text == "old-first").unwrap().generation;
    assert_eq!(old_gen, &rows.iter().find(|r| r.text == "partial-old").unwrap().generation);
    assert_ne!(old_gen, &rows.iter().find(|r| r.text == "new-first").unwrap().generation);
    assert_eq!(old_gen, &rows.iter().find(|r| r.text == "[dw] file rotated").unwrap().generation);
    old.write_all(b"after-closed\n").unwrap();
    tokio::time::sleep(GRACE).await;
    assert!(!records(&source).iter().any(|r| r.text == "after-closed"));
    cancel.cancel();
    handle.await.unwrap();
}

#[tokio::test]
async fn fixed_path_rotation_marker_keeps_old_generation_and_drain_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let (source, cancel, handle) = start(Selection::Exact(path.clone()));
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(&path, "old-first\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "old-first")).await;
    append(&path, "old-last\n");
    std::fs::rename(&path, dir.path().join("db.log.1")).unwrap();
    std::fs::write(&path, "new-first\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "new-first")).await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    let old = rows.iter().position(|r| r.text == "old-last").unwrap();
    let marker = rows.iter().position(|r| r.text == "[dw] file rotated").unwrap();
    let new = rows.iter().position(|r| r.text == "new-first").unwrap();
    assert!(old < marker && marker < new, "{rows:?}");
    let json = serde_json::to_value(&rows[marker]).unwrap();
    assert_eq!(json["generation"], rows[old].generation.as_deref().unwrap());
    assert_eq!(rows[marker].stream, StreamKind::Event);
    assert_ne!(rows[marker].generation, rows[new].generation);
}

#[tokio::test]
async fn rapid_rotations_and_hardlink_aliases_are_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let selection = Selection::patterns(vec![pattern(dir.path(), "db.log*")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(&path, "original\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "original")).await;
    std::fs::rename(&path, dir.path().join("db.log.1")).unwrap();
    std::fs::hard_link(dir.path().join("db.log.1"), dir.path().join("db.log.alias")).unwrap();
    std::fs::write(&path, "middle\n").unwrap();
    std::fs::rename(&path, dir.path().join("db.log.2")).unwrap();
    std::fs::write(&path, "latest\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "middle") && r.iter().any(|r| r.text == "latest")).await;
    tokio::time::sleep(GRACE * 2).await;
    append(&dir.path().join("db.log.1"), "archive-resumed\n");
    wait(&source, |r| r.iter().any(|r| r.text == "archive-resumed")).await;
    cancel.cancel();
    handle.await.unwrap();
    for text in ["original", "middle", "latest", "archive-resumed"] {
        assert_eq!(records(&source).iter().filter(|r| r.text == text).count(), 1, "{text}");
    }
}

#[tokio::test]
async fn initial_files_start_at_tail_new_files_start_at_head_and_cancel_flushes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db-old.log");
    std::fs::write(&path, "historical\n").unwrap();
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "open").await;
    append(&path, "fresh\nold-partial");
    std::fs::write(dir.path().join("db-new.log"), "new-first\nnew-partial").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "fresh") && r.iter().any(|r| r.text == "new-first")).await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    for text in ["fresh", "old-partial", "new-first", "new-partial"] {
        assert_eq!(rows.iter().filter(|r| r.text == text).count(), 1, "{text}");
    }
    assert!(!rows.iter().any(|r| r.text == "historical"));
}

#[tokio::test]
async fn inactive_file_reopens_at_offset_and_detects_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(&path, "before-truncate-long-line\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "before-truncate-long-line")).await;
    tokio::time::sleep(GRACE * 2).await;
    append(&path, "continued\n");
    wait(&source, |r| r.iter().any(|r| r.text == "continued")).await;
    tokio::time::sleep(GRACE * 2).await;
    std::fs::write(&path, "after\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "after")).await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    assert_eq!(rows.iter().filter(|r| r.text == "before-truncate-long-line").count(), 1);
    assert!(rows.iter().any(|r| r.text == "[dw] file truncated"));
}

#[tokio::test]
async fn dormant_file_revalidates_prefix_even_when_length_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(&path, "old-content\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "old-content")).await;
    tokio::time::sleep(GRACE * 2).await;
    // Same device/inode and size: a length-only check would silently skip it.
    std::fs::write(&path, "new-content\n").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "new-content")).await;
    cancel.cancel();
    handle.await.unwrap();
    let rows = records(&source);
    assert_ne!(
        rows.iter().find(|r| r.text == "old-content").unwrap().generation,
        rows.iter().find(|r| r.text == "new-content").unwrap().generation
    );
}

#[test]
fn scanner_handles_literal_metacharacters_and_recursive_patterns() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("cwd[1]*?/nested");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("a.log"), "ok\n").unwrap();
    std::fs::write(nested.join("a.log.gz"), "skip\n").unwrap();
    let selection = Selection::patterns(
        vec![pattern(nested.parent().unwrap(), "**/*")],
        vec![pattern(nested.parent().unwrap(), "**/*.gz")],
    )
    .unwrap();
    let scan = selection.scan(&CancellationToken::new());
    assert!(!scan.limited);
    assert!(scan.error.is_none());
    assert_eq!(scan.candidates.len(), 1);
    assert_eq!(scan.candidates[0].path, nested.join("a.log"));
}

#[tokio::test]
async fn idle_closed_file_leaving_set_flushes_its_partial_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.log");
    let selection = Selection::patterns(vec![pattern(dir.path(), "*.log")], vec![]).unwrap();
    let (source, cancel, handle) = start(selection);
    wait_status(&source, "waiting_for_file").await;
    std::fs::write(&path, "complete\nunfinished").unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "complete")).await;
    tokio::time::sleep(GRACE * 2).await;
    std::fs::rename(&path, dir.path().join("archive")).unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "unfinished")).await;
    cancel.cancel();
    handle.await.unwrap();
    assert_eq!(records(&source).iter().filter(|r| r.text == "unfinished").count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_switch_keeps_old_generation_and_fifo_is_rejected() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("current.log");
    let first = dir.path().join("first");
    let second = dir.path().join("second");
    std::fs::write(&first, "history\n").unwrap();
    symlink(&first, &path).unwrap();
    let (source, cancel, handle) = start(Selection::Exact(path.clone()));
    wait_status(&source, "open").await;
    append(&first, "first-fresh\n");
    wait(&source, |r| r.iter().any(|r| r.text == "first-fresh")).await;
    std::fs::write(&second, "second-first\n").unwrap();
    std::fs::remove_file(&path).unwrap();
    symlink(&second, &path).unwrap();
    wait(&source, |r| r.iter().any(|r| r.text == "second-first")).await;
    append(&first, "first-late\n");
    wait(&source, |r| r.iter().any(|r| r.text == "first-late")).await;
    cancel.cancel();
    handle.await.unwrap();
    let fifo = dir.path().join("fifo");
    let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    let (source, cancel, handle) = start(Selection::Exact(fifo));
    wait_status(&source, "read_failed").await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), handle).await.unwrap().unwrap();
}
