//! Runtime templates, canonical verbs and durable recovery control boundaries.
mod common;
mod runtime_args;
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
    fn start(&self, config: &str) {
        self.write("config.yaml", config);
        self.ok(&["start", "-f", "config.yaml"]);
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
        self.write("release", "cleanup");
        let discovery = std::fs::read(self.root.join("run/discovery.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let _ = self.run(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "5s"]);
        if let Some(d) = discovery
            && let (Some(pid), Ok(identity)) = (
                d["pid"].as_i64(),
                serde_json::from_value::<dw::platform::OsIdentity>(d["process_identity"].clone()),
            )
            && !matches!(dw::platform::verify(pid as i32, &identity), dw::platform::ProcLookup::Absent)
        {
            let _ = dw::platform::signal_verified(pid as i32, &identity, libc::SIGKILL);
        }
    }
}
fn config() -> String {
    r#"schema_version: 2
project_id: optimizations
services:
  a:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
    recovery: {enabled: false}
  b:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 1s}
    recovery: {enabled: false}
actions:
  prep:
    targets_from: runtime
    steps:
      - command: [./record.sh, '${DW_SERVICE_ID}']
        cwd: 'work/${DW_SERVICE_ID}'
        env: {TARGET: '${DW_SERVICE_ID}'}
  hold:
    targets_from: runtime
    steps: [{command: [/usr/bin/python3, hold.py]}]
"#
    .into()
}
#[test]
fn templates_verbs_plan_aliases_and_reload_start_share_configuration() {
    use std::os::unix::fs::PermissionsExt;
    let e = Env::new();
    for sid in ["a", "b"] {
        let d = e.dir.path().join("work").join(sid);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("record.sh"), "#!/bin/sh\nprintf '%s|%s' \"$1\" \"$TARGET\" > result\n").unwrap();
        std::fs::set_permissions(d.join("record.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    e.start(&config());
    e.ok(&["service", "prep", "-s", "a,b", "--yes", "--wait"]);
    for sid in ["a", "b"] {
        assert_eq!(
            std::fs::read_to_string(e.dir.path().join(format!("work/{sid}/result"))).unwrap(),
            format!("{sid}|{sid}")
        );
    }
    let plan = e.api("/v1/plans", json!({"action":"prep","targets":["a"]}));
    assert_eq!(plan["plan"]["action"], "task:prep");
    let result = e.api(
        "/v1/operations",
        json!({"action":"task:prep","targets":["a"],"confirmed_plan_id":plan["plan"]["plan_id"]}),
    );
    assert_eq!(e.terminal(result["operation_id"].as_str().unwrap())["outcome"], "success");
    assert!(
        e.json(&["service", "list", "--verbs"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["action"] == "task:prep")
    );
    e.wait(|| {
        e.json(&["operation", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o["phase"] == "terminal")
    });
    let before = e.json(&["start", "-f", "config.yaml"]);
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    let after = e.json(&["start", "-f", "config.yaml"]);
    assert_eq!(after["outcome"], "existing");
    assert_eq!(before["manager_run_id"], after["manager_run_id"]);
    let record = std::fs::read(e.root.join("deployment.json")).unwrap();
    e.ok(&["deployment", "init"]);
    assert_eq!(record, std::fs::read(e.root.join("deployment.json")).unwrap());
    e.write("config.yaml", &config().replace("stop_timeout: 1s", "stop_timeout: 2s"));
    let (code, out, err) = e.run(&["start", "-f", "config.yaml", "--format", "json"]);
    assert_eq!(code, 8);
    assert!(err.contains("config reload"));
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["error"]["code"], "config_mismatch");
}
#[test]
fn builtin_all_limits_recovery_and_suppression_to_included_services() {
    let e = Env::new();
    e.write("config.yaml", &config());
    e.ok(&["start", "-f", "config.yaml", "--services", "a"]);
    let (code, out, err) = e.run(&["recovery", "pause", "-s", "@all,b"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("'b' is not included"), "{err}");

    let pause = e.json(&["recovery", "pause", "-s", "@all"]);
    let id = pause["items"][0]["suppression_id"].as_str().unwrap();
    let suppressions = e.json(&["suppression", "list"]);
    assert_eq!(suppressions["items"][0]["detail"]["targets"], json!([service_a(&e)["service_uid"]]));
    let released = e.json(&["suppression", "release", id, "-s", "@all"]);
    assert_eq!(released["items"][0]["still_active"], json!([]));

    e.ok(&["recovery", "pause", "-s", "a"]);
    assert_eq!(e.json(&["recovery", "resume", "-s", "group:all"])["items"][0]["resumed"], json!(["a"]));
    assert_eq!(e.json(&["recovery", "reset", "-s", "@all"])["items"][0]["reset"], json!(["a"]));
    let drain = e.json(&["recovery", "reset", "-s", "@all", "--drain", "--wait"]);
    let extra = &drain["items"][0]["extra"];
    assert_eq!(extra["reset_applied"], true);
    assert_eq!(extra["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(extra["accounts"][0]["service_id"], "a");
    e.ok(&["recovery", "reverify", "-s", "@all"]);
    assert_eq!(e.json(&["status"])["items"][1]["included"], false);
}

#[test]
fn draining_reset_waits_fences_conflicts_and_preserves_user_pause() {
    let e = Env::new();
    e.write(
        "hold.py",
        "import pathlib,time\npathlib.Path('entered').touch()\nwhile not pathlib.Path('release').exists(): time.sleep(.01)\n",
    );
    e.start(&config());
    e.ok(&["recovery", "pause", "-s", "a"]);
    let task = e.json(&["service", "hold", "-s", "a"]);
    let task_id = task["operation_id"].as_str().unwrap();
    e.wait(|| e.dir.path().join("entered").exists());
    let drain = e.json(&["recovery", "reset", "-s", "a,b", "--drain"]);
    let id = drain["operation_id"].as_str().unwrap();
    assert_ne!(e.op(id)["phase"], "terminal");
    assert_eq!(e.run(&["service", "start", "-s", "a"]).0, 8);
    assert_eq!(e.run(&["recovery", "reset", "-s", "a"]).0, 8);
    e.write("release", "go");
    assert_eq!(e.terminal(task_id)["outcome"], "success");
    let done = e.terminal(id);
    let text = e.ok(&["operation", "get", id]);
    assert!(text.contains("applied=true drained=true") && text.contains("reserved=0"), "{text}");
    assert_eq!(done["outcome"], "success");
    assert_eq!(done["extra"]["reset_applied"], true);
    assert_eq!(done["extra"]["accounts"].as_array().unwrap().len(), 2);
    for a in done["extra"]["accounts"].as_array().unwrap() {
        assert_eq!(a["used"], 0);
        assert_eq!(a["reserved"], json!([]));
    }
    let suppress = e.json(&["suppression", "list"]);
    assert!(suppress.to_string().contains("user_pause"));
    assert!(!suppress.to_string().contains("budget reset draining"));
}
#[test]
fn drain_deadline_does_not_reset_and_until_recovery_preserves_intent() {
    let e = Env::new();
    e.write(
        "hold.py",
        "import pathlib,time\npathlib.Path('entered').touch()\nwhile not pathlib.Path('release').exists(): time.sleep(.01)\n",
    );
    e.start(&config());
    let task = e.json(&["service", "hold", "-s", "a"]);
    e.wait(|| e.dir.path().join("entered").exists());
    let (code, out, _) = e.run(&["recovery", "reset", "-s", "a", "--drain", "--timeout", "100ms", "--wait", "--format", "json"]);
    assert_eq!(code, 4);
    let timed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(timed["items"][0]["extra"]["reset_applied"], false);
    e.write("release", "go");
    e.terminal(task["operation_id"].as_str().unwrap());
    e.ok(&["service", "start", "-s", "a", "--wait"]);
    e.ok(&["recovery", "pause", "-s", "a"]);
    let stop = e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    assert!(stop.contains("preserved intent"), "{stop}");
    assert_eq!(e.json(&["status"])["items"][0]["desired_state"], "running");
    e.ok(&["service", "start", "-s", "a", "--wait"]);
    e.ok(&["service", "stop", "-s", "a", "--wait"]);
    assert_eq!(e.json(&["status"])["items"][0]["desired_state"], "stopped");
    e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    assert_eq!(e.json(&["status"])["items"][0]["desired_state"], "stopped");
}

#[test]
fn interrupted_drain_is_not_replayed_and_committed_reset_survives_restart() {
    let e = Env::new();
    e.write(
        "hold.py",
        "import pathlib,time\npathlib.Path('entered').touch()\nwhile not pathlib.Path('release').exists(): time.sleep(.01)\n",
    );
    e.start(&config());
    let task = e.json(&["service", "hold", "-s", "a"]);
    e.wait(|| e.dir.path().join("entered").exists());
    let drain = e.json(&["recovery", "reset", "-s", "a", "--drain"]);
    let id = drain["operation_id"].as_str().unwrap();
    let crash = || {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.join("run/discovery.json")).unwrap()).unwrap();
        let pid = d["pid"].as_i64().unwrap() as i32;
        let dw::platform::ProcLookup::Found(p) = dw::platform::proc_lookup(pid) else {
            panic!("manager missing")
        };
        dw::platform::signal_verified(pid, &p.identity, libc::SIGKILL).unwrap();
        e.wait(|| matches!(dw::platform::verify(pid, &p.identity), dw::platform::ProcLookup::Absent));
    };
    crash();
    e.ok(&["start", "-f", "config.yaml"]);
    assert_eq!(e.op(id)["outcome"], "unknown");
    let suppress = e.json(&["suppression", "list"]);
    assert!(!suppress["items"].as_array().unwrap().iter().any(|s| s["detail"]["root_operation_id"] == id));
    e.write("release", "go");
    // The orphan executor is deliberately retained as a safety block until reverified.
    let dw::store::LoadResult::Loaded { state, .. } = dw::store::Store::load(&e.root.join("projects/optimizations"), "optimizations") else {
        panic!("missing test state");
    };
    let old = state.op(task["operation_id"].as_str().unwrap()).unwrap();
    let pid = old.steps.iter().find_map(|s| s.executor.as_ref().map(|e| e.pid)).unwrap();
    e.wait(|| matches!(dw::platform::proc_lookup(pid), dw::platform::ProcLookup::Absent));
    e.ok(&["recovery", "reverify", "-s", "a"]);
    let done = e.json(&["recovery", "reset", "-s", "a", "--drain", "--wait"]);
    let done_id = done["operation_id"].as_str().unwrap();
    let epoch = done["items"][0]["extra"]["accounts"][0]["epoch"].clone();
    crash();
    e.ok(&["start", "-f", "config.yaml"]);
    let saved = e.op(done_id);
    assert_eq!(saved["outcome"], "success");
    assert_eq!(saved["extra"]["accounts"][0]["epoch"], epoch);
}

#[test]
fn api_stop_modes_share_canonical_request_identity_and_reset_endpoint_returns_operation() {
    let e = Env::new();
    e.start(&config());
    let hello = e.api("/v1/hello", Value::Null);
    let rid = format!("{}:stop-mode", hello["request_generation"].as_str().unwrap());
    let preview = e.api("/v1/plans", json!({"action":"stop","stop_mode":"until_recovery","targets":["a"]}));
    assert_eq!(preview["plan"]["action"], "stop_until_recovery");
    let request = json!({"action":"stop","stop_mode":"until_recovery","targets":["a"],"request_id":rid,"confirmed_plan_id":preview["plan"]["plan_id"]});
    let first = e.api("/v1/operations", request);
    e.terminal(first["operation_id"].as_str().unwrap());
    let again = e.api(
        "/v1/operations",
        json!({"action":"stop_until_recovery","targets":["a"],"request_id":rid,"confirmed_plan_id":preview["plan"]["plan_id"]}),
    );
    assert_eq!(first["operation_id"], again["operation_id"]);
    let reset = e.api("/v1/recovery/reset", json!({"targets":["a"],"drain":true,"timeout_ms":10000}));
    assert_eq!(e.terminal(reset["operation_id"].as_str().unwrap())["extra"]["drained"], true);
}

fn recovering_config() -> String {
    config().replacen("enabled: false", "enabled: true", 1).replacen(
        "recovery: {enabled: false}",
        "recovery: {enabled: true, max_attempts: 2, interval: 100ms}",
        1,
    )
}
fn service_a(e: &Env) -> Value {
    e.json(&["status"])["items"][0].clone()
}
fn kill_service_a(e: &Env) {
    let pid = service_a(e)["instance"]["pid"].as_i64().unwrap() as i32;
    let dw::platform::ProcLookup::Found(process) = dw::platform::proc_lookup(pid) else {
        panic!("service missing");
    };
    dw::platform::signal_verified(pid, &process.identity, libc::SIGKILL).unwrap();
}
#[test]
fn repeated_temporary_stops_do_not_spend_or_reset_the_failure_budget() {
    let e = Env::new();
    e.start(&recovering_config());
    e.wait(|| service_a(&e)["observed_liveness"] == "alive" && service_a(&e)["operation"].is_null());
    for _ in 0..12 {
        let before = service_a(&e)["instance"]["pid"].clone();
        e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
        e.wait(|| {
            let s = service_a(&e);
            s["observed_liveness"] == "alive" && s["instance"]["pid"] != before && s["operation"].is_null()
        });
        let s = service_a(&e);
        assert_eq!(s["recovery"]["used"], 0);
        assert_eq!(s["recovery"]["reserved"], 0);
        assert_eq!(s["recovery"]["next_allowed_ms"], 0);
    }
    for used in 1..=2 {
        let before = service_a(&e)["instance"]["pid"].clone();
        kill_service_a(&e);
        e.wait(|| {
            let s = service_a(&e);
            s["observed_liveness"] == "alive" && s["instance"]["pid"] != before && s["operation"].is_null()
        });
        assert_eq!(service_a(&e)["recovery"]["used"], used);
        // A requested stop/start must preserve prior genuine failure accounting.
        e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
        e.wait(|| {
            let s = service_a(&e);
            s["observed_liveness"] == "alive" && s["operation"].is_null()
        });
        assert_eq!(service_a(&e)["recovery"]["used"], used);
    }
    kill_service_a(&e);
    e.wait(|| service_a(&e)["observed_liveness"] == "absent");
    assert_eq!(service_a(&e)["recovery"]["state"], "exhausted");
}

#[test]
fn failed_temporary_resume_is_one_attempt_then_normal_recovery_is_bounded() {
    let e = Env::new();
    let body = recovering_config().replacen(
        "command: [/bin/sleep, '120']",
        "command: [/bin/sh, -c, 'if [ -f fail ]; then exit 1; fi; exec /bin/sleep 120']",
        1,
    );
    e.start(&body);
    e.wait(|| {
        let s = service_a(&e);
        s["observed_liveness"] == "alive" && s["operation"].is_null()
    });
    e.write("fail", "yes");
    e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    e.wait(|| {
        let s = service_a(&e);
        s["observed_liveness"] == "absent" && s["recovery"]["used"] == 2 && s["operation"].is_null()
    });
    let operations = e.json(&["operation", "list"]);
    assert_eq!(operations["items"].as_array().unwrap().iter().filter(|o| o["source"] == "resume").count(), 1);
    assert_eq!(service_a(&e)["recovery"]["state"], "exhausted");
}

#[test]
fn temporary_resume_survives_pause_and_manager_restart_but_manual_start_supersedes_it() {
    let e = Env::new();
    e.start(&recovering_config());
    e.wait(|| {
        let s = service_a(&e);
        s["observed_liveness"] == "alive" && s["operation"].is_null()
    });
    e.ok(&["recovery", "pause", "-s", "a"]);
    e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    assert!(!service_a(&e)["recovery"]["resume"].is_null());
    let discovery: Value = serde_json::from_slice(&std::fs::read(e.root.join("run/discovery.json")).unwrap()).unwrap();
    let pid = discovery["pid"].as_i64().unwrap() as i32;
    let dw::platform::ProcLookup::Found(process) = dw::platform::proc_lookup(pid) else {
        panic!("manager missing")
    };
    dw::platform::signal_verified(pid, &process.identity, libc::SIGKILL).unwrap();
    e.wait(|| matches!(dw::platform::verify(pid, &process.identity), dw::platform::ProcLookup::Absent));
    e.ok(&["start", "-f", "config.yaml"]);
    let paused = service_a(&e);
    assert_eq!(paused["recovery"]["state"], "paused");
    assert!(!paused["recovery"]["resume"].is_null());
    e.ok(&["recovery", "resume", "-s", "a"]);
    e.wait(|| {
        let s = service_a(&e);
        s["observed_liveness"] == "alive" && s["operation"].is_null()
    });
    assert_eq!(service_a(&e)["recovery"]["used"], 0);
    e.ok(&["recovery", "pause", "-s", "a"]);
    e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    assert!(!service_a(&e)["recovery"]["resume"].is_null());
    e.ok(&["service", "start", "-s", "a", "--wait"]);
    assert!(service_a(&e)["recovery"]["resume"].is_null());
    kill_service_a(&e);
    e.wait(|| service_a(&e)["observed_liveness"] == "absent");
    e.ok(&["recovery", "resume", "-s", "a"]);
    e.wait(|| {
        let s = service_a(&e);
        s["observed_liveness"] == "alive" && s["operation"].is_null()
    });
    assert_eq!(service_a(&e)["recovery"]["used"], 1);
}
