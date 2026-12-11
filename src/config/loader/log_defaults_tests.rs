//! Public loader contracts for shared log sources and service-bound paths.

use super::{ConfigErrors, LoadOptions, load};
use crate::config::FrozenCandidate;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn load_layers(dir: &Path, layers: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let files = layers
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let path = dir.join(format!("layer-{index}.yaml"));
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
}

const BASE: &str = r#"
schema_version: 2
project_id: log-defaults
defaults:
  mode: daemon
  daemon:
    inspect: {command: [/bin/true], response: dw-script-v2}
    start: {command: [/bin/true], response: exit_code}
    stop: {command: [/bin/true], response: exit_code}
  logs:
    - {id: stderr, paths: ['/data/log/${DW_SERVICE_ID}/*stdoutput*.log'], exclude: ['/data/log/${DW_SERVICE_ID}/*debug*.log']}
    - {id: admin, path: '/data/next/${DW_SERVICE_ID}/script/${DW_SERVICE_ID}_admin.log'}
services:
  battlesvr: {display_name: display-only, env: {DW_SERVICE_ID: '[broken'}}
  zonesvr: {}
  custom:
    logs: [{id: custom, path: '/custom/${DW_SERVICE_ID}.log'}]
  silent:
    logs: []
"#;

#[test]
fn shared_logs_bind_per_service_and_explicit_lists_replace_or_clear() {
    let dir = tempfile::tempdir().unwrap();
    let candidate = load_layers(dir.path(), &[BASE]).unwrap();
    for sid in ["battlesvr", "zonesvr"] {
        let logs = &candidate.config.services[sid].logs;
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].id, "stderr");
        assert_eq!(logs[0].paths, [PathBuf::from(format!("/data/log/{sid}/*stdoutput*.log"))]);
        assert_eq!(logs[0].exclude, [PathBuf::from(format!("/data/log/{sid}/*debug*.log"))]);
        assert_eq!(logs[1].path.as_deref(), Some(Path::new(&format!("/data/next/{sid}/script/{sid}_admin.log"))));
    }
    let custom = &candidate.config.services["custom"].logs;
    assert_eq!(custom.len(), 1, "service logs replace the entire default list");
    assert_eq!(custom[0].id, "custom");
    assert_eq!(custom[0].path.as_deref(), Some(Path::new("/custom/custom.log")));
    assert!(candidate.config.services["silent"].logs.is_empty());
    candidate.verify().unwrap();
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(restored.config, candidate.config);
}

#[test]
fn later_default_list_applies_after_layers_without_overriding_service_lists() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = r#"
defaults:
  logs:
    - {id: merged, paths: ['${LOG_DIR}/${DW_SERVICE_ID}/*.log']}
services:
  battlesvr: {env: {LOG_DIR: run}}
  zonesvr: {env: {LOG_DIR: archive}}
"#;
    let candidate = load_layers(dir.path(), &[BASE, overlay]).unwrap();
    let services = &candidate.config.services;
    assert_eq!(services["battlesvr"].logs.len(), 1);
    assert_eq!(services["battlesvr"].logs[0].id, "merged");
    assert_eq!(services["battlesvr"].logs[0].paths, [dir.path().join("run/battlesvr/*.log")]);
    assert_eq!(services["zonesvr"].logs[0].paths, [dir.path().join("archive/zonesvr/*.log")]);
    assert_eq!(services["custom"].logs[0].path.as_deref(), Some(Path::new("/custom/custom.log")));
    assert!(services["silent"].logs.is_empty());
}

#[test]
fn log_context_preserves_escapes_identifiers_environment_values_and_literal_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let body = r#"
schema_version: 2
project_id: log-context
env: {LITERAL: '$${DW_SERVICE_ID}'}
services:
  worker-1:
    mode: foreground
    cwd: 'work[1]*?'
    env: {DW_SERVICE_ID: '[broken', LOG_DIR: run}
    foreground: {run: {command: [/bin/true]}}
    logs:
      - id: '${DW_SERVICE_ID}'
        path: '${DW_SERVICE_ID}/$${DW_SERVICE_ID}/${LITERAL}.log'
      - id: set
        paths: ['${LOG_DIR}/${DW_SERVICE_ID}/*.log']
        exclude: ['${LOG_DIR}/${DW_SERVICE_ID}/*-debug.log', '$${DW_SERVICE_ID}/*.gz']
"#;
    let candidate = load_layers(dir.path(), &[body]).unwrap();
    let logs = &candidate.config.services["worker-1"].logs;
    let cwd = dir.path().join("work[1]*?");
    assert_eq!(logs[0].id, "${DW_SERVICE_ID}", "log source IDs are not templates");
    assert_eq!(logs[0].path, Some(cwd.join("worker-1/${DW_SERVICE_ID}/${DW_SERVICE_ID}.log")));
    let escaped_cwd = glob::Pattern::escape(cwd.to_str().unwrap());
    assert_eq!(logs[1].paths, [Path::new(&escaped_cwd).join("run/worker-1/*.log")]);
    assert_eq!(logs[1].exclude[0], Path::new(&escaped_cwd).join("run/worker-1/*-debug.log"));
    assert_eq!(logs[1].exclude[1], Path::new(&escaped_cwd).join("${DW_SERVICE_ID}/*.gz"));
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    assert!(
        glob::Pattern::new(logs[1].paths[0].to_str().unwrap())
            .unwrap()
            .matches_path_with(&cwd.join("run/worker-1/main.log"), options)
    );
    assert!(
        glob::Pattern::new(logs[1].exclude[0].to_str().unwrap())
            .unwrap()
            .matches_path_with(&cwd.join("run/worker-1/main-debug.log"), options)
    );
}

#[test]
fn invalid_default_logs_are_reported_at_the_original_layer_even_if_overridden() {
    let dir = tempfile::tempdir().unwrap();
    let service = "schema_version: 2\nproject_id: invalid-logs\nservices:\n  worker: {mode: foreground, foreground: {run: {command: [/bin/true]}}, logs: []}\n";
    for (logs, field) in [
        ("{}", "defaults.logs"),
        ("[{id: main}]", "defaults.logs[0]"),
        ("[{path: a.log}]", "defaults.logs[0].id"),
        ("[{id: main, path: a.log, paths: ['*.log']}]", "defaults.logs[0]"),
        ("[{id: main, paths: []}]", "defaults.logs[0].paths"),
        ("[{id: main, paths: [false]}]", "defaults.logs[0].paths[0]"),
        ("[{id: main, paths: ['[broken']}]", "defaults.logs[0].paths[0]"),
        ("[{id: main, paths: ['*.log'], exclude: ['[broken']}]", "defaults.logs[0].exclude[0]"),
        ("[{id: main, path: a.log, exclude: []}]", "defaults.logs[0].exclude"),
        ("[{id: main, path: a.log, unexpected: true}]", "defaults.logs[0].unexpected"),
    ] {
        let base = format!("{service}defaults:\n  logs: {logs}\n");
        let errors = load_layers(dir.path(), &[&base, "defaults:\n  logs: []\n"]).unwrap_err().0;
        assert!(
            errors
                .iter()
                .any(|e| e.field == field && e.location.as_ref().is_some_and(|l| l.contains("layer-0.yaml:"))),
            "{field}: {errors:?}"
        );
    }
}

#[test]
fn missing_environment_is_required_only_for_effective_log_sources() {
    let dir = tempfile::tempdir().unwrap();
    let base = BASE.replace("/data/log/${DW_SERVICE_ID}/*stdoutput*.log", "${UNDEFINED}/${DW_SERVICE_ID}/*.log");
    let errors = load_layers(dir.path(), &[&base]).unwrap_err().0;
    assert!(
        errors
            .iter()
            .any(|e| e.code == "missing_env" && e.field == "services.battlesvr.logs[0].paths[0]"),
        "{errors:?}"
    );
    let overlay = "services:\n  battlesvr: {logs: []}\n  zonesvr: {logs: []}\n";
    let candidate = load_layers(dir.path(), &[&base, overlay]).unwrap();
    assert!(candidate.config.services["battlesvr"].logs.is_empty());
    assert!(candidate.config.services["zonesvr"].logs.is_empty());
    assert_eq!(candidate.config.services["custom"].logs.len(), 1);
}

#[test]
fn default_log_validation_defers_variables_until_service_environment_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let body = r#"
schema_version: 2
project_id: log-environment
env: {LOG_DIR: '[broken', FILE: ''}
defaults:
  mode: foreground
  logs:
    - {id: patterns, paths: ['${LOG_DIR}/${DW_SERVICE_ID}/*.log']}
    - {id: literal, path: '${FILE}'}
services:
  worker:
    env: {LOG_DIR: logs, FILE: worker.log}
    foreground: {run: {command: [/bin/true]}}
  disabled:
    foreground: {run: {command: [/bin/true]}}
    logs: []
"#;
    let candidate = load_layers(dir.path(), &[body]).unwrap();
    let logs = &candidate.config.services["worker"].logs;
    assert_eq!(logs[0].paths, [dir.path().join("logs/worker/*.log")]);
    assert_eq!(logs[1].path, Some(dir.path().join("worker.log")));
}
