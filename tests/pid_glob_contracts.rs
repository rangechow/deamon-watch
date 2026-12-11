//! Dynamic PID-file glob selection must never guess which instance a service owns.
mod common;

use dw::app::lifecycle::{self, BootOpts};
use dw::app::{Live, M, ServeOutcome, ops, svc};
use dw::platform::{OsIdentity, ProcLookup};
use dw::store::model::{Action, LaunchMode, Outcome, Source};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn daemon_config(managed: bool, missing_absent: bool) -> String {
    let commands = if managed {
        "      start: {command: [/usr/bin/touch, start-ran], response: exit_code}\n      stop: {command: [/usr/bin/touch, stop-ran], response: exit_code}\n"
    } else {
        ""
    };
    format!(
        "schema_version: 2\nproject_id: pid-glob\ndefaults:\n  daemon:\n    pid_file: {{path: 'run/${{DW_SERVICE_ID}}-*.pid', missing_means_absent: {missing_absent}, expect_exe: sleep}}\nservices:\n  s:\n    mode: daemon\n    management: {}\n    env: {{DW_SERVICE_ID: spoofed}}\n    recovery: {{enabled: {}, max_attempts: 2, interval: 50ms}}\n    daemon:\n      watch_interval: 50ms\n{commands}",
        if managed { "managed" } else { "observe" },
        managed,
    )
}

struct External(Child);

impl External {
    fn new() -> Self {
        Self(
            Command::new("/bin/sleep")
                .arg("3600")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
    fn pid(&self) -> i32 {
        self.0.id() as i32
    }
    fn evidence(&self) -> String {
        let p = match dw::platform::proc_lookup(self.pid()) {
            ProcLookup::Found(p) => p,
            other => panic!("fixture process missing: {other:?}"),
        };
        let token = match p.identity {
            OsIdentity::Linux { start_ticks, .. } => start_ticks,
            OsIdentity::Macos { start_sec, .. } => start_sec,
        };
        format!("{} {token}\n", self.pid())
    }
    fn alive(&self) -> bool {
        matches!(dw::platform::proc_lookup(self.pid()), ProcLookup::Found(p) if !p.zombie)
    }
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for External {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Harness {
    _root: tempfile::TempDir,
    work: tempfile::TempDir,
    m: M,
    rt: tokio::runtime::Runtime,
    serve: tokio::task::JoinHandle<()>,
    _serial: common::SerialGuard,
}

impl Harness {
    fn new(config: &str, prepare: impl FnOnce(&Path)) -> Self {
        let serial = common::serial();
        let _ = dw::exec::GATE_EXE.set(PathBuf::from(env!("CARGO_BIN_EXE_dw")));
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::create_dir(work.path().join("run")).unwrap();
        prepare(work.path());
        let path = work.path().join("c.yaml");
        std::fs::write(&path, config).unwrap();
        lifecycle::init_deployment(&lifecycle::Paths::new(root.path())).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let opts = BootOpts {
            expected_project: Some("pid-glob".into()),
            files: vec![path],
            services: None,
            launch_mode: LaunchMode::Detached,
            nonce: dw::util::random_hex128(),
            expected_digest: None,
            candidate: None,
            handoff: None,
            handshake_fd: None,
            origin: "test".into(),
            root: Some(root.path().to_path_buf()),
            ready: Some(tx),
        };
        let serve = rt.spawn(async move {
            lifecycle::serve(opts).await.expect("embedded manager failed");
        });
        let m = rx.recv_timeout(Duration::from_secs(30)).expect("manager did not become ready");
        Self {
            _root: root,
            work,
            m,
            rt,
            serve,
            _serial: serial,
        }
    }
    fn wait(&self, label: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() {
            assert!(Instant::now() < deadline, "{label}; observed: {:?}", self.m.lock().rt.get("s").map(|r| &r.obs));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn live(&self) -> Live {
        self.m.lock().rt.get("s").map_or(Live::NotObserved, |r| r.obs.liveness)
    }
    fn inspect(&self) -> svc::Inspected {
        let config = self.m.cfg();
        self.rt
            .block_on(svc::inspect_daemon(&self.m, "s", config.services["s"].daemon.as_ref().unwrap(), None))
    }
    fn write(&self, file: &str, value: &str) {
        std::fs::write(self.work.path().join(file), value).unwrap();
    }
    fn remove(&self, file: &str) {
        std::fs::remove_file(self.work.path().join(file)).unwrap();
    }
    fn wait_idle(&self) {
        self.wait("operations did not settle", || self.m.lock().state.operations.iter().all(|o| o.is_terminal()));
    }
    fn action(&self, action: Action) -> Outcome {
        let result = self.rt.block_on(ops::admit(
            &self.m,
            ops::Internal {
                action,
                source: Source::Manual,
                targets: vec!["s".into()],
                attempt: false,
                params: Default::default(),
                extra: Value::Null,
            },
            None,
            None,
            Some(5_000),
        ));
        let id = match result {
            ops::Admission::Accepted { operation_id } => operation_id,
            other => panic!("unexpected admission: {other:?}"),
        };
        self.wait("action did not finish", || self.m.lock().state.op(&id).is_some_and(|o| o.is_terminal()));
        self.m.lock().state.op(&id).unwrap().outcome.unwrap()
    }
    fn assert_no_commands(&self) {
        assert!(!self.work.path().join("start-ran").exists(), "ambiguous locator must never authorize a start");
        assert!(
            !self.work.path().join("stop-ran").exists(),
            "ambiguous locator must never fall back to the old instance for stopping"
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let stopped = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                // Background fixture processes belong to this test, not the manager.
                lifecycle::begin_exit(&self.m, vec![], false, None, None).await;
                self.m.shutdown.cancelled().await;
            })
            .await
            .is_ok()
        });
        if !stopped {
            self.m.request_shutdown(ServeOutcome::Exit(0));
        }
        let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut self.serve).await });
    }
}

#[test]
fn watcher_resolves_new_pid_files_each_time_and_preserves_a_known_live_instance() {
    let mut process = External::new();
    let h = Harness::new(&daemon_config(false, true), |_| {});
    h.wait("no matches should confirm absent", || h.live() == Live::Absent);
    h.write("run/s-1.pid", &process.evidence());
    h.wait("new matching pid file was not discovered", || h.live() == Live::Alive);
    h.wait("instance record was not adopted", || {
        h.m.lock().state.services["s"].instance.as_ref().is_some_and(|i| i.pid == process.pid())
    });
    let original = h.m.lock().state.services["s"].instance.clone().unwrap();
    // Two paths are ambiguous even if their contents identify the same process.
    h.write("run/s-2.pid", &process.evidence());
    h.wait("second match was not noticed", || h.live() == Live::Unknown);
    let inspection = h.inspect();
    assert_eq!(inspection.live, Live::Unknown);
    assert!(inspection.conflict, "ambiguity must prohibit known-instance stop fallback: {inspection:?}");
    assert_eq!(h.m.lock().state.services["s"].instance.as_ref().unwrap().instance_id, original.instance_id);
    h.remove("run/s-2.pid");
    h.wait("unique match did not recover observation", || h.live() == Live::Alive);
    h.remove("run/s-1.pid");
    h.wait("missing pid file must not erase a live known instance", || h.live() == Live::Unknown);
    assert!(process.alive());
    assert_eq!(h.m.lock().state.services["s"].instance.as_ref().unwrap().instance_id, original.instance_id);
    process.stop();
    h.wait("no matches after confirmed exit should be absent", || h.live() == Live::Absent);
    h.wait("ended instance record was retained", || h.m.lock().state.services["s"].instance.is_none());
}

#[test]
fn zero_matches_and_non_regular_matches_remain_unknown_without_reliable_absence() {
    let process = External::new();
    let h = Harness::new(&daemon_config(false, false), |_| {});
    h.wait("missing matches should be unknown", || h.live() == Live::Unknown);
    let path = h.work.path().join("run/s-directory.pid");
    std::fs::create_dir(&path).unwrap();
    let inspection = h.inspect();
    assert_eq!(inspection.live, Live::Unknown, "a matching directory is not a PID file");
    assert!(inspection.instance.is_none());
    std::fs::remove_dir(path).unwrap();
    h.write("run/s-live.pid", &process.pid().to_string());
    h.wait("plain PID contents should remain supported", || h.live() == Live::Alive);
    h.write("run/s-live.pid", "invalid pid content");
    h.wait("invalid selected contents should be unknown", || h.live() == Live::Unknown);
    assert!(process.alive());
}

#[test]
fn multiple_matches_never_run_managed_start_or_stop_commands() {
    let process = External::new();
    let other = External::new();
    let h = Harness::new(&daemon_config(true, true), |work| {
        std::fs::write(work.join("run/s-1.pid"), process.evidence()).unwrap();
    });
    h.wait("initial existing instance was not adopted", || h.live() == Live::Alive);
    h.wait_idle();
    h.assert_no_commands();
    for second_contents in [process.evidence(), other.evidence()] {
        h.write("run/s-2.pid", &second_contents);
        h.wait("ambiguous selection was not observed", || h.live() == Live::Unknown);
        assert!(h.inspect().conflict);
        assert_ne!(h.action(Action::Start), Outcome::Success);
        assert_ne!(h.action(Action::Stop), Outcome::Success);
        h.assert_no_commands();
        assert!(process.alive() && other.alive(), "neither candidate may be signalled");
        assert_eq!(h.m.lock().state.services["s"].budget.used, 0, "unknown must not cause automatic recovery");
    }
    // A refused manual start restores Running intent, so absence of automatic recovery
    // below is due to the ambiguous observation, not the preceding manual stop intent.
    assert_ne!(h.action(Action::Start), Outcome::Success);
    // Several subsequent watcher iterations must also refrain from recovering.
    let until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < until {
        h.assert_no_commands();
        assert_eq!(h.m.lock().state.services["s"].budget.used, 0);
        std::thread::sleep(Duration::from_millis(20));
    }
    h.remove("run/s-2.pid");
    let bad_match = h.work.path().join("run/s-directory.pid");
    std::fs::create_dir(&bad_match).unwrap();
    let inspection = h.inspect();
    assert_eq!(inspection.live, Live::Unknown);
    assert!(inspection.conflict, "a non-regular match prevents proving unique ownership");
    assert_ne!(h.action(Action::Stop), Outcome::Success);
    h.assert_no_commands();
    assert!(process.alive() && other.alive(), "failed discovery must not authorize known-instance fallback");
    std::fs::remove_dir(bad_match).unwrap();
    h.wait("observation did not recover after removing the invalid match", || h.live() == Live::Alive);
}

fn cli(work: &Path, root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dw"))
        .args(args)
        .env("DW_ROOT", root)
        .current_dir(work)
        .output()
        .unwrap()
}

fn cli_json(work: &Path, root: &Path, args: &[&str], code: i32) -> Value {
    let mut args = args.to_vec();
    args.extend(["--format", "json"]);
    let out = cli(work, root, &args);
    assert_eq!(
        out.status.code(),
        Some(code),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn cli_validates_globs_and_shows_environment_and_literal_cwd_resolution() {
    let work = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let cwd = work.path().join("workspace[blue]");
    std::fs::create_dir(&cwd).unwrap();
    // Configuration files are canonicalized on load (macOS /var -> /private/var).
    let cwd = cwd.canonicalize().unwrap();
    let text = r#"schema_version: 2
project_id: pid-glob
services:
  s:
    mode: daemon
    management: observe
    cwd: 'workspace[blue]'
    env: {PID_PATTERN: 'run/scenesvr-*.pid'}
    daemon:
      pid_file: {path: '${PID_PATTERN}', missing_means_absent: true}
"#;
    let path = work.path().join("c.yaml");
    std::fs::write(&path, text).unwrap();
    assert_eq!(
        cli_json(work.path(), root.path(), &["config", "validate", "-f", "c.yaml"], 0)["outcome"],
        "valid"
    );
    let shown = cli_json(work.path(), root.path(), &["config", "show-effective", "-f", "c.yaml"], 0);
    let inspect = &shown["config"]["services"]["s"]["daemon"]["inspect"];
    assert_eq!(inspect["type"], "pid_glob");
    assert_eq!(inspect["path"], format!("{}/run/scenesvr-*.pid", glob::Pattern::escape(&cwd.to_string_lossy())));
    assert_eq!(inspect["missing_means_absent"], true);
    for invalid in ["run/scenesvr-[*.pid", "run/*/../server.pid"] {
        std::fs::write(&path, text.replace("run/scenesvr-*.pid", invalid)).unwrap();
        let error = cli_json(work.path(), root.path(), &["config", "validate", "-f", "c.yaml"], 2);
        assert!(
            error["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["field"] == "services.s.daemon.pid_file.path"),
            "{error}"
        );
    }
    std::fs::write(&path, text.replace("run/scenesvr-*.pid", "run/scenesvr.pid")).unwrap();
    let shown = cli_json(work.path(), root.path(), &["config", "show-effective", "-f", "c.yaml"], 0);
    let inspect = &shown["config"]["services"]["s"]["daemon"]["inspect"];
    assert_eq!(inspect["type"], "pid_file", "a literal filename keeps its existing locator representation");
    assert_eq!(inspect["path"], cwd.join("run/scenesvr.pid").to_string_lossy().as_ref());
}

#[test]
fn cli_expands_service_ids_in_inherited_and_overridden_pid_paths() {
    let work = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let text = r#"schema_version: 2
project_id: pid-context
env: {DW_SERVICE_ID: project-value, PID_DIR: /data/home/user00/bin/pid}
defaults:
  mode: daemon
  daemon:
    pid_file: {path: '${PID_DIR}/${DW_SERVICE_ID}*.pid', missing_means_absent: true}
services:
  scenesvr:
    management: observe
    env: {DW_SERVICE_ID: service-value}
  zonesvr:
    management: observe
    daemon:
      pid_file: {path: '${PID_DIR}/${DW_SERVICE_ID}.pid'}
"#;
    std::fs::write(work.path().join("c.yaml"), text).unwrap();
    assert_eq!(
        cli_json(work.path(), root.path(), &["config", "validate", "-f", "c.yaml"], 0)["outcome"],
        "valid"
    );
    let shown = cli_json(work.path(), root.path(), &["config", "show-effective", "-f", "c.yaml"], 0);
    let scene = &shown["config"]["services"]["scenesvr"]["daemon"]["inspect"];
    assert_eq!(scene["type"], "pid_glob");
    assert_eq!(scene["path"], "/data/home/user00/bin/pid/scenesvr*.pid");
    let zone = &shown["config"]["services"]["zonesvr"]["daemon"]["inspect"];
    assert_eq!(zone["type"], "pid_file");
    assert_eq!(zone["path"], "/data/home/user00/bin/pid/zonesvr.pid");
}
