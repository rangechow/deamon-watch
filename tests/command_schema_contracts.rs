//! Schema 2 command names are a configuration contract, independent of stored argv.
mod common;

use dw::config::{LoadOptions, load};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");
const ALL_COMMANDS: &str = r#"schema_version: 2
project_id: command-schema
services:
  argv:
    mode: foreground
    enabled: false
    env: {argv: secret}
    foreground:
      run:
        command: [/bin/true, foreground-run]
        before: [{command: [/bin/true, before]}]
        after_success: [{command: [/bin/true, after-success]}]
        after_failure: [{command: [/bin/true, after-failure]}]
        cleanup: [{command: [/bin/true, command-cleanup]}]
      stop: {command: [/bin/true, foreground-stop]}
    checks:
      hang:
        exec: {command: [/bin/true, check], response: dw-script-v2}
  daemon:
    mode: daemon
    enabled: false
    daemon:
      inspect: {command: [/bin/true, inspect], response: dw-script-v2}
      start: {command: [/bin/true, start], response: exit_code}
      stop: {command: [/bin/true, stop], response: exit_code}
      force_stop: {command: [/bin/true, force-stop], response: exit_code}
      restart: {command: [/bin/true, restart], response: exit_code}
      reload: {command: [/bin/true, reload], response: exit_code}
actions:
  argv:
    targets: [argv]
    params: {argv: {type: string}}
    steps: [{command: [/bin/true, action-step]}]
    cleanup: [{command: [/bin/true, action-cleanup]}]
tools:
  argv: {command: [/bin/true, tool]}
"#;

struct Files {
    work: tempfile::TempDir,
    root: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        Self {
            work: tempfile::tempdir().unwrap(),
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.work.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .env("DW_ROOT", self.root.path())
            .current_dir(self.work.path())
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str], code: i32) -> Value {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        let out = self.cli(&args);
        assert_eq!(
            out.status.code(),
            Some(code),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn every_command_position_accepts_command_and_reports_removed_argv() {
    let f = Files::new();
    let config = f.write("config.yaml", ALL_COMMANDS);
    assert_eq!(f.json(&["config", "validate", "-f", config.to_str().unwrap()], 0)["outcome"], "valid");

    for (marker, field) in [
        ("foreground-run", "services.argv.foreground.run"),
        ("foreground-stop", "services.argv.foreground.stop"),
        ("before", "services.argv.foreground.run.before[0]"),
        ("after-success", "services.argv.foreground.run.after_success[0]"),
        ("after-failure", "services.argv.foreground.run.after_failure[0]"),
        ("command-cleanup", "services.argv.foreground.run.cleanup[0]"),
        ("check", "services.argv.checks.hang.exec"),
        ("inspect", "services.daemon.daemon.inspect"),
        ("start", "services.daemon.daemon.start"),
        ("stop", "services.daemon.daemon.stop"),
        ("force-stop", "services.daemon.daemon.force_stop"),
        ("restart", "services.daemon.daemon.restart"),
        ("reload", "services.daemon.daemon.reload"),
        ("action-step", "actions.argv.steps[0]"),
        ("action-cleanup", "actions.argv.cleanup[0]"),
        ("tool", "tools.argv"),
    ] {
        let old = ALL_COMMANDS.replace(&format!("command: [/bin/true, {marker}]"), &format!("argv: [/bin/true, {marker}]"));
        f.write("config.yaml", &old);
        let report = f.json(&["config", "validate", "-f", config.to_str().unwrap()], 2);
        let errors = report["errors"].as_array().unwrap();
        assert!(
            errors
                .iter()
                .any(|error| error["field"] == format!("{field}.argv") && error["message"].as_str().unwrap().contains("command")),
            "{report}"
        );
        assert!(
            !errors
                .iter()
                .any(|error| error["field"] == format!("{field}.command") && error["code"] == "missing_field"),
            "migration must not produce redundant missing-command errors: {report}"
        );
    }
}

#[test]
fn old_schema_and_argv_cannot_be_hidden_by_a_valid_override() {
    let f = Files::new();
    let base = f.write("base.yaml", &ALL_COMMANDS.replace("schema_version: 2", "schema_version: 1"));
    let over = f.write("over.yaml", "schema_version: 2\n");
    let report = f.json(&["config", "validate", "-f", base.to_str().unwrap(), "-f", over.to_str().unwrap()], 2);
    assert!(
        report["errors"].as_array().unwrap().iter().any(|error| error["field"] == "schema_version"),
        "{report}"
    );

    f.write(
        "base.yaml",
        &ALL_COMMANDS.replace("command: [/bin/true, action-step]", "argv: [/bin/true, action-step]"),
    );
    f.write("over.yaml", "actions:\n  argv:\n    steps: [{command: [/bin/true, replacement]}]\n");
    let report = f.json(&["config", "validate", "-f", base.to_str().unwrap(), "-f", over.to_str().unwrap()], 2);
    assert!(
        report["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error["field"] == "actions.argv.steps[0].argv" && error["location"].as_str().unwrap().contains("base.yaml")),
        "{report}"
    );

    f.write("base.yaml", ALL_COMMANDS);
    f.write("over.yaml", "tools:\n  argv:\n    command: [/bin/true]\n    argv: [/bin/false]\n");
    let out = f.cli(&["config", "validate", "-f", base.to_str().unwrap(), "-f", over.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("tools.argv.argv") && stderr.contains("command") && stderr.contains("over.yaml"),
        "{stderr}"
    );
}

#[test]
fn defaults_cli_expands_templates_and_keeps_validation_streams_and_exit_codes() {
    let f = Files::new();
    let body = r#"schema_version: 2
project_id: defaults-cli
defaults:
  mode: daemon
  daemon:
    inspect: {command: [/bin/true], response: dw-script-v2}
    start: {command: [/bin/true], response: exit_code, timeout: 150s}
    stop: {command: [/bin/true], response: exit_code}
    watch_interval: 800ms
  checks:
    hang:
      exec: {command: [/bin/true], response: dw-script-v2}
      interval: 20s
  recovery: {on_hang: restart}
services:
  a: {}
  b:
    daemon: {start: {timeout: 60s}}
    checks: {hang: {enabled: false}}
"#;
    f.write("defaults.yaml", body);
    let out = f.cli(&["config", "validate", "-f", "defaults.yaml"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());
    assert!(String::from_utf8_lossy(&out.stdout).contains("valid: project defaults-cli (2 services)"));
    let effective = f.json(&["config", "show-effective", "-f", "defaults.yaml"], 0);
    let services = &effective["config"]["services"];
    assert_eq!(services["a"]["mode"], "daemon");
    assert_eq!(services["a"]["daemon"]["start"]["timeout"], 150_000);
    assert_eq!(services["b"]["daemon"]["start"]["timeout"], 60_000);
    assert_eq!(services["a"]["daemon"]["start"]["command"][0], "/bin/true");
    assert!(services["a"]["hang_check"].is_object());
    assert!(services["b"]["hang_check"].is_null());
    f.write("defaults.yaml", &body.replace("watch_interval: 800ms", "watch_interval: 0s"));
    let out = f.cli(&["config", "validate", "-f", "defaults.yaml"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("defaults.daemon.watch_interval"));
    let report = f.json(&["config", "validate", "-f", "defaults.yaml"], 2);
    assert_eq!(report["errors"][0]["field"], "defaults.daemon.watch_interval");
}

fn assert_public_command(value: &Value, marker: &str) {
    assert_eq!(value["command"][1], marker, "{value}");
    assert!(value.get("argv").is_none(), "command object exposes old key: {value}");
}

#[test]
fn service_context_cli_and_subprocess_use_the_resolved_argument() {
    let f = Files::new();
    let install_root = f.work.path().canonicalize().unwrap();
    std::fs::create_dir(f.work.path().join("env")).unwrap();
    for sid in ["zonesvr", "teamsvr"] {
        std::fs::create_dir_all(f.work.path().join(format!("{sid}/script"))).unwrap();
        f.write(&format!("env/{sid}.env"), "SERVICE_FROM_FILE=${DW_SERVICE_ID}\n");
    }
    let body = r#"schema_version: 2
project_id: placeholder-cli
env: {INSTALL_ROOT: INSTALL_ROOT_VALUE, DW_SERVICE_ID: spoofed}
defaults:
  mode: daemon
  daemon:
    inspect: {command: [/bin/true], response: dw-script-v2}
    start:
      command: [/bin/sh, -c, 'printf "%s|%s|%s|%s\n" "$1" "$PWD" "$CONTEXT" "$SERVICE_FROM_FILE"; printf stderr >&2; exit 7', script, '/data/${DW_SERVICE_ID}/script/admin.sh']
      literal_args: [2]
      response: exit_code
      cwd: '${INSTALL_ROOT}/${DW_SERVICE_ID}/script'
      env: {CONTEXT: '${DW_SERVICE_ID}'}
    stop: {command: [/bin/true], response: exit_code}
services:
  zonesvr: {env_files: ['env/${DW_SERVICE_ID}.env']}
  teamsvr: {env_files: ['env/${DW_SERVICE_ID}.env']}
"#;
    let body = body.replace("INSTALL_ROOT_VALUE", &serde_json::to_string(&install_root).unwrap());
    let path = f.write("template.yaml", &body);
    let report = f.json(&["config", "validate", "-f", path.to_str().unwrap()], 0);
    assert_eq!(report["outcome"], "valid");
    let effective = f.json(&["config", "show-effective", "-f", path.to_str().unwrap()], 0);
    let candidate = load(&LoadOptions {
        files: vec![path],
        base_env: BTreeMap::new(),
    })
    .unwrap();
    for sid in ["zonesvr", "teamsvr"] {
        let command = &effective["config"]["services"][sid]["daemon"]["start"];
        let argv = command["command"].as_array().unwrap();
        let args: Vec<_> = argv.iter().map(|v| v.as_str().unwrap()).collect();
        let cwd = install_root.join(format!("{sid}/script"));
        assert_eq!(command["cwd"], cwd.to_str().unwrap());
        assert_eq!(command["env"]["CONTEXT"], "***");
        let private = candidate.config.services[sid].daemon.as_ref().unwrap().start.as_ref().unwrap();
        assert_eq!(private.cwd, cwd);
        let out = Command::new(args[0]).args(&args[1..]).envs(&private.env).current_dir(&cwd).output().unwrap();
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("/data/{sid}/script/admin.sh|{}|{sid}|{sid}\n", cwd.display())
        );
        assert_eq!(out.stderr, b"stderr");
    }
}

#[test]
fn service_log_defaults_cli_resolves_paths_and_reports_template_errors() {
    let f = Files::new();
    let body = r#"schema_version: 2
project_id: log-defaults
defaults:
  mode: foreground
  logs:
    - {id: stderr, paths: ['/data/log/${DW_SERVICE_ID}/*stdoutput*.log'], exclude: ['/data/log/${DW_SERVICE_ID}/*debug*.log']}
    - {id: admin, path: '/data/${DW_SERVICE_ID}/script/${DW_SERVICE_ID}_admin.log'}
services:
  battlesvr:
    foreground: {run: {command: [/bin/true]}}
  teamsvr:
    foreground: {run: {command: [/bin/true]}}
  silent:
    foreground: {run: {command: [/bin/true]}}
    logs: []
"#;
    let path = f.write("logs.yaml", body);
    assert_eq!(f.json(&["config", "validate", "-f", path.to_str().unwrap()], 0)["outcome"], "valid");
    let effective = f.json(&["config", "show-effective", "-f", path.to_str().unwrap()], 0);
    for sid in ["battlesvr", "teamsvr"] {
        let logs = &effective["config"]["services"][sid]["logs"];
        assert_eq!(logs[0]["paths"][0], format!("/data/log/{sid}/*stdoutput*.log"));
        assert_eq!(logs[0]["exclude"][0], format!("/data/log/{sid}/*debug*.log"));
        assert_eq!(logs[1]["path"], format!("/data/{sid}/script/{sid}_admin.log"));
    }
    assert_eq!(effective["config"]["services"]["silent"]["logs"], serde_json::json!([]));
    f.write("logs.yaml", &body.replace("paths: ['/data/log/${DW_SERVICE_ID}/*stdoutput*.log']", "paths: []"));
    let report = f.json(&["config", "validate", "-f", path.to_str().unwrap()], 2);
    assert_eq!(report["errors"][0]["field"], "defaults.logs[0].paths");
}

#[test]
fn builtin_all_startup_rejects_empty_projects_before_starting_a_manager() {
    let f = Files::new();
    let path = f.write("empty.yaml", "schema_version: 2\nproject_id: empty\nservices: {}\n");
    let out = f.cli(&["start", "-f", path.to_str().unwrap(), "--services", "@all"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("selection '@all' is empty"));
    let help = f.cli(&["service", "start", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).contains("@all"));
}

#[test]
fn effective_config_renames_only_command_fields_and_preserves_named_argv_objects() {
    let f = Files::new();
    let config = f.write("config.yaml", ALL_COMMANDS);
    let report = f.json(&["config", "show-effective", "-f", config.to_str().unwrap()], 0);
    let cfg = &report["config"];
    assert_eq!(cfg["schema_version"], 2);
    let run = &cfg["services"]["argv"]["foreground"]["run"];
    assert_public_command(run, "foreground-run");
    for (key, marker) in [
        ("before", "before"),
        ("after_success", "after-success"),
        ("after_failure", "after-failure"),
        ("cleanup", "command-cleanup"),
    ] {
        assert_public_command(&run[key][0], marker);
    }
    assert_public_command(&cfg["services"]["argv"]["foreground"]["stop"], "foreground-stop");
    assert_public_command(&cfg["services"]["argv"]["hang_check"]["kind"]["command"], "check");
    let daemon = &cfg["services"]["daemon"]["daemon"];
    assert_public_command(&daemon["inspect"]["command"], "inspect");
    for (key, marker) in [
        ("start", "start"),
        ("stop", "stop"),
        ("force_stop", "force-stop"),
        ("restart", "restart"),
        ("reload", "reload"),
    ] {
        assert_public_command(&daemon[key], marker);
    }
    assert_public_command(&cfg["actions"]["argv"]["steps"][0], "action-step");
    assert_public_command(&cfg["actions"]["argv"]["cleanup"][0], "action-cleanup");
    assert_public_command(&cfg["tools"]["argv"], "tool");
    assert_eq!(run["env"]["argv"], "***");
    assert!(cfg["actions"]["argv"]["params"].get("argv").is_some());
}

#[tokio::test]
async fn multiline_shell_preserves_argument_boundaries_exit_code_and_output_streams() {
    let f = Files::new();
    let config = f.write(
        "shell.yaml",
        r#"schema_version: 2
project_id: shell-command
env: {MESSAGE: 'loaded value'}
services:
  shell:
    mode: foreground
    foreground:
      run:
        command:
          - /bin/sh
          - -c
          - |
            printf '%s\n' "$1" "$2" "${MESSAGE}"
            printf 'shell-stderr\n' >&2
            exit 7
          - command-test
          - 'one argument with spaces'
          - 'literal; $(not-executed) *'
        literal_args: [2]
        success_exit_codes: [7]
"#,
    );
    let candidate = load(&LoadOptions {
        files: vec![config],
        base_env: BTreeMap::new(),
    })
    .unwrap();
    let command = &candidate.config.services["shell"].foreground.as_ref().unwrap().run;
    assert!(command.argv[2].contains("${MESSAGE}"));
    let _ = dw::exec::GATE_EXE.set(PathBuf::from(BIN));
    let lines = Arc::new(Mutex::new(vec![]));
    let captured = lines.clone();
    let result = dw::exec::run_readonly(
        command,
        &BTreeMap::new(),
        Duration::from_secs(5),
        Box::new(move |line, stderr| captured.lock().unwrap().push((line.to_owned(), stderr))),
    )
    .await;
    assert_eq!(result.exit_code, Some(7), "{result:?}");
    assert!(result.success(&command.success_exit_codes), "{result:?}");
    assert!(result.cleaned, "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "one argument with spaces\nliteral; $(not-executed) *\nloaded value\n"
    );
    assert_eq!(*lines.lock().unwrap(), vec![("shell-stderr".into(), true)]);
}

#[test]
fn live_config_api_uses_the_same_command_projection() {
    let _serial = common::serial();
    let f = Files::new();
    let config = f.write(
        "live.yaml",
        r#"schema_version: 2
project_id: live-command-schema
services:
  argv:
    mode: foreground
    enabled: false
    foreground: {run: {command: [/bin/true, live]}}
actions:
  argv:
    targets: [argv]
    params: {argv: {type: string}}
    steps: [{command: [/bin/true, action]}]
tools:
  argv: {command: [/bin/true, tool]}
"#,
    );
    assert!(f.cli(&["deployment", "init"]).status.success());
    let started = f.cli(&["start", "-f", config.to_str().unwrap()]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    struct ManagerGuard<'a>(&'a Files);
    impl Drop for ManagerGuard<'_> {
        fn drop(&mut self) {
            let _ = self.0.cli(&["manager", "shutdown", "--wait", "--wait-timeout", "10s"]);
            let until = Instant::now() + Duration::from_secs(10);
            let lock = self.0.root.path().join("manager.lock");
            while dw::platform::lock_held(&lock).unwrap_or(false) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let _manager = ManagerGuard(&f);
    // Omitting -f makes this CLI fetch /v1/config from the running manager.
    let report = f.json(&["config", "show-effective"], 0);
    let cfg = &report["config"];
    assert_public_command(&cfg["services"]["argv"]["foreground"]["run"], "live");
    assert_public_command(&cfg["actions"]["argv"]["steps"][0], "action");
    assert_public_command(&cfg["tools"]["argv"], "tool");
    assert!(cfg["actions"]["argv"]["params"].get("argv").is_some());
}
