//! Sidecars follow configuration activation through the existing initial-start lifecycle.
mod common;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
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
        let e = Self { dir, root, _serial: serial };
        e.ok(&["deployment", "init"]);
        e
    }
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(BIN)
            .arg("--root")
            .arg(&self.root)
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }
    fn ok(&self, args: &[&str]) -> String {
        let (c, o, e) = self.run(args);
        assert_eq!(c, 0, "{args:?}: {o} {e}");
        o
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.extend(["--format", "json"]);
        serde_json::from_str(&self.ok(&a)).unwrap()
    }
    fn write(&self, name: &str, body: &str) {
        std::fs::write(self.dir.path().join(name), body).unwrap();
    }
    fn wait(&self, mut predicate: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!("timeout: {}", self.run(&["status"]).1);
    }
    fn op(&self, id: &str) -> Value {
        self.json(&["operation", "get", id])["items"][0].clone()
    }
    fn terminal(&self, id: &str) -> Value {
        self.wait(|| self.op(id)["phase"] == "terminal");
        self.op(id)
    }
    fn api(&self, path: &str, body: Value) -> Value {
        let d: Value = serde_json::from_slice(&std::fs::read(self.root.join("run/discovery.json")).unwrap()).unwrap();
        let socket = d["control_socket"].as_str().unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(dw::client::raw(
                std::path::Path::new(socket),
                if body.is_null() { "GET" } else { "POST" },
                path,
                Some(&body),
                false,
                Duration::from_secs(10),
            ))
            .unwrap()
            .1
    }
}
impl Drop for Env {
    fn drop(&mut self) {
        let discovery = std::fs::read(self.root.join("run/discovery.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if discovery.is_none() {
            return;
        }
        let _ = self.run(&[
            "manager",
            "shutdown",
            "--project",
            "sidecars",
            "--all-daemons",
            "--wait",
            "--wait-timeout",
            "5s",
        ]);
        if let Some(d) = discovery {
            if let (Some(pid), Ok(identity)) = (
                d["pid"].as_i64(),
                serde_json::from_value::<dw::platform::OsIdentity>(d["process_identity"].clone()),
            ) {
                if !matches!(dw::platform::verify(pid as i32, &identity), dw::platform::ProcLookup::Absent) {
                    let _ = dw::platform::signal_verified(pid as i32, &identity, libc::SIGKILL);
                }
            }
        }
    }
}
fn config() -> String {
    r#"schema_version: 2
project_id: sidecars
services:
  app:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
    recovery: {enabled: false}
  helper:
    sidecar: true
    mode: foreground
    foreground:
      run: {command: [/bin/sh, -c, 'echo start >> helper-starts; exec /bin/sleep 120']}
      stop_timeout: 1s
    recovery: {enabled: false}
  other:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
    recovery: {enabled: false}
"#
    .into()
}
impl Env {
    fn service(&self, id: &str) -> Value {
        self.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["service_id"] == id)
            .unwrap()
            .clone()
    }
    fn alive(&self, id: &str) {
        self.wait(|| {
            let s = self.service(id);
            s["observed_liveness"] == "alive" && s["operation"].is_null()
        });
    }
    fn start_selected(&self, body: &str) {
        self.write("config.yaml", body);
        self.ok(&["start", "-f", "config.yaml", "--services", "app"]);
    }
}
#[test]
fn sidecar_is_added_to_startup_scope_and_manual_stop_survives_restart() {
    let e = Env::new();
    e.start_selected(&config());
    e.alive("helper");
    assert_eq!(e.service("helper")["sidecar"], true);
    assert_eq!(e.service("helper")["recovery"]["used"], 0);
    assert_eq!(e.service("other")["included"], false);
    assert_eq!(e.service("app")["observed_liveness"], "absent");
    let before = e.service("helper")["instance"]["pid"].clone();
    assert_eq!(e.json(&["start", "-f", "config.yaml", "--services", "app"])["outcome"], "existing");
    assert_eq!(e.service("helper")["instance"]["pid"], before);
    assert_eq!(std::fs::read_to_string(e.dir.path().join("helper-starts")).unwrap().lines().count(), 1);
    e.ok(&["service", "stop", "-s", "helper", "--wait"]);
    e.ok(&["manager", "shutdown", "--wait"]);
    e.ok(&["start", "-f", "config.yaml", "--services", "app"]);
    assert_eq!(e.service("helper")["desired_state"], "stopped");
    assert_eq!(e.service("helper")["observed_liveness"], "absent");
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    assert_eq!(e.service("helper")["desired_state"], "stopped");
}
#[test]
fn sidecar_restarts_with_manager_even_when_fault_recovery_is_disabled() {
    let e = Env::new();
    e.start_selected(&config());
    e.alive("helper");
    let old = e.service("helper")["instance"]["pid"].clone();
    e.ok(&["manager", "shutdown", "--wait"]);
    e.ok(&["start", "-f", "config.yaml", "--services", "app"]);
    e.alive("helper");
    assert_ne!(e.service("helper")["instance"]["pid"], old);
    assert_eq!(e.service("helper")["recovery"]["used"], 0);
    assert_eq!(std::fs::read_to_string(e.dir.path().join("helper-starts")).unwrap().lines().count(), 2);
}
#[test]
fn reload_adds_a_sidecar_but_leaves_other_services_and_running_instances_alone() {
    let e = Env::new();
    let ordinary = config().replace("    sidecar: true\n", "");
    e.start_selected(&ordinary);
    assert_eq!(e.service("helper")["included"], false);
    e.write("config.yaml", &config());
    let preview = e.api(
        "/v1/config/reload-preview",
        json!({"files":[e.dir.path().join("config.yaml").canonicalize().unwrap()]}),
    );
    assert!(preview["preview"]["sidecars_to_activate"].as_array().unwrap().contains(&json!("helper")));
    let run = e.json(&["status"])["manager_run_id"].clone();
    let result = e.json(&["config", "reload", "-f", "config.yaml", "--yes"]);
    let id = result["reload"]["sidecar_startup"]["operation_id"].as_str().unwrap();
    assert_eq!(e.terminal(id)["source"], "initial");
    e.alive("helper");
    assert_eq!(e.service("other")["included"], false);
    assert_eq!(e.json(&["status"])["manager_run_id"], run);
    let pid = e.service("helper")["instance"]["pid"].clone();
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    assert_eq!(e.service("helper")["instance"]["pid"], pid);
    assert_eq!(e.service("helper")["recovery"]["used"], 0);
}
#[test]
fn disabled_sidecar_waits_for_enable_and_pause_survives_manager_startup() {
    let e = Env::new();
    e.start_selected(&config().replace("    sidecar: true", "    sidecar: true\n    enabled: false"));
    assert_eq!(e.service("helper")["included"], true);
    assert_eq!(e.service("helper")["observed_liveness"], "absent");
    e.write("config.yaml", &config());
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    e.alive("helper");
    e.ok(&["recovery", "pause", "-s", "helper"]);
    e.ok(&["service", "stop", "-s", "helper", "--until-recovery", "--wait"]);
    e.ok(&["manager", "shutdown", "--wait"]);
    e.ok(&["start", "-f", "config.yaml", "--services", "app"]);
    assert_eq!(e.service("helper")["observed_liveness"], "absent");
    assert_eq!(e.service("helper")["recovery"]["state"], "disabled");
    assert!(e.json(&["suppression", "list"]).to_string().contains("user_pause"));
}

#[test]
fn reload_registers_a_new_sidecar_and_does_not_include_a_new_ordinary_service() {
    let e = Env::new();
    let complete = config();
    let initial = complete.split("  helper:").next().unwrap();
    e.start_selected(initial);
    e.write("config.yaml", &complete);
    let preview = e.api(
        "/v1/config/reload-preview",
        json!({"files":[e.dir.path().join("config.yaml").canonicalize().unwrap()]}),
    );
    assert_eq!(preview["preview"]["new_services_not_included"], json!(["other"]));
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    e.alive("helper");
    assert_eq!(e.service("helper")["included"], true);
    assert_eq!(e.service("other")["included"], false);
    assert_eq!(e.service("helper")["recovery"]["used"], 0);
}

#[test]
fn foreground_manager_run_starts_the_sidecar_without_service_start() {
    let e = Env::new();
    e.write("config.yaml", &config());
    let mut child = Command::new(BIN)
        .arg("--root")
        .arg(&e.root)
        .args(["run", "-f", "config.yaml", "--services", "app"])
        .current_dir(e.dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    e.wait(|| e.root.join("run/discovery.json").exists());
    e.alive("helper");
    assert_eq!(e.service("other")["included"], false);
    e.ok(&["manager", "shutdown"]);
    e.wait(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
}

#[test]
fn daemon_sidecar_is_adopted_without_duplicate_start_on_manager_restart() {
    let e = Env::new();
    let adapter = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daemon_pidfile.py");
    let body = format!(
        r#"schema_version: 2
project_id: sidecars
services:
  app:
    enabled: false
    mode: foreground
    foreground: {{run: {{command: [/bin/sleep, '120']}}}}
  helper:
    sidecar: true
    mode: daemon
    env: {{DEMO_STATE: '.'}}
    recovery: {{enabled: false}}
    daemon:
      inspect: {{command: [/usr/bin/python3, '{adapter}'], response: dw-script-v1}}
      start: {{command: [/usr/bin/python3, '{adapter}'], response: dw-script-v1}}
      stop: {{command: [/usr/bin/python3, '{adapter}'], response: dw-script-v1}}
      watch_interval: 100ms
      confirmation: {{interval: 50ms, timeout: 2s}}
"#,
        adapter = adapter.display()
    );
    e.start_selected(&body);
    e.alive("helper");
    let pid = e.service("helper")["instance"]["pid"].clone();
    e.ok(&["manager", "shutdown", "--wait"]);
    e.ok(&["start", "-f", "config.yaml", "--services", "app"]);
    e.alive("helper");
    assert_eq!(e.service("helper")["instance"]["pid"], pid);
    assert_eq!(e.service("helper")["recovery"]["used"], 0);
}
