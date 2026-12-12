//! Real service processes at the boundaries between observation, waiting and dispatch.
mod common;
use serde_json::Value;
use std::process::Command;
use std::time::{Duration, Instant};

struct Project {
    work: tempfile::TempDir,
    _lock: common::SerialGuard,
}

impl Project {
    fn start(yaml: &str) -> Self {
        let p = Self {
            work: tempfile::tempdir().unwrap(),
            _lock: common::serial(),
        };
        p.write("services.yaml", yaml);
        p.dw(&["deployment", "init"]);
        p.dw(&["start", "-f", "services.yaml"]);
        p
    }

    fn dw(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_dw"))
            .current_dir(self.work.path())
            .env("DW_ROOT", self.work.path().join("root"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.work.path().join(name), text).unwrap();
    }

    fn exists(&self, name: &str) -> bool {
        self.work.path().join(name).exists()
    }

    fn operation(&self) -> Value {
        serde_json::from_str::<Value>(&self.dw(&["operation", "list", "--format", "json"])).unwrap()["items"][0].clone()
    }

    fn status(&self) -> Value {
        serde_json::from_str::<Value>(&self.dw(&["status", "--format", "json"])).unwrap()["items"][0].clone()
    }

    fn wait(&self, test: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !test() {
            assert!(Instant::now() < deadline, "last operation: {}", self.operation());
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.write("release", "");
        if self.exists("root/run/discovery.json") {
            let _ = Command::new(env!("CARGO_BIN_EXE_dw"))
                .env("DW_ROOT", self.work.path().join("root"))
                .args(["manager", "shutdown", "--wait", "--wait-timeout", "10s"])
                .output();
        }
    }
}

fn hang_project(stop: &str) -> Project {
    Project::start(&format!(
        r#"schema_version: 2
project_id: dispatch
services:
  a:
    mode: foreground
    foreground:
      run: {{command: [/bin/sleep, '90']}}
      stop_timeout: 1s
{stop}
    env: {{CHECK_STATE: './check_state'}}
    checks:
      hang:
        exec: {{command: [/usr/bin/python3, '{}/tests/fixtures/simple_check.py'], response: dw-script-v2}}
        interval: 120ms
        timeout: 2s
        failure_threshold: 2
        success_threshold: 1
    recovery: {{on_hang: restart, max_attempts: 1, interval: 100ms, confirm_timeout: 2s}}
"#,
        env!("CARGO_MANIFEST_DIR")
    ))
}

#[test]
fn resume_never_restarts_on_unknown_after_a_previous_hang() {
    let p = hang_project("");
    p.wait(|| p.status()["hang"]["status"] == "pass");
    let pid = p.status()["instance"]["pid"].clone();
    p.dw(&["recovery", "pause", "-s", "a"]);
    p.write("check_state", "fail");
    p.wait(|| p.status()["hang"]["confirmed_hung"] == true);
    p.write("check_state", "unknown");
    p.wait(|| p.status()["hang"]["status"] == "unknown");
    p.dw(&["recovery", "resume", "-s", "a"]);
    for _ in 0..3 {
        let previous = p.status()["hang"]["last_at_ms"].as_i64().unwrap();
        p.wait(|| p.status()["hang"]["last_at_ms"].as_i64().unwrap() > previous);
    }
    let s = p.status();
    assert_eq!(s["hang"]["status"], "unknown");
    assert_eq!(s["instance"]["pid"], pid);
    assert_eq!(s["recovery"]["used"], 0);
    assert_eq!(p.operation()["source"], "initial");

    // A new streak still authorizes a single recovery.
    p.write("check_state", "fail");
    p.wait(|| p.operation()["source"] == "recovery");
    p.write("check_state", "pass");
    p.wait(|| p.operation()["phase"] == "terminal");
    assert_eq!(p.operation()["outcome"], "success");
    assert_ne!(p.status()["instance"]["pid"], pid);
}

#[test]
fn pause_during_a_hang_stop_before_step_revokes_the_stop_permit() {
    let p = hang_project(
        r#"      stop:
        command: [/bin/sh, -c, 'touch stopped']
        before: [{command: [/bin/sh, -c, 'touch entered; while [ ! -e release ]; do sleep 0.05; done'], timeout: 8s}]
        cleanup: [{command: [/usr/bin/touch, cleaned]}]"#,
    );
    p.wait(|| p.status()["hang"]["status"] == "pass");
    let pid = p.status()["instance"]["pid"].clone();
    p.write("check_state", "fail");
    p.wait(|| p.exists("entered"));
    p.dw(&["recovery", "pause", "-s", "a"]);
    p.write("release", "");
    p.wait(|| p.operation()["phase"] == "terminal");
    assert!(p.exists("cleaned"));
    assert!(!p.exists("stopped"));
    assert_eq!(p.status()["instance"]["pid"], pid);
}

#[test]
fn strong_group_failure_revokes_remaining_steps_but_keeps_cleanup_and_independent_work() {
    let p = Project::start(
        r#"schema_version: 2
project_id: dispatch
defaults: {recovery: {enabled: false}}
services:
  a:
    mode: foreground
    foreground:
      run:
        command: [/bin/sleep, '90']
        before: [{command: [/bin/sh, -c, 'while [ ! -e entered ]; do sleep 0.05; done; exit 7'], timeout: 8s}]
  b:
    mode: foreground
    foreground:
      run:
        command: [/bin/sh, -c, 'touch started; exec /bin/sleep 90']
        before:
          - {command: [/bin/sh, -c, 'touch entered; while [ ! -e release ]; do sleep 0.05; done'], timeout: 8s}
          - {command: [/usr/bin/touch, late_before]}
        after_failure: [{command: [/usr/bin/touch, late_after]}]
        cleanup: [{command: [/usr/bin/touch, cleaned]}]
  c:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '90']}}
    depends_on: {a: {coupling: strong}, b: {coupling: strong}}
  d:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '90']}}
"#,
    );
    p.wait(|| p.operation()["items"][0]["outcome"] == "failed");
    assert!(p.exists("entered"));
    p.write("release", "");
    p.wait(|| p.operation()["phase"] == "terminal");
    let op = p.operation();
    assert_eq!(op["items"][2]["outcome"], "skipped");
    assert_eq!(op["items"][3]["outcome"], "success");
    assert!(p.exists("cleaned"));
    for name in ["late_before", "late_after", "started"] {
        assert!(!p.exists(name), "{name}: {op}");
    }
}

#[test]
fn failed_group_does_not_release_a_waiting_sibling_when_the_slot_returns() {
    let mut cfg =
        String::from("schema_version: 2\nproject_id: dispatch\nlimits: {max_parallel_starts: 1}\ndefaults: {recovery: {enabled: false}}\nservices:\n");
    for sid in ["a", "b"] {
        cfg.push_str(&format!(
            r#"  {sid}:
    mode: foreground
    foreground:
      run:
        command: [/bin/sleep, '90']
        before: [{{command: [/bin/sh, -c, 'echo {sid} >> attempts; sleep 0.2; exit 7']}}]
"#
        ));
    }
    cfg.push_str(
        "  c:\n    mode: foreground\n    foreground: {run: {command: [/bin/sleep, '90']}}\n    depends_on: {a: {coupling: strong}, b: {coupling: strong}}\n",
    );
    let p = Project::start(&cfg);
    p.wait(|| p.operation()["phase"] == "terminal");
    assert_eq!(std::fs::read_to_string(p.work.path().join("attempts")).unwrap().lines().count(), 1);
}

#[test]
fn restart_has_one_start_limit_across_independent_components() {
    let mut cfg = String::from("schema_version: 2\nproject_id: dispatch\nlimits: {max_parallel_starts: 1}\nservices:\n");
    for sid in ["a", "b"] {
        cfg.push_str(&format!(
            r#"  {sid}:
    mode: foreground
    foreground:
      run:
        command: [/bin/sleep, '90']
        before: [{{command: [/bin/sh, -c, 'if mkdir busy; then echo {sid} >> attempts; sleep 0.4; rmdir busy; else touch overlap; fi']}}]
"#
        ));
    }
    let p = Project::start(&cfg);
    p.wait(|| p.operation()["phase"] == "terminal");
    p.dw(&["service", "restart", "-s", "a,b", "--yes", "--wait"]);
    assert!(!p.exists("overlap"));
    assert_eq!(std::fs::read_to_string(p.work.path().join("attempts")).unwrap().lines().count(), 4);
}
