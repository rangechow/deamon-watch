//! Contracts for service configuration browser declarations.

use super::{ConfigErrors, LoadOptions, load};
use crate::config::{FrozenCandidate, redacted};
use std::path::Path;

fn layers(dir: &Path, documents: &[&str]) -> Result<FrozenCandidate, ConfigErrors> {
    let files = documents
        .iter()
        .enumerate()
        .map(|(n, yaml)| {
            let path = dir.join(format!("layer-{n}.yaml"));
            std::fs::write(&path, yaml).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: Default::default(),
    })
}

const BASE: &str = r#"
schema_version: 2
project_id: config-sources
env: {DIR: ''}
defaults:
  mode: foreground
  configs: [{id: common, path: '${DIR}/${DW_SERVICE_ID}'}]
services:
  api:
    cwd: 'work/${DW_SERVICE_ID}'
    env: {DIR: conf, DW_SERVICE_ID: ignored}
    foreground: {run: {command: [/bin/true]}}
  worker:
    foreground: {run: {command: [/bin/true]}}
    configs:
      - {id: one, path: '/app/${DW_SERVICE_ID}.ini'}
      - {id: two, path: 'conf[1]/$${DW_SERVICE_ID}'}
  quiet:
    foreground: {run: {command: [/bin/true]}}
    configs: []
"#;

#[test]
fn defaults_and_layers_replace_whole_lists_and_resolve_in_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let initial = layers(dir.path(), &[BASE]).unwrap();
    let services = &initial.config.services;
    assert_eq!(services["api"].configs[0].path, dir.path().join("work/api/conf/api"));
    let worker = &services["worker"].configs;
    assert_eq!(worker.len(), 2);
    assert_eq!(worker[0].path, Path::new("/app/worker.ini"));
    assert_eq!(worker[1].path, dir.path().join("conf[1]/${DW_SERVICE_ID}"));
    assert!(services["quiet"].configs.is_empty());
    let overlay = "defaults: {configs: [{id: new, path: '${DIR}'}]}\nservices: {worker: {configs: [{id: db, path: db.toml}]}}\n";
    let changed = layers(dir.path(), &[BASE, overlay]).unwrap();
    assert_ne!(initial.config_revision, changed.config_revision);
    assert_eq!(changed.config.services["api"].configs[0].path, dir.path().join("work/api/conf"));
    assert_eq!(changed.config.services["worker"].configs.len(), 1);
    assert_eq!(changed.config.services["worker"].configs[0].id, "db");
    assert!(changed.config.services["quiet"].configs.is_empty());
}

#[test]
fn only_effective_declarations_are_frozen_and_files_are_never_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let before = layers(dir.path(), &[BASE]).unwrap();
    let path = &before.config.services["api"].configs[0].path;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "secret marker").unwrap();
    let after = layers(dir.path(), &[BASE]).unwrap();
    assert_eq!(before.candidate_digest, after.candidate_digest);
    assert_eq!(after.format, 5);
    assert_eq!(after.sources.len(), 1);
    let public = redacted(&after.config);
    assert_eq!(public["services"]["api"]["configs"][0]["id"], "common");
    assert!(!public.to_string().contains("secret marker"));
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&after).unwrap()).unwrap();
    restored.verify().unwrap();
    assert_eq!(restored.config, after.config);

    let absent = "schema_version: 2\nproject_id: old\nservices: {api: {mode: foreground, foreground: {run: {command: [/bin/true]}}}}\n";
    let old = layers(dir.path(), &[absent]).unwrap();
    let disabled = layers(dir.path(), &[absent, "defaults: {configs: []}"]).unwrap();
    assert_eq!(disabled.format, 1);
    assert_eq!(old.config_revision, disabled.config_revision);
    assert!(redacted(&disabled.config)["services"]["api"].get("configs").is_none());
}

#[test]
fn validate_config_entries_in_each_layer_and_defer_environment_until_inherited() {
    let dir = tempfile::tempdir().unwrap();
    for (list, field) in [
        ("{}", "configs"),
        ("[1]", "configs[0]"),
        ("[{path: conf}]", "configs[0].id"),
        ("[{id: abc}]", "configs[0].path"),
        ("[{id: bad/id, path: conf}]", "configs[0].id"),
        ("[{id: a, path: conf}, {id: a, path: more}]", "configs[1].id"),
        ("[{id: a, path: true}]", "configs[0].path"),
        ("[{id: a, path: ''}]", "configs[0].path"),
        (r#"[{id: a, path: "a\0b"}]"#, "configs[0].path"),
        ("[{id: a, path: conf, extra: 1}]", "configs[0].extra"),
    ] {
        let base = format!("defaults:\n  configs: {list}\n");
        let errors = layers(dir.path(), &[&base, BASE]).unwrap_err().0;
        assert!(
            errors
                .iter()
                .any(|e| e.field == format!("defaults.{field}") && e.location.as_ref().is_some_and(|l| l.contains("layer-0.yaml:"))),
            "{errors:?}"
        );
    }
    let overlay = "defaults: {configs: [{id: new, path: '${MISSING}'}]}";
    let errors = layers(dir.path(), &[BASE, overlay]).unwrap_err().0;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].code, "missing_env");
    assert_eq!(errors[0].field, "services.api.configs[0].path");
    layers(dir.path(), &[BASE, overlay, "services: {api: {configs: []}}"]).unwrap();
    let errors = layers(dir.path(), &[BASE, "services: {api: {configs: [{id: new, path: '${DIR}'}], env: {DIR: ''}}}"])
        .unwrap_err()
        .0;
    assert!(errors.iter().any(|e| e.field == "services.api.configs[0].path" && e.code == "invalid_value"));
}
