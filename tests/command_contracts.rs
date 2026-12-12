//! PRD F05/A75: every command owns its steps; failed cleanup remains actionable.
mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
    _serial: common::SerialGuard,
}

impl Env {
    fn new(actions: &str) -> Self {
        let serial = common::serial();
        let e = Self {
            root: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
            _serial: serial,
        };
        assert_eq!(e.dw(&["deployment", "init"]).0, 0);
        let config = format!(
            "schema_version: 2\nproject_id: commands\nservices:\n  s:\n    mode: foreground\n    enabled: false\n    foreground: {{run: {{command: [/bin/sleep, '3600']}}}}\n    recovery: {{enabled: false}}\n{actions}"
        );
        e.start(&config);
        e
    }
    fn start(&self, config: &str) {
        let path = self.work.path().join("c.yaml");
        std::fs::write(&path, config).unwrap();
        let (code, out, err) = self.dw(&["start", "-f", path.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}{err}");
    }
    fn dw(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_dw"))
            .args(args)
            .env("DW_ROOT", self.root.path())
            .current_dir(self.work.path())
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into(),
            String::from_utf8_lossy(&out.stderr).into(),
        )
    }
    fn json(&self, args: &[&str]) -> (i32, Value) {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        let (code, out, err) = self.dw(&args);
        (code, serde_json::from_str(&out).unwrap_or_else(|_| panic!("not json: {out} / {err}")))
    }
    fn trace(&self) -> String {
        std::fs::read_to_string(self.work.path().join("trace")).unwrap_or_default()
    }
    fn wait(&self, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < until, "condition not reached");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.dw(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "10s"]);
        // A failed assertion may intentionally leave unresolved declared cleanup. Terminate
        // only this harness's verified manager, so another test can acquire the domain lease.
        if let Ok(bytes) = std::fs::read(self.root.path().join("run/discovery.json"))
            && let Ok(discovery) = serde_json::from_slice::<Value>(&bytes)
            && let Some(pid) = discovery["pid"].as_i64()
            && let dw::platform::ProcLookup::Found(p) = dw::platform::proc_lookup(pid as i32)
        {
            let _ = dw::platform::signal_verified(p.pid, &p.identity, libc::SIGKILL);
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until && !matches!(dw::platform::verify(p.pid, &p.identity), dw::platform::ProcLookup::Absent) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn maintenance_before_failure_skips_main_and_runs_its_failure_and_cleanup() {
    let e = Env::new(
        r#"actions:
  work:
    targets: [s]
    params: {tag: {required: true}}
    steps:
      - command: [/bin/sh, -c, "echo main >> trace"]
        before: [{command: [/bin/sh, -c, "echo before:$DW_PARAM_TAG:$DW_SERVICE_ID >> trace; exit 9"]}]
        after_success: [{command: [/bin/sh, -c, "echo unexpected-success >> trace"]}]
        after_failure: [{command: [/bin/sh, -c, "echo failure >> trace"]}]
        cleanup: [{command: [/bin/sh, -c, "echo cleanup >> trace"]}]
"#,
    );
    let (code, result) = e.json(&["task", "run", "work", "--param", "tag=hello", "--yes", "--wait"]);
    assert_ne!(code, 0, "{result}");
    assert_eq!(e.trace(), "before:hello:s\nfailure\ncleanup\n");
    assert_eq!(result["items"][0]["items"][0]["cleanup"], "confirmed");
}

#[test]
fn failed_cleanup_blocks_changes_and_explicit_retry_does_not_replay_main() {
    let e = Env::new(
        r#"  unused:
    mode: foreground
    enabled: false
    foreground: {run: {command: [/bin/sleep, '120']}}
actions:
  work:
    targets: [s]
    steps: [{command: [/bin/sh, -c, "echo main >> trace"]}]
    cleanup:
      - command: [/bin/sh, -c, "echo cleanup >> trace; test -f ready"]
        before: [{command: [/bin/sh, -c, "echo cleanup-before >> trace"]}]
        after_success: [{command: [/bin/sh, -c, "echo cleanup-success >> trace"]}]
      - command: [/bin/sh, -c, "echo independent-cleanup >> trace"]
"#,
    );
    assert_eq!(e.dw(&["service", "exclude", "-s", "unused", "--wait"]).0, 0);
    let (code, result) = e.json(&["task", "run", "work", "--yes", "--wait"]);
    assert_ne!(code, 0, "{result}");
    assert_eq!(result["items"][0]["items"][0]["cleanup"], "incomplete");
    assert!(e.trace().contains("independent-cleanup"), "cleanup continues after a failed cleanup");
    assert_ne!(e.dw(&["service", "start", "-s", "s", "--wait"]).0, 0);
    let (_, blocks) = e.json(&["suppression", "list"]);
    assert!(blocks.to_string().contains("declared_cleanup"));
    assert!(blocks.to_string().contains("task_pause"));
    assert_eq!(e.dw(&["recovery", "reverify", "-s", "s"]).0, 0);
    assert_ne!(
        e.dw(&["service", "start", "-s", "s", "--wait"]).0,
        0,
        "executor exit must not erase declared cleanup failure"
    );
    std::fs::write(e.work.path().join("ready"), "ok").unwrap();
    let (code, retry) = e.json(&["recovery", "retry-cleanup", "-s", "@all"]);
    assert_eq!(code, 0, "{retry}");
    assert_eq!(retry["items"][0]["targets"], serde_json::json!(["s"]));
    e.wait(|| e.json(&["suppression", "list"]).1["items"].as_array().unwrap().is_empty());
    let trace = e.trace();
    assert_eq!(trace.lines().filter(|x| *x == "main").count(), 1, "{trace}");
    assert_eq!(trace.lines().filter(|x| *x == "cleanup").count(), 2, "{trace}");
    assert_eq!(trace.lines().filter(|x| *x == "independent-cleanup").count(), 1, "{trace}");
    assert!(trace.contains("cleanup-success"));
    assert_eq!(e.dw(&["service", "start", "-s", "s", "--wait"]).0, 0);
}

#[test]
fn nested_cleanup_retry_survives_manager_restart_without_replaying_successful_command() {
    let e = Env::new(
        r#"actions:
  work:
    targets: [s]
    steps:
      - command: [/bin/sh, -c, "echo main >> trace"]
        cleanup: [{command: [/bin/sh, -c, "echo nested >> trace; test -f ready"]}]
"#,
    );
    assert_ne!(e.dw(&["task", "run", "work", "--yes", "--wait"]).0, 0);
    // Shutdown correctly refuses unresolved cleanup; a process interruption must retain it.
    assert_ne!(e.dw(&["manager", "shutdown", "--wait", "--wait-timeout", "10s"]).0, 0);
    assert_eq!(e.dw(&["status"]).0, 0, "failed exit keeps the manager connected");
    let discovery: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
    let pid = discovery["pid"].as_i64().unwrap() as i32;
    let identity = match dw::platform::proc_lookup(pid) {
        dw::platform::ProcLookup::Found(p) => p.identity,
        _ => panic!("manager identity missing"),
    };
    dw::platform::signal_verified(pid, &identity, libc::SIGKILL).unwrap();
    e.wait(|| matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Absent));
    let config = std::fs::read_to_string(e.work.path().join("c.yaml")).unwrap();
    e.start(&config);
    assert_ne!(e.dw(&["service", "start", "-s", "s", "--wait"]).0, 0);
    std::fs::write(e.work.path().join("ready"), "ok").unwrap();
    assert_eq!(e.dw(&["recovery", "retry-cleanup", "-s", "s"]).0, 0);
    e.wait(|| !e.json(&["suppression", "list"]).1.to_string().contains("declared_cleanup"));
    let trace = e.trace();
    assert_eq!(trace.lines().filter(|x| *x == "main").count(), 1, "{trace}");
    assert_eq!(trace.lines().filter(|x| *x == "nested").count(), 2, "{trace}");
    assert_eq!(e.dw(&["manager", "shutdown", "--wait", "--wait-timeout", "10s"]).0, 0);
}

#[test]
fn cleanup_commit_failure_keeps_block_and_does_not_repeat_completed_cleanup() {
    let e = Env::new(
        r#"actions:
  work:
    targets: [s]
    params: {fault: {required: true}}
    steps: [{command: [/bin/sh, -c, 'echo main >> trace']}]
    cleanup:
      - command: [/bin/sh, -c, 'echo cleanup >> trace; test -f ready || exit 1; touch "$DW_PARAM_FAULT"']
"#,
    );
    let fault = e.root.path().join("projects/commands/.fail-commits");
    let parameter = format!("fault={}", fault.display());
    assert_ne!(e.dw(&["task", "run", "work", "--param", &parameter, "--yes", "--wait"]).0, 0);
    std::fs::write(e.work.path().join("ready"), "yes").unwrap();
    assert_eq!(e.dw(&["recovery", "retry-cleanup", "-s", "s"]).0, 0);
    e.wait(|| fault.exists());
    e.wait(|| {
        e.json(&["operation", "list"]).1["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|op| op["phase"] == "terminal")
    });
    assert!(e.json(&["suppression", "list"]).1.to_string().contains("declared_cleanup"));
    assert_ne!(e.dw(&["service", "start", "-s", "s", "--wait"]).0, 0);
    std::fs::remove_file(&fault).unwrap();
    assert_eq!(e.dw(&["manager", "storage-retry"]).0, 0);
    assert_eq!(e.dw(&["recovery", "retry-cleanup", "-s", "s"]).0, 0);
    e.wait(|| !e.json(&["suppression", "list"]).1.to_string().contains("declared_cleanup"));
    assert!(!fault.exists(), "the completed cleanup must not execute again after storage recovers");
    assert_eq!(e.trace().lines().filter(|l| *l == "cleanup").count(), 2);
    assert_eq!(e.trace().lines().filter(|l| *l == "main").count(), 1);
}

#[test]
fn manager_exit_runs_foreground_stop_steps_with_the_exit_context() {
    let e = Env {
        root: tempfile::tempdir().unwrap(),
        work: tempfile::tempdir().unwrap(),
        _serial: common::serial(),
    };
    assert_eq!(e.dw(&["deployment", "init"]).0, 0);
    e.start(
        r#"schema_version: 2
project_id: commands
services:
  s:
    mode: foreground
    foreground:
      run: {command: [/bin/sh, -c, 'echo $$ > own.pid; exec /bin/sleep 3600']}
      stop:
        command: [/bin/sh, -c, 'echo stop >> trace; kill $(cat own.pid)']
        before: [{command: [/bin/sh, -c, 'echo before:$DW_OPERATION_SOURCE:$DW_ATTEMPT_USED >> trace']}]
        after_success: [{command: [/bin/sh, -c, 'echo after >> trace']}]
        cleanup: [{command: [/bin/sh, -c, 'echo cleanup >> trace']}]
      stop_timeout: 1s
    recovery: {enabled: false}
"#,
    );
    e.wait(|| {
        let (_, state) = e.json(&["status"]);
        state["items"][0]["observed_liveness"] == "alive" && state["items"][0]["operation"].is_null()
    });
    let (code, out, err) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(e.trace(), "before:exit:0\nstop\nafter\ncleanup\n");
}

#[test]
fn daemon_force_stop_executes_its_own_steps_after_normal_stop_failure_steps() {
    let serial = common::serial();
    let e = Env {
        root: tempfile::tempdir().unwrap(),
        work: tempfile::tempdir().unwrap(),
        _serial: serial,
    };
    assert_eq!(e.dw(&["deployment", "init"]).0, 0);
    let mut child = Command::new("/bin/sleep").arg("3600").spawn().unwrap();
    let pid = child.id() as i32;
    let identity = match dw::platform::proc_lookup(pid) {
        dw::platform::ProcLookup::Found(p) => p.identity,
        _ => panic!("child identity"),
    };
    struct Reap {
        pid: i32,
        identity: dw::platform::OsIdentity,
        waiter: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = dw::platform::signal_verified(self.pid, &self.identity, libc::SIGTERM);
            if let Some(h) = self.waiter.take() {
                let _ = h.join();
            }
        }
    }
    let _reap = Reap {
        pid,
        identity,
        waiter: Some(std::thread::spawn(move || {
            let _ = child.wait();
        })),
    };
    let pidfile: PathBuf = e.work.path().join("s.pid");
    std::fs::write(&pidfile, pid.to_string()).unwrap();
    e.start(&format!(
        r#"schema_version: 2
project_id: commands
services:
  s:
    mode: daemon
    enabled: false
    daemon:
      pid_file: {{path: {}, missing_means_absent: true}}
      start: {{command: [/bin/sh, -c, 'exit 0'], response: exit_code}}
      stop:
        command: [/bin/sh, -c, 'echo stop >> trace; exit 1']
        response: exit_code
        after_failure: [{{command: [/bin/sh, -c, 'echo stop-failure >> trace']}}]
        after_success: [{{command: [/bin/sh, -c, 'echo wrong-stop-success >> trace']}}]
        cleanup: [{{command: [/bin/sh, -c, 'echo stop-cleanup >> trace']}}]
      force_stop:
        command: [/bin/sh, -c, 'echo force >> trace; kill {pid}']
        response: exit_code
        before: [{{command: [/bin/sh, -c, 'echo force-before >> trace']}}]
        after_success: [{{command: [/bin/sh, -c, 'echo force-success >> trace']}}]
        cleanup: [{{command: [/bin/sh, -c, 'echo force-cleanup >> trace']}}]
      confirmation: {{interval: 20ms, timeout: 500ms}}
    recovery: {{enabled: false}}
"#,
        pidfile.display()
    ));
    let (code, out, err) = e.dw(&["service", "stop", "-s", "s", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        e.trace(),
        "stop\nstop-failure\nstop-cleanup\nforce-before\nforce\nforce-success\nforce-cleanup\n"
    );
}
