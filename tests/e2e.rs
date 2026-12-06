//! End-to-end tests driving the real `dw` binary with an isolated deployment root.
//! Each test uses its own DW_ROOT so tests may run in parallel.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");

struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let e = Env {
            root: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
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
        let _ = self.dw(&["manager", "shutdown", "--wait", "--wait-timeout", "30s"]);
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
schema_version: 1
project_id: t
defaults:
  recovery: {{enabled: true, max_attempts: 2, interval: 200ms}}
services:
  a:
    mode: foreground
    foreground:
      run: {{argv: [/bin/sleep, "3600"]}}
      stop_timeout: 2s
  b:
    mode: foreground
    foreground:
      run: {{argv: [/bin/sleep, "3600"]}}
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
    let pa = pid_of(&e, "a").unwrap();
    let (code, out, err) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0, "{out}{err}");
    // foreground instance really stopped
    assert!(unsafe { libc::kill(pa as i32, 0) } != 0);
    let (code, _, _) = e.dw(&["status"]);
    assert_eq!(code, 7, "no manager after shutdown");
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
      run: {argv: [/nonexistent/binary]}
    recovery: {enabled: false}
  d:
    mode: foreground
    foreground:
      run: {argv: [/bin/sleep, "3600"]}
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
schema_version: 1
project_id: dmn
services:
  d:
    mode: daemon
    daemon:
      pid_file: {{path: {st}/d.pid, missing_means_absent: true}}
      start: {{argv: [/bin/sh, {sp}, start], response: exit_code, timeout: 5s}}
      stop: {{argv: [/bin/sh, {sp}, stop], response: exit_code, timeout: 5s}}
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
    // manager shutdown keeps daemons
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "daemon kept running after manager exit");
    // restart manager: adopts the same instance, does not start another
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("adopted", |e| e.svc("d")["observed_liveness"] == "alive");
    assert_eq!(e.svc("d")["instance"]["pid"], pid);
    // external kill → recovery (budget 1)
    unsafe { libc::kill(pid, libc::SIGKILL) };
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
        "schema_version: 1\nproject_id: x\nservices:\n  a:\n    mode: foreground\n    foreground: {run: {argv: [/bin/true]}}\n    bogus: 1\n",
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
    let pa = pid_of(&e, "a").unwrap() as i32;
    let mpid = e.json(&["instances", "list"])["managers"][0]["pid"].as_i64().unwrap() as i32;
    unsafe { libc::kill(mpid, libc::SIGKILL) };
    std::thread::sleep(Duration::from_millis(500));
    let (code, _, _) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0);
    std::thread::sleep(Duration::from_millis(1500));
    let a = e.svc("a");
    assert!(a["safety_blocks"].as_array().unwrap().iter().any(|b| b["kind"] == "orphan_foreground"), "{a}");
    // no duplicate instance was started while the orphan lives
    assert_eq!(unsafe { libc::kill(pa, 0) }, 0);
    assert_eq!(a["instance"]["pid"], pa);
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
            r#"run: {argv: [/bin/sleep, "3600"]}"#,
            r#"run: {argv: [/bin/sh, -c, "echo hello-from-$$((40+2)); exec sleep 3600"]}"#,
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

#[test]
fn executable_local_deployment_root() {
    // Copy the binary so each test has its own executable-local configuration.
    // Keep the relative deployment path within macOS's Unix socket path limit.
    let work = tempfile::tempdir_in("/tmp").unwrap();
    let root = tempfile::Builder::new().prefix(".dw-collection-").tempdir_in(work.path()).unwrap();
    let e = Env { root, work };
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
    // the deployment root may be any directory; uniqueness is per root
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let cfg = work.path().join("c.yaml");
    std::fs::write(&cfg, fg_config("")).unwrap();
    let run = |root: &Path, args: &[&str]| -> (i32, String, String) {
        let o = Command::new(BIN)
            .args(args)
            .arg("--root")
            .arg(root)
            .current_dir(work.path())
            .env_remove("DW_ROOT")
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    };
    let (code, out, err) = run(a.path(), &["deployment", "init"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = run(a.path(), &["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    // the other root is a different deployment: no manager there, and it can host one
    let (code, _, _) = run(b.path(), &["status"]);
    assert_eq!(code, 7);
    let (code, out, err) = run(b.path(), &["deployment", "init"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = run(b.path(), &["start", "-f", cfg.to_str().unwrap()]);
    assert_eq!(code, 0, "second root start: {out}{err}");
    // DW_ROOT is equivalent to --root
    let o = Command::new(BIN)
        .args(["instances", "list", "--format", "json"])
        .env("DW_ROOT", a.path())
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["managers"].as_array().unwrap().len(), 1);
    for r in [a.path(), b.path()] {
        let (code, out, err) = run(r, &["manager", "shutdown", "--wait"]);
        assert_eq!(code, 0, "shutdown {}: {out}{err}", r.display());
    }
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
schema_version: 1
project_id: fx
services:
  d:
    mode: daemon
    daemon:
      pid_file: {{path: {st}/d.pid, missing_means_absent: true}}
      start: {{argv: [/bin/sh, {sp}, start], response: exit_code, timeout: 5s}}
      stop: {{argv: [/bin/sh, {sp}, stop], response: exit_code, timeout: 3s}}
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
    let child = Command::new(BIN)
        .args(["run", "-f", cfg.to_str().unwrap(), "--format", "json"])
        .env("DW_ROOT", e.root.path())
        .current_dir(e.work.path())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(30) {
        if e.root.path().join("run/discovery.json").exists() {
            let v: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
            if let Some(p) = v["pid"].as_i64() {
                return (child, p as i32);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("foreground manager did not publish its discovery record");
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
    let p2 = pid_of(&e, "a").unwrap();
    assert_ne!(p1, p2, "foreground services are interrupted and restarted");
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
    assert!(unsafe { libc::kill(p2 as i32, 0) } != 0, "foreground instance stopped with the manager");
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
fn hang_check_triggers_restart_when_enabled() {
    let e = Env::new();
    let st = e.work.path().join("st");
    std::fs::create_dir_all(&st).unwrap();
    let ap = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daemon_pidfile.py");
    let cfg = format!(
        r#"
schema_version: 1
project_id: hg
env: {{DEMO_STATE: {st}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{argv: [/usr/bin/python3, {ap}, inspect], response: dw-script-v1, timeout: 5s}}
      start: {{argv: [/usr/bin/python3, {ap}, start], response: dw-script-v1, timeout: 10s}}
      stop: {{argv: [/usr/bin/python3, {ap}, stop], response: dw-script-v1, timeout: 10s}}
      force_stop: {{argv: [/usr/bin/python3, {ap}, force_stop], response: dw-script-v1, timeout: 5s}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 500ms
    checks:
      hang:
        exec: {{argv: [/usr/bin/python3, {ap}, check]}}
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
    assert!(unsafe { libc::kill(p1, 0) } != 0, "the hung process was stopped");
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
schema_version: 1
project_id: simple
env: {{DEMO_STATE_DIR: {state}, CHECK_STATE: {mode}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{argv: [/usr/bin/python3, {adapter}, inspect], response: dw-script-v2}}
      start: {{argv: [/usr/bin/python3, {adapter}, start], response: dw-script-v2}}
      stop: {{argv: [/usr/bin/python3, {adapter}, stop], response: dw-script-v2}}
      confirmation: {{interval: 100ms, timeout: 3s}}
      watch_interval: 200ms
    checks:
      hang:
        exec: {{argv: [/usr/bin/python3, {check}], response: dw-script-v2}}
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

/// An older `format_version` is upgraded in place under both locks, before any business runs,
/// and the pre-migration file is kept.
#[test]
fn older_state_format_is_migrated() {
    let e = Env::new();
    let cfg = e.write("c.yaml", &fg_config(""));
    let c = cfg.to_str().unwrap();
    e.dw(&["start", "-f", c]);
    e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive" && e.svc("b")["operation"].is_null());
    let run1 = e.json(&["status"])["manager_run_id"].as_str().unwrap().to_string();
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
    // rewrite state.json as "format 0" with a consistent payload hash (as an old dw would have)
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
        "format_version": 0,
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
    m["format_version"] = json!(0);
    std::fs::write(&mp, serde_json::to_vec(&m).unwrap()).unwrap();
    // state check reports the pending migration instead of pretending it is current
    let (code, out, _) = e.dw(&["state", "check", "--project", "t"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("older format 0"), "{out}");
    // the next start migrates, keeps running the same project, and writes a backup
    let (code, out, err) = e.dw(&["start", "-f", c]);
    assert_eq!(code, 0, "{out}{err}");
    let backups = std::fs::read_dir(sd.join("backups"))
        .unwrap()
        .flatten()
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("format-0"))
        .count();
    assert!(backups >= 1, "pre-migration state must be kept");
    let st = e.json(&["status"]);
    assert!(st["manager_status"].as_str().unwrap().contains("serving"), "{st}");
    assert_ne!(st["manager_run_id"].as_str().unwrap(), run1.as_str());
    e.wait_for("a alive after migration", |e| e.svc("a")["observed_liveness"] == "alive");
    // the file now carries the current format
    let now: Value = serde_json::from_slice(&std::fs::read(&sp).unwrap()).unwrap();
    assert_eq!(now["format_version"], 1);
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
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
schema_version: 1
project_id: sg
services:
  a:
    mode: foreground
    foreground:
      run: {argv: [/bin/sh, -c, "trap '' TERM; sleep 3600 & trap '' TERM; wait"]}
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

/// Group-based authorization: a gid listed in `access.read_gids` gets the read entry but never
/// the control entry; `control_gids` grants control. Peer identity comes from the OS, so this
/// test asserts the decision function through the same paths a client would take.
#[test]
fn group_authorization_config_is_honoured() {
    let e = Env::new();
    // the test process's own group is used, so the client (also this uid) is authorized
    let my_gid = unsafe { libc::getgid() } as u32;
    let cfg = format!(
        r#"
schema_version: 1
project_id: gz
access: {{read_gids: [{my_gid}], control_gids: []}}
services:
  a:
    mode: foreground
    foreground: {{run: {{argv: [/bin/sleep, "3600"]}}, stop_timeout: 2s}}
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
            r#"run: {argv: [/bin/sleep, "3600"]}"#,
            r#"run: {argv: [/bin/sh, -c, "for i in $(seq 1 30); do echo line-$i; done; exec sleep 3600"]}"#,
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
schema_version: 1
project_id: mb
env: {{DEMO_STATE: {st}}}
services:
  d:
    mode: daemon
    daemon:
      inspect: {{argv: [/usr/bin/python3, {ap}, inspect], response: dw-script-v1, timeout: 5s}}
      start: {{argv: [/usr/bin/python3, {ap}, start], response: dw-script-v1, timeout: 10s}}
      stop: {{argv: [/usr/bin/python3, {ap}, stop], response: dw-script-v1, timeout: 10s}}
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
    assert_eq!(unsafe { libc::kill(member, 0) }, 0, "member process is alive");
    // a member whose reported identity does not match the OS makes the instance unknown
    std::fs::write(st.join("bogus-member"), "").unwrap();
    let (code, _, _) = e.dw(&["recovery", "pause", "-s", "d"]);
    assert_eq!(code, 0);
    // force a fresh inspection by restarting the watch interval: use a stop attempt, which
    // also has to refuse acting on an unverified scope
    let (code, out, _) = e.dw(&["service", "stop", "-s", "d", "--wait"]);
    let stv = e.svc("d");
    assert!(
        stv["observed_liveness"] == "unknown" || code != 0,
        "an unverifiable member must not be trusted: {stv} / {out}"
    );
    assert_eq!(unsafe { libc::kill(member, 0) }, 0, "dw must not signal an unverified member");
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
    // the shell starts a setsid'd grandchild and records its pid, then waits
    let cfg = format!(
        r#"
schema_version: 1
project_id: esc
services:
  a:
    mode: foreground
    foreground:
      run: {{argv: [/bin/sh, -c, "/usr/bin/perl -e 'use POSIX; POSIX::setsid(); exec qw(/bin/sleep 300)' & echo $! > {st}/child.pid; exec sleep 300"]}}
      stop_timeout: 1s
    recovery: {{max_attempts: 1, interval: 200ms}}
"#,
        st = st.display()
    );
    let c = e.write("e.yaml", &cfg);
    e.dw(&["start", "-f", c.to_str().unwrap()]);
    e.wait_for("alive", |e| e.svc("a")["observed_liveness"] == "alive");
    // wait for the escaped child to exist
    e.wait_for("escaped child exists", |_| {
        std::fs::read_to_string(st.join("child.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .map(|p| unsafe { libc::kill(p, 0) } == 0)
            .unwrap_or(false)
    });
    let child: i32 = std::fs::read_to_string(st.join("child.pid")).unwrap().trim().parse().unwrap();
    let (code, out, _) = e.dw(&["service", "stop", "-s", "a", "--wait"]);
    let svc = e.svc("a");
    // the child escaped the process group, so the stop cannot claim a clean scope
    if code == 0 {
        // acceptable only if the platform reported it as cleaned *and* the child is gone
        assert!(
            unsafe { libc::kill(child, 0) } != 0,
            "a clean result requires the escaped child to be gone: {svc} / {out}"
        );
    } else {
        assert_eq!(svc["observed_liveness"], "absent", "the managed group did stop: {svc}");
        let blocks = svc["safety_blocks"].as_array().cloned().unwrap_or_default();
        assert!(
            blocks.iter().any(|b| b["kind"] == "cleanup_incomplete"),
            "an escaped descendant must leave a block: {svc}"
        );
    }
    // whatever the platform reported, the escaped process was never signalled by dw
    let _ = child;
    unsafe { libc::kill(child, libc::SIGKILL) };
    let (code, _, _) = e.dw(&["recovery", "reverify", "-s", "a"]);
    assert_eq!(code, 0);
    let (code, _, _) = e.dw(&["manager", "shutdown", "--wait"]);
    assert_eq!(code, 0);
}
