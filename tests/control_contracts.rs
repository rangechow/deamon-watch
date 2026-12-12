//! Regressions for control ownership, planned starts and observable recovery results.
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
    fn start(&self, config: &str) {
        let path = self.write("config.yaml", config);
        self.ok(&["start", "-f", path.to_str().unwrap()]);
    }
    fn service(&self, sid: &str) -> Value {
        self.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["service_id"] == sid)
            .unwrap()
            .clone()
    }
    fn tool(&self, task: &str) -> Value {
        self.json(&["tool", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["task_id"] == task)
            .unwrap()
            .clone()
    }
    fn wait(&self, label: &str, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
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
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::write(self.dir.path().join("release-child"), "cleanup");
        if let Ok(pid) = std::fs::read_to_string(self.dir.path().join("escaped.pid"))
            && let Ok(pid) = pid.parse::<i32>()
        {
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until && !matches!(dw::platform::proc_lookup(pid), dw::platform::ProcLookup::Absent) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if self.root.join("run/discovery.json").exists() {
            let _ = self.run(&["manager", "shutdown", "--wait", "--wait-timeout", "20s"]);
        }
    }
}

const SERVICE: &str = "mode: foreground, foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}";

#[test]
fn file_logs_follow_inclusion_and_resume_at_the_current_end() {
    use std::io::Write;

    let env = Env::new();
    let config = format!(
        "schema_version: 2\nproject_id: file-scope\nservices:\n  a: {{{SERVICE}, enabled: false, logs: [{{id: main, path: a.log}}]}}\n  b: {{{SERVICE}, enabled: false, logs: [{{id: main, paths: ['b-*.log']}}]}}\n"
    );
    env.write("config.yaml", &config);
    env.ok(&["start", "-f", "config.yaml", "--services", "a"]);
    let status = |source: &str| {
        env.json(&["logs", "--list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["source_id"] == source)
            .map(|v| v["status"].clone())
            .unwrap_or(Value::Null)
    };
    let logs = |sid: &str| env.ok(&["logs", "--service", sid, "--source", "main"]);
    env.wait("initial scan", || status("svc:a:main") == "waiting_for_file");
    assert_eq!(status("svc:b:main"), Value::Null);
    let path = env.write("b-today.log", "before-inclusion\n");
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    env.ok(&["service", "include", "-s", "b", "--wait"]);
    env.wait("included log source", || status("svc:b:main") == "open");
    writeln!(file, "first-interval").unwrap();
    env.wait("first append", || logs("b").contains("first-interval"));
    env.ok(&["service", "exclude", "-s", "b", "--wait"]);
    assert_eq!(status("svc:b:main"), "excluded");
    env.write("config.yaml", &config.replace("id: main, paths", "id: main, exclude: ['*.gz'], paths"));
    env.ok(&["config", "reload", "-f", "config.yaml", "--yes", "--wait"]);
    writeln!(file, "while-excluded").unwrap();
    env.write("a.log", "still-tracked\n");
    env.wait("other service still followed", || logs("a").contains("still-tracked"));
    assert_eq!(status("svc:b:main"), "excluded");
    env.ok(&["service", "include", "-s", "b", "--wait"]);
    env.wait("resumed log source", || status("svc:b:main") == "open");
    writeln!(file, "second-interval").unwrap();
    env.wait("second append", || logs("b").contains("second-interval"));
    let history = logs("b");
    assert_eq!(history.matches("first-interval").count(), 1, "{history}");
    assert_eq!(history.matches("second-interval").count(), 1, "{history}");
    assert!(!history.contains("before-inclusion") && !history.contains("while-excluded"), "{history}");
}

#[test]
fn builtin_all_tracks_included_services_for_runtime_tasks_and_sequences_after_reload() {
    let env = Env::new();
    let body = r#"schema_version: 2
project_id: builtin-all
defaults:
  mode: foreground
services:
  zzz:
    enabled: false
    foreground: {run: {command: [/bin/sleep, '120']}}
  aaa:
    enabled: false
    foreground: {run: {command: [/bin/sleep, '120']}}
actions:
  mark:
    targets_from: runtime
    steps:
      - command: [/bin/sh, -c, 'echo "$DW_SERVICE_ID" >> seen']
        literal_args: [2]
sequences:
  mark_batch:
    stages: [{task: mark}]
"#;
    let path = env.write("all.yaml", body);
    env.ok(&["start", "-f", path.to_str().unwrap(), "--services", "@all"]);
    env.idle();
    assert_eq!(env.service("zzz")["included"], true);
    assert_eq!(env.service("aaa")["included"], true);
    let plan_ids = |action: &str, selector: &str| {
        env.json(&["service", "plan", action, "-s", selector])["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["service_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(plan_ids("task:mark", "aaa,@all,zzz"), ["aaa", "zzz"]);
    let waited = env.json(&["wait", "-s", "@all", "--condition", "stopped", "--timeout", "5s"]);
    assert_eq!(waited["outcome"], "satisfied");
    let (code, stdout, stderr) = env.run(&["service", "plan", "start", "-s", "@missing"]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("unknown group"));
    let over = env.write(
        "new-service.yaml",
        "services:\n  mmm: {mode: foreground, enabled: false, foreground: {run: {command: [/bin/true]}}}\n",
    );
    env.ok(&["config", "reload", "-f", path.to_str().unwrap(), "-f", over.to_str().unwrap(), "--yes"]);
    assert_eq!(env.service("mmm")["included"], false);
    assert_eq!(plan_ids("task:mark", "@all"), ["zzz", "aaa"]);
    assert_eq!(plan_ids("sequence:mark_batch", "group:all"), ["zzz", "aaa"]);
    env.ok(&["task", "run", "mark", "-s", "@all", "--yes", "--wait"]);
    env.ok(&["service", "mark_batch", "-s", "group:all", "--yes", "--wait"]);
    assert_eq!(std::fs::read_to_string(env.dir.path().join("seen")).unwrap(), "zzz\naaa\nzzz\naaa\n");

    env.ok(&["service", "include", "-s", "mmm", "--wait"]);
    assert_eq!(env.service("mmm")["included"], true);
    assert_eq!(plan_ids("mark", "group:all"), ["zzz", "aaa", "mmm"]);
    assert_eq!(plan_ids("mark_batch", "@all"), ["zzz", "aaa", "mmm"]);
    env.shutdown();
}

#[test]
fn inherited_hang_checks_can_be_disabled_and_reenabled_on_reload() {
    let env = Env::new();
    let body = r#"schema_version: 2
project_id: default-checks
defaults:
  mode: foreground
  checks:
    hang:
      exec:
        command: [/bin/sh, -c, 'echo "$1" >> checks.log; exit 1', check, '${NAME}']
        literal_args: [2]
        response: dw-script-v2
      interval: 50ms
      timeout: 1s
  recovery: {on_hang: restart}
services:
  active:
    env: {NAME: active}
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
  disabled:
    env: {NAME: disabled}
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
    checks: {hang: {enabled: false}}
"#;
    env.start(body);
    env.idle();
    let records = || std::fs::read_to_string(env.dir.path().join("checks.log")).unwrap_or_default();
    env.wait("active inherited check runs", || records().lines().filter(|l| *l == "active").count() >= 3);
    assert!(!records().lines().any(|l| l == "disabled"));
    let config = env.write("reloaded.yaml", &body.replace("enabled: false", "enabled: true"));
    let over = env.write("override.yaml", "services:\n  active: {checks: {hang: {enabled: false}}}\n");
    env.ok(&["config", "reload", "-f", config.to_str().unwrap(), "-f", over.to_str().unwrap(), "--yes"]);
    let active_count = records().lines().filter(|l| *l == "active").count();
    env.wait("reenabled check runs", || records().lines().filter(|l| *l == "disabled").count() >= 3);
    assert_eq!(
        records().lines().filter(|l| *l == "active").count(),
        active_count,
        "disabled watcher must be drained on reload"
    );
    env.shutdown();
}

#[test]
fn planned_start_respects_disabled_recovery_without_charging_enabled_services() {
    let env = Env::new();
    let config =
        format!("schema_version: 2\nproject_id: controls\nservices:\n  disabled: {{{SERVICE}, recovery: {{enabled: false}}}}\n  enabled: {{{SERVICE}}}\n");
    env.start(&config);
    env.wait("both initially running", || {
        env.service("disabled")["observed_liveness"] == "alive" && env.service("enabled")["observed_liveness"] == "alive"
    });
    env.idle();
    env.shutdown();
    env.start(&config);
    env.wait("enabled planned start", || env.service("enabled")["observed_liveness"] == "alive");
    env.idle();
    assert_eq!(env.service("disabled")["observed_liveness"], "absent");
    assert_eq!(env.service("disabled")["desired_state"], "running");
    assert_eq!(env.service("enabled")["recovery"]["used"], 0);
}

#[test]
fn exclusive_tool_keeps_its_claim_until_it_has_ended() {
    let env = Env::new();
    env.start(&format!("schema_version: 2\nproject_id: controls\nservices:\n  a: {{{SERVICE}}}\ntools:\n  diagnostic:\n    command: [/bin/sleep, '120']\n    targets: [a]\n    concurrency: exclusive\n"));
    env.wait("service alive", || env.service("a")["observed_liveness"] == "alive");
    env.idle();
    let tool = env.json(&["tool", "start", "diagnostic"]);
    let task = tool["items"][0]["task_id"].as_str().unwrap();
    let before = env.service("a")["instance"]["pid"].clone();
    for action in ["start", "stop", "restart"] {
        let (code, _, error) = env.run(&["service", action, "-s", "a", "--yes", "--wait"]);
        assert_ne!(code, 0, "{action} bypassed the tool claim");
        assert!(error.contains("tool task"), "{error}");
    }
    assert_eq!(env.service("a")["instance"]["pid"], before);
    env.ok(&["tool", "stop", task]);
    env.ok(&["service", "restart", "-s", "a", "--yes", "--wait"]);
    assert_ne!(env.service("a")["instance"]["pid"], before);
}

#[test]
fn runtime_task_preview_preserves_order_and_different_params_do_not_merge() {
    let env = Env::new();
    env.start(&format!("schema_version: 2\nproject_id: controls\nservices:\n  a: {{{SERVICE}}}\n  b: {{{SERVICE}}}\nactions:\n  work:\n    targets_from: runtime\n    params:\n      value: {{type: string, required: true}}\n    steps:\n      - {{command: [/bin/sleep, '2'], response: exit_code}}\n"));
    env.wait("services alive", || {
        env.service("a")["observed_liveness"] == "alive" && env.service("b")["observed_liveness"] == "alive"
    });
    env.idle();
    let plan = env.json(&["service", "plan", "task:work", "-s", "b,a,b"]);
    let targets: Vec<_> = plan["targets"].as_array().unwrap().iter().map(|t| t["service_id"].as_str().unwrap()).collect();
    assert_eq!(targets, ["b", "a"]);
    let first = env.json(&["task", "run", "work", "-s", "a", "--param", "value=first"]);
    let (code, out, error) = env.run(&["task", "run", "work", "-s", "a", "--param", "value=second"]);
    assert_ne!(code, 0, "different parameter call merged into {}: {out}", first["operation_id"]);
    assert!(error.contains("owned by operation"), "{error}");
    env.idle();
}

#[test]
fn hang_recovery_waits_for_health_and_reports_persistent_hang_as_failure() {
    let env = Env::new();
    let check = env.write("check.py", "import json, os\nr=json.load(open(os.environ['DW_REQUEST_FILE']))\nprint(json.dumps({'ret_code':1,'message':'still hung','pid':r['expected_instance']['pid']}))\n");
    env.start(&format!("schema_version: 2\nproject_id: controls\nservices:\n  a:\n    mode: foreground\n    foreground: {{run: {{command: [/bin/sleep, '120']}}, stop_timeout: 1s}}\n    checks:\n      hang:\n        exec: {{command: [/usr/bin/python3, '{}'], response: dw-script-v2}}\n        interval: 100ms\n        timeout: 1s\n        failure_threshold: 1\n        success_threshold: 2\n    recovery: {{on_hang: restart, max_attempts: 1, interval: 100ms, confirm_timeout: 700ms}}\n", check.display()));
    env.wait("recovery complete", || {
        env.json(&["operation", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["source"] == "recovery" && o["phase"] == "terminal")
    });
    let operations = env.json(&["operation", "list"]);
    let recovery = operations["items"].as_array().unwrap().iter().find(|o| o["source"] == "recovery").unwrap();
    assert_eq!(recovery["outcome"], "timed_out", "{recovery}");
    assert_eq!(env.service("a")["hang"]["confirmed_hung"], true);
    assert_eq!(env.service("a")["recovery"]["used"], 1);
    assert!(recovery["items"][0]["message"].as_str().unwrap().contains("hang was not confirmed cleared"));
}

#[test]
fn pty_gate_never_executes_the_declared_tool_without_a_permit() {
    let _serial = common::serial();
    let _ = dw::exec::GATE_EXE.set(PathBuf::from(BIN));
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("executed");
    let spec = dw::terminal::ToolSpec {
        argv: vec!["/usr/bin/touch".into(), marker.display().to_string()],
        cwd: dir.path().to_path_buf(),
        env: Default::default(),
        cols: 80,
        rows: 24,
        retain_output: true,
        scrollback: 100,
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let prepared = dw::terminal::prepare_tool("unreleased-test", spec.clone()).await.unwrap();
        let task = prepared.task.clone();
        assert!(!marker.exists());
        drop(prepared);
        let mut exited = task.exited();
        tokio::time::timeout(Duration::from_secs(5), exited.wait_for(|v| *v)).await.unwrap().unwrap();
        task.terminate(Duration::from_millis(50)).await;
        assert!(!marker.exists(), "uncommitted task produced a business effect");
        let mut prepared = dw::terminal::prepare_tool("released-test", spec).await.unwrap();
        prepared.release().unwrap();
        let mut exited = prepared.task.exited();
        tokio::time::timeout(Duration::from_secs(5), exited.wait_for(|v| *v)).await.unwrap().unwrap();
        prepared.task.terminate(Duration::from_millis(50)).await;
        assert!(marker.exists(), "permitted tool did not execute");
    });
}

#[test]
fn escaped_tool_cleanup_reverify_updates_live_state_and_preserves_other_pauses() {
    let env = Env::new();
    let script = env.write(
        "escaped.py",
        r#"import os, pathlib, signal, time
signal.signal(signal.SIGHUP, signal.SIG_IGN)
signal.signal(signal.SIGTERM, lambda *_: os._exit(7))
if os.fork() == 0:
    os.setsid()
    pathlib.Path('escaped.pid').write_text(str(os.getpid()))
    until = time.monotonic() + 15
    while not pathlib.Path('release-child').exists() and time.monotonic() < until:
        time.sleep(0.02)
    os._exit(0)
while not pathlib.Path('escaped.pid').exists():
    time.sleep(0.01)
while True:
    time.sleep(0.02)
"#,
    );
    // The child retains the PTY slave after leaving the original process group.
    env.start(&format!("schema_version: 2\nproject_id: controls\nservices:\n  a: {{{SERVICE}}}\ntools:\n  escape:\n    command: [/usr/bin/python3, '{}']\n    targets: [a]\n    concurrency: exclusive\n    pause_recovery: true\n", script.display()));
    env.wait("service alive", || env.service("a")["observed_liveness"] == "alive");
    env.idle();
    env.ok(&["recovery", "pause", "-s", "a"]);
    let tool = env.json(&["tool", "start", "escape"]);
    let task = tool["items"][0]["task_id"].as_str().unwrap().to_string();
    env.wait("escaped descendant ready", || env.dir.path().join("escaped.pid").exists());
    env.ok(&["tool", "stop", &task]);
    env.wait("tool cleanup incomplete", || env.tool(&task)["status"]["state"] == "cleanup_incomplete");
    let list = env.json(&["tool", "list"]);
    assert!(list["items"][0]["ended_ms"].is_null());
    assert_eq!(env.service("a")["operation"]["task_id"], task);
    let unresolved = env.json(&["recovery", "reverify", "-s", "a"]);
    assert!(unresolved.to_string().contains("tools_still_blocked"));
    assert_eq!(env.service("a")["operation"]["task_id"], task, "a live escaped child must retain the claim");
    assert_ne!(env.run(&["service", "restart", "-s", "a", "--yes", "--wait"]).0, 0);
    env.write("release-child", "finish");
    env.wait("tool cleanup reverified", || {
        env.ok(&["recovery", "reverify", "-s", "a"]);
        env.tool(&task)["status"]["state"] == "exited"
    });
    let live = env.tool(&task);
    assert_eq!(live["status"]["code"], 7, "reverification preserves the real leader exit code");
    let record = env.json(&["tool", "list"]);
    assert!(record["items"][0]["ended_ms"].as_i64().is_some());
    assert!(env.service("a")["operation"].is_null());
    let pauses = env.service("a")["suppressions"].as_array().unwrap().clone();
    assert!(pauses.iter().any(|s| s["kind"] == "user_pause"));
    assert!(!pauses.iter().any(|s| s["root_operation_id"] == task));
    env.ok(&["service", "restart", "-s", "a", "--yes", "--wait"]);
    let before = Instant::now();
    env.shutdown();
    assert!(
        before.elapsed() < Duration::from_secs(8),
        "resolved tool must not keep manager shutdown waiting"
    );
}
