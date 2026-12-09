//! Additional PRD contracts for state continuity, abandoned exit and ordered targets.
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
        let _ = std::fs::write(self.dir.path().join("allow_stop"), "cleanup");
        if self.root.join("run/discovery.json").exists() {
            let _ = self.run(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "20s"]);
        }
    }
}

const SERVICE: &str = "mode: foreground, foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}";

fn daemon_adapter(env: &Env) -> PathBuf {
    env.write(
        "daemon.py",
        r#"import os, pathlib, signal, subprocess, sys
action, filename = sys.argv[1:3]
path = pathlib.Path(filename)
if action == 'start':
    child = subprocess.Popen(['/bin/sleep', '120'], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    path.write_text(str(child.pid))
else:
    if filename == 'failing.pid' and not pathlib.Path('allow_stop').exists():
        sys.exit(7)
    if path.exists():
        try: os.kill(int(path.read_text()), signal.SIGTERM)
        except ProcessLookupError: pass
        path.unlink()
"#,
    )
}

fn daemon_service(name: &str, adapter: &std::path::Path, pidfile: &str) -> String {
    format!(
        "  {name}:\n    mode: daemon\n    daemon:\n      pid_file: {{path: {pidfile}, missing_means_absent: true}}\n      start: {{command: [/usr/bin/python3, '{}', start, {pidfile}], response: exit_code}}\n      stop: {{command: [/usr/bin/python3, '{}', stop, {pidfile}], response: exit_code}}\n      force_stop: {{command: [/usr/bin/python3, '{}', force_stop, {pidfile}], response: exit_code}}\n      confirmation: {{interval: 50ms, timeout: 300ms}}\n      watch_interval: 100ms\n",
        adapter.display(),
        adapter.display(),
        adapter.display()
    )
}

fn kill_service(env: &Env, sid: &str) {
    let pid = env.service(sid)["instance"]["pid"].as_i64().unwrap() as i32;
    let dw::platform::ProcLookup::Found(process) = dw::platform::proc_lookup(pid) else {
        panic!("instance missing")
    };
    dw::platform::signal_verified(pid, &process.identity, libc::SIGKILL).unwrap();
}

#[test]
fn stopped_paused_disabled_and_recovery_budgets_survive_manager_restart() {
    let env = Env::new();
    let adapter = daemon_adapter(&env);
    let config = format!(
        "schema_version: 2\nproject_id: controls\ndefaults:\n  recovery: {{max_attempts: 3, interval: 100ms}}\nservices:\n  stopped: {{{SERVICE}}}\n  paused: {{{SERVICE}}}\n  disabled: {{{SERVICE}, recovery: {{enabled: false}}}}\n  partial: {{{SERVICE}}}\n  exhausted: {{{SERVICE}, recovery: {{max_attempts: 1}}}}\n{}{}",
        daemon_service("daemon_stopped", &adapter, "stopped.pid"),
        daemon_service("daemon_kept", &adapter, "kept.pid")
    );
    env.start(&config);
    env.wait("initial project alive", || {
        env.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["observed_liveness"] == "alive")
    });
    env.idle();
    for service in env.json(&["status"])["items"].as_array().unwrap() {
        assert_eq!(service["recovery"]["used"], 0, "first inclusion must not consume a recovery attempt: {service}");
    }
    assert!(
        env.json(&["operation", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["source"] != "recovery"),
        "watchers must not replace the initial operation with recovery"
    );
    env.ok(&["service", "stop", "-s", "stopped,daemon_stopped", "--yes", "--wait"]);
    env.ok(&["recovery", "pause", "-s", "paused"]);
    kill_service(&env, "paused");
    for sid in ["partial", "exhausted"] {
        kill_service(&env, sid);
        env.wait("one recovery", || {
            env.service(sid)["observed_liveness"] == "alive" && env.service(sid)["recovery"]["used"] == 1
        });
    }
    env.idle();
    kill_service(&env, "exhausted");
    env.wait("budget exhausted", || {
        env.service("exhausted")["observed_liveness"] == "absent" && env.service("exhausted")["recovery"]["state"] == "exhausted"
    });
    let daemon_pid = env.service("daemon_kept")["instance"]["pid"].clone();
    env.shutdown();
    env.start(&config);
    env.wait("eligible service planned start and daemon adoption", || {
        env.service("partial")["observed_liveness"] == "alive" && env.service("daemon_kept")["observed_liveness"] == "alive"
    });
    env.idle();
    for sid in ["stopped", "daemon_stopped"] {
        assert_eq!(env.service(sid)["desired_state"], "stopped", "{sid}");
        assert_eq!(env.service(sid)["observed_liveness"], "absent", "{sid}");
    }
    assert_eq!(env.service("paused")["observed_liveness"], "absent");
    assert_eq!(env.service("paused")["recovery"]["state"], "paused");
    assert_eq!(env.service("disabled")["observed_liveness"], "absent");
    assert_eq!(env.service("exhausted")["observed_liveness"], "absent");
    assert_eq!(env.service("exhausted")["recovery"]["used"], 1);
    assert_eq!(env.service("partial")["recovery"]["used"], 1, "planned start must preserve the used budget");
    assert_eq!(
        env.service("daemon_kept")["instance"]["pid"],
        daemon_pid,
        "adoption must not restart a running daemon"
    );
}

#[test]
fn new_run_abandons_failed_exit_and_releases_only_its_suppression() {
    let env = Env::new();
    let adapter = daemon_adapter(&env);
    let config = format!(
        "schema_version: 2\nproject_id: controls\nservices:\n  a: {{{SERVICE}}}\n  paused: {{{SERVICE}}}\n{}",
        daemon_service("b", &adapter, "failing.pid")
    );
    env.start(&config);
    env.wait("initial project alive", || {
        env.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["observed_liveness"] == "alive")
    });
    env.idle();
    env.ok(&["recovery", "pause", "-s", "paused"]);
    let bpid = env.service("b")["instance"]["pid"].clone();
    let (code, _, _) = env.run(&["manager", "shutdown", "--stop-daemons", "b", "--wait", "--wait-timeout", "15s"]);
    assert_ne!(code, 0);
    assert_eq!(env.service("a")["observed_liveness"], "absent");
    assert_eq!(env.service("paused")["observed_liveness"], "absent");
    let operations = env.json(&["operation", "list"]);
    let exit = operations["items"].as_array().unwrap().iter().find(|o| o["action"] == "exit").unwrap();
    let exit_id = exit["operation_id"].as_str().or_else(|| exit["id"].as_str()).unwrap().to_string();
    assert_eq!(exit["outcome"], "failed");
    let discovery: Value = serde_json::from_slice(&std::fs::read(env.root.join("run/discovery.json")).unwrap()).unwrap();
    let pid = discovery["pid"].as_i64().unwrap() as i32;
    let dw::platform::ProcLookup::Found(manager) = dw::platform::proc_lookup(pid) else {
        panic!("manager missing")
    };
    dw::platform::signal_verified(pid, &manager.identity, libc::SIGKILL).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !matches!(dw::platform::verify(pid, &manager.identity), dw::platform::ProcLookup::Absent) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
    env.start(&config);
    env.wait("planned restart", || env.service("a")["observed_liveness"] == "alive");
    env.idle();
    assert_eq!(env.service("a")["recovery"]["used"], 0);
    assert_eq!(env.service("paused")["observed_liveness"], "absent");
    assert_eq!(env.service("paused")["recovery"]["state"], "paused");
    assert_eq!(env.service("b")["instance"]["pid"], bpid);
    let previous = env.json(&["operation", "get", &exit_id]);
    assert_eq!(previous["items"][0]["outcome"], "abandoned", "{previous}");
    assert_eq!(previous["items"][0]["extra"]["previous_outcome"], "failed");
    assert!(!env.json(&["suppression", "list"]).to_string().contains("manager_exit"));
    env.write("allow_stop", "cleanup");
}

#[test]
fn ordered_runtime_tasks_stop_or_continue_after_failure_and_claim_every_target() {
    let env = Env::new();
    let config = format!(
        "schema_version: 2\nproject_id: controls\nservices:\n  zeta: {{{SERVICE}, enabled: false}}\n  alpha: {{{SERVICE}, enabled: false}}\n  beta: {{{SERVICE}, enabled: false}}\ngroups:\n  second: [beta, zeta]\n  first: [alpha, zeta]\nactions:\n  halt:\n    targets_from: runtime\n    steps:\n      - command: [/bin/sh, -c, 'echo $DW_SERVICE_ID >> trace; test $DW_SERVICE_ID != alpha']\n  proceed:\n    targets_from: runtime\n    continue_on_failure: true\n    steps:\n      - command: [/bin/sh, -c, 'echo $DW_SERVICE_ID >> trace; test $DW_SERVICE_ID != alpha']\n  hold:\n    targets_from: runtime\n    steps: [{{command: [/bin/sleep, '1']}}]\n"
    );
    env.start(&config);
    env.idle();
    let state = env.json(&["status"]);
    let ids: Vec<_> = state["items"].as_array().unwrap().iter().map(|s| s["service_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["zeta", "alpha", "beta"], "status preserves declaration order");
    let plan = env.json(&["service", "plan", "task:halt", "-s", "@first,@second,alpha"]);
    let ids: Vec<_> = plan["targets"].as_array().unwrap().iter().map(|s| s["service_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["alpha", "zeta", "beta"]);
    for (task, outcomes, trace) in [
        ("halt", ["failed", "skipped", "skipped"], "alpha\n"),
        ("proceed", ["failed", "success", "success"], "alpha\nzeta\nbeta\n"),
    ] {
        env.write("trace", "");
        let (code, out, error) = env.run(&["task", "run", task, "-s", "@first,@second,alpha", "--yes", "--wait", "--format", "json"]);
        assert_ne!(code, 0, "{out}{error}");
        let result: Value = serde_json::from_str(&out).unwrap();
        let items = result["items"][0]["items"].as_array().unwrap();
        assert_eq!(
            items.iter().map(|i| i["service_id"].as_str().unwrap()).collect::<Vec<_>>(),
            ["alpha", "zeta", "beta"]
        );
        assert_eq!(items.iter().map(|i| i["outcome"].as_str().unwrap()).collect::<Vec<_>>(), outcomes);
        assert_eq!(std::fs::read_to_string(env.dir.path().join("trace")).unwrap(), trace);
    }
    env.json(&["task", "run", "hold", "-s", "@first,@second", "--yes"]);
    for action in ["start", "stop"] {
        let (code, _, error) = env.run(&["service", action, "-s", "beta", "--yes"]);
        assert_ne!(code, 0, "unstarted final target must stay claimed");
        assert!(error.contains("maintenance task"), "{error}");
    }
    env.idle();
}
