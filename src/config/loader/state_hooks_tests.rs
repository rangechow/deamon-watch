//! State notifications retain strict loading, service context and frozen compatibility.

use super::{ConfigErrors, LoadOptions, load};
use crate::config::{FrozenCandidate, ResponseKind, redacted};
use std::collections::BTreeMap;

fn load_layers(layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let dir = tempfile::tempdir().unwrap();
    let files = layers
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let file = dir.path().join(format!("layer-{i}.yaml"));
            std::fs::write(&file, body).unwrap();
            file
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

const BASE: &str = r#"
schema_version: 2
project_id: hooks
defaults:
  mode: foreground
  hooks:
    on_down:
      command: [bash, '/scripts/${DW_SERVICE_ID}/hook.sh', down]
      repeat_interval: 30s
      env: {TOKEN: private, OVERRIDE: default}
    on_up: {command: [bash, hook.sh, up]}
    on_hang: {command: [bash, hook.sh, hang]}
    on_recovery_exhausted:
      command: [bash, hook.sh, exhausted]
      timeout: 35s
      repeat_interval: 300s
services:
  a:
    cwd: work/a
    env: {SERVICE_ENV: a}
    foreground: {run: {command: [/bin/sleep, '3600']}}
  b:
    foreground: {run: {command: [/bin/sleep, '3600']}}
    hooks:
      on_down:
        command: [notify, '${DW_SERVICE_ID}', down]
        timeout: 5s
        env: {OVERRIDE: service}
"#;

#[test]
fn hooks_inherit_commands_and_service_context_with_explicit_overrides() {
    let candidate = load_layers(&[BASE]).unwrap();
    let a = &candidate.config.services["a"].hooks;
    let down = a.on_down.as_ref().unwrap();
    assert_eq!(down.command.argv, ["bash", "/scripts/a/hook.sh", "down"]);
    assert!(down.command.cwd.ends_with("work/a"));
    assert_eq!(down.command.env["TOKEN"], "private");
    assert_eq!(down.command.env["SERVICE_ENV"], "a");
    assert_eq!(down.command.timeout.unwrap().0, 30_000);
    assert_eq!(down.repeat_interval.unwrap().0, 30_000);
    assert_eq!(down.command.response, ResponseKind::ExitCode);
    assert_eq!(a.on_up.as_ref().unwrap().command.timeout.unwrap().0, 10_000);
    assert!(a.on_up.as_ref().unwrap().repeat_interval.is_none());
    assert_eq!(a.on_hang.as_ref().unwrap().command.timeout.unwrap().0, 30_000);
    let exhausted = a.on_recovery_exhausted.as_ref().unwrap();
    assert_eq!(exhausted.command.timeout.unwrap().0, 35_000);
    assert_eq!(exhausted.repeat_interval.unwrap().0, 300_000);

    let b = &candidate.config.services["b"].hooks;
    let down = b.on_down.as_ref().unwrap();
    assert_eq!(down.command.argv, ["notify", "b", "down"]);
    assert_eq!(down.command.timeout.unwrap().0, 5000);
    assert_eq!(down.repeat_interval.unwrap().0, 30_000);
    assert_eq!(down.command.env["OVERRIDE"], "service");
    assert_eq!(down.command.env["TOKEN"], "private");
    assert!(b.on_up.is_some());
}

#[test]
fn layers_merge_hook_fields_before_service_binding_and_preserve_escaping() {
    let over = r#"
defaults:
  hooks:
    on_down: {timeout: 7s}
services:
  a:
    hooks:
      on_up:
        command: [notify, '${DW_SERVICE_ID}', '$${DW_SERVICE_ID}', '${DW_SERVICE_ID}', '$DW_SERVICE_ID']
        literal_args: [3]
      on_down: {repeat_interval: 90s}
"#;
    let candidate = load_layers(&[BASE, over]).unwrap();
    let a = &candidate.config.services["a"].hooks;
    assert_eq!(a.on_down.as_ref().unwrap().command.timeout.unwrap().0, 7000);
    assert_eq!(a.on_down.as_ref().unwrap().repeat_interval.unwrap().0, 90_000);
    assert_eq!(
        a.on_up.as_ref().unwrap().command.argv,
        ["notify", "a", "${DW_SERVICE_ID}", "${DW_SERVICE_ID}", "$DW_SERVICE_ID"]
    );
    assert_eq!(candidate.config.services["b"].hooks.on_down.as_ref().unwrap().command.timeout.unwrap().0, 5000);
}

#[test]
fn public_hooks_are_flat_commands_and_redact_command_environment() {
    let candidate = load_layers(&[BASE]).unwrap();
    let view = redacted(&candidate.config);
    let down = &view["services"]["a"]["hooks"]["on_down"];
    assert_eq!(down["command"], serde_json::json!(["bash", "/scripts/a/hook.sh", "down"]));
    assert!(down.get("argv").is_none());
    assert_eq!(down["env"]["TOKEN"], "***");
    assert_eq!(down["timeout"], 30_000);
    assert_eq!(down["repeat_interval"], 30_000);

    candidate.verify().unwrap();
    let encoded = serde_json::to_vec(&candidate).unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(restored.config, candidate.config);
    restored.verify().unwrap();
}

#[test]
fn no_hooks_preserves_legacy_frozen_bytes_and_digest() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../../../tests/fixtures/command-schema-v1.json")).unwrap();
    let candidate: FrozenCandidate = serde_json::from_value(fixture["candidate"].clone()).unwrap();
    assert!(candidate.config.services.values().all(|service| service.hooks.is_empty()));
    candidate.verify().unwrap();
    assert_eq!(serde_json::to_value(candidate).unwrap(), fixture["candidate"]);
}

#[test]
fn invalid_hooks_are_rejected_before_overrides_can_hide_them() {
    for (declaration, suffix) in [
        ("on_down: {command: []}", "on_down.command"),
        ("on_down: {command: notify}", "on_down.command"),
        ("on_down: {command: [notify], timeout: 0s}", "on_down.timeout"),
        ("on_down: {command: [notify], repeat_interval: 0s}", "on_down.repeat_interval"),
        ("on_down: {command: [notify], repeat_interval: 1}", "on_down.repeat_interval"),
        ("on_up: {command: [notify], repeat_interval: 1s}", "on_up.repeat_interval"),
        ("on_hang: {command: [notify], repeat_interval: 1s}", "on_hang.repeat_interval"),
        ("on_down: {command: [notify], response: dw-script-v2}", "on_down.response"),
        ("on_down: {command: [notify], before: []}", "on_down.before"),
        ("on_down: {command: [notify], after_success: []}", "on_down.after_success"),
        ("on_down: {command: [notify], after_failure: []}", "on_down.after_failure"),
        ("on_down: {command: [notify], cleanup: []}", "on_down.cleanup"),
        ("on_down: {command: [notify], typo: true}", "on_down.typo"),
        ("prepare: []", "prepare"),
    ] {
        for prefix in ["defaults:\n  hooks:", "services:\n  a:\n    hooks:"] {
            let indent = if prefix.starts_with("defaults") { "    " } else { "      " };
            let invalid = format!("{prefix}\n{indent}{declaration}\n");
            let errors = load_layers(&[&invalid, BASE]).unwrap_err();
            assert!(errors.0.iter().any(|error| error.field.ends_with(suffix)), "{declaration}: {errors}");
            assert!(
                errors
                    .0
                    .iter()
                    .any(|error| error.location.as_ref().is_some_and(|location| location.contains("layer-0.yaml"))),
                "{declaration}: {errors}"
            );
        }
    }
}

#[test]
fn hook_declarations_require_commands_in_the_effective_service() {
    let config = r#"
schema_version: 2
project_id: hooks
defaults:
  hooks:
    on_down: {timeout: 30s}
services:
  a:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '3600']}}
"#;
    let errors = load_layers(&[config]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.code == "missing_field" && error.field == "services.a.hooks.on_down.command"),
        "{errors}"
    );
}
