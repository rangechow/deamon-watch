//! Configuration layering and CLI contracts for custom service verbs.
mod common;

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_dw");
const BASE: &str = r#"schema_version: 2
project_id: sequence-cli
services:
  svc:
    enabled: false
    mode: foreground
    foreground:
      run: {command: [/bin/sleep, '120']}
    recovery: {enabled: false}
actions:
  prep:
    targets_from: runtime
    steps: [{command: [/bin/sh, -c, 'true']}]
"#;
const SEQUENCE: &str = "sequences:\n  ready:\n    stages:\n      - task: prep\n";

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
            // A correct explicit root must override this deliberately different inherited one.
            .env("DW_ROOT", self.work.path().join("wrong-root"))
            .current_dir(self.work.path())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.cli(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn validate(&self, files: &[&std::path::Path], expected_code: i32) -> Value {
        let mut args = vec!["config", "validate", "--format", "json"];
        for path in files {
            args.extend(["-f", path.to_str().unwrap()]);
        }
        let out = self.cli(&args);
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn sequence_references_are_checked_after_configuration_layers_are_merged() {
    let files = Files::new();
    let base = files.write("base.yaml", BASE);
    let over = files.write("override.yaml", SEQUENCE);
    assert_eq!(files.validate(&[&base, &over], 0)["outcome"], "valid");

    files.write("override.yaml", &SEQUENCE.replace("task: prep", "task: absent"));
    let report = files.validate(&[&base, &over], 2);
    assert!(
        report["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| { error["code"] == "unknown_reference" && error["field"] == "sequences.ready.stages[0].task" }),
        "{report}"
    );
}

#[test]
fn sequence_rejects_required_action_parameters_using_the_merged_declaration() {
    let files = Files::new();
    let base = files.write("base.yaml", &format!("{BASE}    params:\n      name: {{type: string, required: true}}\n"));
    let over = files.write("override.yaml", SEQUENCE);
    let report = files.validate(&[&base, &over], 2);
    assert!(
        report["errors"].as_array().unwrap().iter().any(|error| {
            error["code"] == "unsupported_capability"
                && error["field"] == "sequences.ready.stages[0].task"
                && error["message"].as_str().unwrap().contains("name")
        }),
        "{report}"
    );

    files.write(
        "override.yaml",
        &format!("{SEQUENCE}actions:\n  prep:\n    params:\n      name: {{required: false}}\n"),
    );
    assert_eq!(files.validate(&[&base, &over], 0)["outcome"], "valid");
}

#[test]
fn every_builtin_service_command_is_reserved_for_sequences() {
    let files = Files::new();
    for name in ["start", "stop", "restart", "reload", "include", "exclude", "list", "plan", "deps", "help"] {
        let config = files.write("reserved.yaml", &format!("{BASE}{}", SEQUENCE.replace("ready:", &format!("{name}:"))));
        let report = files.validate(&[&config], 2);
        assert!(
            report["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| { error["field"] == format!("sequences.{name}") && error["message"].as_str().unwrap().contains("built-in service verb") }),
            "{name}: {report}"
        );
    }
}

#[test]
fn custom_verb_help_and_parse_errors_use_the_builtin_output_contract() {
    let files = Files::new();
    let root = files.root.path().to_str().unwrap();
    for args in [
        vec!["service", "start", "--help"],
        vec!["service", "ready", "--help"],
        vec!["service", "ready", "--root", root, "--help"],
        vec!["--root", root, "service", "ready", "--help"],
        vec!["service", "--root", root, "ready", "--help"],
    ] {
        let out = files.ok(&args);
        assert!(String::from_utf8_lossy(&out.stdout).contains("Usage:"));
        assert!(out.stderr.is_empty(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    for args in [
        vec!["service", "ready", "-s", "svc", "--not-an-option"],
        vec!["service", "ready", "-s", "svc", "--param", "missing-equals"],
    ] {
        let out = files.cli(&args);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}

struct Running<'a>(&'a Files);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let root = self.0.root.path().to_str().unwrap();
        let _ = self.0.cli(&["--root", root, "manager", "shutdown", "--wait", "--wait-timeout", "20s"]);
        let until = Instant::now() + Duration::from_secs(5);
        while self.0.root.path().join("run/discovery.json").exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[test]
fn custom_verbs_honor_root_positions_and_share_task_parameter_values() {
    let _serial = common::serial();
    let files = Files::new();
    let root = files.root.path().to_str().unwrap();
    let config = files.write(
        "config.yaml",
        &format!(
            r#"{BASE}  report:
    targets_from: runtime
    params:
      name: {{type: string, required: true}}
    steps:
      - command: [/bin/sh, -c, 'printf "%s" "$DW_PARAM_NAME" > received']
  static_report:
    targets: [svc]
    params:
      name: {{type: string, required: true}}
    steps:
      - command: [/bin/sh, -c, 'printf "%s" "$DW_PARAM_NAME" > received']
{SEQUENCE}"#
        ),
    );
    files.ok(&["--root", root, "deployment", "init"]);
    files.ok(&["--root", root, "start", "-f", config.to_str().unwrap()]);
    let _running = Running(&files);

    for args in [
        vec!["--root", root, "service", "ready", "-s", "svc", "--wait", "--format", "json"],
        vec!["service", "--root", root, "ready", "-s", "svc", "--wait", "--format", "json"],
        vec!["service", "ready", "-s", "svc", "--root", root, "--wait", "--format", "json"],
    ] {
        let out = files.ok(&args);
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        let op: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(op["items"][0]["action"], "sequence:ready", "{op}");
    }

    let params = files.write("params.json", r#"{"name":"from-file"}"#);
    for entry in [vec!["task", "run", "report"], vec!["service", "report"]] {
        let mut args = vec!["--root", root];
        args.extend(entry);
        args.extend([
            "-s",
            "svc",
            "--param",
            "name=from-flag",
            "--params-file",
            params.to_str().unwrap(),
            "--wait",
            "--format",
            "json",
        ]);
        let out = files.ok(&args);
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(files.work.path().join("received")).unwrap(), "from-file");
    }
    for entry in [vec!["task", "run", "static_report"], vec!["service", "static_report"]] {
        let mut args = vec!["--root", root];
        args.extend(entry);
        args.extend(["--param", "name=static-target", "--wait", "--format", "json"]);
        let out = files.ok(&args);
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(files.work.path().join("received")).unwrap(), "static-target");
    }
    let out = files.cli(&["--root", root, "service", "ready", "-s", "svc", "--param", "name=unused"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not accept parameters"));
}
