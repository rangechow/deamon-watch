use super::*;
use crate::platform::{self, OsIdentity};
use std::os::unix::fs::{PermissionsExt, symlink};

fn pattern(dir: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}/{suffix}", Pattern::escape(dir.to_str().unwrap())))
}

fn inspect(path: &Path, missing_absent: bool) -> Inspected {
    inspect_pid_glob(path, None, missing_absent, true, &CancellationToken::new())
}

fn write_pid(path: &Path) {
    std::fs::write(path, std::process::id().to_string()).unwrap();
}

#[test]
fn zero_one_and_ambiguous_matches_are_reevaluated_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let glob = pattern(dir.path(), "worker*.pid");
    assert_eq!(inspect(&glob, false).live, Live::Unknown);
    assert!(!inspect(&glob, false).conflict);
    assert_eq!(inspect(&glob, true).live, Live::Absent);
    let first = dir.path().join("worker1.pid");
    write_pid(&first);
    let found = inspect(&glob, false);
    assert_eq!(found.live, Live::Alive, "{}", found.reason);
    assert_eq!(found.instance.as_ref().unwrap().pid, std::process::id() as i32);
    let second = dir.path().join("worker2.pid");
    write_pid(&second);
    let same_pid = inspect(&glob, true);
    assert_eq!(same_pid.live, Live::Unknown);
    assert!(same_pid.conflict, "multiple paths are ambiguous even for one PID");
    std::fs::write(&second, (std::process::id() + 1).to_string()).unwrap();
    assert!(inspect(&glob, true).conflict, "different PIDs are also ambiguous");
    std::fs::remove_file(&first).unwrap();
    write_pid(&second);
    assert_eq!(inspect(&glob, false).live, Live::Alive);
    std::fs::remove_file(&second).unwrap();
    assert_eq!(inspect(&glob, true).live, Live::Absent);
}

#[test]
fn nested_wildcards_and_recursive_matches_find_one_instance() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("svc-a/one/two");
    std::fs::create_dir_all(&nested).unwrap();
    write_pid(&nested.join("worker7.pid"));
    for suffix in ["svc-?/one/two/worker[0-9].pid", "svc-*/**/worker?.pid", "**/**/worker*.pid"] {
        let found = inspect(&pattern(dir.path(), suffix), false);
        assert_eq!(found.live, Live::Alive, "{suffix}: {}", found.reason);
    }
}

#[test]
fn literal_prefix_metacharacters_and_quotes_are_not_shell_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("service [x] ? * 'quoted' space");
    std::fs::create_dir(&nested).unwrap();
    write_pid(&nested.join("worker's pid7.pid"));
    let found = inspect(&pattern(&nested, "worker's pid?.pid"), false);
    assert_eq!(found.live, Live::Alive, "{}", found.reason);
}

#[test]
fn selected_file_errors_are_never_reliable_absence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("worker.pid");
    let glob = pattern(dir.path(), "*.pid");
    for contents in [b"invalid pid".to_vec(), vec![b'1'; 4097], vec![0xff, 0xfe]] {
        std::fs::write(&path, contents).unwrap();
        assert_eq!(inspect(&glob, true).live, Live::Unknown);
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(inspect(&glob, true).live, Live::Unknown, "matching directories are errors");
    std::fs::remove_dir(&path).unwrap();
    let disappeared = inspect_selected_pidfile(&path, None, true, true);
    assert!(disappeared.conflict, "selected read errors must block fallback mutations");
    assert_eq!(
        disappeared.live,
        Live::Unknown,
        "a selected path disappearing cannot become a zero-match result"
    );
}

#[test]
fn fifo_and_symlink_candidates_do_not_block_or_authorize_absence() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("worker.pid");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let started = Instant::now();
    assert_eq!(inspect(&pattern(dir.path(), "*.pid"), true).live, Live::Unknown);
    assert_eq!(inspect_selected_pidfile(&fifo, None, true, true).live, Live::Unknown);
    assert!(inspect_selected_pidfile(&fifo, None, true, true).conflict);
    assert!(started.elapsed() < Duration::from_secs(1));
    std::fs::remove_file(&fifo).unwrap();
    write_pid(&dir.path().join("actual"));
    symlink("actual", &fifo).unwrap();
    assert_eq!(inspect(&pattern(dir.path(), "*.pid"), true).live, Live::Unknown);
}

#[test]
fn directory_symlinks_are_only_allowed_in_the_fixed_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    write_pid(&real.join("worker.pid"));
    symlink(&real, dir.path().join("current")).unwrap();
    assert_eq!(inspect(&pattern(&dir.path().join("current"), "*.pid"), false).live, Live::Alive);
    let dynamic = inspect(&pattern(dir.path(), "cur*/*.pid"), true);
    assert_eq!(dynamic.live, Live::Unknown);
    assert!(dynamic.reason.contains("symlink"), "{}", dynamic.reason);
    assert!(dynamic.conflict);
    symlink(dir.path(), real.join("cycle")).unwrap();
    let cycle = inspect(&pattern(dir.path(), "**/*.pid"), true);
    assert_eq!(cycle.live, Live::Unknown);
    assert!(cycle.reason.contains("symlink"), "{}", cycle.reason);
}

#[test]
fn traversal_prunes_unrelated_directories_and_reports_relevant_errors() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("svc-a");
    let bad = dir.path().join("unrelated");
    std::fs::create_dir(&good).unwrap();
    std::fs::create_dir(&bad).unwrap();
    write_pid(&good.join("worker.pid"));
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(inspect(&pattern(dir.path(), "svc-*/*.pid"), false).live, Live::Alive);
    if platform::current_uid() != 0 {
        assert_eq!(inspect(&pattern(dir.path(), "un*/*.pid"), true).live, Live::Unknown);
        std::fs::set_permissions(good.join("worker.pid"), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(inspect(&pattern(dir.path(), "svc-*/*.pid"), true).live, Live::Unknown);
    }
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn malformed_patterns_cancelled_scans_and_limits_are_unknown() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(inspect(&pattern(dir.path(), "["), true).live, Live::Unknown);
    assert!(inspect(&pattern(dir.path(), "["), true).conflict);
    for i in 0..8 {
        std::fs::write(dir.path().join(format!("other{i}")), "x").unwrap();
    }
    let glob = pattern(dir.path(), "*.pid");
    let error = discover(&glob, &CancellationToken::new(), 4).unwrap_err();
    assert!(error.contains("limit"), "{error}");
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(inspect_pid_glob(&glob, None, true, true, &cancel).live, Live::Unknown);
    let too_deep = pattern(dir.path(), &std::iter::repeat_n("x", 129).collect::<Vec<_>>().join("/"));
    assert_eq!(inspect(&too_deep, true).live, Live::Unknown);
}

#[test]
fn glob_selection_retains_pid_birth_evidence_and_executable_validation() {
    let dir = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let evidence = match platform::self_identity().unwrap() {
        OsIdentity::Linux { start_ticks, .. } => start_ticks,
        OsIdentity::Macos { start_sec, .. } => start_sec,
    };
    let path = dir.path().join("worker.pid");
    let glob = pattern(dir.path(), "*.pid");
    std::fs::write(&path, format!("{pid} {evidence}")).unwrap();
    let found = inspect(&glob, false);
    assert_eq!(found.live, Live::Alive);
    assert_eq!(found.instance.as_ref().unwrap().os_identity, platform::self_identity().unwrap());
    assert_eq!(inspect_pid_glob(&glob, None, true, false, &CancellationToken::new()).live, Live::Unknown);
    assert_eq!(
        inspect_pid_glob(&glob, Some("deliberately-not-this-process"), false, true, &CancellationToken::new()).live,
        Live::Unknown
    );
    std::fs::write(&path, format!("{pid} 999999999")).unwrap();
    assert_eq!(
        inspect(&glob, false).live,
        Live::Absent,
        "identity mismatch retains existing PID-file semantics"
    );
}
