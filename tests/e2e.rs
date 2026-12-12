//! End-to-end tests driving the real `dw` binary with an isolated deployment root.
//! Tests have isolated state directories and serialize through the real domain lease.

mod common;

use dw::platform::{self, OsIdentity, ProcLookup};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");

struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
    _serial: common::SerialGuard,
}

impl Env {
    fn new() -> Env {
        let serial = common::serial();
        let e = Env {
            root: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
            _serial: serial,
        };
        let out = e.dw(&["deployment", "init"]);
        assert!(out.0 == 0, "init: {:?}", out);
        e
    }
    fn dw(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(BIN)
            .args(args)
            .env("DW_ROOT", self.root.path())
            .current_dir(self.work.path())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.extend(["--format", "json"]);
        let (_, out, err) = self.dw(&a);
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("not json: {out} / {err}"))
    }
    fn write(&self, name: &str, s: &str) -> PathBuf {
        let p = self.work.path().join(name);
        std::fs::write(&p, s).unwrap();
        p
    }
    fn svc(&self, id: &str) -> Value {
        let v = self.json(&["status"]);
        v["items"].as_array().unwrap().iter().find(|s| s["service_id"] == id).cloned().unwrap()
    }
    fn wait_for(&self, what: &str, mut f: impl FnMut(&Env) -> bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(20) {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("timed out waiting for {what}; status: {}", self.dw(&["status"]).1);
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if !self.root.path().join("run/discovery.json").exists() {
            return;
        }
        let _ = self.dw(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "30s"]);
        // Wait until the manager really released the deployment lock before the temp
        // directories disappear underneath it; otherwise a still-finishing exit loses
        // its state directory.
        let lock = self.root.path().join("manager.lock");
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) && crate::lock_held(&lock) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if crate::lock_held(&lock) {
            // Last resort: terminate the manager so later tests are not affected.
            if let Ok(d) = std::fs::read(self.root.path().join("run/discovery.json"))
                && let Ok(v) = serde_json::from_slice::<Value>(&d)
                && let Some(pid) = v["pid"].as_i64()
            {
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            }
        }
    }
}

/// Is an exclusive flock held on `path` (i.e. a manager still owns the deployment)?
fn lock_held(path: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(f) = std::fs::File::open(path) else { return false };
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
        return false;
    }
    true
}

fn fg_config(extra: &str) -> String {
    format!(
        r#"
schema_version: 2
project_id: t
defaults:
  recovery: {{enabled: true, max_attempts: 2, interval: 200ms}}
services:
  a:
    mode: foreground
    foreground:
      run: {{command: [/bin/sleep, "3600"]}}
      stop_timeout: 2s
  b:
    mode: foreground
    foreground:
      run: {{command: [/bin/sleep, "3600"]}}
      stop_timeout: 2s
    depends_on:
      a: {{coupling: strong}}
{extra}
"#
    )
}

fn pid_of(e: &Env, id: &str) -> Option<i64> {
    e.svc(id)["instance"]["pid"].as_i64()
}

struct ObservedProcess {
    pid: i32,
    identity: OsIdentity,
}

impl ObservedProcess {
    fn capture(pid: i32) -> Self {
        match platform::proc_lookup(pid) {
            ProcLookup::Found(p) if !p.zombie => Self { pid, identity: p.identity },
            other => panic!("expected running test process {pid}: {other:?}"),
        }
    }

    fn running(&self) -> bool {
        match platform::verify(self.pid, &self.identity) {
            ProcLookup::Found(p) => !p.zombie,
            ProcLookup::Absent => false,
            ProcLookup::Unknown(e) => panic!("cannot verify test process {}: {e}", self.pid),
        }
    }
}

struct KillOnDrop(ObservedProcess);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = platform::signal_verified(self.0.pid, &self.0.identity, libc::SIGKILL);
    }
}

#[test]
fn start_existing_run_conflict_and_shutdown() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let c = cfg.to_str().unwrap();
    let (code, out, err) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("started"));
    e.wait_for("a,b alive", |e| {
        e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["observed_liveness"] == "alive"
    });
    // repeated start with the same config → existing, no new run
    let run1 = e.json(&["status"])["manager_run_id"].clone();
    let (code, out, _) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0);
    assert!(out.contains("existing"), "{out}");
    assert_eq!(e.json(&["status"])["manager_run_id"], run1);
    // different scope → conflict
    let (code, _, _) = e.dw(&["start", "-f", c, "--services", "a"]);
    assert_eq!(code, 8);
    // different config → conflict
    let cfg2 = e.write("c2.yaml", &fg_config("").replace("max_attempts: 2", "max_attempts: 4"));
    let (code, _, err) = e.dw(&["start", "-f", cfg2.to_str().unwrap()]);
    assert_eq!(code, 8, "{err}");
    // run always conflicts while a manager exists
    let (code, _, _) = e.dw(&["run", "-f", c]);
    assert_eq!(code, 8);
    // different project → conflict
    let other = e.write("o.yaml", &fg_config("").replace("project_id: t", "project_id: other"));
    let (code, _, _) = e.dw(&["start", "-f", other.to_str().unwrap()]);
    assert_eq!(code, 8);
    let pa = ObservedProcess::capture(pid_of(&e, "a").unwrap() as i32);
    let (code, out, err) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    // foreground instance really stopped
    assert!(!pa.running());
    let (code, _, _) = e.dw(&["status"]);
    assert_eq!(code, 7, "no manager after shutdown");
}

#[test]
fn builtin_all_limits_service_control_and_wait_to_included_services() {
    let e = Env::new();
    let extra = r#"  c:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
"#;
    let cfg = e.write("c.yaml", &fg_config(extra));
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap(), "--services", "a,b"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a,b alive", |e| {
        e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["observed_liveness"] == "alive"
    });
    assert_eq!(e.svc("c")["included"], false);

    for selection in ["c", "@all,c"] {
        let (code, out, err) = e.dw(&["service", "stop", "-s", selection, "--yes", "--wait"]);
        assert_eq!(code, 2, "{out}{err}");
        assert!(err.contains("'c' is not included in management"), "{err}");
    }
    for args in [
        &["service", "plan", "stop", "-s", "@all"][..],
        &["service", "plan", "stop", "-s", "group:all", "--until-recovery"],
    ] {
        let plan = e.json(args);
        let targets: Vec<_> = plan["targets"].as_array().unwrap().iter().map(|t| t["service_id"].as_str().unwrap()).collect();
        assert_eq!(targets, ["a", "b"]);
        assert_eq!(plan["requires_confirmation"], true);
    }
    for verb in ["start", "restart", "reload", "exclude"] {
        let plan = e.json(&["service", "plan", verb, "-s", "@all"]);
        let ids: Vec<_> = plan["targets"].as_array().unwrap().iter().map(|t| t["service_id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b"], "{verb}");
    }
    let include = e.json(&["service", "plan", "include", "-s", "@all"]);
    assert_eq!(include["targets"][2]["service_id"], "c");
    let (code, out, err) = e.dw(&["service", "stop", "-s", "@all", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("outcome=success"), "{out}");
    assert!(err.lines().any(|line| line == "stop affects: a, b"), "{err}");
    for id in ["a", "b"] {
        let svc = e.svc(id);
        assert_eq!(svc["desired_state"], "stopped");
        assert_eq!(svc["observed_liveness"], "absent");
    }
    let wait = |condition: &str| {
        let (code, out, err) = e.dw(&["wait", "-s", "@all", "--condition", condition, "--timeout", "5s"]);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(out.lines().count(), 2, "{out}");
        assert!(err.is_empty(), "{err}");
    };
    wait("stopped");
    for verb in ["start", "restart"] {
        let (code, out, err) = e.dw(&["service", verb, "-s", "group:all", "--yes", "--wait"]);
        assert_eq!(code, 0, "{verb}: {out}{err}");
        wait("alive");
    }
    assert_eq!(e.svc("c")["included"], false);
    let (code, out, err) = e.dw(&["wait", "-s", "@all,c", "--condition", "alive", "--timeout", "100ms"]);
    assert_eq!(code, 4, "{out}{err}");
    assert!(out.contains("c: not satisfied (not included in management)"), "{out}");
    for verb in ["stop", "exclude"] {
        let (code, out, err) = e.dw(&["service", verb, "-s", "@all", "--yes", "--wait"]);
        assert_eq!(code, 0, "{verb}: {out}{err}");
    }
    let (code, out, err) = e.dw(&["service", "start", "-s", "@all", "--wait"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("no included services"), "{err}");
    let (code, out, err) = e.dw(&["service", "include", "-s", "@all", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(e.svc("c")["included"], true);
}

#[test]
fn recovery_budget_and_manual_stop_intent() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    let p1 = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p1 as i32, libc::SIGKILL) };
    e.wait_for("a recovered", |e| {
        pid_of(e, "a").map(|p| p != p1).unwrap_or(false) && e.svc("a")["observed_liveness"] == "alive"
    });
    assert_eq!(e.svc("a")["recovery"]["used"], 1);
    // exhaust: kill twice more
    for _ in 0..2 {
        let p = pid_of(&e, "a").unwrap();
        unsafe { libc::kill(p as i32, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(1200));
    }
    e.wait_for("budget exhausted", |e| e.svc("a")["recovery"]["state"] == "exhausted");
    assert_eq!(e.svc("a")["observed_liveness"], "absent");
    // manual start is still allowed and does not refill the budget
    let (code, out, err) = e.dw(&["service", "start", "-s", "a", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(e.svc("a")["recovery"]["used"], 2);
    // manual stop sets persistent stop intent: no recovery
    // `b` depends on `a` and runs: without confirmation the stop is refused (non-tty)
    let (code, _, _) = e.dw(&["service", "stop", "-s", "a", "--wait"]);
    assert_eq!(code, 2);
    let (code, _, _) = e.dw(&["service", "stop", "-s", "a", "--wait", "--yes"]);
    assert_eq!(code, 0);
    std::thread::sleep(Duration::from_millis(800));
    let a = e.svc("a");
    assert_eq!(a["desired_state"], "stopped");
    assert_eq!(a["observed_liveness"], "absent");
    // reset budget does not start a stopped service
    let (code, _, _) = e.dw(&["recovery", "reset", "-s", "a"]);
    assert_eq!(code, 0);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(e.svc("a")["observed_liveness"], "absent");
    assert_eq!(e.svc("a")["recovery"]["used"], 0);
}

#[test]
fn pause_suppression_and_wait_conditions() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("b alive", |e| e.svc("b")["observed_liveness"] == "alive");
    let (code, _, _) = e.dw(&["recovery", "pause", "-s", "b"]);
    assert_eq!(code, 0);
    let p = pid_of(&e, "b").unwrap();
    unsafe { libc::kill(p as i32, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(e.svc("b")["observed_liveness"], "absent");
    assert_eq!(e.svc("b")["recovery"]["state"], "paused");
    // condition waits do not change anything
    let (code, _, _) = e.dw(&["wait", "-s", "b", "--condition", "alive", "--timeout", "1s"]);
    assert_eq!(code, 4);
    let (code, _, _) = e.dw(&["wait", "-s", "b", "--condition", "stopped", "--timeout", "2s"]);
    assert_eq!(code, 0);
    let (code, _, _) = e.dw(&["wait", "-s", "nope", "--condition", "alive", "--timeout", "1s"]);
    assert_eq!(code, 2, "unknown targets are rejected, not 'satisfied'");
    let (code, _, _) = e.dw(&["recovery", "resume", "-s", "b"]);
    assert_eq!(code, 0);
    e.wait_for("b recovered after resume", |e| e.svc("b")["observed_liveness"] == "alive");
}

#[test]
fn strong_group_start_failure_and_cancel() {
    let e = Env::new();
    let extra = r#"  c:
    mode: foreground
    foreground:
      run: {command: [/nonexistent/binary]}
    recovery: {enabled: false}
  d:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
    depends_on:
      c: {coupling: strong}
"#;
    let cfg = e.write("c.yaml", &fg_config(extra));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("initial op done", |e| e.json(&["operation", "list"])["items"][0]["phase"] == "terminal");
    let op = e.json(&["operation", "list"])["items"].as_array().unwrap().last().unwrap().clone();
    let items = op["items"].as_array().unwrap();
    let get = |id: &str| items.iter().find(|i| i["service_id"] == id).unwrap().clone();
    assert_eq!(get("c")["outcome"], "failed");
    assert_eq!(get("d")["outcome"], "skipped");
    assert_eq!(get("a")["outcome"], "success", "independent group continues");
    assert_eq!(op["outcome"], "partial");
    // d carries a group-failure suppression; no automatic start
    let d = e.svc("d");
    assert!(d["suppressions"].as_array().unwrap().iter().any(|s| s["kind"] == "group_failure"), "{d}");
    // an explicit start of d releases only d's part; it then waits on c and fails, a stays fine
    let (code, out, _) = e.dw(&["service", "start", "-s", "d", "--wait", "--wait-timeout", "30s"]);
    assert_ne!(code, 0, "{out}");
}

#[test]
fn daemon_script_protocol_lifecycle() {
    let e = Env::new();
    let state = e.work.path().join("st");
    std::fs::create_dir_all(&state).unwrap();
    // A minimal POSIX-sh dw-script-v1 adapter using a pid file; identity is obtained by
    // asking dw itself is not possible from sh, so this test uses a pid_file inspector.
    let script = format!(
        r#"#!/bin/sh
# exit_code adapter for start/stop; inspection via pid_file
case "$1" in
  start) /bin/sleep 3600 >/dev/null 2>&1 </dev/null & echo $! > {st}/d.pid; exit 0 ;;
  stop) kill $(cat {st}/d.pid) 2>/dev/null; rm -f {st}/d.pid; exit 0 ;;
  fail) exit 3 ;;
esac
"#,
        st = state.display()
    );
    let sp = e.write("adm.sh", &script);
    let cfg = format!(
        r#"
schema_version: 2
project_id: dmn
services:
  d:
    mode: daemon
    daemon:
      pid_file: {{path: {st}/d.pid, missing_means_absent: true}}
      start: {{command: [/bin/sh, {sp}, start], response: exit_code, timeout: 5s}}
      stop: {{command: [/bin/sh, {sp}, stop], response: exit_code, timeout: 5s}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 300ms
    recovery: {{max_attempts: 1, interval: 100ms}}
"#,
        st = state.display(),
        sp = sp.display()
    );
    let c = e.write("d.yaml", &cfg);
    let (code, out, err) = e.dw(&["start", "-f", c.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("daemon alive", |e| e.svc("d")["observed_liveness"] == "alive");
    let pid: i32 = std::fs::read_to_string(state.join("d.pid")).unwrap().trim().parse().unwrap();
    assert_eq!(e.svc("d")["instance"]["pid"], pid);
    let original = ObservedProcess::capture(pid);
    // manager shutdown keeps daemons
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
    assert!(original.running(), "daemon kept running after manager exit");
    // restart manager: adopts the same instance, does not start another
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("adopted", |e| e.svc("d")["observed_liveness"] == "alive");
    assert_eq!(e.svc("d")["instance"]["pid"], pid);
    // external kill → recovery (budget 1)
    assert!(platform::signal_verified(pid, &original.identity, libc::SIGKILL).unwrap());
    e.wait_for("daemon recovered", |e| {
        e.svc("d")["instance"]["pid"].as_i64().map(|p| p != pid as i64).unwrap_or(false)
    });
    assert_eq!(e.svc("d")["recovery"]["used"], 1);
    // explicit stop
    let (code, out, err) = e.dw(&["service", "stop", "-s", "d", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(e.svc("d")["observed_liveness"], "absent");
}

#[test]
fn config_validation_errors() {
    let e = Env::new();
    let bad = e.write(
        "bad.yaml",
        "schema_version: 2\nproject_id: x\nservices:\n  a:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n    bogus: 1\n",
    );
    let (code, _, err) = e.dw(&["config", "validate", "-f", bad.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert!(err.contains("unknown_field") && err.contains(":7:"), "{err}");
    let v = e.json(&["config", "validate", "-f", bad.to_str().unwrap()]);
    assert_eq!(v["outcome"], "invalid");
    // status/connect never starts a manager
    let (code, _, _) = e.dw(&["status"]);
    assert_eq!(code, 7);
}

#[test]
fn manager_crash_leaves_orphan_restricted() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive");
    let pa = ObservedProcess::capture(pid_of(&e, "a").unwrap() as i32);
    let mpid = e.json(&["instances", "list"])["managers"][0]["pid"].as_i64().unwrap() as i32;
    unsafe { libc::kill(mpid, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(500));
    let (code, _, _) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0);
    std::thread::sleep(Duration::from_millis(1500));
    let a = e.svc("a");
    assert!(a["safety_blocks"].as_array().unwrap().iter().any(|b| b["kind"] == "orphan_foreground"), "{a}");
    // no duplicate instance was started while the orphan lives
    assert!(pa.running());
    assert_eq!(a["instance"]["pid"], pa.pid);
    // explicit stop handles the verified orphan; start then works
    let (code, out, err) = e.dw(&["service", "stop", "-s", "a,b", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = e.dw(&["service", "start", "-s", "a,b", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
}

#[test]
fn request_dedupe_and_read_only() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
        let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
        let rd = PathBuf::from(d["read_socket"].as_str().unwrap());
        let hello = http(&ctl, "GET", "/v1/hello", None).await.1;
        let rid = format!("{}:abcdef0123456789abcdef0123456789", hello["request_generation"].as_str().unwrap());
        let body = serde_json::json!({"request_id": rid, "action": "restart", "targets": ["b"]});
        let (s1, v1) = http(&ctl, "POST", "/v1/operations", Some(&body)).await;
        let (s2, v2) = http(&ctl, "POST", "/v1/operations", Some(&body)).await;
        assert_eq!(s1, 202);
        assert_eq!(s2, 202);
        assert_eq!(v1["operation_id"], v2["operation_id"], "same request id → same operation");
        let body2 = serde_json::json!({"request_id": rid, "action": "stop", "targets": ["b"]});
        let (s3, _) = http(&ctl, "POST", "/v1/operations", Some(&body2)).await;
        assert_eq!(s3, 409, "same id different content");
        // read-only entry cannot mutate even with a raw request
        let (s4, v4) = http(&rd, "POST", "/v1/operations", Some(&serde_json::json!({"action": "stop", "targets": ["a"]}))).await;
        assert_eq!(s4, 403, "{v4}");
        let (s5, _) = http(&rd, "POST", "/v1/recovery/pause", Some(&serde_json::json!({"targets": ["a"]}))).await;
        assert_eq!(s5, 403);
        // empty selection is never "all"
        let (s6, _) = http(&ctl, "POST", "/v1/operations", Some(&serde_json::json!({"action": "stop", "targets": []}))).await;
        assert_eq!(s6, 400);
    });
}

async fn http(sock: &Path, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: dw\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
        b.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out);
    let status: u16 = text.split_whitespace().nth(1).unwrap().parse().unwrap();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
    // handle chunked bodies crudely
    let json_start = body.find('{').unwrap_or(0);
    let json_end = body.rfind('}').map(|i| i + 1).unwrap_or(body.len());
    (status, serde_json::from_str(&body[json_start..json_end]).unwrap_or(Value::Null))
}

#[test]
fn storage_failure_restricts_then_recovers() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let sd = e.root.path().join("projects/t");
    std::fs::write(sd.join(".fail-commits"), "").unwrap();
    // a mutation now cannot be durably accepted
    let (code, _, err) = e.dw(&["service", "stop", "-s", "b", "--wait"]);
    assert_ne!(code, 0, "{err}");
    let st = e.json(&["status"]);
    assert!(st["manager_status"].as_str().unwrap().starts_with("restricted"), "{st}");
    // dispatch is suspended: crashes are observed but not recovered
    let pa = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(pa as i32, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(e.svc("a")["observed_liveness"], "absent");
    // manual retry while the disk is still failing reports the error
    let (code, _, _) = e.dw(&["manager", "storage-retry"]);
    assert_ne!(code, 0);
    // fix the disk: automatic retry (or explicit) clears the restriction and recovery resumes
    std::fs::remove_file(sd.join(".fail-commits")).unwrap();
    let (code, out, err) = e.dw(&["manager", "storage-retry"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("serving", |e| e.json(&["status"])["manager_status"] == "serving");
    e.wait_for("a recovered", |e| e.svc("a")["observed_liveness"] == "alive");
    // the rejected stop was not accepted: b keeps its running intent
    assert_eq!(e.svc("b")["desired_state"], "running");
}

#[test]
fn automatic_storage_retry() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let sd = e.root.path().join("projects/t");
    std::fs::write(sd.join(".fail-commits"), "").unwrap();
    let _ = e.dw(&["recovery", "pause", "-s", "a"]);
    assert!(e.json(&["status"])["manager_status"].as_str().unwrap().starts_with("restricted"));
    std::fs::remove_file(sd.join(".fail-commits")).unwrap();
    e.wait_for("auto retry cleared restriction", |e| e.json(&["status"])["manager_status"] == "serving");
}

#[test]
fn offline_state_repair() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("idle", |e| e.svc("b")["operation"].is_null() && e.svc("b")["observed_liveness"] == "alive");
    // state commands refuse while a manager runs
    let (code, _, _) = e.dw(&["state", "check", "--project", "t"]);
    assert_eq!(code, 8);
    // generate enough commits for a backup
    for _ in 0..6 {
        e.dw(&["recovery", "pause", "-s", "a"]);
        e.dw(&["recovery", "resume", "-s", "a"]);
    }
    let r = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(
        r.0,
        0,
        "shutdown: {r:?}\nlog: {}",
        std::fs::read_to_string(e.root.path().join("manager.log")).unwrap_or_default()
    );
    let sp = e.root.path().join("projects/t/state.json");
    let (code, out, _) = e.dw(&["state", "check", "--project", "t"]);
    assert_eq!(code, 0, "{out}");
    // corrupt state.json → manager starts restricted, nothing is dispatched
    let txt = std::fs::read_to_string(&sp).unwrap();
    std::fs::write(&sp, txt.replace("\"desired\":\"running\"", "\"desired\":\"stopped\"")).unwrap();
    let (code, out, _) = e.dw(&["state", "check", "--project", "t", "--format", "json"]);
    assert_eq!(code, 1);
    let rep: Value = serde_json::from_str(&out).unwrap();
    let (code, out, _) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0);
    assert!(out.contains("RESTRICTED"), "{out}");
    let (code, _, _) = e.dw(&["service", "start", "-s", "a"]);
    assert_ne!(code, 0, "restricted manager rejects mutations");
    let (code, _, _) = e.dw(&["manager", "storage-retry"]);
    assert_ne!(code, 0, "load-time damage cannot be retried in-process");
    e.dw(&["manager", "shutdown", "--wait"]);
    // explicit restore of the newest valid backup
    let backup = rep["backups"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|b| b["valid"] == true)
        .map(|b| b["file"].as_str().unwrap().to_string());
    if let Some(b) = backup {
        let (code, out, err) = e.dw(&["state", "restore", "--project", "t", "--backup", &b, "--yes"]);
        assert_eq!(code, 0, "{out}{err}");
    } else {
        let (code, _, _) = e.dw(&["state", "reinit", "--project", "t", "--yes"]);
        assert_eq!(code, 0);
    }
    let (code, out, _) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0);
    assert!(!out.contains("RESTRICTED"), "{out}");
    e.wait_for("a running again", |e| e.svc("a")["observed_liveness"] == "alive");
}

#[test]
fn impact_confirmation_enforced_server_side() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
        let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
        // raw stop of two running services without a plan → rejected
        let (s, v) = http(
            &ctl,
            "POST",
            "/v1/operations",
            Some(&serde_json::json!({"action": "stop", "targets": ["a", "b"]})),
        )
        .await;
        assert_eq!(s, 409, "{v}");
        assert_eq!(v["error"]["code"], "confirmation_required");
        // stopping only `a` while `b` (dependent) runs also needs confirmation
        let (s, _) = http(&ctl, "POST", "/v1/operations", Some(&serde_json::json!({"action": "stop", "targets": ["a"]}))).await;
        assert_eq!(s, 409);
        // preview, then the world changes (b stopped) → stale plan
        let (_, p) = http(&ctl, "POST", "/v1/plans", Some(&serde_json::json!({"action": "stop", "targets": ["a", "b"]}))).await;
        let pid = p["plan"]["plan_id"].as_str().unwrap().to_string();
        assert_eq!(p["plan"]["requires_confirmation"], true);
        // a plan for a different target set is not accepted
        let (s, v) = http(
            &ctl,
            "POST",
            "/v1/operations",
            Some(&serde_json::json!({"action": "stop", "targets": ["a"], "confirmed_plan_id": pid})),
        )
        .await;
        assert_eq!(s, 409, "{v}");
        assert_eq!(v["error"]["code"], "stale_plan");
        // matching plan → accepted
        let (s, v) = http(
            &ctl,
            "POST",
            "/v1/operations",
            Some(&serde_json::json!({"action": "stop", "targets": ["a", "b"], "confirmed_plan_id": pid})),
        )
        .await;
        assert_eq!(s, 202, "{v}");
    });
    e.wait_for("stopped", |e| {
        e.svc("a")["observed_liveness"] == "absent" && e.svc("b")["observed_liveness"] == "absent"
    });
    // starting needs no confirmation
    e.wait_for("stop op finished", |e| e.svc("a")["operation"].is_null() && e.svc("b")["operation"].is_null());
    let (code, _, err) = e.dw(&["service", "start", "-s", "a,b", "--wait"]);
    assert_eq!(code, 0, "{err}");
    // plan impact changes when running state changes
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
        let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
        let (_, p) = http(
            &ctl,
            "POST",
            "/v1/plans",
            Some(&serde_json::json!({"action": "restart", "targets": ["a", "b"]})),
        )
        .await;
        let pid = p["plan"]["plan_id"].as_str().unwrap().to_string();
        let (s, _) = http(&ctl, "POST", "/v1/operations", Some(&serde_json::json!({"action": "stop", "targets": ["b"]}))).await;
        assert_eq!(s, 202);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (s, v) = http(
            &ctl,
            "POST",
            "/v1/operations",
            Some(&serde_json::json!({"action": "restart", "targets": ["a", "b"], "confirmed_plan_id": pid})),
        )
        .await;
        assert_eq!(s, 409, "{v}");
        assert_eq!(v["error"]["code"], "stale_plan");
    });
}

#[test]
fn persisted_output_and_diagnostics() {
    let e = Env::new();
    let cfg = e.write(
        "c.yaml",
        &fg_config("").replace("project_id: t", "project_id: t\nenv: {API_TOKEN: s3cr3t-value}").replace(
            r#"run: {command: [/bin/sleep, "3600"]}"#,
            r#"run: {command: [/bin/sh, -c, "echo hello-from-$$((40+2)); exec sleep 3600"]}"#,
        ),
    );
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    std::thread::sleep(Duration::from_millis(300));
    e.dw(&["manager", "shutdown", "--wait"]);
    e.dw(&["start", "-f", c]);
    e.wait_for("idle again", |e| e.svc("b")["observed_liveness"] == "alive");
    std::thread::sleep(Duration::from_millis(300));
    // durable history spans both runs
    let (code, out, err) = e.dw(&["logs", "--service", "a", "--persisted", "--tail", "50", "--format", "json"]);
    assert_eq!(code, 0, "{err}");
    let runs: std::collections::BTreeSet<String> = out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "record" && v["record"]["text"] == "hello-from-42")
        .filter_map(|v| v["run"].as_str().map(String::from))
        .collect();
    assert_eq!(runs.len(), 2, "{out}");
    let (code, out, _) = e.dw(&["events", "--persisted", "--tail", "500"]);
    assert_eq!(code, 0);
    assert!(out.contains("exit"), "{out}");
    // diagnostics bundle: redacted, no business output
    let d = e.work.path().join("diag");
    let (code, _, err) = e.dw(&["diag", "bundle", "-o", d.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    for f in [
        "version.json",
        "hello.json",
        "services.json",
        "config-redacted.json",
        "events.ndjson",
        "notes.json",
    ] {
        assert!(d.join(f).exists(), "{f}");
    }
    let all: String = std::fs::read_dir(&d)
        .unwrap()
        .flatten()
        .map(|f| std::fs::read_to_string(f.path()).unwrap_or_default())
        .collect();
    assert!(!all.contains("hello-from-42"), "bundle must not contain business output by default");
    // ... unless the user explicitly asks for that source
    let d2 = e.work.path().join("diag2");
    let (code, _, err) = e.dw(&[
        "diag",
        "bundle",
        "-o",
        d2.to_str().unwrap(),
        "--include-output",
        "svc:a",
        "--output-lines",
        "50",
    ]);
    assert_eq!(code, 0, "{err}");
    let included: String = std::fs::read_dir(&d2)
        .unwrap()
        .flatten()
        .map(|f| std::fs::read_to_string(f.path()).unwrap_or_default())
        .collect();
    assert!(included.contains("hello-from-42"), "an explicitly named source is included");
    let notes = std::fs::read_to_string(d2.join("notes.json")).unwrap();
    assert!(notes.contains("included_output") && notes.contains("svc:a"), "the consent is recorded: {notes}");
    assert!(!all.contains("s3cr3t-value"), "environment values are not included");
}

fn file_log_records(e: &Env, source: &str) -> Vec<Value> {
    let (code, out, err) = e.dw(&["logs", "--service", "a", "--source", source, "--tail", "100", "--format", "json"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
    out.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|frame| frame["type"] == "record")
        .map(|frame| frame["record"].clone())
        .collect()
}

fn file_log_source_status(e: &Env, source: &str) -> String {
    e.json(&["logs", "--list"])["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["source_id"] == source)
        .and_then(|item| item["status"].as_str())
        .unwrap_or("")
        .to_owned()
}

#[test]
fn file_log_sets_cli_validate_rotate_and_keep_legacy_sources() {
    use std::io::Write;

    let e = Env::new();
    let original = fg_config("").replace(
        "  a:\n",
        "  a:\n    logs:\n      - {id: main, paths: ['run/db.log', 'run/db*.log', 'run/db.log.*'], exclude: ['**/*.gz']}\n      - {id: legacy, path: run/legacy.log}\n",
    );
    let cfg = e.write("c.yaml", &original);
    let (code, out, err) = e.dw(&["config", "validate", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("valid: project t (2 services)"), "{out}");
    assert!(err.is_empty(), "{err}");

    let invalid = e.write("invalid.yaml", &original.replace("id: main, paths:", "id: main, path: run/db.log, paths:"));
    let (code, out, err) = e.dw(&["config", "validate", "-f", invalid.to_str().unwrap()]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("services.a.logs[0]") && err.contains("path"), "{err}");

    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("file sources initial scan", |e| {
        file_log_source_status(e, "svc:a:main") == "waiting_for_file" && file_log_source_status(e, "svc:a:legacy") == "waiting_for_file"
    });
    std::fs::create_dir(e.work.path().join("run")).unwrap();
    let active = e.work.path().join("run/db.log");
    let mut old = std::fs::OpenOptions::new().create(true).append(true).open(&active).unwrap();
    old.write_all(b"old-before-rotation\n").unwrap();
    e.write("run/legacy.log", "legacy-file-line\n");
    e.wait_for("initial file output", |e| {
        file_log_records(e, "main").iter().any(|record| record["text"] == "old-before-rotation")
            && file_log_records(e, "legacy").iter().any(|record| record["text"] == "legacy-file-line")
    });

    std::fs::rename(&active, e.work.path().join("run/db.log.1")).unwrap();
    e.write("run/db.log", "new-after-rotation\n");
    e.wait_for("replacement file discovered", |e| {
        file_log_records(e, "main").iter().any(|record| record["text"] == "new-after-rotation")
    });
    // This write happens after the replacement was consumed: draining the old
    // handle just once at rename time would lose it.
    old.write_all(b"old-late-write\n").unwrap();
    e.write("run/db-2026-12-10.log", "next-day-line\n");
    e.write("run/db.log.2", "archived-between-scans\n");
    e.write("run/db.log.2.gz", "excluded-archive-line\n");
    e.wait_for("late and date-named output", |e| {
        let records = file_log_records(e, "main");
        records.iter().any(|record| record["text"] == "old-late-write")
            && records.iter().any(|record| record["text"] == "next-day-line")
            && records.iter().any(|record| record["text"] == "archived-between-scans")
    });
    let records = file_log_records(&e, "main");
    for text in [
        "old-before-rotation",
        "new-after-rotation",
        "old-late-write",
        "next-day-line",
        "archived-between-scans",
    ] {
        assert_eq!(records.iter().filter(|record| record["text"] == text).count(), 1, "{records:?}");
    }
    assert!(!records.iter().any(|record| record["text"] == "excluded-archive-line"), "{records:?}");
    assert!(records.iter().all(|record| record["source_id"] == "svc:a:main"));
    let before = records.iter().find(|record| record["text"] == "old-before-rotation").unwrap();
    let late = records.iter().find(|record| record["text"] == "old-late-write").unwrap();
    let new = records.iter().find(|record| record["text"] == "new-after-rotation").unwrap();
    assert_eq!(before["generation"], late["generation"], "rename keeps the file identity");
    assert_ne!(before["generation"], new["generation"], "the replacement has its own identity");

    let (code, out, err) = e.dw(&["logs", "--service", "a", "--source", "main", "--tail", "100"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
    assert!(out.contains("file   old-late-write") && out.contains("file   next-day-line"), "{out}");
    let (code, out, err) = e.dw(&["logs", "--list"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.lines().filter(|line| line.starts_with("svc:a:main ")).count(), 1, "{out}");
    assert_eq!(out.lines().filter(|line| line.starts_with("svc:a:legacy ")).count(), 1, "{out}");
}

#[test]
fn file_log_sets_config_reload_keeps_partial_lines_and_applies_new_patterns() {
    use std::io::Write;

    let e = Env::new();
    let original = fg_config("").replace("  a:\n", "  a:\n    logs: [{id: main, paths: ['run/db-*.log']}]\n");
    let cfg = e.write("c.yaml", &original);
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("startup and first scan", |e| {
        e.svc("b")["observed_liveness"] == "alive"
            && e.svc("a")["operation"].is_null()
            && e.svc("b")["operation"].is_null()
            && file_log_source_status(e, "svc:a:main") == "waiting_for_file"
    });
    let instance = e.svc("a")["instance"].clone();
    std::fs::create_dir(e.work.path().join("run")).unwrap();
    let mut old = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(e.work.path().join("run/db-today.log"))
        .unwrap();
    old.write_all(b"before-reload\npartial-").unwrap();
    e.wait_for("partial line read", |e| {
        file_log_records(e, "main").iter().any(|record| record["text"] == "before-reload")
    });
    let changed = original.replace("max_attempts: 2", "max_attempts: 5");
    e.write("c.yaml", &changed);
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("config reloaded"), "{out}");
    old.write_all(b"continued\n").unwrap();
    e.wait_for("preserved partial line", |e| {
        file_log_records(e, "main").iter().any(|record| record["text"] == "partial-continued")
    });
    let records = file_log_records(&e, "main");
    assert_eq!(records.iter().filter(|record| record["text"] == "before-reload").count(), 1, "{records:?}");
    assert!(!records.iter().any(|record| record["text"] == "partial-"), "{records:?}");

    e.write("c.yaml", &changed.replace("run/db-*.log", "run/new-*.log"));
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("replacement pattern initial scan", |e| {
        file_log_source_status(e, "svc:a:main") == "waiting_for_file"
    });
    old.write_all(b"removed-pattern-line\n").unwrap();
    e.write("run/new-today.log", "replacement-pattern-line\n");
    e.wait_for("replacement pattern output", |e| {
        file_log_records(e, "main").iter().any(|record| record["text"] == "replacement-pattern-line")
    });
    let records = file_log_records(&e, "main");
    assert!(!records.iter().any(|record| record["text"] == "removed-pattern-line"), "{records:?}");
    assert_eq!(e.svc("a")["instance"], instance, "log changes do not restart the service");
}

#[test]
fn executable_local_deployment_root() {
    // Copy the binary so each test has its own executable-local configuration.
    // Keep the relative deployment path within macOS's Unix socket path limit.
    let work = tempfile::tempdir_in("/tmp").unwrap();
    let root = tempfile::Builder::new().prefix(".dw-collection-").tempdir_in(work.path()).unwrap();
    let e = Env {
        root,
        work,
        _serial: common::serial(),
    };
    let scripts = e.work.path().join("scripts");
    let elsewhere = e.work.path().join("elsewhere");
    std::fs::create_dir(&scripts).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    let scripts = scripts.canonicalize().unwrap();
    let elsewhere = elsewhere.canonicalize().unwrap();
    let bin = scripts.join("dw");
    std::fs::copy(BIN, &bin).unwrap();
    let pointer = scripts.join("deployment-root");
    let run = |exe: &Path, args: &[&str], env_root: Option<&Path>| {
        let mut cmd = Command::new(exe);
        cmd.args(args).current_dir(&elsewhere).env_remove("DW_ROOT");
        if let Some(root) = env_root {
            cmd.env("DW_ROOT", root);
        }
        let o = cmd.output().unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let show = ["deployment", "show", "--format", "json"];
    let (code, baseline, err) = run(&bin, &show, None);
    assert_eq!(code, 0, "{baseline}{err}");
    assert!(err.is_empty(), "{err}");
    // An empty local pointer retains the existing system/default selection.
    std::fs::write(&pointer, " \n\t").unwrap();
    let (code, empty, err) = run(&bin, &show, None);
    assert_eq!(code, 0, "{empty}{err}");
    assert_eq!(
        serde_json::from_str::<Value>(&empty).unwrap(),
        serde_json::from_str::<Value>(&baseline).unwrap()
    );
    // A pointer in cwd must not affect selection. Relative paths use the binary directory.
    std::fs::write(elsewhere.join("deployment-root"), "/wrong-cwd-root").unwrap();
    let relative = format!("../{}", e.root.path().file_name().unwrap().to_str().unwrap());
    std::fs::write(&pointer, format!("  {relative}\n")).unwrap();
    let (code, out, err) = run(&bin, &show, None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let selected = scripts.join(&relative);
    assert_eq!(v["deployment_root"], selected.to_str().unwrap());
    assert_eq!(v["source"], "exe:deployment-root");
    // Absolute pointers are accepted too, including when invoked via a symlink elsewhere.
    std::fs::write(&pointer, e.root.path().to_str().unwrap()).unwrap();
    let link = elsewhere.join("dw");
    std::os::unix::fs::symlink(&bin, &link).unwrap();
    let (code, out, err) = run(&link, &show, None);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["deployment_root"], e.root.path().to_str().unwrap());
    assert_eq!(v["source"], "exe:deployment-root");
    // DW_ROOT overrides the local pointer, and --root overrides DW_ROOT.
    let (code, out, err) = run(&bin, &show, Some(Path::new("env-root")));
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["deployment_root"], elsewhere.join("env-root").to_str().unwrap());
    assert_eq!(v["source"], "env:DW_ROOT");
    let (code, out, err) = run(&bin, &["--root", "flag-root", "deployment", "show", "--format", "json"], Some(e.root.path()));
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["deployment_root"], elsewhere.join("flag-root").to_str().unwrap());
    // Exercise init, missing-manager diagnostics, detached startup, status and apply.
    std::fs::write(&pointer, &relative).unwrap();
    let (code, out, err) = run(&bin, &["deployment", "init"], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("deployment "), "{out}");
    assert!(err.is_empty(), "{err}");
    let (code, out, err) = run(&bin, &["status"], None);
    assert_eq!(code, 7, "{out}{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains(&format!("no manager in deployment {}", selected.display())), "{err}");
    let cfg = e.write("local.yaml", &fg_config(""));
    let (code, out, err) = run(&bin, &["start", "-f", cfg.to_str().unwrap()], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("started: manager run "), "{out}");
    assert!(err.is_empty(), "{err}");
    let (code, out, err) = run(&bin, &["wait", "-s", "a,b", "--condition", "alive", "--timeout", "20s"], None);
    assert_eq!(code, 0, "{out}{err}");
    // A running manager must retain its deployment during apply if the pointer changes.
    std::fs::write(&pointer, "../different-deployment").unwrap();
    std::fs::write(&cfg, fg_config("groups:\n  all: [a, b]\n")).unwrap();
    let (code, out, err) = run(
        &bin,
        &[
            "--root",
            e.root.path().to_str().unwrap(),
            "config",
            "apply",
            "-f",
            cfg.to_str().unwrap(),
            "--yes",
            "--wait",
        ],
        None,
    );
    assert_eq!(code, 0, "{out}{err}");
    std::fs::write(&pointer, &relative).unwrap();
    let (code, out, err) = run(&bin, &["status"], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("project t"), "{out}");
    assert!(out.contains("foreground"), "{out}");
    assert!(err.is_empty(), "{err}");
    let (code, out, err) = run(&bin, &["manager", "shutdown", "--wait"], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
}

#[test]
fn arbitrary_root_via_flag_and_env() {
    let e = Env::new();
    let other = tempfile::tempdir().unwrap();
    let cfg = e.write("c.yaml", &fg_config(""));
    let c = cfg.to_str().unwrap();
    let (code, out, err) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0, "{out}{err}");
    let original = e.json(&["status"])["manager_run_id"].clone();
    let run = |args: &[&str]| {
        Command::new(BIN)
            .args(args)
            .arg("--root")
            .arg(other.path())
            .env_remove("DW_ROOT")
            .current_dir(e.work.path())
            .output()
            .unwrap()
    };
    assert!(run(&["deployment", "init"]).status.success());
    // Root selection is a storage choice, never a second machine/container domain.
    let status = run(&["status", "--format", "json"]);
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&status.stdout).unwrap()["manager_run_id"], original);
    let existing = run(&["start", "-f", c]);
    assert!(existing.status.success());
    assert!(String::from_utf8_lossy(&existing.stdout).contains("existing"));
    assert!(!other.path().join("run/discovery.json").exists());
    assert_eq!(run(&["run", "-f", c]).status.code(), Some(8));
    let conflicting = e.write("other.yaml", &fg_config("").replace("project_id: t", "project_id: other"));
    assert_eq!(run(&["start", "-f", conflicting.to_str().unwrap()]).status.code(), Some(8));
    let o = run(&["instances", "list", "--format", "json"]);
    assert_eq!(serde_json::from_slice::<Value>(&o.stdout).unwrap()["managers"].as_array().unwrap().len(), 1);
    // Receipt lookup also follows the actual manager, even through a different --root.
    let o = run(&["manager", "shutdown", "--wait"]);
    assert!(
        o.status.success(),
        "{} {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn failed_exit_then_recover_management() {
    // A daemon whose stop script fails and cannot be forced: the exit must fail, keep the
    // manager reachable, and leave a recoverable state.
    let e = Env::new();
    let st = e.work.path().join("st");
    std::fs::create_dir_all(&st).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  start) /bin/sleep 3600 >/dev/null 2>&1 </dev/null & echo $! > {st}/d.pid; exit 0 ;;\n  stop) exit 4 ;;\nesac\n",
        st = st.display()
    );
    let sp = e.write("adm.sh", &script);
    let cfg = format!(
        r#"
schema_version: 2
project_id: fx
services:
  d:
    mode: daemon
    daemon:
      pid_file: {{path: {st}/d.pid, missing_means_absent: true}}
      start: {{command: [/bin/sh, {sp}, start], response: exit_code, timeout: 5s}}
      stop: {{command: [/bin/sh, {sp}, stop], response: exit_code, timeout: 3s}}
      confirmation: {{interval: 100ms, timeout: 1s}}
      watch_interval: 500ms
    recovery: {{max_attempts: 1, interval: 100ms}}
"#,
        st = st.display(),
        sp = sp.display()
    );
    let c = e.write("f.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("d alive", |e| e.svc("d")["observed_liveness"] == "alive");
    // exit stopping the daemon fails (stop=4, no force_stop declared)
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "d", "--wait", "--wait-timeout", "30s"]);
    assert_ne!(code, 0, "{out}{err}");
    // the manager is still reachable and reports exit_failed
    let st2 = e.json(&["status"]);
    assert!(st2["manager_status"].as_str().unwrap().contains("serving"), "{st2}");
    let ops = e.json(&["operation", "list"]);
    let exit_op = ops["items"].as_array().unwrap().iter().find(|o| o["action"] == "exit").cloned().unwrap();
    assert_eq!(exit_op["outcome"], "failed");
    assert_eq!(exit_op["extra"]["stage"], "exit_failed");
    // the exit-rooted suppression keeps the daemon from being touched, and no new mutation
    // of a failed target is attempted automatically
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(e.svc("d")["observed_liveness"], "alive");
    // recover: exit-rooted suppressions are released, the manager stays up
    let (code, out, err) = e.dw(&["manager", "recover"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("management resumed"), "{out}");
    assert_eq!(e.svc("d")["suppressions"].as_array().unwrap().len(), 0, "no exit suppression remains");
    // the daemon keeps running and is managed again
    assert_eq!(e.svc("d")["observed_liveness"], "alive");
    // a second recover is a no-op error (nothing to recover)
    let (code, _, _) = e.dw(&["manager", "recover"]);
    assert_eq!(code, 2);
    // and a clean shutdown now works once the stop script succeeds
    std::fs::write(
        &sp,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n  stop) kill $(cat {}/d.pid) 2>/dev/null; rm -f {}/d.pid; exit 0 ;;\n  *) exit 0 ;;\nesac\n",
            st.display(),
            st.display()
        ),
    )
    .unwrap();
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "d", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
}

/// A foreground manager (`dw run`) applies a new configuration: the same OS process keeps
/// running (same PID) but the logical run changes and foreground services are restarted.
#[allow(clippy::zombie_processes)] // the returned handle is waited on by the caller
fn spawn_run(e: &Env, cfg: &Path) -> (std::process::Child, i32) {
    let log = std::fs::File::create(e.work.path().join("run.log")).unwrap();
    let mut child = Command::new(BIN)
        .args(["run", "-f", cfg.to_str().unwrap(), "--format", "json"])
        .env("DW_ROOT", e.root.path())
        .current_dir(e.work.path())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(30) {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("foreground manager exited before publishing discovery: {status}");
        }
        if let Ok(bytes) = std::fs::read(e.root.path().join("run/discovery.json")) {
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            let pid = child.id() as i32;
            if v["pid"].as_i64() == Some(i64::from(pid)) {
                return (child, pid);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("foreground manager did not publish its discovery record");
}

fn wait_for_child_exit(child: &mut std::process::Child) -> std::process::ExitStatus {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("foreground manager did not exit in time");
}

#[test]
fn foreground_run_replaces_stale_discovery_after_lease_is_released() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let discovery = e.root.path().join("run/discovery.json");
    let (mut old, _) = spawn_run(&e, &cfg);
    e.wait_for("initial start complete", |e| {
        e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null()
    });
    let old_json = std::fs::read(&discovery).unwrap();
    let old_run: Value = serde_json::from_slice(&old_json).unwrap();
    // The test is this manager's parent: wait/reap it ourselves rather than
    // asking the CLI to wait for a process we have not reaped yet.
    let (code, out, err) = e.dw(&["manager", "shutdown"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(wait_for_child_exit(&mut old).success());
    assert!(!lock_held(&e.root.path().join("manager.lock")));
    // Recreate the on-disk residue of an unclean shutdown without killing business processes.
    std::fs::write(discovery, old_json).unwrap();
    let (mut new, _) = spawn_run(&e, &cfg);
    let new_run = e.json(&["status"])["manager_run_id"].clone();
    assert_ne!(new_run, old_run["manager_run_id"]);
    // The test is this manager's parent: wait/reap it ourselves rather than
    // asking the CLI to wait for a process we have not reaped yet.
    let (code, out, err) = e.dw(&["manager", "shutdown"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(wait_for_child_exit(&mut new).success());
}

#[test]
fn foreground_config_apply_keeps_pid_and_changes_run() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let (mut child, pid) = spawn_run(&e, &cfg);
    e.wait_for("b alive", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let run1 = e.json(&["status"])["manager_run_id"].as_str().unwrap().to_string();
    let p1 = pid_of(&e, "a").unwrap();
    assert_eq!(
        e.json(&["instances", "list"])["managers"][0]["launch_mode"],
        "foreground",
        "dw run must report the foreground launch mode"
    );
    // apply a changed configuration
    let cfg2 = e.write("c2.yaml", &fg_config("").replace("max_attempts: 2", "max_attempts: 5"));
    let (code, out, err) = e.dw(&["config", "apply", "-f", cfg2.to_str().unwrap(), "--yes", "--wait", "--wait-timeout", "90s"]);
    assert_eq!(code, 0, "{out}{err}");
    // the OS process is unchanged, the logical run is new
    let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
    assert_eq!(d["pid"], pid, "controlled exec must keep the PID");
    assert_eq!(d["launch_mode"], "foreground", "apply must not turn run into start");
    let run2 = e.json(&["status"])["manager_run_id"].as_str().unwrap().to_string();
    assert_ne!(run1, run2, "a new logical run must be created");
    // foreground services were restarted by the new run
    e.wait_for("b alive after apply", |e| e.svc("b")["observed_liveness"] == "alive");
    let p2 = ObservedProcess::capture(pid_of(&e, "a").unwrap() as i32);
    assert_ne!(p1, i64::from(p2.pid), "foreground services are interrupted and restarted");
    // the new limit is in effect
    assert_eq!(e.json(&["status"])["items"][0]["recovery"]["limit"], 5);
    // SIGTERM on the dw run process performs a normal exit
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(30) {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let st = child.try_wait().ok().flatten();
    assert!(st.is_some(), "dw run did not exit after SIGTERM");
    assert_eq!(st.unwrap().code(), Some(0), "normal exit must succeed");
    assert!(!p2.running(), "foreground instance stopped with the manager");
    let (code, _, _) = e.dw(&["status"]);
    assert_eq!(code, 7);
}

#[test]
fn detached_config_apply_keeps_daemon_and_new_run() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    e.wait_for("b alive", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let run1 = e.json(&["status"])["manager_run_id"].as_str().unwrap().to_string();
    let old_pid = e.json(&["instances", "list"])["managers"][0]["pid"].as_i64().unwrap();
    let cfg2 = e.write("c2.yaml", &fg_config("").replace("max_attempts: 2", "max_attempts: 7"));
    let (code, out, err) = e.dw(&["config", "apply", "-f", cfg2.to_str().unwrap(), "--yes", "--wait", "--wait-timeout", "90s"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("applied"), "{out}");
    let st = e.json(&["status"]);
    assert_ne!(st["manager_run_id"].as_str().unwrap(), run1.as_str());
    assert_eq!(st["launch_mode"], "detached", "apply must not change the launch mode");
    assert_ne!(
        e.json(&["instances", "list"])["managers"][0]["pid"].as_i64().unwrap(),
        old_pid,
        "detached apply starts a new process"
    );
    assert_eq!(st["items"][0]["recovery"]["limit"], 7);
    e.wait_for("b alive", |e| e.svc("b")["observed_liveness"] == "alive");
    // the old run's exit receipt exists
    let receipts = std::fs::read_dir(e.root.path().join("receipts")).unwrap().flatten().count();
    assert!(receipts >= 1);
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
}

#[test]
fn config_reload_cli_keeps_manager_and_service_processes() {
    let e = Env::new();
    let original = fg_config("");
    let cfg = e.write("c.yaml", &original);
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("startup settled", |e| {
        e.svc("b")["observed_liveness"] == "alive" && e.svc("a")["operation"].is_null() && e.svc("b")["operation"].is_null()
    });
    let before = e.json(&["status"]);
    let manager = e.json(&["instances", "list"])["managers"][0].clone();
    let a = e.svc("a");
    let b = e.svc("b");
    e.write("c.yaml", &original.replace("max_attempts: 2", "max_attempts: 5"));

    // Non-interactive reload requires explicit confirmation and must leave the old config.
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("confirmation required"), "{err}");
    assert_eq!(e.svc("a")["recovery"]["limit"], 2);

    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("config reloaded"), "{out}");
    assert!(err.contains("config reload preview"), "{err}");
    assert_eq!(e.json(&["status"])["manager_run_id"], before["manager_run_id"]);
    assert_eq!(e.json(&["instances", "list"])["managers"][0]["pid"], manager["pid"]);
    assert_eq!(e.svc("a")["instance"], a["instance"]);
    assert_eq!(e.svc("b")["instance"], b["instance"]);
    assert_eq!(e.svc("a")["recovery"]["limit"], 5);
    let applied = e.json(&["config", "show-effective"]);
    assert_eq!(applied["config"]["services"]["a"]["recovery"]["max_attempts"], 5);

    e.write("c.yaml", "schema_version: 2\nservices: [broken\n");
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(!err.is_empty());
    assert_eq!(e.json(&["config", "show-effective"])["candidate_digest"], applied["candidate_digest"]);
    assert_eq!(e.svc("a")["instance"], a["instance"]);
}

#[test]
fn config_reload_cli_timeout_reports_pending_result_and_keeps_running() {
    let e = Env::new();
    let checking = e.work.path().join("checking");
    let release = e.work.path().join("release");
    let check = e.write(
        "check.py",
        "import json, os, pathlib, sys, time\nr=json.load(open(os.environ['DW_REQUEST_FILE']))\npathlib.Path(sys.argv[1]).touch()\nwhile not pathlib.Path(sys.argv[2]).exists(): time.sleep(0.01)\nprint(json.dumps({'ret_code':0,'message':'released','pid':r['expected_instance']['pid']}))\n",
    );
    let original = format!(
        "schema_version: 2\nproject_id: reload-timeout\nservices:\n  a:\n    mode: foreground\n    foreground: {{run: {{command: [/bin/sleep, '3600']}}, stop_timeout: 1s}}\n    recovery: {{on_hang: observe, max_attempts: 2}}\n    checks:\n      hang:\n        exec: {{command: [/usr/bin/python3, '{}', '{}', '{}'], response: dw-script-v2}}\n        interval: 100ms\n        timeout: 10s\n",
        check.display(),
        checking.display(),
        release.display(),
    );
    let cfg = e.write("c.yaml", &original);
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("active hang check", |e| checking.exists() && e.svc("a")["operation"].is_null());
    let instance = e.svc("a")["instance"].clone();
    e.write("c.yaml", &original.replace("max_attempts: 2", "max_attempts: 5"));
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait-timeout", "100ms"]);
    // Release the checker even if the CLI returned the wrong exit code, so teardown
    // and the next test do not inherit a still-draining configuration transaction.
    e.write("release", "continue");
    assert_eq!(code, 4, "{out}{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("config reload not confirmed") && err.contains("config show-effective"), "{err}");
    e.wait_for("reload completed after caller timeout", |e| e.svc("a")["recovery"]["limit"] == 5);
    assert_eq!(e.svc("a")["instance"], instance);
}

#[test]
fn config_reload_adds_replaces_and_removes_running_hang_checks() {
    let e = Env::new();
    let check = e.write(
        "check.py",
        "import json, os, sys\nr=json.load(open(os.environ['DW_REQUEST_FILE']))\nprint(json.dumps({'ret_code':int(sys.argv[1]),'message':sys.argv[2],'pid':r['expected_instance']['pid']}))\n",
    );
    let original = "schema_version: 2\nproject_id: hotchecks\nservices:\n  a:\n    mode: foreground\n    foreground: {run: {command: [/bin/sleep, '3600']}, stop_timeout: 1s}\n    recovery: {on_hang: observe}\n";
    let cfg = e.write("c.yaml", original);
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("service ready", |e| {
        e.svc("a")["observed_liveness"] == "alive" && e.svc("a")["operation"].is_null()
    });
    let instance = e.svc("a")["instance"].clone();
    for (ret_code, reason, status) in [(0, "hot-pass", "pass"), (1, "hot-fail", "fail")] {
        let changed = format!(
            "{original}    checks:\n      hang:\n        exec: {{command: [/usr/bin/python3, '{}', '{ret_code}', {reason}], response: dw-script-v2}}\n        interval: 100ms\n        timeout: 1s\n        failure_threshold: 1\n        success_threshold: 1\n",
            check.display(),
        );
        e.write("c.yaml", &changed);
        let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait"]);
        assert_eq!(code, 0, "{out}{err}");
        e.wait_for(reason, |e| {
            let service = e.svc("a");
            service["hang"]["status"] == status && service["hang"]["last_reason"].as_str().is_some_and(|message| message.ends_with(reason))
        });
        assert_eq!(e.svc("a")["instance"], instance);
    }
    e.write("c.yaml", original);
    let (code, out, err) = e.dw(&["config", "reload", "-f", cfg.to_str().unwrap(), "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    // An old worker must not republish its verdict after the check has been removed.
    std::thread::sleep(Duration::from_millis(350));
    let service = e.svc("a");
    assert!(service["hang"].is_null() || service["hang"]["status"] == "not_configured", "{service}");
    assert_eq!(service["instance"], instance);
}

#[test]
fn hang_check_triggers_restart_when_enabled() {
    let e = Env::new();
    let st = e.work.path().join("st");
    std::fs::create_dir_all(&st).unwrap();
    let ap = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daemon_pidfile.py");
    let cfg = format!(
        r#"
schema_version: 2
project_id: hg
env: {{DEMO_STATE: {st}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{command: [/usr/bin/python3, {ap}, inspect], response: dw-script-v1, timeout: 5s}}
      start: {{command: [/usr/bin/python3, {ap}, start], response: dw-script-v1, timeout: 10s}}
      stop: {{command: [/usr/bin/python3, {ap}, stop], response: dw-script-v1, timeout: 10s}}
      force_stop: {{command: [/usr/bin/python3, {ap}, force_stop], response: dw-script-v1, timeout: 5s}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 500ms
    checks:
      hang:
        exec: {{command: [/usr/bin/python3, {ap}, check]}}
        interval: 300ms
        timeout: 3s
        failure_threshold: 2
        success_threshold: 1
    recovery: {{on_hang: restart, max_attempts: 3, interval: 100ms}}
"#,
        st = st.display(),
        ap = ap.display()
    );
    let c = e.write("h.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("d alive", |e| e.svc("d")["observed_liveness"] == "alive");
    e.wait_for("first check passed", |e| e.svc("d")["hang"]["status"] == "pass");
    let p1: i32 = std::fs::read_to_string(st.join("d.pid")).unwrap().trim().parse().unwrap();
    let original = ObservedProcess::capture(p1);
    // the business hang is confirmed after failure_threshold checks → restart
    std::fs::write(st.join("hung"), "").unwrap();
    e.wait_for("hung instance replaced", |e| {
        std::fs::read_to_string(st.join("d.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .map(|p| p != p1)
            .unwrap_or(false)
            && e.svc("d")["observed_liveness"] == "alive"
    });
    assert!(!original.running(), "the hung process was stopped");
    let p2: i32 = std::fs::read_to_string(st.join("d.pid")).unwrap().trim().parse().unwrap();
    assert_ne!(p1, p2);
    // the recovery actually used one budget slot
    assert!(e.svc("d")["recovery"]["used"].as_u64().unwrap() >= 1);
    // clearing the condition returns the assessment to "not hung"
    std::fs::remove_file(st.join("hung")).unwrap();
    e.wait_for("check passes again", |e| e.svc("d")["hang"]["status"] == "pass");
    assert_eq!(e.svc("d")["hang"]["confirmed_hung"], false);
    let (code, _, _) = e.dw(&["manager", "shutdown", "--stop-daemons", "d", "--wait"]);
    assert_eq!(code, 0);
}

#[test]
fn simple_script_protocol_and_main_process_metrics() {
    let e = Env::new();
    let state = e.work.path().join("simple-state");
    let mode = e.work.path().join("check-mode");
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/demo/admin/daemon.py");
    let check = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/simple_check.py");
    let cfg = format!(
        r#"
schema_version: 2
project_id: simple
env: {{DEMO_STATE_DIR: {state}, CHECK_STATE: {mode}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{command: [/usr/bin/python3, {adapter}, inspect], response: dw-script-v2}}
      start: {{command: [/usr/bin/python3, {adapter}, start], response: dw-script-v2}}
      stop: {{command: [/usr/bin/python3, {adapter}, stop], response: dw-script-v2}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 200ms
    checks:
      hang:
        exec: {{command: [/usr/bin/python3, {check}], response: dw-script-v2}}
        interval: 100ms
        timeout: 1s
        failure_threshold: 1
        success_threshold: 1
    recovery: {{on_hang: observe}}
"#,
        state = state.display(),
        mode = mode.display(),
        adapter = adapter.display(),
        check = check.display()
    );
    let config = e.write("simple.yaml", &cfg);
    let (code, out, err) = e.dw(&["start", "-f", config.to_str().unwrap()]);
    assert_eq!(code, 0, "{out} / {err}");
    e.wait_for("simple daemon and resource counters", |e| {
        let s = e.svc("d");
        s["observed_liveness"] == "alive" && s["process"]["cpu_percent"].is_number()
    });
    let first = e.svc("d");
    let pid = first["instance"]["pid"].as_i64().unwrap();
    assert_eq!(first["process"]["pid"], pid);
    assert!(first["process"]["rss_bytes"].as_u64().unwrap() > 0);
    assert!(first["process"]["uptime_ms"].as_u64().unwrap() > 0);
    let (code, out, err) = e.dw(&["status"]);
    assert_eq!(code, 0);
    assert!(err.is_empty(), "{err}");
    assert!(out.contains("CPU%") && out.contains("RSS MiB") && out.contains("UPTIME s"), "{out}");
    for (value, expected) in [
        ("pass", "pass"),
        ("fail", "fail"),
        ("unknown", "unknown"),
        ("wrong_pid", "unknown"),
        ("invalid", "unknown"),
        ("exit", "unknown"),
    ] {
        let previous_check = e.svc("d")["hang"]["last_at_ms"].as_i64().unwrap();
        std::fs::write(&mode, value).unwrap();
        e.wait_for(value, |e| {
            let s = e.svc("d");
            s["hang"]["status"] == expected && s["instance"]["pid"] == pid && s["hang"]["last_at_ms"].as_i64().unwrap() > previous_check
        });
    }
    std::fs::write(&mode, "pass").unwrap();
    let (code, out, err) = e.dw(&["service", "restart", "-s", "d", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out} / {err}");
    e.wait_for("replacement metrics", |e| {
        let s = e.svc("d");
        s["instance"]["pid"] != pid && s["process"]["pid"] == s["instance"]["pid"] && s["process"]["cpu_percent"].is_number()
    });
    let (code, out, err) = e.dw(&["service", "stop", "-s", "d", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out} / {err}");
    let stopped = e.svc("d");
    assert_eq!(stopped["observed_liveness"], "absent");
    assert!(stopped["process"].is_null());
}

/// Hold an owned child unreaped so the result is independent of systemd (or a container init).
#[test]
fn daemon_zombie_blocks_restart_until_reaped() {
    struct ReapOnDrop(std::process::Child);

    impl Drop for ReapOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let e = Env::new();
    let state = e.work.path().join("zombie-state");
    std::fs::create_dir(&state).unwrap();
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/demo/admin/daemon.py");
    let config = e.write(
        "zombie.yaml",
        &format!(
            r#"
schema_version: 2
project_id: zombie
services:
  d:
    mode: daemon
    env: {{DEMO_STATE_DIR: {state}}}
    daemon:
      inspect: {{command: [/usr/bin/python3, {adapter}, inspect], response: dw-script-v2}}
      start: {{command: [/usr/bin/python3, {adapter}, start], response: dw-script-v2}}
      stop: {{command: [/usr/bin/python3, {adapter}, stop], response: dw-script-v2}}
      confirmation: {{interval: 100ms, timeout: 1s}}
      watch_interval: 200ms
    recovery: {{enabled: false}}
"#,
            state = state.display(),
            adapter = adapter.display()
        ),
    );
    let mut child = ReapOnDrop(Command::new("/bin/sleep").arg("120").current_dir(&state).spawn().unwrap());
    let pid = child.0.id() as i32;
    let original = ObservedProcess::capture(pid);
    std::fs::write(state.join("db.pid"), pid.to_string()).unwrap();
    let record = json!({"pid": pid, "uid": platform::current_uid(), "os_identity": original.identity});
    std::fs::write(state.join("db.identity.json"), serde_json::to_vec(&record).unwrap()).unwrap();

    let (code, out, err) = e.dw(&["start", "-f", config.to_str().unwrap()]);
    assert_eq!(code, 0, "{out} / {err}");
    e.wait_for("owned child adopted", |e| {
        let svc = e.svc("d");
        svc["observed_liveness"] == "alive" && svc["operation"].is_null() && svc["instance"]["pid"] == pid
    });
    // This stop sends TERM to our child, but the test deliberately does not wait() yet.
    let (code, out, err) = e.dw(&["service", "stop", "-s", "d", "--yes", "--wait"]);
    assert_ne!(code, 0, "stop cannot claim cleanup of an unreaped process: {out} / {err}");
    assert!(matches!(platform::verify(pid, &original.identity), ProcLookup::Found(p) if p.zombie));
    assert_eq!(e.svc("d")["observed_liveness"], "zombie");
    let (code, out, err) = e.dw(&["service", "restart", "-s", "d", "--yes", "--wait"]);
    assert_ne!(code, 0, "restart must not replace the zombie: {out} / {err}");
    assert_eq!(std::fs::read_to_string(state.join("db.pid")).unwrap().trim(), pid.to_string());
    assert_eq!(e.svc("d")["instance"]["pid"], pid);

    child.0.wait().unwrap();
    let (code, out, err) = e.dw(&["service", "start", "-s", "d", "--wait"]);
    assert_eq!(code, 0, "{out} / {err}");
    let replacement = KillOnDrop(ObservedProcess::capture(pid_of(&e, "d").unwrap() as i32));
    assert_ne!(replacement.0.identity, original.identity);
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "d", "--wait"]);
    assert_eq!(code, 0, "{out} / {err}");
}

/// An older `format_version` is upgraded in place under both locks, before any business runs,
/// and the pre-migration file is kept.
#[test]
fn older_state_format_is_migrated() {
    for format in 0..dw::store::FORMAT_VERSION {
        let e = Env::new();
        let cfg = e.write("c.yaml", &fg_config(""));
        let c = cfg.to_str().unwrap();
        e.dw(&["start", "-f", c]);
        e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
        let run1 = e.json(&["status"])["manager_run_id"].as_str().unwrap().to_string();
        let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
        assert_eq!(code, 0);
        // rewrite state.json as an older format with a consistent payload hash (as an old dw would have)
        let sd = e.root.path().join("projects/t");
        let sp = sd.join("state.json");
        let v: Value = serde_json::from_slice(&std::fs::read(&sp).unwrap()).unwrap();
        let payload = v["payload"].to_string();
        let raw = payload.as_bytes();
        let sha = {
            use sha2::Digest as _;
            let mut h = sha2::Sha256::new();
            h.update(raw);
            hex::encode(h.finalize())
        };
        let old = json!({
            "format_version": format,
            "project_id": v["project_id"], "store_id": v["store_id"],
            "revision": v["revision"], "previous_revision": v["previous_revision"],
            "commit_id": v["commit_id"], "saved_at": v["saved_at"],
            "payload_bytes": raw.len(), "payload_sha256": sha,
            "payload": v["payload"],
        });
        std::fs::write(&sp, serde_json::to_vec(&old).unwrap()).unwrap();
        // the marker still says the old version too
        let mp = sd.join("project.json");
        let mut m: Value = serde_json::from_slice(&std::fs::read(&mp).unwrap()).unwrap();
        m["format_version"] = json!(format);
        std::fs::write(&mp, serde_json::to_vec(&m).unwrap()).unwrap();
        // state check reports the pending migration instead of pretending it is current
        let (code, out, _) = e.dw(&["state", "check", "--project", "t"]);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains(&format!("older format {format}")), "{out}");
        // the next start migrates, keeps running the same project, and writes a backup
        let (code, out, err) = e.dw(&["start", "-f", c]);
        assert_eq!(code, 0, "{out}{err}");
        let backups = std::fs::read_dir(sd.join("backups"))
            .unwrap()
            .flatten()
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(&format!("format-{format}")))
            .count();
        assert!(backups >= 1, "pre-migration state must be kept");
        let st = e.json(&["status"]);
        assert!(st["manager_status"].as_str().unwrap().contains("serving"), "{st}");
        assert_ne!(st["manager_run_id"].as_str().unwrap(), run1.as_str());
        e.wait_for("a alive after migration", |e| e.svc("a")["observed_liveness"] == "alive");
        // the file now carries the current format
        let now: Value = serde_json::from_slice(&std::fs::read(&sp).unwrap()).unwrap();
        assert_eq!(now["format_version"], dw::store::FORMAT_VERSION);
        let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
        assert_eq!(code, 0);
    }
}

/// A foreground process group that survives SIGKILL keeps its target occupied with a durable
/// safety block, and no replacement is started until the facts are re-verified.
#[test]
fn surviving_group_blocks_restart_until_reverified() {
    let e = Env::new();
    // the child ignores TERM and detaches into its own group with a member that outlives it
    let cfg = e.write(
        "c.yaml",
        r#"
schema_version: 2
project_id: sg
services:
  a:
    mode: foreground
    foreground:
      run: {command: [/bin/sh, -c, "trap '' TERM; sleep 3600 & trap '' TERM; wait"]}
      stop_timeout: 1s
    recovery: {max_attempts: 3, interval: 100ms}
"#,
    );
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive");
    // stop: TERM is ignored, SIGKILL kills the shell but not immediately the whole group
    let (code, out, _) = e.dw(&["service", "stop", "-s", "a", "--wait"]);
    let st = e.svc("a");
    if code == 0 {
        // the group died completely: nothing to block, which is also a correct outcome
        assert_eq!(st["observed_liveness"], "absent");
        return;
    }
    assert!(
        st["safety_blocks"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "an unconfirmed cleanup must leave a safety block: {st} / {out}"
    );
    let started = e.svc("a")["observed_liveness"].clone();
    assert_ne!(started, "alive", "no replacement may run while the old group is unconfirmed");
    // retrying the stop is allowed (verified identity), starting a new instance is not
    let (code, _, err) = e.dw(&["service", "start", "-s", "a", "--wait"]);
    assert_ne!(code, 0, "{err}");
    // re-verify clears the block once the members are really gone
    let (code, _, _) = e.dw(&["recovery", "reverify", "-s", "a"]);
    assert_eq!(code, 0);
    let _ = e.dw(&["service", "stop", "-s", "a", "--yes", "--wait"]);
    let (code, _, _) = e.dw(&["recovery", "reverify", "-s", "a"]);
    assert_eq!(code, 0);
}

/// Smoke-test the GID fields and owner access. The API authorization unit tests cover the
/// decisions for a non-owner; this process already has access as the manager owner.
#[test]
fn group_config_parses_and_owner_retains_access() {
    let e = Env::new();
    let my_gid = unsafe { libc::getegid() };
    let cfg = format!(
        r#"
schema_version: 2
project_id: gz
access: {{read_gids: [{my_gid}], control_gids: []}}
services:
  a:
    mode: foreground
    foreground: {{run: {{command: [/bin/sleep, "3600"]}}, stop_timeout: 2s}}
"#
    );
    let p = e.write("g.yaml", &cfg);
    let (code, out, err) = e.dw(&["config", "validate", "-f", p.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.dw(&["start", "-f", p.to_str().unwrap()]);
    e.wait_for("startup complete", |e| {
        let service = e.svc("a");
        service["observed_liveness"] == "alive" && service["operation"].is_null()
    });
    // reads work
    let (code, _, _) = e.dw(&["status"]);
    assert_eq!(code, 0);
    // the owner uid still has control (owner is always allowed)
    let (code, _, err) = e.dw(&["service", "restart", "-s", "a", "--yes", "--wait"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
    // and the config parsed the new keys (they are part of the effective snapshot)
    let (code, out, _) = e.dw(&["config", "show-effective", "-f", p.to_str().unwrap(), "--format", "json"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("read_gids"), "{out}");
}

/// Pagination and retention: cursors continue where the previous page stopped, and the
/// persisted reader never returns duplicates.
#[test]
fn persisted_log_pagination_and_retention() {
    let e = Env::new();
    let cfg = e.write(
        "p.yaml",
        &fg_config("").replace(
            r#"run: {command: [/bin/sleep, "3600"]}"#,
            r#"run: {command: [/bin/sh, -c, "for i in $(seq 1 30); do echo line-$i; done; exec sleep 3600"]}"#,
        ),
    );
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("b alive", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    e.wait_for("30 lines persisted", |e| {
        let (_, out, _) = e.dw(&["logs", "--service", "a", "--persisted", "--tail", "100", "--format", "json"]);
        out.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["type"] == "record" && v["record"]["text"].as_str().map(|t| t.starts_with("line-")).unwrap_or(false))
            .count()
            >= 30
    });
    let (_, page1, _) = e.dw(&["logs", "--service", "a", "--persisted", "--tail", "100", "--limit", "10", "--format", "json"]);
    let seqs: Vec<u64> = page1
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "record")
        .filter_map(|v| v["record"]["seq"].as_u64())
        .collect();
    assert_eq!(seqs.len(), 10, "limit is honoured: {page1}");
    let last = *seqs.last().unwrap();
    let (_, page2, _) = e.dw(&[
        "logs",
        "--service",
        "a",
        "--persisted",
        "--after",
        &last.to_string(),
        "--limit",
        "10",
        "--format",
        "json",
    ]);
    let seqs2: Vec<u64> = page2
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "record")
        .filter_map(|v| v["record"]["seq"].as_u64())
        .collect();
    assert!(!seqs2.is_empty(), "{page2}");
    assert!(seqs2.iter().all(|s| *s > last), "cursor must advance: {seqs2:?} after {last}");
    assert!(!seqs.iter().any(|s| seqs2.contains(s)), "pages must not overlap");
    // The default CLI tail must not override the page limit or the delivered
    // cursor in either reader. Follow end.last_seq through the empty page.
    for persisted in [false, true] {
        let mut cursor = 0;
        let mut delivered = Vec::new();
        for count in [11, 11, 8, 0] {
            let after = cursor.to_string();
            let mut args = vec!["logs", "--service", "a", "--after", &after, "--limit", "11", "--format", "json"];
            if persisted {
                args.push("--persisted");
            }
            let (code, out, err) = e.dw(&args);
            assert_eq!(code, 0, "{out}{err}");
            assert!(err.is_empty(), "{err}");
            let mut frames: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            let end = frames.pop().unwrap();
            assert_eq!(end["type"], "end");
            assert_eq!(frames.len(), count);
            delivered.extend(frames.iter().map(|v| v["record"]["seq"].as_u64().unwrap()));
            cursor = end["last_seq"].as_u64().unwrap();
            assert_eq!(Some(&cursor), delivered.last());
        }
        assert_eq!(delivered, (1..=30).collect::<Vec<_>>());
    }
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
}

/// dw verifies every reported member against the OS; an unverifiable member makes the whole
/// instance unknown instead of being silently trusted (SCRIPT-PROTOCOL §5.1).
#[test]
fn inspect_verifies_members_individually() {
    let e = Env::new();
    let st = e.work.path().join("mst");
    std::fs::create_dir_all(&st).unwrap();
    let ap = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daemon_members.py");
    let cfg = format!(
        r#"
schema_version: 2
project_id: mb
env: {{DEMO_STATE: {st}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{command: [/usr/bin/python3, {ap}, inspect], response: dw-script-v1, timeout: 5s}}
      start: {{command: [/usr/bin/python3, {ap}, start], response: dw-script-v1, timeout: 10s}}
      stop: {{command: [/usr/bin/python3, {ap}, stop], response: dw-script-v1, timeout: 10s}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 5s
    recovery: {{max_attempts: 1, interval: 200ms}}
"#,
        st = st.display(),
        ap = ap.display()
    );
    let c = e.write("m.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("alive with verified members", |e| e.svc("d")["observed_liveness"] == "alive");
    let inst = e.svc("d")["instance"].clone();
    assert_eq!(inst["members"], 1, "the member is recorded: {inst}");
    let member: i32 = std::fs::read_to_string(st.join("member.pid")).unwrap().trim().parse().unwrap();
    let member = KillOnDrop(ObservedProcess::capture(member));
    // a member whose reported identity does not match the OS makes the instance unknown
    std::fs::write(st.join("bogus-member"), "").unwrap();
    let (code, _, _) = e.dw(&["recovery", "pause", "-s", "d"]);
    assert_eq!(code, 0);
    // force a fresh inspection by restarting the watch interval: use a stop attempt, which
    // also has to refuse acting on an unverified scope
    let (code, out, _) = e.dw(&["service", "stop", "-s", "d", "--wait"]);
    let stv = e.svc("d");
    assert_ne!(code, 0, "an unverifiable member must not be trusted: {stv} / {out}");
    assert_eq!(stv["observed_liveness"], "unknown", "{stv} / {out}");
    assert!(member.0.running(), "dw must not signal an unverified member");
    std::fs::remove_file(st.join("bogus-member")).unwrap();
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "d", "--wait"]);
    assert_eq!(code, 0, "{out} / {err}");
}

/// The request generation and its closed watermark are durable: after a manager restart a
/// reclaimed generation still reports `expired`, while a generation that was never published
/// is rejected as invalid (TECHNICAL-DESIGN §6.2).
#[test]
fn request_generation_watermark_is_durable() {
    let e = Env::new();
    // a tiny retention window forces several rotations
    let cfg = e.write("c.yaml", &fg_config("").replace("defaults:", "limits: {request_retention: 2}\ndefaults:"));
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("idle", |e| e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (gen1, gen_last) = rt.block_on(async {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
        let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
        let (_, hello) = http(&ctl, "GET", "/v1/hello", None).await;
        let first: u64 = hello["request_generation"].as_str().unwrap().parse().unwrap();
        // generate enough accepted requests to rotate the generation past the retention window
        for i in 0..10 {
            // read the *current* published generation for every request
            let (_, h) = http(&ctl, "GET", "/v1/hello", None).await;
            let g = h["request_generation"].as_str().unwrap_or("1").to_string();
            let (_, p) = http(&ctl, "POST", "/v1/plans", Some(&json!({"action": "restart", "targets": ["a"]}))).await;
            let plan = p["plan"]["plan_id"].as_str().map(|x| x.to_string());
            let body = json!({"request_id": format!("{g}:{:032x}", i + 1), "action": "restart", "targets": ["a"], "confirmed_plan_id": plan});
            let (s, v) = http(&ctl, "POST", "/v1/operations", Some(&body)).await;
            assert!(s == 202 || s == 409, "unexpected {s} {v}");
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let (_, hello2) = http(&ctl, "GET", "/v1/hello", None).await;
        let last: u64 = hello2["request_generation"].as_str().unwrap().parse().unwrap();
        (first, last)
    });
    assert!(gen_last > gen1, "the generation must advance ({gen1} → {gen_last})");
    let wm = e.json(&["status"]); // touch the manager
    assert!(wm["manager_status"].as_str().unwrap().contains("serving"));
    // restart the manager: the watermark is read from the snapshot, not recomputed
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
    e.dw(&["start", "-f", c]);
    e.wait_for("serving again", |e| e.json(&["status"])["manager_status"] == "serving");
    let state: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("projects/t/state.json")).unwrap()).unwrap();
    let payload: Value = match &state["payload"] {
        Value::String(t) => serde_json::from_str(t).unwrap_or(Value::Null),
        other => other.clone(),
    };
    let wm_disk = payload["request_generation_watermark"].as_u64().unwrap_or(0);
    assert!(wm_disk >= gen1, "the closed watermark survives the restart (got {wm_disk}, gen1 {gen1})");
    // a request from a reclaimed generation reports `expired`
    let (s, v) = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
        let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
        http(
            &ctl,
            "POST",
            "/v1/operations",
            Some(&json!({"request_id": format!("{gen1}:{:032x}", 999), "action": "start", "targets": ["a"]})),
        )
        .await
    });
    assert_eq!(s, 410, "{v}");
    assert_eq!(v["error"]["code"], "request_expired");
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
}

/// A business command that deliberately moves a child into a new session puts that child
/// outside the managed process group. dw must report it as an unconfirmed cleanup instead of
/// claiming the target is fully stopped (TECHNICAL-DESIGN §6.3).
#[test]
fn escaped_descendant_is_reported_not_assumed_clean() {
    let e = Env::new();
    let st = e.work.path().join("esc");
    std::fs::create_dir_all(&st).unwrap();
    // Publish the child PID only after the new session is ready, not before setsid runs.
    let cfg = format!(
        r#"
schema_version: 2
project_id: esc
services:
  a:
    mode: foreground
    foreground:
      run:
        command:
          - /usr/bin/python3
          - -c
          - |
            import subprocess, sys, time
            child = subprocess.Popen(['/bin/sleep', '300'], start_new_session=True,
                                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            with open(sys.argv[1], 'w') as f:
                f.write(str(child.pid))
            time.sleep(300)
          - {st}/child.pid
      stop_timeout: 1s
    recovery: {{max_attempts: 1, interval: 200ms}}
"#,
        st = st.display()
    );
    let c = e.write("e.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive");
    let child_pidfile = st.join("child.pid");
    e.wait_for("escaped child exists", |_| {
        std::fs::read_to_string(&child_pidfile)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .is_some()
    });
    let child: i32 = std::fs::read_to_string(&child_pidfile).unwrap().trim().parse().unwrap();
    let child = KillOnDrop(ObservedProcess::capture(child));
    let (code, out, _) = e.dw(&["service", "stop", "-s", "a", "--wait"]);
    let svc = e.svc("a");
    assert_ne!(code, 0, "the escaped child is outside the managed group: {svc} / {out}");
    assert_eq!(svc["observed_liveness"], "absent", "the managed group did stop: {svc}");
    let blocks = svc["safety_blocks"].as_array().cloned().unwrap_or_default();
    assert!(
        blocks.iter().any(|b| b["kind"] == "cleanup_incomplete"),
        "an escaped descendant must leave a block: {svc}"
    );
    assert!(child.0.running(), "dw must not signal the escaped child");
    drop(child);
    let (code, _, _) = e.dw(&["recovery", "reverify", "-s", "a"]);
    assert_eq!(code, 0);
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
}

#[test]
fn stable_window_resets_budget_and_records_its_source() {
    let e = Env::new();
    // One attempt is consumed by the first kill; the window then clears the count even
    // though the service never managed to stay up for a full "recovery".
    let cfg = e.write(
        "c.yaml",
        r#"
schema_version: 2
project_id: t
services:
  a:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
      stop_timeout: 2s
    recovery: {max_attempts: 2, interval: 200ms, stable_reset: 1500ms}
"#,
    );
    // The manager is started without the window so the first kill leaves a visible count.
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    let p1 = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p1 as i32, libc::SIGKILL) };
    e.wait_for("recovered once", |e| {
        pid_of(e, "a").map(|p| p != p1).unwrap_or(false) && e.svc("a")["observed_liveness"] == "alive"
    });
    assert_eq!(e.svc("a")["recovery"]["used"], 1);
    assert_eq!(e.svc("a")["recovery"]["epoch"], 1);
    // Staying alive past the window clears the count and labels the reset.
    e.wait_for("stable window reset", |e| e.svc("a")["recovery"]["last_reset_source"] == "stable_window");
    let r = &e.svc("a")["recovery"];
    assert_eq!(r["used"], 0, "stable window clears the used count");
    assert_eq!(r["epoch"], 2, "the reset advances the budget epoch");
    assert!(r["last_reset_ms"].as_i64().unwrap_or(0) > 0);
    // The reset did not touch intent, and the service keeps running under management.
    assert_eq!(e.svc("a")["desired_state"], "running");
    assert_eq!(e.svc("a")["observed_liveness"], "alive");
}

#[test]
fn stable_window_disabled_keeps_explicit_reset_only() {
    let e = Env::new();
    let cfg = e.write(
        "c.yaml",
        r#"
schema_version: 2
project_id: t
services:
  a:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
      stop_timeout: 2s
    recovery: {max_attempts: 3, interval: 200ms}
"#,
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    let p1 = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p1 as i32, libc::SIGKILL) };
    e.wait_for("recovered once", |e| {
        pid_of(e, "a").map(|p| p != p1).unwrap_or(false) && e.svc("a")["observed_liveness"] == "alive"
    });
    // No window means no automatic reset: the count survives a long healthy period.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(e.svc("a")["recovery"]["used"], 1);
    assert_eq!(e.svc("a")["recovery"]["last_reset_source"], Value::Null);
    // An explicit reset still works and is labelled as such.
    let (code, out, err) = e.dw(&["recovery", "reset", "-s", "a"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("explicit reset", |e| e.svc("a")["recovery"]["last_reset_source"] == "explicit");
    assert_eq!(e.svc("a")["recovery"]["used"], 0);
}

#[test]
fn backoff_schedules_fast_then_slow_intervals() {
    let e = Env::new();
    let cfg = e.write(
        "c.yaml",
        r#"
schema_version: 2
project_id: t
services:
  a:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
      stop_timeout: 2s
    recovery: {max_attempts: 4, interval: 30s, backoff: {fast_attempts: 1, fast_interval: 900ms, slow_interval: 12s}}
"#,
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    // `used` advances when an attempt starts, while `next_allowed_ms` is only written in the
    // terminal commit. Wait for a *future* instant so the schedule of this attempt (not a
    // leftover from the previous one) is what gets inspected.
    let scheduled = |e: &Env| -> Option<(u64, i64)> {
        let r = &e.svc("a")["recovery"];
        let next = r["next_allowed_ms"].as_i64()?;
        if next <= dw::util::now_ms() {
            return None;
        }
        Some((r["used"].as_u64()?, next))
    };
    // First attempt (used = 1): the fast interval applies.
    let p1 = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p1 as i32, libc::SIGKILL) };
    e.wait_for("fast schedule", |e| scheduled(e).map(|(used, _)| used == 1).unwrap_or(false));
    let (_, next) = scheduled(&e).unwrap();
    let until = next - dw::util::now_ms();
    assert!(until > 0 && until <= 900, "first retry should use the fast interval (~900ms), got {until}ms");
    // Bring it back up; the second attempt falls past `fast_attempts` and uses the slow one.
    e.wait_for("alive again", |e| e.svc("a")["observed_liveness"] == "alive");
    let p2 = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p2 as i32, libc::SIGKILL) };
    e.wait_for("slow schedule", |e| scheduled(e).map(|(used, _)| used == 2).unwrap_or(false));
    let (_, next) = scheduled(&e).unwrap();
    let until = next - dw::util::now_ms();
    assert!(until > 5_000, "later retries should use the slow interval (~12s), got {until}ms");
}

#[test]
fn pidfile_identity_evidence_confirms_absence_only_on_conflict() {
    let e = Env::new();
    let pidf = e.work.path().join("d.pid");
    // The start script writes the real background pid into the locator file.
    let script = e.write("st.sh", "#!/bin/sh\nsleep 3600 &\necho $! > \"$1\"\n");
    let _ = std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    let cfg = e.write(
        "c.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  d:
    mode: daemon
    daemon:
      pid_file: {{path: {}, missing_means_absent: true}}
      start: {{command: [/bin/sh, {}, {}], timeout: 5s, response: exit_code}}
      stop: {{command: [/bin/sh, -c, "kill $(cat {}) 2>/dev/null || true; rm -f {}"], timeout: 5s, response: exit_code}}
"#,
            pidf.display(),
            script.display(),
            pidf.display(),
            pidf.display(),
            pidf.display()
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("d alive", |e| e.svc("d")["observed_liveness"] == "alive");
    let pid = pid_of(&e, "d").unwrap();
    let ProcLookup::Found(found) = platform::proc_lookup(pid as i32) else {
        panic!("instance vanished")
    };
    let ticks = match &found.identity {
        OsIdentity::Linux { start_ticks, .. } => start_ticks.clone(),
        OsIdentity::Macos { start_sec, .. } => start_sec.clone(),
    };
    // Matching evidence keeps the instance alive and managed.
    std::fs::write(&pidf, format!("{pid} {ticks}\n")).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(e.svc("d")["observed_liveness"], "alive", "matching evidence must not change the verdict");
    // Unparsable evidence is "cannot check": the process is clearly there, so it stays alive
    // rather than being reported absent (a start must never be authorised by a parse failure).
    std::fs::write(&pidf, format!("{pid} garbage\n")).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    let unreadable = e.svc("d")["observed_liveness"].clone();
    assert!(
        unreadable == "alive" || unreadable == "unknown",
        "unparsable evidence must not confirm absence, got {unreadable}"
    );
}
#[test]
fn shutdown_scope_expands_groups_and_rejects_bad_ones() {
    let e = Env::new();
    // `--stop-daemons` applies to background services only; the group names one of them.
    let start_script = e.write("st.sh", "#!/bin/sh\nsleep 3600 &\necho $! > \"$1\"\n");
    let _ = std::fs::set_permissions(&start_script, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    let daemon = |id: &str| {
        format!(
            r#"
  {id}:
    mode: daemon
    daemon:
      pid_file: {{path: {pidf}, missing_means_absent: true}}
      start: {{command: [/bin/sh, {script}, {pidf}], timeout: 5s, response: exit_code}}
      stop: {{command: [/bin/sh, -c, "kill $(cat {pidf}) 2>/dev/null || true; rm -f {pidf}"], timeout: 5s, response: exit_code}}
    recovery: {{max_attempts: 1, interval: 100ms}}
"#,
            pidf = e.work.path().join(format!("{id}.pid")).display(),
            script = start_script.display()
        )
    };
    let fg = r#"
  w:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
      stop_timeout: 2s
    recovery: {max_attempts: 1, interval: 100ms}
"#;
    let cfg = e.write(
        "c.yaml",
        &format!(
            "schema_version: 2\nproject_id: t\ngroups:\n  backend: [a]\n  empty: []\nservices:\n{}{}{}",
            daemon("a"),
            daemon("b"),
            fg
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap(), "--services", "a,b,w"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("daemons alive", |e| {
        e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["observed_liveness"] == "alive"
    });
    let _kept = KillOnDrop(ObservedProcess::capture(pid_of(&e, "b").unwrap() as i32));
    // A mixed selection including the foreground service is also invalid.
    for bad in ["@nope", "nosuch", "@empty", "@all"] {
        let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", bad, "--wait", "--wait-timeout", "10s"]);
        assert_ne!(code, 0, "scope '{bad}' must be rejected: {out}{err}");
        assert!(
            out.contains("invalid_request") || err.contains("invalid_request"),
            "scope '{bad}' needs an explicit error: {out}{err}"
        );
    }
    assert_eq!(e.svc("a")["observed_liveness"], "alive", "a refused exit must not stop anything");
    // The two flags are mutually exclusive.
    let (code, _, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "a", "--all-daemons"]);
    assert_ne!(code, 0, "{err}");
    // A group expands to its members (a), leaving b untouched.
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "@backend", "--wait", "--wait-timeout", "30s"]);
    assert_eq!(code, 0, "{out}{err}");
    let kept = e.work.path().join("b.pid");
    assert!(kept.exists(), "a daemon outside the requested scope must be kept");
}

#[test]
fn builtin_all_limits_reload_and_shutdown_to_included_daemons() {
    let e = Env::new();
    let start_script = e.write("st.sh", "#!/bin/sh\nsleep 3600 &\necho $! > \"$1\"\n");
    let _ = std::fs::set_permissions(&start_script, std::os::unix::fs::PermissionsExt::from_mode(0o755));
    let daemon = |id: &str| {
        format!(
            r#"
  {id}:
    mode: daemon
    daemon:
      pid_file: {{path: {pidf}, missing_means_absent: true}}
      start: {{command: [/bin/sh, {script}, {pidf}], timeout: 5s, response: exit_code}}
      reload: {{command: [/bin/sh, -c, "test -s {pidf}"], response: exit_code}}
      stop: {{command: [/bin/sh, -c, "kill $(cat {pidf}) 2>/dev/null || true; rm -f {pidf}"], timeout: 5s, response: exit_code}}
    recovery: {{max_attempts: 1, interval: 100ms}}
"#,
            pidf = e.work.path().join(format!("{id}.pid")).display(),
            script = start_script.display()
        )
    };
    let cfg = e.write(
        "c.yaml",
        &format!("schema_version: 2\nproject_id: t\nservices:\n{}{}{}", daemon("a"), daemon("b"), daemon("c")),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap(), "--services", "a,b"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("both alive", |e| {
        e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null()
    });
    assert_eq!(e.svc("c")["included"], false);
    let (code, out, err) = e.dw(&["service", "reload", "-s", "@all", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = e.dw(&["manager", "shutdown", "--stop-daemons", "@all,c", "--wait"]);
    assert_eq!(code, 2, "{out}{err}");
    assert!(err.contains("'c' is not an included background service"), "{err}");
    let (code, out, err) = e.dw(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "30s"]);
    assert_eq!(code, 0, "{out}{err}");
    // Both daemons were asked to stop: each script removed its own pid file.
    assert!(!e.work.path().join("a.pid").exists(), "a should have been stopped");
    assert!(!e.work.path().join("b.pid").exists(), "b should have been stopped");
}

#[test]
fn manager_diagnostic_log_rotates_with_a_marker_and_stays_bounded() {
    let e = Env::new();
    let cfg = e.write(
        "c.yaml",
        r#"
schema_version: 2
project_id: t
limits: {manager_log_bytes: 2048, manager_log_keep: 1}
services:
  a:
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, "3600"]}
      stop_timeout: 2s
"#,
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    // Generate enough diagnostics to cross the bound.
    for _ in 0..12 {
        let _ = e.dw(&["service", "restart", "-s", "a", "--yes", "--wait", "--wait-timeout", "15s"]);
    }
    let log = e.root.path().join("manager.log");
    let rotated = e.root.path().join("manager.log.1");
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(30) && !rotated.exists() {
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(rotated.exists(), "manager.log should have been rotated");
    // Retention is bounded: only `keep` copies exist, never .2.
    assert!(!e.root.path().join("manager.log.2").exists(), "only one retained copy is configured");
    let live = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    let kept = std::fs::metadata(&rotated).map(|m| m.len()).unwrap_or(0);
    assert!(live < 64 * 1024 && kept < 64 * 1024, "log stays bounded (live {live}, kept {kept})");
    // The rotation is visible in the retained file, never silent.
    let text = std::fs::read_to_string(&rotated).unwrap_or_default();
    assert!(text.contains("rotated"), "rotation must leave a marker: {}", &text[..text.len().min(400)]);
    // Client reads never trigger a rotation, and management keeps working.
    let before = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    for _ in 0..3 {
        let _ = e.dw(&["status"]);
        let _ = e.dw(&["logs", "--list"]);
    }
    let after = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    assert!(after >= before, "queries must not truncate the log");
    assert_eq!(e.svc("a")["observed_liveness"], "alive");
}

#[test]
fn declared_actions_receive_operation_source_and_used_attempts() {
    let e = Env::new();
    let log = e.work.path().join("hook.log");
    // Every prepare hook records the injected context; the service is a trivial foreground
    // process so restarts and recoveries are fast and deterministic.
    let cfg = e.write(
        "c.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  a:
    mode: foreground
    foreground:
      run:
        command: [/bin/sleep, "3600"]
        before:
          - {{command: [/bin/sh, -c, "echo \"$DW_OPERATION_SOURCE $DW_ATTEMPT_USED/$DW_ATTEMPT_LIMIT\" >> {}"], timeout: 5s, response: exit_code}}
      stop_timeout: 2s
    recovery: {{max_attempts: 3, interval: 300ms}}
"#,
            log.display()
        ),
    );
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("a alive", |e| e.svc("a")["observed_liveness"] == "alive");
    e.wait_for("first hook", |_| read().contains("initial"));
    assert!(read().contains("initial 0/3"), "first inclusion: {}", read());

    // A manual restart reports the manual source and the unchanged count.
    let (code, out, err) = e.dw(&["service", "restart", "-s", "a", "--yes", "--wait", "--wait-timeout", "20s"]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("manual hook", |_| read().contains("manual"));
    assert!(read().contains("manual 0/3"), "manual restart: {}", read());

    // An unexpected death is recovered by dw itself; the recovery attempt is reported with
    // the count *after* its reservation, which is what the action has to reason about.
    let p = pid_of(&e, "a").unwrap();
    unsafe { libc::kill(p as i32, libc::SIGKILL) };
    e.wait_for("recovery hook", |_| read().contains("recovery"));
    let text = read();
    assert!(text.contains("recovery 1/3"), "recovery reports the reserved attempt: {text}");
    // The injected values are scoped to the declared action: nothing was written into the
    // persisted control state or the business log by the injection itself.
    let state = std::fs::read_to_string(e.root.path().join("projects/t/state.json")).unwrap_or_default();
    assert!(!state.contains("DW_OPERATION_SOURCE"), "injection must not leak into control state");
}

#[test]
fn runtime_targets_run_once_per_target_and_report_independently() {
    let e = Env::new();
    let log = e.work.path().join("targets.log");
    // A74: each selected target must see its own ID, in the requested order.
    let cfg = e.write(
        "c.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  ok1: {{mode: foreground, foreground: {{run: {{command: [/bin/sleep, "3600"]}}}}}}
  bad: {{mode: foreground, foreground: {{run: {{command: [/bin/sleep, "3600"]}}}}}}
  ok2: {{mode: foreground, foreground: {{run: {{command: [/bin/sleep, "3600"]}}}}}}
actions:
  touch:
    targets_from: runtime
    steps:
      - command: [/bin/sh, -c, "echo \"$DW_SERVICE_ID\" >> {}"]
        response: exit_code
"#,
            log.display()
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    // A live first instance can still be owned by the shared initial-start operation.
    e.wait_for("all three startup claims released", |e| {
        let status = e.json(&["status"]);
        let services = status["items"].as_array().unwrap();
        services.len() == 3 && services.iter().all(|s| s["observed_liveness"] == "alive" && s["operation"].is_null())
    });

    // Every target runs once, in the order the caller passed, and sees its own id.
    let (code, out, err) = e.dw(&["task", "run", "touch", "-s", "ok1,bad,ok2", "--yes", "--wait", "--wait-timeout", "20s"]);
    assert_eq!(code, 0, "{out}{err}");
    let seen = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(seen.lines().collect::<Vec<_>>(), vec!["ok1", "bad", "ok2"], "{seen}");

    // Without -s a runtime task is rejected instead of running with no targets.
    let (code, out, err) = e.dw(&["task", "run", "touch", "--wait"]);
    assert_ne!(code, 0, "a runtime task with no targets must be refused: {out}{err}");
    assert!(
        err.contains("pass at least one") || out.contains("pass at least one"),
        "the refusal must explain the missing targets: {out}{err}"
    );
}

#[test]
fn static_targets_and_runtime_targets_are_mutually_exclusive() {
    let e = Env::new();
    // Declaring both leaves the winner ambiguous, so the configuration is rejected outright.
    let cfg = e.write(
        "c.yaml",
        "schema_version: 2\nproject_id: t\n\
         services:\n  a: {mode: foreground, foreground: {run: {command: [/bin/sleep, \"3600\"]}}}\n\
         actions:\n  t:\n    targets_from: runtime\n    targets: [a]\n    steps:\n      - {command: [/bin/true]}\n",
    );
    let (code, out, err) = e.dw(&["config", "validate", "-f", cfg.to_str().unwrap()]);
    assert_ne!(code, 0, "both target sources must be refused: {out}{err}");
    assert!(
        format!("{out}{err}").contains("does not accept a static 'targets' list"),
        "the error must name the conflict: {out}{err}"
    );
}

/// Helper for A71: a script that starts a real process but exits non-zero, which is exactly the
/// historical zonesvr/dbproxy shape.
fn alive_but_failing_script(dir: &std::path::Path, pidfile: &std::path::Path) -> PathBuf {
    let p = dir.join("start.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\n/usr/bin/python3 -c 'import os; os.setsid(); os.execlp(\"sleep\", \"sleep\", \"3600\")'  >/dev/null 2>&1 &\necho $! > {}\necho 'start reported failure' >&2\nexit 1\n",
            pidfile.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

#[test]
fn start_command_failure_with_a_live_instance_follows_the_declared_policy() {
    let e = Env::new();
    let pidfile = e.work.path().join("svc.pid");
    let script = alive_but_failing_script(e.work.path(), &pidfile);

    // `lax`: the alive instance wins, so the action succeeds.
    let lax = e.write(
        "lax.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  s:
    mode: daemon
    daemon:
      pid_file: {{path: {pid}, missing_means_absent: true}}
      alive_overrides_command: lax
      start: {{command: [{script}], response: exit_code}}
      stop: {{command: [/bin/sh, -c, "kill $(cat {pid}) 2>/dev/null; rm -f {pid}"], response: exit_code}}
      watch_interval: 1s
    recovery: {{enabled: false}}
"#,
            pid = pidfile.display(),
            script = script.display()
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", lax.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("s alive", |e| e.svc("s")["observed_liveness"] == "alive");
    let op = e.dw(&["operation", "list"]);
    assert!(op.1.contains("success"), "lax must report success: {}{}", op.1, op.2);
    let _ = e.dw(&["manager", "shutdown", "--stop-daemons", "s", "--wait"]);
}

#[test]
fn strict_start_failure_blocks_the_dependent_while_error_does_not() {
    // Two services: `dep` is alive-but-failing, `down` declares an ordered dependency on it.
    for (policy, dep_starts) in [("strict", false), ("error", true)] {
        let e = Env::new();
        let pidfile = e.work.path().join("dep.pid");
        let script = alive_but_failing_script(e.work.path(), &pidfile);
        let started = e.work.path().join("down.started");
        let cfg = e.write(
            "c.yaml",
            &format!(
                r#"
schema_version: 2
project_id: t
services:
  dep:
    mode: daemon
    daemon:
      pid_file: {{path: {pid}, missing_means_absent: true}}
      alive_overrides_command: {policy}
      start: {{command: [{script}], response: exit_code}}
      stop: {{command: [/bin/sh, -c, "kill $(cat {pid}) 2>/dev/null; rm -f {pid}"], response: exit_code}}
      watch_interval: 1s
    recovery: {{enabled: false}}
  down:
    mode: foreground
    foreground:
      run: {{command: [/bin/sh, -c, "echo up > {started}; /bin/sleep 3600"]}}
    depends_on:
      dep: {{coupling: order}}
    recovery: {{enabled: false}}
"#,
                pid = pidfile.display(),
                script = script.display(),
                policy = policy,
                started = started.display()
            ),
        );
        let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}{err}");
        // Give the start operation time to settle either way.
        std::thread::sleep(std::time::Duration::from_secs(3));
        let observed = started.exists();
        assert_eq!(
            observed,
            dep_starts,
            "{policy}: a failing dependency must {} block the dependent",
            if dep_starts { "not" } else { "" }
        );
        let _ = e.dw(&["manager", "shutdown", "--stop-daemons", "dep", "--wait"]);
    }
}

#[test]
fn command_level_steps_follow_their_own_command() {
    let e = Env::new();
    let log = e.work.path().join("steps.log");
    // A75: only `start` declares steps, so `stop` must not run them; and a dedicated
    // `restart` command must not inherit the stop/start steps either.
    let cfg = e.write(
        "c.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  s:
    mode: daemon
    daemon:
      pid_file: {{path: {pid}, missing_means_absent: true}}
      start:
        command: [/bin/sh, -c, "/usr/bin/python3 -c 'import os; os.setsid(); os.execlp(\"sleep\", \"sleep\", \"3600\")'  >/dev/null 2>&1 & echo $! > {pid}"]
        response: exit_code
        before:
          - {{command: [/bin/sh, -c, "echo start:before >> {log}"], response: exit_code}}
        after_success:
          - {{command: [/bin/sh, -c, "echo start:after >> {log}"], response: exit_code}}
        cleanup:
          - {{command: [/bin/sh, -c, "echo start:cleanup >> {log}"], response: exit_code}}
      stop:
        command: [/bin/sh, -c, "kill $(cat {pid}) 2>/dev/null; rm -f {pid}"]
        response: exit_code
      restart:
        command: [/bin/sh, -c, "kill $(cat {pid}) 2>/dev/null; sleep 0.2; /usr/bin/python3 -c 'import os; os.setsid(); os.execlp(\"sleep\", \"sleep\", \"3600\")'  >/dev/null 2>&1 & echo $! > {pid}"]
        response: exit_code
        before:
          - {{command: [/bin/sh, -c, "echo restart:before >> {log}"], response: exit_code}}
      watch_interval: 1s
    recovery: {{enabled: false}}
"#,
            pid = e.work.path().join("s.pid").display(),
            log = log.display()
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("s alive", |e| e.svc("s")["observed_liveness"] == "alive");
    // `alive` becomes observable inside the start action, before this command's closing steps
    // run, so wait for the steps instead of reading the log once.
    e.wait_for("start steps recorded", |_| {
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        seen.contains("start:before") && seen.contains("start:after") && seen.contains("start:cleanup")
    });
    e.wait_for("start operation terminal", |e| e.svc("s")["operation"].is_null());
    // A dedicated restart runs only its own steps.
    std::fs::write(&log, "").unwrap();
    let (code, out, err) = e.dw(&["service", "restart", "-s", "s", "--yes", "--wait", "--wait-timeout", "20s"]);
    assert_eq!(code, 0, "{out}{err}");
    let mut seen = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(seen.contains("restart:before"), "{seen}");
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(lines, vec!["restart:before"], "restart runs only its own steps: {seen}");

    // A plain stop declares no steps, so nothing at all is recorded.
    std::fs::write(&log, "").unwrap();
    let (code, out, err) = e.dw(&["service", "stop", "-s", "s", "--yes", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    seen = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(seen.is_empty(), "stop declares no steps: {seen}");
}

#[test]
fn steps_on_a_read_only_command_are_refused() {
    let e = Env::new();
    // `inspect` and `check` are observation paths; accepting steps there would let a config
    // gain side effects on an interval.
    for body in [
        "project_id: t\nservices:\n  s:\n    mode: daemon\n    daemon:\n      pid_file: {path: /tmp/x.pid}\n      \
         inspect:\n        command: [/bin/true]\n        response: dw-script-v2\n        before: [{command: [/bin/true]}]\n      \
         start: {command: [/bin/true], response: exit_code}\n      stop: {command: [/bin/true], response: exit_code}\n",
        "project_id: t\nservices:\n  s:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n    \
         checks:\n      hang:\n        exec:\n          command: [/bin/true]\n          response: dw-script-v2\n          \
          cleanup: [{command: [/bin/true]}]\n",
    ] {
        let cfg = e.write("c.yaml", &format!("schema_version: 2\n{body}"));
        let (code, out, err) = e.dw(&["config", "validate", "-f", cfg.to_str().unwrap()]);
        assert_ne!(code, 0, "steps on a read-only command must be refused: {out}{err}");
        assert!(
            format!("{out}{err}").contains("does not accept steps"),
            "the error must name the restriction: {out}{err}"
        );
    }
}

#[test]
fn a_hang_check_does_not_judge_a_target_that_is_busy() {
    let e = Env::new();
    let log = e.work.path().join("check.log");
    // A72: while a manual stop owns the target, the check must not run and must not produce a
    // business verdict. Hold the stop at a test-controlled barrier while observing two ticks.
    let pidfile = e.work.path().join("s.pid");
    let stop_entered = e.work.path().join("stop-entered");
    let stop_release = e.work.path().join("stop-release");
    // A v2 checker: record that it ran and report the instance as healthy.
    let checker = e.work.path().join("check.sh");
    std::fs::write(
        &checker,
        format!(
            "#!/bin/sh\necho run >> {}\nexec /bin/sh -c \"printf '{{\\\"ret_code\\\":0,\\\"message\\\":\\\"pass\\\",\\\"pid\\\":%s}}\\n' \"$(cat {})\"\"\n",
            log.display(),
            pidfile.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&checker, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let cfg = e.write(
        "c.yaml",
        &format!(
            r#"
schema_version: 2
project_id: t
services:
  s:
    mode: daemon
    daemon:
      pid_file: {{path: {pid}, missing_means_absent: true}}
      start: {{command: [/bin/sh, -c, "/usr/bin/python3 -c 'import os; os.setsid(); os.execlp(\"sleep\", \"sleep\", \"3600\")'  >/dev/null 2>&1 & echo $! > {pid}"], response: exit_code}}
      stop: {{command: [/bin/sh, -c, "echo entered > {entered}; while [ ! -f {release} ]; do sleep 0.05; done; kill $(cat {pid}) 2>/dev/null; rm -f {pid}"], response: exit_code, timeout: 30s}}
      watch_interval: 1s
    checks:
      hang:
        exec:
          command: [{checker}]
          response: dw-script-v2
        interval: 1s
        timeout: 5s
"#,
            pid = pidfile.display(),
            checker = checker.display(),
            entered = stop_entered.display(),
            release = stop_release.display(),
        ),
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    e.wait_for("startup settled and checker ran", |e| {
        let service = e.svc("s");
        service["observed_liveness"] == "alive" && service["operation"].is_null() && !std::fs::read_to_string(&log).unwrap_or_default().is_empty()
    });
    let before_stop_check = e.svc("s")["hang"]["last_at_ms"].as_i64().unwrap();

    // Release even if a synchronization assertion panics, so teardown can finish the stop.
    struct ReleaseStop(PathBuf);
    impl Drop for ReleaseStop {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.0, "release");
        }
    }
    let release = ReleaseStop(stop_release);
    let stop = std::process::Command::new(BIN)
        .args(["service", "stop", "-s", "s", "--yes", "--wait"])
        .env("DW_ROOT", e.root.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    e.wait_for("stop entered and observer skipped busy target", |e| {
        let service = e.svc("s");
        stop_entered.exists()
            && !service["operation"].is_null()
            && service["hang"]["last_reason"] == "target is busy with an operation"
            && service["hang"]["last_at_ms"].as_i64().unwrap() > before_stop_check
    });
    // A check dispatched before stop admission may still finish afterwards. A fresh busy
    // observation proves that the sequential observer has drained that earlier invocation.
    let before = std::fs::read_to_string(&log).unwrap_or_default().lines().count();
    let mut skipped_at = e.svc("s")["hang"]["last_at_ms"].as_i64().unwrap();
    for _ in 0..2 {
        e.wait_for("next check tick skips busy target", |e| {
            let service = e.svc("s");
            !service["operation"].is_null()
                && service["hang"]["last_reason"] == "target is busy with an operation"
                && service["hang"]["last_at_ms"].as_i64().unwrap() > skipped_at
        });
        skipped_at = e.svc("s")["hang"]["last_at_ms"].as_i64().unwrap();
    }
    let during = std::fs::read_to_string(&log).unwrap_or_default().lines().count() - before;
    drop(release);
    let stopped = stop.wait_with_output().unwrap();
    assert!(
        stopped.status.success(),
        "stop: {}{}",
        String::from_utf8_lossy(&stopped.stdout),
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_eq!(during, 0, "no check may run while the target is owned by an operation");
}

// ---------------------------------------------------------------------------------------------
// A77/A78: order-only coupling, group phases and bounded concurrent starts.
// ---------------------------------------------------------------------------------------------

/// Build a daemon block for `phase_daemon.py` so a test only names its services.
fn phase_service(adapter: &Path, id: &str, extra: &str) -> String {
    format!(
        r#"
  {id}:
    mode: daemon
    daemon:
      inspect: {{command: [/usr/bin/python3, {ap}, inspect, {id}], response: dw-script-v2, timeout: 10s}}
      start: {{command: [/usr/bin/python3, {ap}, start, {id}], response: dw-script-v2, timeout: 30s}}
      stop: {{command: [/usr/bin/python3, {ap}, stop, {id}], response: dw-script-v2, timeout: 10s}}
      confirmation: {{interval: 50ms, timeout: 5s}}
      watch_interval: 300ms
    recovery: {{enabled: false}}
{extra}"#,
        ap = adapter.display()
    )
}

/// `(service, event, epoch_ms)` rows written by the fixture, in file order.
fn phase_events(path: &Path) -> Vec<(String, String, i64)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut p = l.split_whitespace();
            Some((p.next()?.to_string(), p.next()?.to_string(), p.next()?.parse().ok()?))
        })
        .collect()
}

fn first_event(events: &[(String, String, i64)], svc: &str, kind: &str) -> Option<i64> {
    events.iter().find(|(s, e, _)| s == svc && e == kind).map(|(_, _, t)| *t)
}

fn last_event(events: &[(String, String, i64)], svc: &str, kind: &str) -> Option<i64> {
    events.iter().rev().find(|(s, e, _)| s == svc && e == kind).map(|(_, _, t)| *t)
}

#[test]
fn order_only_coupling_neither_gates_nor_requires_an_alive_predecessor() {
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase_daemon.py");
    // `a` cannot start and is never running; `b` only needs `a`'s attempt to have finished.
    let order_only = |coupling: &str| {
        let e = Env::new();
        let st = e.work.path().join("st");
        std::fs::create_dir_all(&st).unwrap();
        let log = e.work.path().join("phase.log");
        let cfg = format!(
            r#"
schema_version: 2
project_id: ord
env: {{PHASE_LOG: {log}, PHASE_STATE: {st}, FAIL_SVC: a}}
services: {a}{b}"#,
            log = log.display(),
            st = st.display(),
            a = phase_service(&adapter, "a", ""),
            b = phase_service(&adapter, "b", &format!("    depends_on:\n      a: {{coupling: {coupling}}}\n")),
        );
        let c = e.write("o.yaml", &cfg);
        e.dw(&["start", "-f", c.to_str().unwrap()]);
        (e, log)
    };

    // `after`: the failed predecessor does not block, and it is not required to be alive.
    let (e, log) = order_only("after");
    e.wait_for("b alive despite a failing", |e| e.svc("b")["observed_liveness"] == "alive");
    let a_state = e.svc("a")["observed_liveness"].as_str().unwrap_or("").to_string();
    assert_ne!(a_state, "alive", "the failing predecessor really is not running");
    let events = phase_events(&log);
    assert!(first_event(&events, "b", "begin").is_some(), "b was started: {events:?}");
    let (code, _, _) = e.dw(&["manager", "shutdown", "--all-daemons", "--wait"]);
    assert_eq!(code, 0);
    drop(e);

    // `order` (the default): the same setup blocks the dependent instead.
    let (e, log) = order_only("order");
    // Give the scheduler time to settle, then confirm b never started.
    std::thread::sleep(Duration::from_secs(2));
    assert_ne!(e.svc("b")["observed_liveness"], "alive", "order gating still blocks b");
    let events = phase_events(&log);
    assert!(first_event(&events, "b", "begin").is_none(), "b must not run: {events:?}");
    let _ = e.dw(&["manager", "shutdown", "--all-daemons", "--wait"]);
}

#[test]
fn group_phases_serialise_groups_and_keep_members_parallel() {
    let e = Env::new();
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase_daemon.py");
    let st = e.work.path().join("st");
    std::fs::create_dir_all(&st).unwrap();
    let log = e.work.path().join("phase.log");
    let cfg = format!(
        r#"
schema_version: 2
project_id: phases
env: {{PHASE_LOG: {log}, PHASE_STATE: {st}, START_DELAY_MS: "300"}}
groups:
  early: [e1, e2]
  late: {{members: [l1], after: [early]}}
services: {e1}{e2}{l1}"#,
        log = log.display(),
        st = st.display(),
        e1 = phase_service(&adapter, "e1", ""),
        e2 = phase_service(&adapter, "e2", ""),
        l1 = phase_service(&adapter, "l1", ""),
    );
    let c = e.write("g.yaml", &cfg);
    let (code, out, err) = e.dw(&["start", "-f", c.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    for s in ["e1", "e2", "l1"] {
        e.wait_for("alive", |e| e.svc(s)["observed_liveness"] == "alive");
    }
    // Liveness is published before the startup operation finishes persisting
    // its result and releases its targets for the subsequent restart.
    e.wait_for("startup operation released", |e| {
        ["e1", "e2", "l1"].iter().all(|service| e.svc(service)["operation"].is_null())
    });
    let events = phase_events(&log);
    // Intra-group parallelism: both `early` members begin before either of them finishes.
    let ends: Vec<i64> = ["e1", "e2"].iter().filter_map(|s| first_event(&events, s, "end")).collect();
    assert_eq!(ends.len(), 2, "{events:?}");
    let begins: Vec<i64> = ["e1", "e2"].iter().filter_map(|s| first_event(&events, s, "begin")).collect();
    assert_eq!(begins.len(), 2, "{events:?}");
    assert!(
        begins.iter().all(|b| *b < ends.iter().copied().min().unwrap()),
        "early members overlap: {events:?}"
    );
    // Inter-group serialisation: `late` starts only after every `early` member finished.
    let late_begin = first_event(&events, "l1", "begin").expect("l1 started");
    assert!(late_begin >= ends.iter().copied().max().unwrap(), "late waits for early: {events:?}");

    // Restart is one operation over three targets: the stop phase reverses the phases and the
    // start phase keeps them, so the two groups stay in the same component.
    let restart_from = phase_events(&log).len();
    let (code, _, err) = e.dw(&["service", "restart", "-s", "e1,e2,l1", "--yes", "--wait"]);
    assert_eq!(code, 0, "restart: {err}");
    let restart: Vec<(String, String, i64)> = phase_events(&log).into_iter().skip(restart_from).collect();
    let late_restart_stop = first_event(&restart, "l1", "end").expect("l1 stopped for the restart");
    let early_restart_stop: Vec<i64> = ["e1", "e2"].iter().filter_map(|s| first_event(&restart, s, "begin")).collect();
    assert_eq!(early_restart_stop.len(), 2, "{restart:?}");
    assert!(
        early_restart_stop.iter().all(|b| *b >= late_restart_stop),
        "the stop phase is reversed: {restart:?}"
    );
    // The start phase restarts `early` before `late`. Events are per service, so the second
    // `begin` of each service belongs to this restart.
    let late_restart_start = last_event(&restart, "l1", "begin").expect("l1 restarted");
    let early_restart_start_end: Vec<i64> = ["e1", "e2"].iter().filter_map(|s| last_event(&restart, s, "end")).collect();
    assert_eq!(early_restart_start_end.len(), 2, "{restart:?}");
    assert!(
        early_restart_start_end.iter().all(|t| *t <= late_restart_start),
        "the start phase keeps the phase order: {restart:?}"
    );

    // Reverse: stopping the same set stops `late` before `early`.
    let stop_from = phase_events(&log).len();
    e.dw(&["service", "stop", "-s", "e1,e2,l1", "--yes", "--wait"]);
    let tail: Vec<(String, String, i64)> = phase_events(&log).into_iter().skip(stop_from).collect();
    let late_stop_end = first_event(&tail, "l1", "end").expect("l1 stopped");
    let early_stop_begin: Vec<i64> = ["e1", "e2"].iter().filter_map(|s| first_event(&tail, s, "begin")).collect();
    assert_eq!(early_stop_begin.len(), 2, "{tail:?}");
    assert!(
        early_stop_begin.iter().all(|b| *b >= late_stop_end),
        "early stops only after late finished: {tail:?}"
    );
    let _ = e.dw(&["manager", "shutdown", "--all-daemons", "--wait"]);
}

#[test]
fn max_parallel_starts_bounds_concurrent_starts() {
    let e = Env::new();
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/phase_daemon.py");
    let st = e.work.path().join("st");
    std::fs::create_dir_all(&st).unwrap();
    let log = e.work.path().join("phase.log");
    let cfg = format!(
        r#"
schema_version: 2
project_id: bounded
limits: {{max_parallel_starts: 2}}
env: {{PHASE_LOG: {log}, PHASE_STATE: {st}, START_DELAY_MS: "400"}}
services: {s1}{s2}{s3}{s4}"#,
        log = log.display(),
        st = st.display(),
        s1 = phase_service(&adapter, "w1", ""),
        s2 = phase_service(&adapter, "w2", ""),
        s3 = phase_service(&adapter, "w3", ""),
        s4 = phase_service(&adapter, "w4", ""),
    );
    let c = e.write("b.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    for s in ["w1", "w2", "w3", "w4"] {
        e.wait_for("alive", |e| e.svc(s)["observed_liveness"] == "alive");
    }
    let mut events = phase_events(&log);
    events.sort_by_key(|(_, _, t)| *t);
    let (mut running, mut peak) = (0i32, 0i32);
    for (_, kind, _) in &events {
        match kind.as_str() {
            "begin" => {
                running += 1;
                peak = peak.max(running);
            }
            "end" => running -= 1,
            _ => {}
        }
    }
    assert_eq!(peak, 2, "the limit is respected, not ignored: {events:?}");
    let _ = e.dw(&["manager", "shutdown", "--all-daemons", "--wait"]);
}

#[test]
fn state_growth_preserves_stop_headroom_and_rejects_before_storage_failure() {
    let e = Env::new();
    let cfg = e.write(
        "budget.yaml",
        r#"
schema_version: 2
project_id: budget
limits: {max_state_bytes: 50000, operation_state_bytes: 8192}
services:
  a:
    mode: foreground
    enabled: false
    foreground: {run: {command: [/bin/sleep, '300']}}
actions:
  ping:
    targets: [a]
    steps: [{command: [/bin/sh, -c, 'true'], response: exit_code}]
"#,
    );
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    let mut accepted = 0;
    let mut rejected = false;
    for _ in 0..80 {
        let (code, out, err) = e.dw(&["task", "run", "ping", "--yes", "--wait", "--format", "json"]);
        if code != 0 {
            assert!(
                out.contains("capacity_exceeded"),
                "must reject at admission rather than fail a commit: {out}{err}"
            );
            rejected = true;
            break;
        }
        accepted += 1;
    }
    assert!(rejected && accepted > 1, "history growth must change admission accounting");
    let health = e.json(&["manager", "health"]);
    assert_eq!(health["ok"], true, "{health}");
    assert!(health["restricted"].is_null());
    let (code, out, err) = e.dw(&["manager", "shutdown", "--wait", "--wait-timeout", "10s"]);
    assert_eq!(code, 0, "reserved stop headroom must permit graceful exit: {out}{err}");
}

#[test]
fn another_root_cannot_bypass_an_occupied_domain_with_missing_discovery() {
    let e = Env::new();
    let cfg = e.write("empty.yaml", "schema_version: 2\nproject_id: domain\nservices: {}\n");
    let (code, out, err) = e.dw(&["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    let path = e.root.path().join("run/discovery.json");
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let other = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(BIN)
            .args(args)
            .arg("--root")
            .arg(other.path())
            .env_remove("DW_ROOT")
            .output()
            .unwrap()
    };
    assert!(run(&["deployment", "init"]).status.success());
    let conflict = run(&["run", "-f", cfg.to_str().unwrap()]);
    // Restore our discovery before any assertion/cleanup, preserving the active endpoint.
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(conflict.status.code(), Some(8), "{}", String::from_utf8_lossy(&conflict.stderr));
    assert!(!other.path().join("run/discovery.json").exists());
    assert_eq!(e.json(&["status"])["project_id"], "domain");
}
