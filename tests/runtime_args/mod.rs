//! Real CLI, manager and process contracts for dynamic startup arguments.
use super::{Env, Value, json, kill_service_a, service_a};
use std::{fs, path::Path, time::Duration};

const CONFIG: &str = r#"schema_version: 2
project_id: optimizations
defaults:
  allow_runtime_args: true
services:
  a:
    enabled: false
    mode: foreground
    foreground:
      run:
        command: [/usr/bin/python3, program.py, a, fixed]
        before: [{command: [/usr/bin/python3, program.py, before]}]
        cleanup: [{command: [/usr/bin/python3, program.py, cleanup]}]
      stop: {command: [/usr/bin/python3, program.py, stop]}
      stop_timeout: 1s
    recovery: {enabled: false}
  b:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/usr/bin/python3, program.py, b, fixed]}, stop_timeout: 1s}
    recovery: {enabled: false}
  denied:
    enabled: false
    allow_runtime_args: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '60']}}
groups:
  pair: [a, b]
"#;

fn setup(config: &str) -> Env {
    let e = Env::new();
    e.write(
        "program.py",
        r#"import sys, os, json, pathlib
name = sys.argv[1]
with open(name + '.log', 'a') as out:
    print(json.dumps(sys.argv[2:]), file=out)
if name in ('a', 'b'):
    if pathlib.Path('reject').exists():
        sys.exit(1)
    os.execl('/bin/sleep', 'sleep', '120')
"#,
    );
    e.start(config);
    e
}
fn records(e: &Env, name: &str) -> Vec<Value> {
    fs::read_to_string(e.dir.path().join(format!("{name}.log")))
        .unwrap_or_default()
        .lines()
        .filter_map(|s| serde_json::from_str(s).ok())
        .collect()
}
fn ready(e: &Env, count: usize) {
    e.wait(|| {
        let s = service_a(e);
        s["observed_liveness"] == "alive" && s["operation"].is_null() && records(e, "a").len() >= count
    });
}
fn error_code(e: &Env, path: &str, body: Value) -> String {
    let d: Value = serde_json::from_slice(&fs::read(e.root.join("run/discovery.json")).unwrap()).unwrap();
    match tokio::runtime::Runtime::new().unwrap().block_on(dw::client::raw(
        Path::new(d["control_socket"].as_str().unwrap()),
        "POST",
        path,
        Some(&body),
        false,
        Duration::from_secs(10),
    )) {
        Err(dw::client::ClientError::Api { code, .. }) => code,
        other => panic!("expected rejection, got {other:?}"),
    }
}

#[test]
fn literal_arguments_noop_conflict_restart_reset_and_stop() {
    let e = setup(CONFIG);
    let tail = [
        "--port",
        "9000",
        "--name",
        "测试 'abc' \"two\"",
        "",
        "--x=1",
        "--x=2",
        "$HOME",
        "*",
        "--",
        "--wait",
        "--root",
        "private-tail",
    ];
    let mut args = vec!["service", "start", "-s", "a", "--wait", "--format", "json", "--"];
    args.extend(tail);
    let (code, out, err) = e.run(&args);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty(), "{err}");
    assert!(!out.contains("private-tail"));
    let info: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(info["items"][0]["runtime_arg_counts"]["a"], tail.len());
    ready(&e, 1);
    let expected = json!([&["fixed"][..], &tail[..]].concat());
    assert_eq!(records(&e, "a"), vec![expected.clone()]);
    let status = service_a(&e);
    assert_eq!(status["runtime_arg_count"], tail.len());
    assert!(!status.to_string().contains("private-tail"));
    let pid = status["instance"]["pid"].clone();
    e.ok(&args);
    assert_eq!(records(&e, "before").len(), 1);
    assert_eq!(records(&e, "cleanup").len(), 1);
    e.ok(&["service", "start", "-s", "a", "--wait"]);
    assert_eq!(e.run(&["service", "start", "-s", "a", "--", "--port", "9001"]).0, 8);
    assert_eq!(e.run(&["service", "start", "-s", "a", "--reset-args"]).0, 8);
    assert_eq!(service_a(&e)["instance"]["pid"], pid);
    e.ok(&["service", "restart", "-s", "a", "--wait"]);
    ready(&e, 2);
    assert_eq!(records(&e, "a"), vec![expected.clone(), expected]);
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "--port", "9001"]);
    ready(&e, 3);
    assert_eq!(records(&e, "a")[2], json!(["fixed", "--port", "9001"]));
    e.ok(&["service", "restart", "-s", "a", "--wait", "--reset-args"]);
    ready(&e, 4);
    assert_eq!(records(&e, "a")[3], json!(["fixed"]));
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "temp"]);
    ready(&e, 5);
    e.ok(&["service", "stop", "-s", "a", "--wait"]);
    assert_eq!(service_a(&e)["runtime_arg_count"], 0);
    e.ok(&["service", "start", "-s", "a", "--wait"]);
    ready(&e, 6);
    assert_eq!(records(&e, "a")[5], json!(["fixed"]));
    for name in ["before", "cleanup", "stop"] {
        let rows = records(&e, name);
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r| r == &json!([])), "{name}: {rows:?}");
    }
}

#[test]
fn groups_preflight_permissions_and_bind_plans_and_retry_identity() {
    let e = setup(CONFIG);
    let (code, out, err) = e.run(&["service", "plan", "start", "-s", "@pair", "--format", "json", "--", "secret-arg"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.is_empty());
    assert!(!out.contains("secret-arg"));
    let plan: Value = serde_json::from_str(&out).unwrap();
    let rid = format!("{}:runtime-args", e.api("/v1/hello", Value::Null)["request_generation"].as_str().unwrap());
    let mut body = json!({"action":"start","targets":["@pair"],"request_id":rid,"confirmed_plan_id":plan["plan_id"],"runtime_args":["other"]});
    assert_eq!(error_code(&e, "/v1/operations", body.clone()), "stale_plan");
    body["runtime_args"] = json!(["secret-arg"]);
    let result = e.api("/v1/operations", body.clone());
    assert_eq!(e.terminal(result["operation_id"].as_str().unwrap())["outcome"], "success");
    assert_eq!(e.api("/v1/operations", body.clone())["operation_id"], result["operation_id"]);
    body["runtime_args"] = json!(["different"]);
    assert_eq!(error_code(&e, "/v1/operations", body), "conflict");
    for name in ["a", "b"] {
        assert_eq!(records(&e, name), vec![json!(["fixed", "secret-arg"])]);
    }
    let pid = service_a(&e)["instance"]["pid"].clone();
    let (code, _, err) = e.run(&["service", "restart", "-s", "a,denied", "--yes", "--wait", "--", "--test"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("allow_runtime_args"));
    assert_eq!(service_a(&e)["instance"]["pid"], pid);
    assert!(records(&e, "stop").is_empty());
    assert_eq!(
        error_code(&e, "/v1/operations", json!({"action":"stop","targets":["a"],"runtime_args":[]})),
        "invalid_request"
    );
    for invalid in [json!(["a\u{0}b"]), json!(vec!["x"; 129]), json!(["x".repeat(16385)])] {
        assert_eq!(
            error_code(&e, "/v1/operations", json!({"action":"restart","targets":["a"],"runtime_args":invalid})),
            "invalid_request"
        );
    }
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "new-a"]);
    e.ok(&["service", "restart", "-s", "@pair", "--yes", "--wait"]);
    assert_eq!(records(&e, "a").last().unwrap(), &json!(["fixed", "new-a"]));
    assert_eq!(records(&e, "b").last().unwrap(), &json!(["fixed", "secret-arg"]));
}

#[test]
fn recovery_resume_sidecar_reload_and_shutdown_inherit_arguments() {
    let cfg = CONFIG.replacen("enabled: false", "enabled: true\n    sidecar: true", 1).replacen(
        "recovery: {enabled: false}",
        "recovery: {enabled: true, interval: 100ms}",
        1,
    );
    let e = setup(&cfg);
    ready(&e, 1);
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "--port", "9000"]);
    ready(&e, 2);
    kill_service_a(&e);
    ready(&e, 3);
    assert_eq!(service_a(&e)["recovery"]["used"], 1);
    e.ok(&["service", "stop", "-s", "a", "--until-recovery", "--wait"]);
    ready(&e, 4);
    for row in &records(&e, "a")[1..] {
        assert_eq!(row, &json!(["fixed", "--port", "9000"]));
    }
    e.write("changed.yaml", &cfg.replace("allow_runtime_args: true", "allow_runtime_args: false"));
    for verb in ["reload", "apply"] {
        let (code, _, err) = e.run(&["config", verb, "-f", "changed.yaml", "--yes"]);
        assert_eq!(code, 8, "{err}");
        assert!(err.contains("--reset-args"), "{err}");
    }
    let changed = cfg.replace("a, fixed", "a, updated");
    e.write("config.yaml", &changed);
    e.ok(&["config", "reload", "-f", "config.yaml", "--yes"]);
    e.ok(&["service", "restart", "-s", "a", "--wait"]);
    ready(&e, 5);
    e.ok(&["manager", "shutdown", "--wait"]);
    e.ok(&["start", "-f", "config.yaml"]);
    ready(&e, 6);
    e.ok(&["config", "apply", "-f", "config.yaml", "--yes", "--wait"]);
    ready(&e, 7);
    for row in &records(&e, "a")[4..] {
        assert_eq!(row, &json!(["updated", "--port", "9000"]));
    }
    e.ok(&["service", "restart", "-s", "a", "--wait", "--reset-args"]);
    e.ok(&["config", "reload", "-f", "changed.yaml", "--yes"]);
    assert_eq!(service_a(&e)["allow_runtime_args"], false);
}

#[test]
fn cli_rejects_unsupported_tail_and_conflicting_reset_before_connecting() {
    let e = Env::new();
    for args in [
        vec!["service", "start", "-s", "a", "--reset-args", "--", "--port", "42"],
        vec!["service", "restart", "-s", "a", "--port", "42"],
        vec!["service", "stop", "-s", "a", "--", "--flag"],
        vec!["service", "plan", "reload", "-s", "a", "--", "arg"],
    ] {
        let (code, out, err) = e.run(&args);
        assert_eq!(code, 2, "{args:?}: {out}{err}");
        assert!(out.is_empty());
        assert!(!err.is_empty());
    }
}

fn daemon_env(dedicated: bool) -> Env {
    let e = Env::new();
    e.write(
        "manage.py",
        r#"import json, os, pathlib, signal, subprocess, sys
pidfile = pathlib.Path('daemon.pid')
action = sys.argv[1]
with open(action + '.log', 'a') as f:
    print(json.dumps(sys.argv[2:]), file=f)
if action in ('stop','restart'):
    os.kill(int(pidfile.read_text()), signal.SIGTERM)
    pidfile.unlink()
if action in ('start','restart'):
    child = subprocess.Popen(['/bin/sleep', '90'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
    pidfile.write_text(str(child.pid))
"#,
    );
    let extra = if dedicated {
        "      restart: {command: [/usr/bin/python3, manage.py, restart, fixed-restart], response: exit_code}\n"
    } else {
        ""
    };
    e.start(&format!(
        r#"schema_version: 2
project_id: optimizations
services:
  a:
    mode: daemon
    allow_runtime_args: true
    enabled: false
    recovery: {{enabled: false}}
    daemon:
      pid_file: {{path: daemon.pid, missing_means_absent: true}}
      watch_interval: 100ms
      confirmation: {{interval: 50ms, timeout: 3s}}
      start: {{command: [/usr/bin/python3, manage.py, start, fixed-start], response: exit_code}}
      stop: {{command: [/usr/bin/python3, manage.py, stop], response: exit_code}}
{extra}"#
    ));
    e
}

#[test]
fn daemon_dedicated_and_composite_restart_only_append_to_launch_command() {
    for dedicated in [false, true] {
        let e = daemon_env(dedicated);
        e.ok(&["service", "start", "-s", "a", "--wait", "--", "--port", "7777"]);
        e.ok(&["service", "start", "-s", "a", "--wait", "--", "--port", "7777"]);
        let (code, _, err) = e.run(&["service", "start", "-s", "a", "--", "replacement"]);
        assert_eq!(code, 8, "{err}");
        assert!(err.contains("restart"));
        e.ok(&["service", "restart", "-s", "a", "--wait"]);
        e.ok(&["service", "restart", "-s", "a", "--wait", "--", "--port", "8888"]);
        e.ok(&["service", "start", "-s", "a", "--wait", "--", "--port", "8888"]);
        if dedicated {
            assert_eq!(records(&e, "start"), vec![json!(["fixed-start", "--port", "7777"])]);
            assert_eq!(
                records(&e, "restart"),
                vec![json!(["fixed-restart", "--port", "7777"]), json!(["fixed-restart", "--port", "8888"])]
            );
            assert!(records(&e, "stop").is_empty());
        } else {
            assert_eq!(
                records(&e, "start"),
                vec![
                    json!(["fixed-start", "--port", "7777"]),
                    json!(["fixed-start", "--port", "7777"]),
                    json!(["fixed-start", "--port", "8888"])
                ]
            );
            assert_eq!(records(&e, "stop"), vec![json!([]), json!([])]);
        }
        e.ok(&["service", "exclude", "-s", "a", "--wait"]);
        e.ok(&["service", "include", "-s", "a", "--wait"]);
        assert_eq!(service_a(&e)["runtime_arg_count"], 0);
        // Re-registering the running daemon adopts an instance without argument provenance.
        assert_eq!(e.run(&["service", "start", "-s", "a", "--", "--port", "8888"]).0, 8);
        assert_eq!(service_a(&e)["runtime_arg_count"], 0);
        e.ok(&["service", "stop", "-s", "a", "--wait"]);
        assert_eq!(records(&e, "stop").last().unwrap(), &json!([]));
    }
}

#[test]
fn failed_restart_keeps_replacement_arguments_for_automatic_retry() {
    let cfg = CONFIG.replacen("enabled: false", "enabled: true", 1).replacen(
        "recovery: {enabled: false}",
        "recovery: {enabled: true, interval: 300ms, max_attempts: 4}",
        1,
    );
    let e = setup(&cfg);
    ready(&e, 1);
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "old"]);
    ready(&e, 2);
    e.ok(&["recovery", "pause", "-s", "a"]);
    e.write("reject", "yes");
    let (code, out, err) = e.run(&["service", "restart", "-s", "a", "--wait", "--", "new"]);
    assert_eq!(code, 1, "{out} {err}");
    fs::remove_file(e.dir.path().join("reject")).unwrap();
    e.ok(&["recovery", "resume", "-s", "a"]);
    ready(&e, 4);
    assert_eq!(records(&e, "a")[2..], [json!(["fixed", "new"]), json!(["fixed", "new"])]);
}

#[test]
fn hang_restart_and_recovery_controls_keep_the_same_launch_arguments() {
    let cfg = CONFIG.replacen("enabled: false", "enabled: true", 1).replacen(
        "    recovery: {enabled: false}",
        r#"    checks:
      hang:
        exec: {command: [/usr/bin/python3, check.py], response: dw-script-v2}
        interval: 150ms
        timeout: 3s
        failure_threshold: 1
        success_threshold: 1
    recovery: {enabled: true, interval: 200ms, on_hang: restart}"#,
        1,
    );
    let e = setup(&cfg);
    e.write(
        "check.py",
        r#"import os, sys, json, pathlib
assert len(sys.argv) == 1
req = json.load(open(os.environ['DW_REQUEST_FILE']))
pid = req['expected_instance']['pid']
bad = pathlib.Path('bad-pid')
print(json.dumps(dict(ret_code=int(bad.exists() and bad.read_text()==str(pid)), message='test', pid=pid)))
"#,
    );
    ready(&e, 1);
    e.ok(&["service", "restart", "-s", "a", "--wait", "--", "--port", "9000"]);
    ready(&e, 2);
    e.ok(&["recovery", "pause", "-s", "a"]);
    e.ok(&["recovery", "reset", "-s", "a", "--drain", "--wait"]);
    e.ok(&["recovery", "resume", "-s", "a"]);
    let old = service_a(&e)["instance"]["pid"].clone();
    e.write("bad-pid", &old.to_string());
    ready(&e, 3);
    assert_ne!(service_a(&e)["instance"]["pid"], old);
    assert_eq!(records(&e, "a")[2], json!(["fixed", "--port", "9000"]));
    assert_eq!(service_a(&e)["recovery"]["used"], 1);
}

#[test]
fn daemon_argument_identity_and_saved_tail_survive_manager_crash() {
    let e = daemon_env(true);
    e.ok(&["service", "start", "-s", "a", "--wait", "--", "--port", "1234"]);
    let daemon_pid = service_a(&e)["instance"]["pid"].clone();
    let discovery: Value = serde_json::from_slice(&fs::read(e.root.join("run/discovery.json")).unwrap()).unwrap();
    let pid = discovery["pid"].as_i64().unwrap() as i32;
    let identity = serde_json::from_value(discovery["process_identity"].clone()).unwrap();
    assert!(dw::platform::signal_verified(pid, &identity, libc::SIGKILL).unwrap());
    e.wait(|| matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Absent));
    e.ok(&["start", "-f", "config.yaml"]);
    e.ok(&["service", "start", "-s", "a", "--wait", "--", "--port", "1234"]);
    assert_eq!(service_a(&e)["instance"]["pid"], daemon_pid);
    assert_eq!(records(&e, "start").len(), 1);
    e.ok(&["service", "restart", "-s", "a", "--wait"]);
    assert_eq!(records(&e, "restart"), vec![json!(["fixed-restart", "--port", "1234"])]);
    e.ok(&["service", "stop", "-s", "a", "--wait"]);
}
