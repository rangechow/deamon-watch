//! Selection contracts shared by CLI/API operations and startup.

use super::{FrozenCandidate, LoadOptions, Management, ProjectConfig, load};
use std::collections::BTreeMap;

fn config(layers: &[&str]) -> ProjectConfig {
    let dir = tempfile::tempdir().unwrap();
    let files = layers
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let path = dir.path().join(format!("layer-{index}.yaml"));
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    load(&LoadOptions {
        files,
        base_env: BTreeMap::new(),
    })
    .unwrap()
    .config
}

fn select(config: &ProjectConfig, names: &[&str]) -> Result<Vec<String>, String> {
    config.resolve_selection(&names.iter().map(|name| (*name).to_string()).collect::<Vec<_>>())
}

const BASE: &str = r#"
schema_version: 2
project_id: selection
services:
  zzz:
    mode: foreground
    enabled: false
    foreground: {run: {command: [/bin/true]}}
  aaa:
    mode: daemon
    management: observe
    daemon: {pid_file: {path: aaa.pid}}
  mmm:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
groups:
  pair: [mmm, zzz]
"#;

#[test]
fn builtin_all_preserves_declaration_and_call_site_order_without_filtering_services() {
    let cfg = config(&[BASE]);
    assert!(!cfg.services["zzz"].enabled);
    assert_eq!(cfg.services["aaa"].management, Management::Observe);
    for spelling in ["@all", "group:all"] {
        assert_eq!(select(&cfg, &[spelling]).unwrap(), ["zzz", "aaa", "mmm"]);
    }
    assert_eq!(
        select(&cfg, &["mmm", "@all", "@pair", "group:all", "aaa"]).unwrap(),
        ["mmm", "zzz", "aaa"],
        "first explicit occurrence wins when ids, groups and all are combined"
    );
}

#[test]
fn scoped_all_filters_only_implicit_members_before_deduplication() {
    let cfg = config(&[BASE]);
    let included = |id: &str| id == "aaa";
    for all in ["@all", "group:all"] {
        let names = [all.into(), "@pair".into(), "aaa".into()];
        assert_eq!(cfg.resolve_selection_with_all_filter(&names, included).unwrap(), ["aaa", "mmm", "zzz"]);
        assert!(
            cfg.resolve_selection_with_all_filter(&[all.into()], |_| false)
                .unwrap_err()
                .contains("no included services")
        );
    }
    let explicit = config(&[BASE, "groups:\n  all: [mmm, zzz]\n"]);
    assert_eq!(explicit.resolve_selection_with_all_filter(&["@all".into()], included).unwrap(), ["mmm", "zzz"]);
}

#[test]
fn builtin_all_follows_layered_service_order_and_newly_added_services() {
    let overlay = r#"
services:
  aaa: {display_name: renamed}
  new:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
  zzz: {enabled: true}
"#;
    let cfg = config(&[BASE, overlay]);
    assert_eq!(cfg.service_order, ["zzz", "aaa", "mmm", "new"]);
    assert_eq!(select(&cfg, &["@all"]).unwrap(), ["zzz", "aaa", "mmm", "new"]);
    assert_eq!(select(&cfg, &["new", "@pair", "group:all"]).unwrap(), ["new", "mmm", "zzz", "aaa"]);
}

#[test]
fn explicit_all_group_keeps_its_legacy_subset_order_and_empty_group_error() {
    let cfg = config(&[BASE, "groups:\n  all: [mmm, zzz]\n"]);
    for spelling in ["@all", "group:all", "all"] {
        assert_eq!(select(&cfg, &[spelling]).unwrap(), ["mmm", "zzz"]);
    }
    let cfg = config(&[BASE, "groups:\n  all: []\n"]);
    for spelling in ["@all", "group:all", "all"] {
        assert_eq!(select(&cfg, &[spelling]).unwrap_err(), "group 'all' is empty");
    }
}

#[test]
fn bare_all_is_a_service_name_and_empty_or_unknown_selections_still_fail() {
    let cfg = config(&[BASE]);
    assert!(select(&cfg, &["all"]).unwrap_err().contains("unknown service or group"));
    let cfg = config(&[BASE, "services:\n  all: {mode: foreground, foreground: {run: {command: [/bin/true]}}}\n"]);
    assert_eq!(select(&cfg, &["all"]).unwrap(), ["all"]);
    assert_eq!(select(&cfg, &["@all"]).unwrap(), ["zzz", "aaa", "mmm", "all"]);
    assert!(select(&cfg, &[]).is_err());
    assert!(select(&cfg, &["@missing"]).is_err());
    assert!(select(&cfg, &["@all", "missing"]).is_err(), "all cannot hide a bad later target");
    let empty = config(&["schema_version: 2\nproject_id: empty\nservices: {}\n"]);
    for spelling in ["@all", "group:all"] {
        assert!(select(&empty, &[spelling]).unwrap_err().contains("empty"));
    }
}

#[test]
fn legacy_configs_without_service_order_fall_back_to_stable_key_order() {
    let mut serialized = serde_json::to_value(config(&[BASE])).unwrap();
    serialized.as_object_mut().unwrap().remove("service_order");
    let legacy: ProjectConfig = serde_json::from_value(serialized).unwrap();
    assert!(legacy.service_order.is_empty());
    assert_eq!(select(&legacy, &["@all"]).unwrap(), ["aaa", "mmm", "zzz"]);
    assert_eq!(select(&legacy, &["zzz", "group:all"]).unwrap(), ["zzz", "aaa", "mmm"]);

    // Exercise the real precomputed legacy candidate without altering its stored digest.
    let fixture: serde_json::Value = serde_json::from_str(include_str!("../../tests/fixtures/command-schema-v1.json")).unwrap();
    let candidate: FrozenCandidate = serde_json::from_value(fixture["candidate"].clone()).unwrap();
    candidate.verify().unwrap();
    assert!(candidate.config.services.is_empty());
    assert!(select(&candidate.config, &["@all"]).unwrap_err().contains("empty"));
    candidate.verify().unwrap();
}
