use super::{ConfigErrors, LoadOptions, load};
use crate::config::{FrozenCandidate, SCHEMA_VERSION};
use std::collections::BTreeMap;

const MINIMAL: &str =
    "schema_version: 2\nproject_id: commands\nservices:\n  worker:\n    mode: foreground\n    foreground:\n      run: {command: [/bin/true]}\n";

fn load_layers(layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let dir = tempfile::tempdir().unwrap();
    let files = layers
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let path = dir.path().join(format!("layer-{i}.yaml"));
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

const ALL_COMMANDS: &str = r#"
schema_version: 2
project_id: commands
services:
  worker:
    mode: foreground
    foreground:
      run:
        command: [/bin/true]
        before: [{command: [/bin/true]}]
        after_success: [{command: [/bin/true]}]
        after_failure: [{command: [/bin/true]}]
        cleanup: [{command: [/bin/true]}]
      stop: {command: [/bin/true]}
    checks:
      hang:
        exec: {command: [/bin/true], response: dw-script-v2}
  db:
    mode: daemon
    daemon:
      inspect: {command: [/bin/true], response: dw-script-v2}
      start: {command: [/bin/true], response: dw-script-v2}
      stop: {command: [/bin/true], response: exit_code}
      force_stop: {command: [/bin/true], response: exit_code}
      restart: {command: [/bin/true], response: exit_code}
      reload: {command: [/bin/true], response: exit_code}
tools:
  cli: {command: [/bin/true]}
actions:
  maintain:
    targets: [worker]
    steps:
      - command: [/bin/true]
        before: [{command: [/bin/true]}]
    cleanup: [{command: [/bin/true]}]
"#;

#[test]
fn command_is_accepted_at_every_command_entry_point() {
    let candidate = load_layers(&[ALL_COMMANDS]).unwrap();
    assert_eq!(candidate.config.schema_version, SCHEMA_VERSION);
    assert_eq!(candidate.config.tools["cli"].argv, ["/bin/true"]);
    assert_eq!(candidate.config.actions["maintain"].steps[0].argv, ["/bin/true"]);
}

#[test]
fn removed_argv_reports_precise_paths_without_missing_command_errors() {
    let old = ALL_COMMANDS.replace("command:", "argv:");
    let errors = load_layers(&[&old]).unwrap_err().0;
    let mut expected = vec![
        "services.worker.foreground.run.argv",
        "services.worker.foreground.run.before[0].argv",
        "services.worker.foreground.run.after_success[0].argv",
        "services.worker.foreground.run.after_failure[0].argv",
        "services.worker.foreground.run.cleanup[0].argv",
        "services.worker.foreground.stop.argv",
        "services.worker.checks.hang.exec.argv",
        "services.db.daemon.inspect.argv",
        "services.db.daemon.start.argv",
        "services.db.daemon.stop.argv",
        "services.db.daemon.force_stop.argv",
        "services.db.daemon.restart.argv",
        "services.db.daemon.reload.argv",
        "tools.cli.argv",
        "actions.maintain.steps[0].argv",
        "actions.maintain.steps[0].before[0].argv",
        "actions.maintain.cleanup[0].argv",
    ];
    let mut actual: Vec<_> = errors.iter().map(|e| e.field.as_str()).collect();
    expected.sort_unstable();
    actual.sort_unstable();
    assert_eq!(actual, expected);
    for error in errors {
        assert_eq!(error.code, "unknown_field");
        assert!(error.message.contains("rename it to 'command'"));
        assert!(error.location.unwrap().contains("layer-0.yaml:"));
    }
}

#[test]
fn argv_is_rejected_even_when_command_is_also_present() {
    for body in [
        MINIMAL.replace("command: [/bin/true]", "command: [/bin/true], argv: [/bin/false]"),
        format!("{MINIMAL}tools:\n  cli: {{command: [/bin/true], argv: [/bin/false]}}\n"),
    ] {
        let errors = load_layers(&[&body]).unwrap_err().0;
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].code, "unknown_field");
        assert!(errors[0].field.ends_with(".argv"));
    }
}

#[test]
fn old_arguments_in_replaced_step_lists_are_rejected_in_the_original_layer() {
    let base = format!("{MINIMAL}actions:\n  maintain:\n    targets: [worker]\n    steps: [{{argv: [/bin/false]}}]\n");
    let override_layer = "actions:\n  maintain:\n    steps: [{command: [/bin/true]}]\n";
    let errors = load_layers(&[&base, override_layer]).unwrap_err().0;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].field, "actions.maintain.steps[0].argv");
    assert!(errors[0].location.as_ref().unwrap().contains("layer-0.yaml:"));

    let override_layer = "services:\n  worker:\n    foreground:\n      run: {argv: [/bin/false]}\n";
    let errors = load_layers(&[MINIMAL, override_layer]).unwrap_err().0;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].field, "services.worker.foreground.run.argv");
    assert!(errors[0].location.as_ref().unwrap().contains("layer-1.yaml:"));
}

#[test]
fn schema_one_has_an_actionable_migration_error() {
    let old = MINIMAL.replace("schema_version: 2", "schema_version: 1");
    let errors = load_layers(&[&old]).unwrap_err().0;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].code, "unsupported_schema");
    assert_eq!(errors[0].field, "schema_version");
    assert!(errors[0].message.contains("schema_version: 2"));
    assert!(errors[0].message.contains("'argv' to 'command'"));
}

#[test]
fn command_requires_a_nonempty_array_in_commands_and_tools() {
    for (value, code) in [("[]", "invalid_value"), ("/bin/true", "invalid_type")] {
        for (body, field) in [
            (MINIMAL.replace("[/bin/true]", value), "services.worker.foreground.run.command"),
            (format!("{MINIMAL}tools:\n  cli: {{command: {value}}}\n"), "tools.cli.command"),
        ] {
            let errors = load_layers(&[&body]).unwrap_err().0;
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].code, code);
            assert_eq!(errors[0].field, field);
        }
    }
}

#[test]
fn executable_must_not_be_empty_but_empty_arguments_are_preserved() {
    for executable in ["''", "'${EMPTY}'"] {
        for (body, field) in [
            (
                format!("{}env: {{EMPTY: ''}}\n", MINIMAL.replace("[/bin/true]", &format!("[{executable}, argument]"))),
                "services.worker.foreground.run.command[0]",
            ),
            (
                format!("{MINIMAL}env: {{EMPTY: ''}}\ntools:\n  cli: {{command: [{executable}, argument]}}\n"),
                "tools.cli.command[0]",
            ),
        ] {
            let errors = load_layers(&[&body]).unwrap_err().0;
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].code, "invalid_value");
            assert_eq!(errors[0].field, field);
        }
    }
    let yaml = MINIMAL.replace("[/bin/true]", "[/bin/true, '']");
    let yaml = format!("{yaml}tools:\n  cli: {{command: [/bin/true, '']}}\n");
    let candidate = load_layers(&[&yaml]).unwrap();
    assert_eq!(candidate.config.services["worker"].foreground.as_ref().unwrap().run.argv[1], "");
    assert_eq!(candidate.config.tools["cli"].argv[1], "");
}

#[test]
fn explicit_shell_arguments_keep_multiline_and_literal_interpolation_semantics() {
    let yaml = r#"
schema_version: 2
project_id: commands
env: {EXPANDED: 'a b'}
services:
  worker:
    mode: foreground
    foreground:
      run:
        command:
          - /bin/sh
          - -c
          - |
            printf '%s\n' "${RUNTIME_ONLY}"
            exit 7
          - '${EXPANDED}'
          - 42
        literal_args: [2]
"#;
    let candidate = load_layers(&[yaml]).unwrap();
    let command = &candidate.config.services["worker"].foreground.as_ref().unwrap().run;
    assert_eq!(command.argv, ["/bin/sh", "-c", "printf '%s\\n' \"${RUNTIME_ONLY}\"\nexit 7\n", "a b", "42"]);
}

#[test]
fn argv_remains_a_valid_identifier_parameter_and_argument_value() {
    let yaml = r#"
schema_version: 2
project_id: commands
services:
  argv:
    mode: foreground
    foreground:
      run: {command: [/bin/echo, argv], env: {argv: literal}}
tools:
  argv: {command: [/bin/echo, argv]}
actions:
  argv:
    targets: [argv]
    params: {argv: {type: string}}
    steps: [{command: [/bin/echo, argv]}]
"#;
    let candidate = load_layers(&[yaml]).unwrap();
    assert!(candidate.config.services.contains_key("argv"));
    assert!(candidate.config.actions["argv"].params.contains_key("argv"));
    assert_eq!(candidate.config.tools["argv"].argv[1], "argv");
}
