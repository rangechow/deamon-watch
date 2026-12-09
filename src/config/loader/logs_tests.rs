use super::{ConfigErrors, LoadOptions, load};
use crate::config::model::LogSourceConfig;
use std::collections::BTreeMap;
use std::path::Path;

fn matching_options() -> glob::MatchOptions {
    glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}

fn configured(dir: &Path, declaration: &str, env: BTreeMap<String, String>) -> Result<LogSourceConfig, ConfigErrors> {
    let path = dir.join("logs.yaml");
    std::fs::write(
        &path,
        format!(
            "schema_version: 2\nproject_id: logs\nservices:\n  api:\n    mode: foreground\n    cwd: work\n    foreground:\n      run: {{command: [/bin/sleep, '3600']}}\n    logs:\n      - id: main\n        {declaration}\n"
        ),
    )
    .unwrap();
    let loaded = load(&LoadOptions {
        files: vec![path],
        base_env: env,
    })?;
    Ok(loaded.config.services["api"].logs[0].clone())
}

#[test]
fn literal_log_path_remains_literal_and_old_snapshot_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let log = configured(dir.path(), "path: 'run/db[1]*.log'", BTreeMap::new()).unwrap();
    assert_eq!(log.path, Some(dir.path().join("work/run/db[1]*.log")));
    assert!(log.paths.is_empty());
    assert!(log.exclude.is_empty());

    let snapshot = serde_json::json!({"id": "main", "path": "/var/log/db.log"});
    let old: LogSourceConfig = serde_json::from_value(snapshot.clone()).unwrap();
    assert_eq!(old.path.as_deref(), Some(Path::new("/var/log/db.log")));
    assert!(old.paths.is_empty());
    assert!(old.exclude.is_empty());
    assert_eq!(serde_json::to_value(&old).unwrap(), snapshot);
}

#[test]
fn log_patterns_resolve_environment_and_literal_service_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("project[1]*?");
    let work = dir.join("work");
    std::fs::create_dir_all(work.join("run")).unwrap();
    let file = work.join("run/db-2026-12-09.log");
    std::fs::write(&file, "old\n").unwrap();
    let log = configured(
        &dir,
        "paths: ['${LOG_DIR}/db-*.log', '/var/log/db.log.*']\n        exclude: ['**/*.gz', '${LOG_DIR}/*-debug.log']",
        [("LOG_DIR".into(), "run".into())].into(),
    )
    .unwrap();
    assert!(log.path.is_none());
    assert_eq!(log.paths[1], Path::new("/var/log/db.log.*"));
    let matches: Vec<_> = glob::glob_with(log.paths[0].to_str().unwrap(), matching_options())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(matches, vec![file]);
    assert!(
        glob::Pattern::new(log.exclude[0].to_str().unwrap())
            .unwrap()
            .matches_path_with(&work.join("run/db.log.1.gz"), matching_options())
    );
    assert!(
        glob::Pattern::new(log.exclude[1].to_str().unwrap())
            .unwrap()
            .matches_path_with(&work.join("run/db-debug.log"), matching_options())
    );
    let json = serde_json::to_value(&log).unwrap();
    assert!(json.get("path").is_none());
    assert_eq!(serde_json::from_value::<LogSourceConfig>(json).unwrap(), log);
}

#[test]
fn invalid_log_pattern_declarations_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    for declaration in [
        "path: run/db.log\n        paths: ['run/*.log']",
        "path: run/db.log\n        exclude: []",
        "paths: []",
        "paths: '*.log'",
        "paths: [12]",
        "paths: [null]",
        "paths: ['']",
        "paths: ['run/[broken.log']",
        "paths: ['run/**suffix.log']",
        "paths: ['run/*.log']\n        exclude: ['[broken']",
        "paths: ['run/*.log']\n        exclude: '*.gz'",
        "paths: ['run/*.log']\n        exclude: [false]",
        "path: ''",
        "type: file",
        "exclude: ['*.gz']",
        "paths: ['${MISSING}/db.log']",
        "paths: ['run/*.log']\n        unknown: true",
    ] {
        assert!(configured(dir.path(), declaration, BTreeMap::new()).is_err(), "accepted {declaration}");
    }
    assert!(configured(dir.path(), "paths: ['${EMPTY}']", [("EMPTY".into(), String::new())].into()).is_err());
    assert!(configured(dir.path(), "path: '${EMPTY}'", [("EMPTY".into(), String::new())].into()).is_err());
}

#[test]
fn pattern_errors_identify_the_config_field() {
    let dir = tempfile::tempdir().unwrap();
    let errors = configured(dir.path(), "paths: ['run/*.log', '[broken']", BTreeMap::new()).unwrap_err();
    assert!(
        errors
            .0
            .iter()
            .any(|error| error.field == "services.api.logs[0].paths[1]" && error.code == "invalid_value")
    );
}

#[test]
fn glob_parent_components_are_only_allowed_in_the_literal_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("work/logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("db.log"), "line\n").unwrap();
    for pattern in ["logs/*/../db.log".to_string(), logs.join("*/../db.log").to_str().unwrap().to_string()] {
        let errors = configured(dir.path(), &format!("paths: ['{pattern}']"), BTreeMap::new()).unwrap_err();
        assert!(
            errors
                .0
                .iter()
                .any(|error| error.code == "invalid_value" && error.message.contains("before the first glob"))
        );
    }
    let errors = configured(dir.path(), "paths: ['logs/*.log']\n        exclude: ['logs/**/../*.gz']", BTreeMap::new()).unwrap_err();
    assert!(errors.0.iter().any(|error| error.field == "services.api.logs[0].exclude[0]"));
    let log = configured(
        dir.path(),
        "paths: ['../work/logs/*.log']\n        exclude: ['../work/logs/*.gz']",
        BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(log.paths, vec![logs.join("*.log")]);
    assert_eq!(log.exclude, vec![logs.join("*.gz")]);
    let pattern = logs.join("../logs/*.log");
    let absolute = configured(dir.path(), &format!("paths: ['{}']", pattern.display()), BTreeMap::new()).unwrap();
    assert_eq!(absolute.paths, log.paths);
}

#[test]
fn log_patterns_may_use_environment_from_an_override_layer() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.yaml");
    std::fs::write(
        &base,
        "schema_version: 2\nproject_id: logs\nservices:\n  api:\n    mode: foreground\n    foreground: {run: {command: [/bin/sleep, '3600']}}\n    logs: [{id: main, paths: ['${LOG_DIR}/*.log']}]\n",
    )
    .unwrap();
    let overlay = dir.path().join("overlay.yaml");
    std::fs::write(&overlay, "services:\n  api:\n    env: {LOG_DIR: run}\n").unwrap();
    let loaded = load(&LoadOptions {
        files: vec![base, overlay],
        base_env: BTreeMap::new(),
    })
    .unwrap();
    assert_eq!(loaded.config.services["api"].logs[0].paths[0], dir.path().join("run/*.log"));
}
