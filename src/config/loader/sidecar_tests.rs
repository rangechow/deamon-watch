//! Sidecar syntax, selection scope and frozen-candidate compatibility.
use crate::config::{FrozenCandidate, LoadOptions, load, redacted};
use std::collections::BTreeMap;
const BASE: &str = "schema_version: 2\nproject_id: sidecars\nservices:\n  app:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n  helper:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n";
#[test]
fn sidecar_defaults_preserve_digests_and_only_supplement_startup_scope() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dw.yaml");
    let options = LoadOptions {
        files: vec![file.clone()],
        base_env: BTreeMap::new(),
    };
    std::fs::write(&file, BASE).unwrap();
    let old = load(&options).unwrap();
    assert_eq!(old.format, 1);
    std::fs::write(&file, BASE.replace("  helper:", "  helper:\n    sidecar: false")).unwrap();
    assert_eq!(old.config_revision, load(&options).unwrap().config_revision);
    std::fs::write(&file, BASE.replace("  helper:", "  helper:\n    sidecar: true")).unwrap();
    let sidecar = load(&options).unwrap();
    assert_eq!(sidecar.format, 3);
    assert!(sidecar.config.services["helper"].sidecar);
    assert_eq!(sidecar.config.resolve_selection(&["app".into()]).unwrap(), ["app"]);
    assert_eq!(sidecar.config.with_sidecars(vec!["app".into()]), ["app", "helper"]);
    assert_eq!(sidecar.config.with_sidecars(vec!["helper".into(), "app".into()]), ["helper", "app"]);
    assert_eq!(redacted(&sidecar.config)["services"]["helper"]["sidecar"], true);
    let restored: FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&sidecar).unwrap()).unwrap();
    restored.verify().unwrap();
}
#[test]
fn sidecar_requires_boolean_and_managed_service() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dw.yaml");
    for value in ["'true'", "[true]", "123"] {
        std::fs::write(&file, BASE.replace("  helper:", &format!("  helper:\n    sidecar: {value}"))).unwrap();
        let errors = load(&LoadOptions {
            files: vec![file.clone()],
            base_env: BTreeMap::new(),
        })
        .unwrap_err();
        assert!(errors.0.iter().any(|e| e.field == "services.helper.sidecar" && e.code == "invalid_type"));
    }
    std::fs::write(&file, BASE.replace("  helper:", "  helper:\n    sidecar: true\n    management: observe")).unwrap();
    let errors = load(&LoadOptions {
        files: vec![file],
        base_env: BTreeMap::new(),
    })
    .unwrap_err();
    assert!(errors.0.iter().any(|e| e.field == "services.helper.sidecar" && e.code == "invalid_value"));
}
