//! Sequence boundaries must retain the lifecycle, cleanup and durable recovery contracts.
mod common;

use dw::platform::{self, ProcLookup};
use dw::store::model::{Operation, State};
use dw::store::{LoadResult, Store};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");
const PROJECT: &str = "sequence_recovery";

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
        env.write(
            "stop.py",
            "import os, pathlib, signal, time\npathlib.Path('stop_entered').touch()\nwhile pathlib.Path('block_stop').exists(): time.sleep(0.01)\ntry: os.kill(int(pathlib.Path('service.pid').read_text()), signal.SIGTERM)\nexcept ProcessLookupError: pass\n",
        );
        // A single process owns this barrier, so manager-crash tests can verify its identity
        // and disappearance without leaving an untracked shell/sleep descendant behind.
        env.write(
            "hold.py",
            "import os, pathlib, time\npathlib.Path('task.pid').write_text(str(os.getpid()))\nwhile not pathlib.Path('release_task').exists(): time.sleep(0.01)\n",
        );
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

    fn exists(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }

    fn start(&self, config: &str) {
        let path = self.write("config.yaml", config);
        self.ok(&["start", "-f", path.to_str().unwrap()]);
    }

    fn wait(&self, label: &str, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out: {label}; {}", self.run(&["status"]).1);
    }

    fn service(&self) -> Value {
        self.json(&["status"])["items"][0].clone()
    }

    fn idle(&self) {
        self.wait("operations terminal", || {
            self.json(&["operation", "list"])["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["phase"] == "terminal")
        });
    }

    fn submit(&self, name: &str) -> String {
        self.json(&["service", name, "-s", "svc", "--yes"])["operation_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn operation(&self, id: &str) -> Value {
        // Querying a failed terminal operation is a successful read; --wait would instead
        // return the operation's business exit code.
        self.json(&["operation", "get", id])["items"][0].clone()
    }

    fn terminal(&self, id: &str) -> Value {
        self.wait("sequence terminal", || self.operation(id)["phase"] == "terminal");
        self.operation(id)
    }

    fn state(&self) -> Box<State> {
        match Store::load(&self.root.join("projects").join(PROJECT), PROJECT) {
            LoadResult::Loaded { state, .. } => state,
            other => panic!("expected a valid committed snapshot: {other:?}"),
        }
    }

    fn saved_operation(&self, id: &str) -> Operation {
        self.state().op(id).unwrap().clone()
    }

    fn crash_manager(&self) {
        let discovery = self.root.join("run/discovery.json");
        let value: Value = serde_json::from_slice(&std::fs::read(discovery).unwrap()).unwrap();
        let pid = value["pid"].as_i64().unwrap() as i32;
        let ProcLookup::Found(process) = platform::proc_lookup(pid) else {
            panic!("test manager is missing");
        };
        assert!(platform::signal_verified(pid, &process.identity, libc::SIGKILL).unwrap());
        self.wait("crashed manager gone", || {
            matches!(platform::verify(pid, &process.identity), ProcLookup::Absent)
        });
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.path().join("block_stop"));
        let _ = std::fs::write(self.dir.path().join("release_task"), "cleanup");
        let _ = std::fs::write(self.dir.path().join("allow_cleanup"), "cleanup");
        if self.root.join("run/discovery.json").exists() {
            let _ = self.run(&["manager", "shutdown", "--wait", "--wait-timeout", "15s"]);
        }
        // Even an assertion during a crash scenario must clean only this deployment's
        // recorded processes, with birth identity verification protecting PID reuse.
        if let LoadResult::Loaded { state, .. } = Store::load(&self.root.join("projects").join(PROJECT), PROJECT) {
            for instance in state.services.values().filter_map(|s| s.instance.as_ref()) {
                let _ = platform::signal_verified(instance.pid, &instance.os_identity, libc::SIGKILL);
            }
            for executor in state.operations.iter().flat_map(|op| &op.steps).filter_map(|s| s.executor.as_ref()) {
                if let Some(identity) = &executor.os_identity {
                    let _ = platform::signal_verified(executor.pid, identity, libc::SIGKILL);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.root.join("run/discovery.json").exists() && Instant::now() < deadline {
            if platform::FileLock::try_acquire(&self.root.join("manager.lock")).ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn config(enabled: bool, recovery: bool) -> String {
    format!(
        r#"schema_version: 2
project_id: {PROJECT}
services:
  svc:
    enabled: {enabled}
    mode: foreground
    foreground:
      run:
        command: [/bin/sh, -c, 'echo $$ > service.pid; exec /bin/sleep 120']
        literal_args: [2]
      stop:
        command: [/usr/bin/python3, stop.py]
        timeout: 15s
      stop_timeout: 1s
    recovery: {{enabled: {recovery}, max_attempts: 3, interval: 100ms}}
actions:
  prepare:
    targets_from: runtime
    steps: [{{command: [/bin/sh, -c, 'echo prepared >> events.log']}}]
  slow:
    targets_from: runtime
    steps: [{{command: [/bin/sleep, '5']}}]
  slow_hook:
    targets_from: runtime
    timeout: 200ms
    steps:
      - command: [/bin/sh, -c, 'touch hook_main_ran']
        before: [{{command: [/bin/sleep, '2']}}]
  hold:
    targets_from: runtime
    steps: [{{command: [/usr/bin/python3, hold.py]}}]
  cleanup_fail:
    targets_from: runtime
    steps: [{{command: [/usr/bin/true]}}]
    cleanup: [{{command: [/bin/sh, -c, 'test -f allow_cleanup']}}]
  after:
    targets_from: runtime
    steps: [{{command: [/bin/sh, -c, 'touch after_ran']}}]
sequences:
  start_seq:
    stages:
      - task: prepare
      - operation: start
  timed_restart:
    timeout: 1s
    on_stage_failure: continue
    stages:
      - task: slow
      - operation: restart
  cleanup_seq:
    on_stage_failure: continue
    stages:
      - task: cleanup_fail
      - task: after
  local_timeout_seq:
    timeout: 10s
    on_stage_failure: continue
    stages:
      - task: slow_hook
      - task: after
  blocked_seq:
    stages:
      - task: prepare
      - task: hold
      - task: after
  restart_seq:
    stages:
      - operation: restart
"#
    )
}

fn has_suppression(service: &Value, kind: &str, root: &str) -> bool {
    service["suppressions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["kind"] == kind && s["root_operation_id"] == root)
}

#[test]
fn sequence_start_restores_running_intent_and_automatic_recovery() {
    let env = Env::new();
    env.start(&config(true, true));
    env.wait("initial service alive", || env.service()["observed_liveness"] == "alive");
    env.idle();
    env.ok(&["service", "stop", "-s", "svc", "--wait"]);
    let stopped = env.service();
    assert_eq!(stopped["desired_state"], "stopped");

    let id = env.submit("start_seq");
    assert_eq!(env.terminal(&id)["outcome"], "success");
    let started = env.service();
    assert_eq!(started["desired_state"], "running", "{started}");
    assert!(started["intent_revision"].as_u64() > stopped["intent_revision"].as_u64());
    assert!(!has_suppression(&started, "task_pause", &id));
    let pid = started["instance"]["pid"].as_i64().unwrap() as i32;
    let ProcLookup::Found(process) = platform::proc_lookup(pid) else {
        panic!("started service missing");
    };
    assert!(platform::signal_verified(pid, &process.identity, libc::SIGKILL).unwrap());
    env.wait("sequence-started service recovered", || {
        let service = env.service();
        service["observed_liveness"] == "alive" && service["instance"]["pid"].as_i64() != Some(pid as i64) && service["recovery"]["used"] == 1
    });
}

#[test]
fn expired_sequence_does_not_enter_a_restart_stop_phase() {
    let env = Env::new();
    env.start(&config(true, false));
    env.wait("initial service alive", || env.service()["observed_liveness"] == "alive");
    env.idle();
    let original = env.service()["instance"]["pid"].clone();

    let id = env.submit("timed_restart");
    let op = env.terminal(&id);
    assert_eq!(op["outcome"], "timed_out", "{op}");
    assert_eq!(op["extra"]["stages"][0]["outcome"], "timed_out", "{op}");
    assert_eq!(op["extra"]["stages"][1]["outcome"], "skipped", "{op}");
    assert!(!env.exists("stop_entered"), "an expired sequence must not start stopping the service");
    assert_eq!(env.service()["instance"]["pid"], original);
    assert_eq!(env.service()["observed_liveness"], "alive");
}

#[test]
fn continue_does_not_bypass_an_unfinished_declared_cleanup() {
    let env = Env::new();
    env.start(&config(false, false));
    env.idle();
    let id = env.submit("cleanup_seq");
    let op = env.terminal(&id);
    assert_ne!(op["outcome"], "success", "{op}");
    assert_eq!(op["extra"]["stages"][1]["outcome"], "skipped", "{op}");
    assert!(!env.exists("after_ran"));
    let rendered = env.ok(&["operation", "get", &id]);
    assert!(rendered.contains("unresolved safety or cleanup state"), "{rendered}");
    let service = env.service();
    assert!(service["safety_blocks"].as_array().unwrap().iter().any(|b| b["kind"] == "declared_cleanup"));
    assert!(has_suppression(&service, "task_pause", &id));
    env.write("allow_cleanup", "retry");
    env.ok(&["recovery", "retry-cleanup", "-s", "svc"]);
}

#[test]
fn task_deadline_covers_before_hooks_without_expiring_later_stages() {
    let env = Env::new();
    env.start(&config(false, false));
    env.idle();
    let id = env.submit("local_timeout_seq");
    let op = env.terminal(&id);
    assert_eq!(op["extra"]["stages"][0]["outcome"], "timed_out", "{op}");
    assert_eq!(op["extra"]["stages"][1]["outcome"], "success", "{op}");
    assert!(!env.exists("hook_main_ran"), "the action's before hook consumed its deadline");
    assert!(env.exists("after_ran"), "the sequence still has time for the next stage");
}

fn blocked_sequence(env: &Env) -> (String, platform::ProcInfo) {
    let id = env.submit("blocked_seq");
    env.wait("second stage entered and committed", || {
        env.exists("task.pid")
            && env.saved_operation(&id).extra["stage_running"]["index"] == 1
            && env.saved_operation(&id).steps.iter().any(|s| s.state == dw::store::model::StepState::Released)
    });
    let saved = env.saved_operation(&id);
    assert_eq!(saved.extra["stages"][0]["outcome"], "success", "{saved:?}");
    assert_eq!(saved.extra["stages"].as_array().unwrap().len(), 1);
    let visible = env.operation(&id);
    assert_eq!(visible["extra"]["stages"][0]["outcome"], "success");
    assert_eq!(visible["extra"]["stage_running"]["index"], 1);
    let rendered = env.ok(&["operation", "get", &id]);
    assert!(
        rendered.contains("prepare") && rendered.contains("hold") && rendered.contains("in flight"),
        "{rendered}"
    );
    let pid = std::fs::read_to_string(env.dir.path().join("task.pid")).unwrap().trim().parse().unwrap();
    let ProcLookup::Found(process) = platform::proc_lookup(pid) else {
        panic!("barrier executor missing");
    };
    (id, process)
}

#[test]
fn crash_keeps_completed_stages_and_releases_pause_when_executor_is_gone() {
    let env = Env::new();
    let cfg = config(false, false);
    env.start(&cfg);
    env.idle();
    let (id, executor) = blocked_sequence(&env);
    env.crash_manager();
    env.write("release_task", "finish without manager");
    env.wait("old executor gone", || {
        matches!(platform::verify(executor.pid, &executor.identity), ProcLookup::Absent)
    });
    env.start(&cfg);

    let op = env.operation(&id);
    assert_eq!(op["phase"], "terminal", "{op}");
    assert_eq!(op["outcome"], "unknown", "{op}");
    assert_eq!(op["extra"]["stages"][0]["outcome"], "success", "{op}");
    assert_eq!(op["extra"]["stages"][1]["outcome"], "unknown", "{op}");
    assert!(op["extra"]["stage_running"].is_null(), "{op}");
    assert!(!has_suppression(&env.service(), "task_pause", &id));
    assert!(env.service()["safety_blocks"].as_array().unwrap().is_empty());
    assert!(!env.exists("after_ran"), "restarting a manager must not resume an interrupted sequence");
}

#[test]
fn crash_retains_pause_for_a_live_executor_until_reverified() {
    let env = Env::new();
    let cfg = config(false, false);
    env.start(&cfg);
    env.idle();
    let (id, executor) = blocked_sequence(&env);
    env.crash_manager();
    env.start(&cfg);
    let service = env.service();
    assert_eq!(env.operation(&id)["phase"], "terminal");
    assert!(
        service["safety_blocks"].as_array().unwrap().iter().any(|b| b["kind"] == "execution_unknown"),
        "{service}"
    );
    assert!(has_suppression(&service, "task_pause", &id));

    env.write("release_task", "finish after reconciliation");
    env.wait("old executor gone", || {
        matches!(platform::verify(executor.pid, &executor.identity), ProcLookup::Absent)
    });
    env.ok(&["recovery", "reverify", "-s", "svc"]);
    assert!(!has_suppression(&env.service(), "task_pause", &id));
}

#[test]
fn cancelling_during_restart_stop_prevents_automatic_restart() {
    let env = Env::new();
    env.start(&config(true, true));
    env.wait("initial service alive", || env.service()["observed_liveness"] == "alive");
    env.idle();
    env.write("block_stop", "hold stop while cancelling");
    let id = env.submit("restart_seq");
    env.wait("restart stop command entered", || env.exists("stop_entered"));
    env.ok(&["operation", "cancel", &id]);
    std::fs::remove_file(env.dir.path().join("block_stop")).unwrap();
    let op = env.terminal(&id);
    assert_eq!(op["outcome"], "cancelled", "{op}");
    let service = env.service();
    assert_eq!(service["observed_liveness"], "absent", "{service}");
    assert_eq!(service["desired_state"], "running");
    assert!(has_suppression(&service, "cancel", &id), "{service}");
    assert!(!has_suppression(&service, "task_pause", &id));
    assert_eq!(service["recovery"]["used"], 0);

    // An explicit start is the intended way to release this cancellation, as for an ordinary
    // restart; it must not require an unrelated recovery resume command.
    env.ok(&["service", "start", "-s", "svc", "--wait"]);
    assert_eq!(env.service()["observed_liveness"], "alive");
    assert!(!has_suppression(&env.service(), "cancel", &id));
}
