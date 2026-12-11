use super::{ConfigErrors, LoadOptions, load};
use crate::config::{CheckKind, FrozenCandidate, Inspector, Mode, OnHang, ResponseKind};
use std::collections::BTreeMap;

fn load_layers(layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let dir = tempfile::tempdir().unwrap();
    let files = layers
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let path = dir.path().join(format!("layer-{i}.yaml"));
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

const DEFAULTS: &str = r#"
schema_version: 2
project_id: defaults
defaults:
  mode: daemon
  confirmation: {interval: 250ms, timeout: 30s}
  stop_timeout: 7s
  recovery: {max_attempts: 10, on_hang: restart}
  daemon:
    inspect: {command: [/bin/true, inspect], response: dw-script-v2, timeout: 10s}
    start:
      command: [/bin/true, start]
      response: exit_code
      timeout: 150s
      env: {COMMON: inherited, OVERRIDE: original}
      before: [{command: [/bin/true, before], timeout: 60s}]
    stop: {command: [/bin/true, stop], response: exit_code, timeout: 45s}
    force_stop: {command: [/bin/true, force_stop], response: exit_code, timeout: 30s}
    restart: {command: [/bin/true, restart], response: exit_code, timeout: 195s}
    reload: {command: [/bin/true, reload], response: exit_code, timeout: 15s}
    confirmation: {timeout: 20s}
    watch_interval: 800ms
  checks:
    hang:
      exec: {command: [/bin/true, check], response: dw-script-v2}
      interval: 20s
      timeout: 25s
      failure_threshold: 3
      success_threshold: 1
      startup_grace: 1s
services:
  inherited: {}
  custom:
    daemon:
      start:
        command: [/bin/true, custom-start]
        timeout: 260s
        env: {OVERRIDE: custom}
        before: []
      restart: {timeout: 305s}
      confirmation: {interval: 500ms}
    checks:
      hang: {failure_threshold: 5, startup_grace: 0s}
    recovery: {enabled: false}
  unchecked:
    checks:
      hang: {enabled: false}
  front:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
    checks:
      hang: {enabled: false}
"#;

#[test]
fn defaults_inherit_and_service_fields_override_recursively() {
    let candidate = load_layers(&[DEFAULTS]).unwrap();
    candidate.verify().unwrap();
    let inherited = &candidate.config.services["inherited"];
    assert_eq!(inherited.mode, Mode::Daemon);
    let daemon = inherited.daemon.as_ref().unwrap();
    assert_eq!(daemon.start.as_ref().unwrap().timeout.unwrap().0, 150_000);
    assert_eq!(daemon.start.as_ref().unwrap().before[0].timeout.unwrap().0, 60_000);
    assert_eq!(daemon.stop.as_ref().unwrap().timeout.unwrap().0, 45_000);
    assert_eq!(daemon.force_stop.as_ref().unwrap().timeout.unwrap().0, 30_000);
    assert_eq!(daemon.reload.as_ref().unwrap().timeout.unwrap().0, 15_000);
    assert_eq!(
        (daemon.confirm_interval.0, daemon.confirm_timeout.0, daemon.watch_interval.0),
        (250, 20_000, 800)
    );
    let custom = &candidate.config.services["custom"];
    let daemon = custom.daemon.as_ref().unwrap();
    let start = daemon.start.as_ref().unwrap();
    assert_eq!(start.argv, ["/bin/true", "custom-start"]);
    assert_eq!(start.response, ResponseKind::ExitCode);
    assert_eq!(start.timeout.unwrap().0, 260_000);
    assert!(start.before.is_empty());
    assert_eq!(start.env["COMMON"], "inherited");
    assert_eq!(start.env["OVERRIDE"], "custom");
    assert_eq!(daemon.restart.as_ref().unwrap().timeout.unwrap().0, 305_000);
    assert_eq!((daemon.confirm_interval.0, daemon.confirm_timeout.0), (500, 20_000));
    let check = custom.hang_check.as_ref().unwrap();
    assert_eq!(
        (
            check.interval.0,
            check.timeout.0,
            check.failure_threshold,
            check.success_threshold,
            check.startup_grace.0
        ),
        (20_000, 25_000, 5, 1, 0)
    );
    assert!(!custom.recovery.enabled);
    assert_eq!(custom.recovery.max_attempts, 10);
    let unchecked = &candidate.config.services["unchecked"];
    assert!(unchecked.hang_check.is_none());
    assert_eq!(unchecked.recovery.on_hang, OnHang::Restart, "policy is inert while the check is disabled");
    let front = &candidate.config.services["front"];
    assert_eq!(front.mode, Mode::Foreground);
    assert!(front.daemon.is_none());
    assert_eq!(front.foreground.as_ref().unwrap().stop_timeout.0, 7000);
}

#[test]
fn file_layers_merge_before_defaults_and_service_environment_resolution() {
    let base = r#"
schema_version: 2
project_id: layered
defaults:
  mode: daemon
  daemon:
    inspect: {timeout: 10s}
    start: {response: exit_code, timeout: 150s}
    stop: {response: exit_code}
  checks:
    hang: {interval: 20s, timeout: 25s}
services:
  worker:
    cwd: services/worker
    daemon:
      inspect: {command: [./admin, inspect], response: dw-script-v2}
      start: {command: [./admin, '${NAME}'], timeout: 60s}
      stop: {command: [./admin, stop]}
    checks:
      hang:
        exec: {command: [./check, '${NAME}'], response: dw-script-v2}
"#;
    let over = r#"
defaults:
  daemon:
    start:
      timeout: 200s
      before: [{command: [./prepare, '${NAME}']}]
  checks:
    hang: {failure_threshold: 7}
services:
  worker:
    env: {NAME: worker}
"#;
    let c = load_layers(&[base, over]).unwrap();
    let service = &c.config.services["worker"];
    let daemon = service.daemon.as_ref().unwrap();
    let Inspector::Script { command: inspect } = &daemon.inspect else {
        panic!("script inspector")
    };
    assert_eq!(inspect.timeout.unwrap().0, 10_000);
    let start = daemon.start.as_ref().unwrap();
    assert_eq!(start.timeout.unwrap().0, 60_000, "service wins over later-file defaults");
    assert_eq!(start.argv[1], "worker");
    assert_eq!(start.before[0].argv[1], "worker");
    assert!(start.before[0].argv[0].ends_with("/services/worker/prepare"));
    let check = service.hang_check.as_ref().unwrap();
    assert_eq!(check.failure_threshold, 7);
    let CheckKind::Exec { command } = &check.kind else { panic!("exec check") };
    assert_eq!(command.argv[1], "worker");
    let response_default = base
        .replace("inspect: {timeout: 10s}", "inspect: {timeout: 10s, response: dw-script-v2}")
        .replace("command: [./admin, inspect], response: dw-script-v2", "command: [./admin, inspect]");
    assert!(load_layers(&[&response_default, over]).is_ok(), "inspect response can be supplied by defaults");
}

#[test]
fn legacy_defaults_keep_their_field_mappings_and_priority() {
    let body = r#"
schema_version: 2
project_id: legacy-defaults
defaults:
  recovery: {max_attempts: 8, interval: 7s}
  confirmation: {interval: 300ms, timeout: 30s}
  stop_timeout: 9s
services:
  daemon:
    mode: daemon
    daemon:
      inspect: {command: [/bin/true], response: dw-script-v2}
      start: {command: [/bin/true], response: exit_code}
      stop: {command: [/bin/true], response: exit_code}
      confirmation: {timeout: 40s}
    recovery: {enabled: false}
  front:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
"#;
    let c = load_layers(&[body]).unwrap();
    let daemon = &c.config.services["daemon"];
    assert!(!daemon.recovery.enabled);
    assert_eq!((daemon.recovery.max_attempts, daemon.recovery.interval.0), (8, 7000));
    let d = daemon.daemon.as_ref().unwrap();
    assert_eq!((d.confirm_interval.0, d.confirm_timeout.0), (300, 40_000));
    assert_eq!(c.config.services["front"].foreground.as_ref().unwrap().stop_timeout.0, 9000);
}

#[test]
fn disabled_hang_can_be_reenabled_and_empty_mapping_does_not_disable() {
    let disabled = DEFAULTS.replace("      interval: 20s", "      enabled: false\n      interval: 20s");
    let over = "services:\n  inherited:\n    checks: {hang: {enabled: true}}\n  custom:\n    checks: {}\n";
    let c = load_layers(&[&disabled, over]).unwrap();
    assert!(c.config.services["inherited"].hang_check.is_some());
    assert!(c.config.services["custom"].hang_check.is_none());
    let c = load_layers(&[DEFAULTS, "services:\n  inherited: {checks: {}}\n"]).unwrap();
    assert!(c.config.services["inherited"].hang_check.is_some());
}

#[test]
fn invalid_defaults_cannot_be_hidden_by_service_or_later_file_overrides() {
    for (from, to, field) in [
        ("mode: daemon", "mode: invalid", "defaults.mode"),
        ("watch_interval: 800ms", "watch_interval: 0s", "defaults.daemon.watch_interval"),
        ("timeout: 150s", "timeout: null", "defaults.daemon.start.timeout"),
        ("command: [/bin/true, start]", "command: []", "defaults.daemon.start.command"),
        ("command: [/bin/true, start]", "command: ['', start]", "defaults.daemon.start.command[0]"),
        ("failure_threshold: 3", "failure_threshold: 0", "defaults.checks.hang.failure_threshold"),
        (
            "hang:\n      exec:",
            "hang:\n      enabled: invalid\n      exec:",
            "defaults.checks.hang.enabled",
        ),
        ("watch_interval: 800ms", "unexpected: true", "defaults.daemon.unexpected"),
        ("command: [/bin/true, check]", "argv: [/bin/true, check]", "defaults.checks.hang.exec.argv"),
    ] {
        let bad = DEFAULTS.replacen(from, to, 1);
        assert_ne!(bad, DEFAULTS);
        let errs = load_layers(&[&bad, DEFAULTS]).unwrap_err().0;
        assert!(
            errs.iter()
                .any(|e| e.field == field && e.location.as_ref().is_some_and(|l| l.contains("layer-0.yaml:"))),
            "{field}: {errs:?}"
        );
    }
}

#[test]
fn required_fields_are_checked_after_defaults_and_service_merge() {
    for (body, field) in [
        (
            DEFAULTS.replace("response: exit_code", "success_exit_codes: [0]"),
            "services.inherited.daemon.start.response",
        ),
        (DEFAULTS.replace("command: [/bin/true, stop], ", ""), "services.inherited.daemon.stop.command"),
        (
            DEFAULTS.replace("      exec: {command: [/bin/true, check], response: dw-script-v2}\n", ""),
            "services.inherited.checks.hang.exec",
        ),
    ] {
        let errs = load_layers(&[&body]).unwrap_err().0;
        assert!(errs.iter().any(|e| e.code == "missing_field" && e.field == field), "{field}: {errs:?}");
    }
    let minimal = "schema_version: 2\nproject_id: disabled\nservices:\n  worker:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n    checks: {hang: {enabled: false}}\n";
    assert!(load_layers(&[minimal]).unwrap().config.services["worker"].hang_check.is_none());
    let partial_check = format!("{minimal}defaults:\n  checks:\n    hang:\n      exec: {{response: dw-script-v2, env: {{UNUSED: '${{UNDEFINED}}'}}}}\n");
    assert!(
        load_layers(&[&partial_check]).is_ok(),
        "disabled checks need neither a complete command nor its environment"
    );
    let enabled = minimal.replace("enabled: false", "enabled: true");
    assert!(
        load_layers(&[&enabled])
            .unwrap_err()
            .0
            .iter()
            .any(|e| e.field == "services.worker.checks.hang.exec")
    );
    let missing = minimal.replace("    checks: {hang: {enabled: false}}", "    recovery: {on_hang: restart}");
    assert!(
        load_layers(&[&missing])
            .unwrap_err()
            .0
            .iter()
            .any(|e| e.field == "services.worker.recovery.on_hang")
    );
}

#[test]
fn disabled_and_unused_templates_still_reject_invalid_fields() {
    let unused = "schema_version: 2\nproject_id: unused\nservices:\n  worker: {mode: foreground, foreground: {run: {command: [/bin/true]}}}\n";
    for (extra, field) in [
        ("defaults: {daemon: {start: {timeout: 0s}}}", "defaults.daemon.start.timeout"),
        (
            "defaults: {checks: {hang: {enabled: false, failure_threshold: 0}}}",
            "defaults.checks.hang.failure_threshold",
        ),
        ("defaults: {confirmation: {timeout: 0s}}", "defaults.confirmation.timeout"),
        (
            "defaults: {checks: {hang: {exec: {command: [/bin/true], before: []}}}}",
            "defaults.checks.hang.exec.before",
        ),
    ] {
        let errs = load_layers(&[&format!("{unused}{extra}\n")]).unwrap_err().0;
        assert!(errs.iter().any(|e| e.field == field), "{errs:?}");
    }
    let null = DEFAULTS.replace("hang: {enabled: false}", "hang: null");
    assert!(
        load_layers(&[&null])
            .unwrap_err()
            .0
            .iter()
            .any(|e| e.field == "services.unchecked.checks.hang" && e.code == "invalid_type")
    );
}
