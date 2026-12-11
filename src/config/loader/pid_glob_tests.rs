//! PID-file patterns inherit ordinary service context and preserve literal compatibility.

use super::{ConfigErrors, LoadOptions, load};
use crate::config::{FrozenCandidate, Inspector, redacted};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn load_layers(dir: &Path, layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let files = layers
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let file = dir.join(format!("layer-{index}.yaml"));
            std::fs::write(&file, body).unwrap();
            file
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

const DEFAULTS: &str = r#"
schema_version: 2
project_id: pid-patterns
defaults:
  mode: daemon
  daemon:
    pid_file: {path: 'run/*.pid', expect_exe: worker, missing_means_absent: true}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
services:
  inherited: {cwd: services/one}
  literal:
    daemon:
      pid_file: {path: worker.pid}
  custom:
    daemon:
      pid_file: {path: 'run/worker-?.pid', missing_means_absent: false}
"#;

fn glob_path(inspector: &Inspector) -> &Path {
    match inspector {
        Inspector::PidGlob { path, .. } => path,
        other => panic!("expected glob locator, got {other:?}"),
    }
}

#[test]
fn defaults_and_service_overrides_choose_glob_or_literal_locators() {
    let dir = tempfile::tempdir().unwrap();
    let candidate = load_layers(dir.path(), &[DEFAULTS]).unwrap();
    let Inspector::PidGlob {
        path,
        expect_exe,
        missing_means_absent,
    } = &candidate.config.services["inherited"].daemon.as_ref().unwrap().inspect
    else {
        panic!("glob expected");
    };
    assert_eq!(path, &dir.path().join("services/one/run/*.pid"));
    assert_eq!(expect_exe.as_deref(), Some("worker"));
    assert!(*missing_means_absent);
    assert_eq!(
        candidate.config.services["literal"].daemon.as_ref().unwrap().inspect,
        Inspector::PidFile {
            path: dir.path().join("worker.pid"),
            expect_exe: Some("worker".into()),
            missing_means_absent: true,
        }
    );
    assert_eq!(
        candidate.config.services["custom"].daemon.as_ref().unwrap().inspect,
        Inspector::PidGlob {
            path: dir.path().join("run/worker-?.pid"),
            expect_exe: Some("worker".into()),
            missing_means_absent: false,
        }
    );
    let overlay = "defaults:\n  daemon:\n    pid_file: {path: 'new/[ab]*.pid', expect_exe: new-worker}\n";
    let candidate = load_layers(dir.path(), &[DEFAULTS, overlay]).unwrap();
    assert_eq!(
        glob_path(&candidate.config.services["inherited"].daemon.as_ref().unwrap().inspect),
        dir.path().join("services/one/new/[ab]*.pid")
    );
    assert!(matches!(
        candidate.config.services["literal"].daemon.as_ref().unwrap().inspect,
        Inspector::PidFile { .. }
    ));
}

#[test]
fn environment_expansion_precedes_glob_detection_and_literal_cwd_is_escaped() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: pid-environment
defaults:
  mode: daemon
  daemon:
    pid_file: {path: '${PID_PATH}'}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
services:
  wildcard:
    cwd: 'work[1]*?'
    env: {PID_PATH: 'run/worker-*.pid'}
  literal:
    cwd: 'work[1]*?'
    env: {PID_PATH: worker.pid}
  context:
    env: {DW_SERVICE_ID: from-environment}
    daemon:
      pid_file: {path: '${DW_SERVICE_ID}/*.pid'}
  escaped:
    daemon:
      pid_file: {path: '$${DW_SERVICE_ID}/*.pid'}
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    let cwd = dir.path().join("work[1]*?");
    let escaped_cwd = glob::Pattern::escape(cwd.to_str().unwrap());
    let path = glob_path(&candidate.config.services["wildcard"].daemon.as_ref().unwrap().inspect);
    assert_eq!(path, Path::new(&escaped_cwd).join("run/worker-*.pid"));
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    assert!(
        glob::Pattern::new(path.to_str().unwrap())
            .unwrap()
            .matches_path_with(&cwd.join("run/worker-123.pid"), options)
    );
    assert!(
        !glob::Pattern::new(path.to_str().unwrap())
            .unwrap()
            .matches_path_with(&dir.path().join("work1xx/run/worker-123.pid"), options)
    );
    assert!(matches!(
        &candidate.config.services["literal"].daemon.as_ref().unwrap().inspect,
        Inspector::PidFile { path, .. } if path == &cwd.join("worker.pid")
    ));
    assert_eq!(
        glob_path(&candidate.config.services["context"].daemon.as_ref().unwrap().inspect),
        dir.path().join("context/*.pid")
    );
    assert_eq!(
        glob_path(&candidate.config.services["escaped"].daemon.as_ref().unwrap().inspect),
        dir.path().join("${DW_SERVICE_ID}/*.pid")
    );
}

#[test]
fn only_literal_prefix_parent_components_are_normalized() {
    let dir = tempfile::tempdir().unwrap();
    let config = DEFAULTS.replace("run/*.pid", "../one/run/*.pid");
    let candidate = load_layers(dir.path(), &[&config]).unwrap();
    assert_eq!(
        glob_path(&candidate.config.services["inherited"].daemon.as_ref().unwrap().inspect),
        dir.path().join("services/one/run/*.pid")
    );
    let absolute = DEFAULTS.replace("run/*.pid", "/var/local/../run/*.pid");
    let candidate = load_layers(dir.path(), &[&absolute]).unwrap();
    assert_eq!(
        glob_path(&candidate.config.services["inherited"].daemon.as_ref().unwrap().inspect),
        Path::new("/var/run/*.pid")
    );
    for pattern in [
        "run/*/../worker.pid",
        "run/?/../worker.pid",
        "run/[ab]/../worker.pid",
        "/var/run/**/../worker.pid",
    ] {
        let config = DEFAULTS.replace("run/*.pid", pattern);
        let errors = load_layers(dir.path(), &[&config]).unwrap_err();
        assert!(
            errors
                .0
                .iter()
                .any(|error| error.field == "defaults.daemon.pid_file.path" && error.message.contains("before the first glob")),
            "{errors}"
        );
    }
}

#[test]
fn invalid_literal_globs_and_empty_paths_cannot_be_hidden_by_overrides() {
    let dir = tempfile::tempdir().unwrap();
    for path in ["", "[broken", "run/*/../worker.pid", "${BASE}/[broken", "${BASE}/run/*/../worker.pid"] {
        for parent in ["defaults:\n  daemon:\n    pid_file:", "services:\n  inherited:\n    daemon:\n      pid_file:"] {
            let indent = if parent.starts_with("defaults") { "      " } else { "        " };
            let invalid = format!("{parent}\n{indent}path: '{path}'\n");
            let errors = load_layers(dir.path(), &[&invalid, DEFAULTS]).unwrap_err();
            assert!(
                errors.0.iter().any(|error| {
                    error.code == "invalid_value"
                        && error.field.ends_with("daemon.pid_file.path")
                        && error.location.as_ref().is_some_and(|location| location.contains("layer-0.yaml:"))
                }),
                "{path:?}: {errors}"
            );
        }
    }
}

#[test]
fn templates_and_layered_environment_are_validated_in_the_effective_service() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: pid-template-env
env: {PID_PATH: '[broken'}
defaults:
  mode: daemon
  daemon:
    pid_file: {path: '${PID_PATH}'}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
services:
  overridden:
    env: {PID_PATH: 'run/*.pid'}
  independent:
    daemon:
      pid_file: {path: worker.pid}
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    assert_eq!(
        glob_path(&candidate.config.services["overridden"].daemon.as_ref().unwrap().inspect),
        dir.path().join("run/*.pid")
    );
    let base = config.replace("env: {PID_PATH: 'run/*.pid'}", "env: {PID_PATH: '[broken'}");
    let overlay = "services:\n  overridden:\n    env: {PID_PATH: 'later/*.pid'}\n";
    let candidate = load_layers(dir.path(), &[&base, overlay]).unwrap();
    assert_eq!(
        glob_path(&candidate.config.services["overridden"].daemon.as_ref().unwrap().inspect),
        dir.path().join("later/*.pid")
    );
    let errors = load_layers(dir.path(), &[&base]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.code == "invalid_value" && error.field == "services.overridden.daemon.pid_file.path"),
        "{errors}"
    );
}

#[test]
fn effective_empty_or_missing_environment_paths_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let empty = DEFAULTS
        .replace("project_id: pid-patterns", "project_id: pid-patterns\nenv: {PID_PATH: ''}")
        .replace("run/*.pid", "${PID_PATH}");
    let errors = load_layers(dir.path(), &[&empty]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.code == "invalid_value" && error.field == "services.inherited.daemon.pid_file.path"),
        "{errors}"
    );
    let missing = DEFAULTS.replace("run/*.pid", "${MISSING_PID_DIR}/*.pid");
    let errors = load_layers(dir.path(), &[&missing]).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.code == "missing_env" && error.field == "services.inherited.daemon.pid_file.path"),
        "{errors}"
    );
}

#[test]
fn public_view_and_frozen_candidate_keep_the_resolved_glob() {
    let dir = tempfile::tempdir().unwrap();
    let candidate = load_layers(dir.path(), &[DEFAULTS]).unwrap();
    let view = redacted(&candidate.config);
    let inspector = &view["services"]["inherited"]["daemon"]["inspect"];
    assert_eq!(inspector["type"], "pid_glob");
    assert_eq!(inspector["path"], dir.path().join("services/one/run/*.pid").to_str().unwrap());
    assert_eq!(view["services"]["literal"]["daemon"]["inspect"]["type"], "pid_file");
    candidate.verify().unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(restored.config, candidate.config);
}

#[test]
fn legacy_literal_inspector_and_candidate_bytes_do_not_change() {
    let wire = serde_json::json!({"type":"pid_file", "path":"/run/worker.pid", "expect_exe":"worker", "missing_means_absent":true});
    let inspector: Inspector = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        inspector,
        Inspector::PidFile {
            path: PathBuf::from("/run/worker.pid"),
            expect_exe: Some("worker".into()),
            missing_means_absent: true
        }
    );
    assert_eq!(serde_json::to_value(inspector).unwrap(), wire);
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../../../tests/fixtures/command-schema-v1.json")).unwrap();
    let candidate: FrozenCandidate = serde_json::from_value(fixture["candidate"].clone()).unwrap();
    candidate.verify().unwrap();
    assert_eq!(serde_json::to_value(candidate).unwrap(), fixture["candidate"]);
}

#[test]
fn pid_paths_bind_service_ids_after_defaults_and_layers_merge() {
    let dir = tempfile::tempdir().unwrap();
    let base = r#"
schema_version: 2
project_id: pid-service-context
env: {DW_SERVICE_ID: project-value, PID_DIR: project-pids}
defaults:
  mode: daemon
  daemon:
    pid_file: {path: '${PID_DIR}/${DW_SERVICE_ID}.pid', missing_means_absent: true}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
services:
  scenesvr:
    display_name: display-only
    cwd: 'work[blue]'
    env: {DW_SERVICE_ID: service-value, PID_DIR: run}
  zonesvr: {}
  teamsvr: {}
"#;
    let overlay = r#"
defaults:
  daemon:
    pid_file: {path: '${PID_DIR}/${DW_SERVICE_ID}/${DW_SERVICE_ID}-*.pid'}
services:
  zonesvr:
    daemon:
      pid_file: {path: '${PID_DIR}/${DW_SERVICE_ID}.pid'}
"#;
    let candidate = load_layers(dir.path(), &[base, overlay]).unwrap();
    let view = redacted(&candidate.config);
    let cwd = glob::Pattern::escape(dir.path().join("work[blue]").to_str().unwrap());
    let scenesvr = &view["services"]["scenesvr"]["daemon"]["inspect"];
    assert_eq!(scenesvr["type"], "pid_glob");
    assert_eq!(scenesvr["path"], format!("{cwd}/run/scenesvr/scenesvr-*.pid"));
    assert_eq!(
        view["services"]["teamsvr"]["daemon"]["inspect"]["path"],
        dir.path().join("project-pids/teamsvr/teamsvr-*.pid").to_str().unwrap()
    );
    let zonesvr = &view["services"]["zonesvr"]["daemon"]["inspect"];
    assert_eq!(zonesvr["type"], "pid_file");
    assert_eq!(zonesvr["path"], dir.path().join("project-pids/zonesvr.pid").to_str().unwrap());
    assert_eq!(zonesvr["missing_means_absent"], true);
    candidate.verify().unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(restored.config, candidate.config);
}

#[test]
fn pid_service_context_needs_no_environment_and_preserves_single_pass_escaping() {
    let dir = tempfile::tempdir().unwrap();
    let config = r#"
schema_version: 2
project_id: pid-service-escaping
env: {INDIRECT: '$${DW_SERVICE_ID}'}
defaults:
  mode: daemon
  daemon:
    pid_file: {path: 'run/${DW_SERVICE_ID}.pid'}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
services:
  worker-1: {}
  escaped:
    daemon:
      pid_file: {path: 'run/$${DW_SERVICE_ID}.pid'}
  indirect:
    daemon:
      pid_file: {path: 'run/${INDIRECT}/${DW_SERVICE_ID}-*.pid'}
  unbraced:
    daemon:
      pid_file: {path: 'run/$DW_SERVICE_ID.pid'}
"#;
    let candidate = load_layers(dir.path(), &[config]).unwrap();
    let view = redacted(&candidate.config);
    for (sid, relative, kind) in [
        ("worker-1", "run/worker-1.pid", "pid_file"),
        ("escaped", "run/${DW_SERVICE_ID}.pid", "pid_file"),
        ("indirect", "run/${DW_SERVICE_ID}/indirect-*.pid", "pid_glob"),
        ("unbraced", "run/$DW_SERVICE_ID.pid", "pid_file"),
    ] {
        let inspector = &view["services"][sid]["daemon"]["inspect"];
        assert_eq!(inspector["type"], kind);
        assert_eq!(inspector["path"], dir.path().join(relative).to_str().unwrap());
    }
}

#[test]
fn pid_context_keeps_other_missing_variables_and_pattern_errors_visible() {
    let dir = tempfile::tempdir().unwrap();
    let missing = DEFAULTS.replace("run/*.pid", "${MISSING_PID_DIR}/${DW_SERVICE_ID}-*.pid");
    let errors = load_layers(dir.path(), &[&missing]).unwrap_err();
    assert!(
        errors.0.iter().any(|error| {
            error.field == "services.inherited.daemon.pid_file.path" && error.code == "missing_env" && error.message.contains("MISSING_PID_DIR")
        }),
        "{errors}"
    );
    let invalid = "defaults:\n  daemon:\n    pid_file: {path: '${DW_SERVICE_ID}/[broken'}\n";
    let errors = load_layers(dir.path(), &[invalid, DEFAULTS]).unwrap_err();
    assert!(
        errors.0.iter().any(|error| {
            error.field == "defaults.daemon.pid_file.path"
                && error.code == "invalid_value"
                && error.location.as_ref().is_some_and(|location| location.contains("layer-0.yaml:"))
        }),
        "{errors}"
    );
}
