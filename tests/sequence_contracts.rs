//! Sequences (0.7.0): ordered multi-stage operations and the unified `dw service <verb>` entry.
mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");

struct Env {
    dir: tempfile::TempDir,
    root: PathBuf,
    _serial: common::SerialGuard,
}

impl Env {
    fn new() -> Self {
        let serial = common::serial();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let env = Self { dir, root, _serial: serial };
        env.ok(&["deployment", "init"]);
        env
    }
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = Command::new(BIN)
            .arg("--root")
            .arg(&self.root)
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into(),
            String::from_utf8_lossy(&output.stderr).into(),
        )
    }
    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {out} {err}");
        out
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        serde_json::from_str(&self.ok(&args)).unwrap()
    }
    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
    fn start(&self, config: &str) -> PathBuf {
        let path = self.write("config.yaml", config);
        self.ok(&["start", "-f", path.to_str().unwrap()]);
        path
    }
    fn wait(&self, label: &str, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out: {label}; {}", self.ok(&["status"]));
    }
    fn idle(&self) {
        self.wait("operations terminal", || {
            self.json(&["operation", "list"])["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["phase"] == "terminal")
        });
    }
    fn shutdown(&self) {
        self.ok(&["manager", "shutdown", "--wait", "--wait-timeout", "20s"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.root.join("run/discovery.json").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::write(self.dir.path().join("allow_stop"), "cleanup");
        if self.root.join("run/discovery.json").exists() {
            let _ = self.run(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "20s"]);
        }
    }
}

/// A daemon whose start really leaves a process behind, so a stage's verdict is observable.
fn config(stages: &str, on_failure: &str, extra_actions: &str) -> String {
    format!(
        r#"schema_version: 2
project_id: seq
actions:
  cleartsm:
    targets_from: runtime
    steps:
      - command: [/bin/sh, -c, 'echo cleartsm >> steps.log']
  boom:
    targets_from: runtime
    steps:
      - command: [/bin/sh, -c, 'echo boom >> steps.log; exit 3']
{extra_actions}sequences:
  clean_start:
    targets_from: runtime
    pause_recovery: true
    on_stage_failure: {on_failure}
    stages:
{stages}
services:
  svc:
    mode: daemon
    daemon:
      pid_file: {{path: svc.pid, missing_means_absent: true}}
      start:
        command:
          - /bin/sh
          - -c
          - 'nohup /bin/sleep 120 >/dev/null 2>&1 & echo $! > svc.pid; echo started >> steps.log'
        response: exit_code
      stop:
        command:
          - /bin/sh
          - -c
          - 'kill $(cat svc.pid) 2>/dev/null; rm -f svc.pid; echo stopped >> steps.log'
        response: exit_code
      confirmation: {{interval: 100ms, timeout: 3s}}
    recovery: {{enabled: false}}
"#
    )
}

fn stages_task_then_start() -> &'static str {
    "      - task: cleartsm\n      - operation: start\n"
}

fn stages_boom_then_start() -> &'static str {
    "      - task: boom\n      - operation: start\n"
}

/// A sequence runs its stages in order, inside one operation, and reports each stage.
#[test]
fn sequence_runs_stages_in_order_and_reports_them() {
    let env = Env::new();
    env.start(&config(stages_task_then_start(), "stop", ""));
    env.idle();
    // The initial startup already ran the start command; stop first so the sequence's start
    // stage has real work to do, then clear the log to observe only the sequence's effects.
    env.ok(&["service", "stop", "-s", "svc", "--yes", "--wait"]);
    env.idle();
    let _ = std::fs::remove_file(env.dir.path().join("steps.log"));
    let out = env.ok(&["service", "clean_start", "-s", "svc", "--yes", "--wait"]);
    assert!(out.contains("outcome=success"), "{out}");
    let log = env.log("steps.log");
    let clear = log.find("cleartsm").expect(&log);
    let started = log.find("started").expect(&log);
    assert!(clear < started, "cleartsm must run before the start stage: {log}");
    assert!(out.contains("[0] task"), "{out}");
    assert!(out.contains("[1] operation"), "{out}");
    env.shutdown();
}

/// `stop` short-circuits: the lifecycle stage never runs.
#[test]
fn stop_policy_skips_remaining_stages() {
    let env = Env::new();
    env.start(&config(stages_boom_then_start(), "stop", ""));
    env.idle();
    env.ok(&["service", "stop", "-s", "svc", "--yes", "--wait"]);
    env.idle();
    let _ = std::fs::remove_file(env.dir.path().join("steps.log"));
    let (_, out, err) = env.run(&["service", "clean_start", "-s", "svc", "--yes", "--wait"]);
    let out = format!("{out}{err}");
    assert!(out.contains("skipped"), "{out}");
    assert!(out.contains("outcome=failed"), "{out}");
    assert!(!env.log("steps.log").contains("started"), "the start stage must not run");
    env.shutdown();
}

/// `continue` runs the next stage anyway and aggregates to `partial`.
#[test]
fn continue_policy_runs_remaining_stages() {
    let env = Env::new();
    env.start(&config(stages_boom_then_start(), "continue", ""));
    env.idle();
    env.ok(&["service", "stop", "-s", "svc", "--yes", "--wait"]);
    env.idle();
    let _ = std::fs::remove_file(env.dir.path().join("steps.log"));
    let (_, out, err) = env.run(&["service", "clean_start", "-s", "svc", "--yes", "--wait"]);
    let out = format!("{out}{err}");
    assert!(out.contains("partial"), "{out}");
    assert!(env.log("steps.log").contains("started"), "the start stage must run");
    env.shutdown();
}

/// The unified entry and the legacy `task run` submit the same operation.
#[test]
fn service_verb_matches_task_run_for_an_action() {
    let env = Env::new();
    env.start(&config(stages_task_then_start(), "stop", ""));
    env.idle();
    env.ok(&["service", "cleartsm", "-s", "svc", "--wait"]);
    let via_verb = env.json(&["operation", "list"])["items"][0].clone();
    env.ok(&["task", "run", "cleartsm", "-s", "svc", "--wait"]);
    let via_task = env.json(&["operation", "list"])["items"][0].clone();
    assert_eq!(via_verb["action"], "task:cleartsm");
    assert_eq!(via_task["action"], "task:cleartsm");
    env.shutdown();
}

/// An unknown verb names the alternatives instead of guessing a namespace.
#[test]
fn unknown_verb_lists_available_names() {
    let env = Env::new();
    env.start(&config(stages_task_then_start(), "stop", ""));
    env.idle();
    let (code, out, err) = env.run(&["service", "nope", "-s", "svc"]);
    assert_eq!(code, 2, "{out} {err}");
    assert!(err.contains("unknown verb 'nope'"), "{err}");
    assert!(err.contains("cleartsm"), "{err}");
    assert!(err.contains("clean_start"), "{err}");
    env.shutdown();
}

/// Configuration errors are reported at the stage that caused them.
#[test]
fn invalid_sequence_declarations_are_rejected() {
    let env = Env::new();
    let cases = [
        ("      - task: nosuch\n", "[unknown_reference]"),
        ("      - operation: stop\n", "[invalid_value]"),
        ("      - task: cleartsm\n        operation: start\n", "[invalid_value]"),
    ];
    for (stages, want) in cases {
        let path = env.write("bad.yaml", &config(stages, "stop", ""));
        let (code, out, err) = env.run(&["config", "validate", "-f", path.to_str().unwrap()]);
        assert_eq!(code, 2, "{stages}: {out} {err}");
        assert!(err.contains(want), "{stages}: {err}");
    }
    let empty = env.write("empty.yaml", &config("", "stop", "").replace("    stages:\n", "    stages: []\n"));
    let (code, _, err) = env.run(&["config", "validate", "-f", empty.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("at least one stage"), "{err}");
}

/// A sequence may not shadow an action or a built-in verb: `dw service <verb>` must be unambiguous.
#[test]
fn sequence_names_must_not_collide() {
    let env = Env::new();
    let shadow_action = config(stages_task_then_start(), "stop", "").replace("sequences:\n", "sequences:\n  cleartsm:\n    stages:\n      - task: boom\n");
    let path = env.write("a.yaml", &shadow_action);
    let (code, _, err) = env.run(&["config", "validate", "-f", path.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("already declared as an action"), "{err}");

    let shadow_verb = config(stages_task_then_start(), "stop", "").replace("sequences:\n", "sequences:\n  restart:\n    stages:\n      - task: boom\n");
    let path = env.write("b.yaml", &shadow_verb);
    let (code, _, err) = env.run(&["config", "validate", "-f", path.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("built-in service verb"), "{err}");
}

/// The pause covers the whole operation and is gone once the operation is terminal, so no
/// manual `recovery resume` is ever needed.
#[test]
fn pause_is_scoped_to_the_operation() {
    let env = Env::new();
    env.start(&config(stages_task_then_start(), "stop", ""));
    env.idle();
    env.ok(&["service", "clean_start", "-s", "svc", "--yes", "--wait"]);
    let sup = env.json(&["suppression", "list"]);
    let items = sup["items"].as_array().cloned().unwrap_or_default();
    assert!(
        items.iter().all(|s| s["kind"] != "task_pause"),
        "a finished sequence must not leave a pause behind: {sup}"
    );
    env.shutdown();
}
