//! A61 cross-user isolation; explicitly run as root inside an isolated Linux container.
#![cfg(target_os = "linux")]
mod common;

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn run(uid: u32, root: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_dw"))
        .uid(uid)
        .gid(uid)
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into(),
        String::from_utf8_lossy(&output.stderr).into(),
    )
}

fn until(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "condition not reached");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Cleanup {
    roots: Vec<PathBuf>,
    stale: Option<(u64, u64)>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for root in &self.roots {
            let Some(discovery) = dw::app::lifecycle::read_discovery(&dw::app::lifecycle::Paths::new(root)) else {
                continue;
            };
            let Some(identity) = discovery.process_identity else { continue };
            if !matches!(dw::platform::verify(discovery.pid, &identity), dw::platform::ProcLookup::Found(p) if [1001, 1002].contains(&p.uid)) {
                continue;
            }
            let _ = dw::platform::signal_verified(discovery.pid, &identity, libc::SIGTERM);
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end && !matches!(dw::platform::verify(discovery.pid, &identity), dw::platform::ProcLookup::Absent) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = dw::platform::signal_verified(discovery.pid, &identity, libc::SIGKILL);
        }
        if let Some((device, inode)) = self.stale {
            let path = dw::platform::domain_discovery_path().unwrap();
            if let Ok(metadata) = std::fs::symlink_metadata(&path)
                && metadata.dev() == device
                && metadata.ino() == inode
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[test]
#[ignore = "requires Linux root in an isolated container; exercises uid 1001 and uid 1002"]
fn cross_uid_discovery_control_conflict_handoff_and_stale_entry_are_enforced() {
    assert_eq!(dw::platform::current_uid(), 0, "run explicitly as root inside the Linux test container");
    let _serial = common::serial();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let roots: Vec<_> = [1001, 1002]
        .iter()
        .map(|uid| {
            let path = dir.path().join(format!("uid-{uid}"));
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(c_path.as_ptr(), *uid, *uid) }, 0);
            let initialized = run(*uid, &path, &["deployment", "init"]);
            assert_eq!(initialized.0, 0, "{initialized:?}");
            path
        })
        .collect();
    let mut cleanup = Cleanup {
        roots: roots.clone(),
        stale: None,
    };
    let first = dir.path().join("first.yaml");
    let second = dir.path().join("second.yaml");
    std::fs::write(&first, "schema_version: 1\nproject_id: first-user\naccess: {read_uids: [1002]}\nservices: {}\n").unwrap();
    std::fs::write(&second, "schema_version: 1\nproject_id: second-user\nservices: {}\n").unwrap();
    let started = run(1001, &roots[0], &["start", "-f", first.to_str().unwrap()]);
    assert_eq!(started.0, 0, "{started:?}");
    let read = run(1002, &roots[1], &["status", "--format", "json"]);
    assert_eq!(read.0, 0, "reader should discover the other uid's root: {read:?}");
    assert!(read.1.contains("first-user"));
    let denied = run(1002, &roots[1], &["manager", "shutdown", "--wait"]);
    assert_ne!(denied.0, 0, "read authorization must not confer control: {denied:?}");
    let conflict = run(1002, &roots[1], &["run", "-f", second.to_str().unwrap()]);
    assert_eq!(conflict.0, 8, "changing uid and root must not create another manager: {conflict:?}");
    assert_eq!(run(1001, &roots[0], &["manager", "shutdown", "--wait"]).0, 0);
    let socket = dw::platform::domain_discovery_path().unwrap();
    until(|| !socket.exists() && matches!(dw::platform::domain_owner(), Ok(dw::platform::DomainOwner::Idle)));
    let takeover = run(1002, &roots[1], &["start", "-f", second.to_str().unwrap()]);
    assert_eq!(takeover.0, 0, "normal exit must let another uid acquire the domain: {takeover:?}");
    assert_eq!(run(1002, &roots[1], &["manager", "shutdown", "--wait"]).0, 0);
    until(|| !socket.exists());

    // An exited foreign owner leaves a socket inode protected by /tmp's sticky bit. The
    // next user must fail closed, even though the flock itself has become available.
    let created = Command::new("/usr/bin/python3")
        .uid(1001)
        .gid(1001)
        .args(["-c", "import socket,sys; s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1])"])
        .arg(&socket)
        .output()
        .unwrap();
    assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
    let metadata = std::fs::symlink_metadata(&socket).unwrap();
    cleanup.stale = Some((metadata.dev(), metadata.ino()));
    assert_eq!(metadata.uid(), 1001);
    let blocked = run(1002, &roots[1], &["run", "-f", second.to_str().unwrap()]);
    assert_eq!(blocked.0, 8, "foreign stale socket must not be replaced: {blocked:?}");
    assert!(blocked.2.contains("belongs to uid 1001"), "{blocked:?}");
    assert_eq!(std::fs::symlink_metadata(&socket).unwrap().ino(), metadata.ino());
    assert!(matches!(dw::platform::domain_owner().unwrap(), dw::platform::DomainOwner::Idle));
    let removed = Command::new("/usr/bin/python3")
        .uid(1001)
        .gid(1001)
        .args(["-c", "import os,sys; os.unlink(sys.argv[1])"])
        .arg(&socket)
        .output()
        .unwrap();
    assert!(removed.status.success());
    cleanup.stale = None;
    assert_eq!(run(1002, &roots[1], &["start", "-f", second.to_str().unwrap()]).0, 0);
    assert_eq!(run(1002, &roots[1], &["manager", "shutdown", "--wait"]).0, 0);
    until(|| !socket.exists());
}
