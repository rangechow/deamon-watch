//! Global discovery must authenticate its endpoint rather than trust the writable lock file.
mod common;

use serde_json::Value;
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Env {
    dir: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    manager: (i32, dw::platform::OsIdentity),
    _serial: common::SerialGuard,
}

impl Env {
    fn new() -> Self {
        let serial = common::serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, "schema_version: 2\nproject_id: trusted\nservices:\n  s:\n    enabled: false\n    mode: foreground\n    foreground: {run: {command: [/bin/sleep, '120']}}\n    recovery: {enabled: false}\n").unwrap();
        assert_eq!(run(&root, &["deployment", "init"]).0, 0);
        let started = run(&root, &["start", "-f", config.to_str().unwrap()]);
        assert_eq!(started.0, 0, "{started:?}");
        let discovery: Value = serde_json::from_slice(&std::fs::read(root.join("run/discovery.json")).unwrap()).unwrap();
        let pid = discovery["pid"].as_i64().unwrap() as i32;
        let identity = match dw::platform::proc_lookup(pid) {
            dw::platform::ProcLookup::Found(p) => p.identity,
            _ => panic!("manager identity missing"),
        };
        Self {
            dir,
            root,
            config,
            manager: (pid, identity),
            _serial: serial,
        }
    }
}

fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_dw")).arg("--root").arg(root).args(args).output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into(),
        String::from_utf8_lossy(&output.stderr).into(),
    )
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = run(&self.root, &["manager", "shutdown", "--wait", "--wait-timeout", "10s"]);
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && !matches!(dw::platform::domain_owner(), Ok(dw::platform::DomainOwner::Idle)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !matches!(dw::platform::verify(self.manager.0, &self.manager.1), dw::platform::ProcLookup::Absent) {
            let _ = dw::platform::signal_verified(self.manager.0, &self.manager.1, libc::SIGKILL);
        }
    }
}

#[test]
fn repeated_real_status_connections_keep_discovery_authenticated() {
    let e = Env::new();
    for round in 0..100 {
        let (code, output, error) = run(&e.root, &["status", "--format", "json"]);
        assert_eq!(code, 0, "status round {round}: {output} {error}");
        assert_eq!(serde_json::from_str::<Value>(&output).unwrap()["project_id"], "trusted");
    }
}

#[test]
fn tampering_with_lock_contents_cannot_redirect_discovery_or_create_another_manager() {
    let e = Env::new();
    let other = e.dir.path().join("other");
    assert_eq!(run(&other, &["deployment", "init"]).0, 0);
    // Exactly the attacker-controlled bytes that previously selected the client's root.
    std::fs::write(dw::platform::domain_lock_path().unwrap(), serde_json::to_vec(&other).unwrap()).unwrap();
    let mut spoofed: Value = serde_json::from_slice(&std::fs::read(e.root.join("run/discovery.json")).unwrap()).unwrap();
    spoofed["read_socket"] = "/nonexistent/attacker.sock".into();
    std::fs::write(other.join("run/discovery.json"), serde_json::to_vec(&spoofed).unwrap()).unwrap();
    let owner = match dw::platform::domain_owner().unwrap() {
        dw::platform::DomainOwner::Busy(Some(owner)) => owner,
        other => panic!("expected authenticated discovery, got {other:?}"),
    };
    assert_eq!(owner.pid, e.manager.0);
    assert_eq!(owner.uid, dw::platform::current_uid());
    assert_eq!(owner.root, e.root.canonicalize().unwrap());
    let (code, status, error) = run(&other, &["status", "--format", "json"]);
    assert_eq!(code, 0, "{status} {error}");
    assert_eq!(serde_json::from_str::<Value>(&status).unwrap()["project_id"], "trusted");
    let repeated = run(&other, &["start", "-f", e.config.to_str().unwrap()]);
    assert_eq!(repeated.0, 0, "{repeated:?}");
    assert!(repeated.1.contains("existing"));
    assert_eq!(run(&other, &["run", "-f", e.config.to_str().unwrap()]).0, 8);
    assert_eq!(run(&other, &["manager", "shutdown", "--wait"]).0, 0);
    let until = Instant::now() + Duration::from_secs(5);
    while dw::platform::domain_discovery_path().unwrap().exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !dw::platform::domain_discovery_path().unwrap().exists(),
        "own discovery socket is unlinked on clean exit"
    );
    assert!(matches!(dw::platform::domain_owner().unwrap(), dw::platform::DomainOwner::Idle));
}

#[test]
fn client_does_not_send_control_data_to_a_replaced_deployment_socket() {
    let e = Env::new();
    let file = e.root.join("run/discovery.json");
    let original = std::fs::read(&file).unwrap();
    let mut discovery: Value = serde_json::from_slice(&original).unwrap();
    let fake = e.dir.path().join("fake.sock");
    let listener = UnixListener::bind(&fake).unwrap();
    discovery["control_socket"] = fake.display().to_string().into();
    std::fs::write(&file, serde_json::to_vec(&discovery).unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut bytes = vec![];
        socket.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let rejected = run(&e.root, &["recovery", "pause", "-s", "s"]);
    std::fs::write(&file, original).unwrap();
    assert_ne!(rejected.0, 0);
    assert!(rejected.2.contains("PID/UID"), "{rejected:?}");
    assert!(
        worker.join().unwrap().is_empty(),
        "authentication happens before sending HTTP headers or a body"
    );
}
