use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;
use std::io::Write;

fn write(dir: &Path, name: &str, s: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::File::create(&p).unwrap().write_all(s.as_bytes()).unwrap();
    p
}

const BASE: &str = r#"
schema_version: 2
project_id: demo
defaults:
  recovery: {enabled: true, max_attempts: 3, interval: 5s}
services:
  api:
    mode: foreground
    foreground:
      run: {command: [./bin/api, "--name=a b", "${HOME_X}"]}
    logs:
      - {id: main, path: logs/api.log}
  db:
    mode: daemon
    daemon:
      inspect: {command: [./db, inspect], response: dw-script-v1}
      start: {command: [./db, start], response: dw-script-v1, timeout: 20s}
      stop: {command: [./db, stop], response: exit_code}
    depends_on: {}
"#;

fn env() -> BTreeMap<String, String> {
    [("HOME_X".to_string(), "/h".to_string()), ("PATH".into(), "/usr/bin:/bin".into())]
        .into_iter()
        .collect()
}

#[test]
fn maintenance_target_sources_reject_empty_static_and_explicit_runtime_static_mix() {
    let d = tempfile::tempdir().unwrap();
    for declaration in ["targets: []", "targets_from: runtime\n    targets: []", "targets_from: config"] {
        let path = write(
            d.path(),
            "targets.yaml",
            &format!("{BASE}\nactions:\n  t:\n    {declaration}\n    steps: [{{command: [/bin/sh, -c, 'exit 0']}}]\n"),
        );
        assert!(
            load(&LoadOptions {
                files: vec![path],
                base_env: env()
            })
            .is_err(),
            "{declaration}"
        );
    }
}

#[test]
fn merge_presence() {
    let d = tempfile::tempdir().unwrap();
    let b = write(d.path(), "base.yaml", BASE);
    let o = write(
        d.path(),
        "over.yaml",
        "services:\n  api:\n    recovery: {enabled: false}\n    logs: []\n    enabled: false\n",
    );
    let c = load(&LoadOptions {
        files: vec![b, o],
        base_env: env(),
    })
    .unwrap();
    let api = &c.config.services["api"];
    assert!(!api.recovery.enabled);
    assert_eq!(api.recovery.max_attempts, 3, "inherits default");
    assert!(api.logs.is_empty());
    assert!(!api.enabled);
    let run = &api.foreground.as_ref().unwrap().run;
    assert_eq!(run.argv[1], "--name=a b");
    assert_eq!(run.argv[2], "/h");
    assert!(run.argv[0].starts_with('/'));
}

#[test]
fn invalid_values() {
    let d = tempfile::tempdir().unwrap();
    let b = write(d.path(), "base.yaml", BASE);
    let o = write(d.path(), "o.yaml", "services:\n  api:\n    recovery: {max_attempts: 0}\n");
    let e = load(&LoadOptions {
        files: vec![b.clone(), o],
        base_env: env(),
    })
    .unwrap_err();
    assert!(e.0.iter().any(|e| e.code == "invalid_value"), "{e}");
    let o2 = write(d.path(), "o2.yaml", "services:\n  api:\n    bogus: 1\n");
    let e = load(&LoadOptions {
        files: vec![b.clone(), o2],
        base_env: env(),
    })
    .unwrap_err();
    assert_eq!(e.0[0].code, "unknown_field");
    // missing env
    let e = load(&LoadOptions {
        files: vec![b.clone()],
        base_env: BTreeMap::new(),
    })
    .unwrap_err();
    assert!(e.0.iter().any(|e| e.code == "missing_env"));
    // invalid base hidden by valid override still reported
    let bad = BASE.replace("interval: 5s", "interval: 5");
    let b2 = write(d.path(), "b2.yaml", &bad);
    let o3 = write(d.path(), "o3.yaml", "defaults:\n  recovery: {interval: 2s}\n");
    assert!(
        load(&LoadOptions {
            files: vec![b2, o3],
            base_env: env()
        })
        .is_err()
    );
}

#[test]
fn cycles_and_daemon_requirements() {
    let d = tempfile::tempdir().unwrap();
    let y = r#"
schema_version: 2
project_id: p
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}, depends_on: {b: {coupling: strong}}}
  b: {mode: foreground, foreground: {run: {command: [/bin/true]}}, depends_on: {a: null}}
  c:
    mode: daemon
    daemon:
      start: {command: [/bin/true]}
      stop: {command: [/bin/true], response: exit_code}
"#;
    let p = write(d.path(), "c.yaml", y);
    let e = load(&LoadOptions {
        files: vec![p],
        base_env: env(),
    })
    .unwrap_err();
    let codes: Vec<_> = e.0.iter().map(|e| e.code).collect();
    assert!(codes.contains(&"dependency_cycle"), "{e}");
    assert!(codes.contains(&"missing_field"), "{e}");
}

#[test]
fn env_file_parsing() {
    let v = parse_env_file("# c\nA=1\nB = 'x ${A}'\nC=\"a\\tb\"\nD= spaced value # not comment \n", "f").unwrap();
    assert_eq!(v[0], ("A".into(), "1".into(), false));
    assert_eq!(v[1], ("B".into(), "x ${A}".into(), true));
    assert_eq!(v[2].1, "a\tb");
    assert_eq!(v[3].1, "spaced value # not comment");
    assert!(parse_env_file("A=1\nA=2\n", "f").is_err());
    assert!(parse_env_file("NOEQ\n", "f").is_err());
    let env: BTreeMap<_, _> = [("X".to_string(), "1".to_string())].into_iter().collect();
    assert_eq!(interpolate("a$${X}${X}", &env).unwrap(), "a${X}1");
    assert!(interpolate("${Y}", &env).is_err());
}

#[test]
fn digest_stable() {
    let d = tempfile::tempdir().unwrap();
    let b = write(d.path(), "base.yaml", BASE);
    let c1 = load(&LoadOptions {
        files: vec![b.clone()],
        base_env: env(),
    })
    .unwrap();
    let c2 = load(&LoadOptions {
        files: vec![b],
        base_env: env(),
    })
    .unwrap();
    assert_eq!(c1.candidate_digest, c2.candidate_digest);
    assert_eq!(c1.config_revision, c2.config_revision);
    c1.verify().unwrap();
    // A76: declaration and call-site order is preserved; a duplicate keeps its first position.
    assert_eq!(
        c1.config.resolve_selection(&["db".into(), "api".into(), "db".into()]).unwrap(),
        vec!["db", "api"]
    );
    assert!(c1.config.resolve_selection(&[]).is_err());
    assert!(c1.config.resolve_selection(&["nope".into()]).is_err());
}

#[test]
fn selection_preserves_group_and_call_site_order() {
    let d = tempfile::tempdir().unwrap();
    let body = r#"
schema_version: 2
project_id: order
groups:
  late: [zzz, aaa, mmm]
services:
  zzz: {mode: foreground, foreground: {run: {command: [./bin/z]}}}
  aaa: {mode: foreground, foreground: {run: {command: [./bin/a]}}}
  mmm: {mode: foreground, foreground: {run: {command: [./bin/m]}}}
"#;
    let c = load_one(d.path(), "order.yaml", body).unwrap();
    // A76: a group expands in declared order, not sorted by name.
    assert_eq!(c.config.resolve_selection(&["@late".into()]).unwrap(), vec!["zzz", "aaa", "mmm"]);
    // Call-site order wins over declaration order, and repeats keep the first position.
    assert_eq!(
        c.config.resolve_selection(&["mmm".into(), "zzz".into(), "mmm".into()]).unwrap(),
        vec!["mmm", "zzz"]
    );
    // Mixing a group and a bare id keeps both orders.
    assert_eq!(c.config.resolve_selection(&["aaa".into(), "@late".into()]).unwrap(), vec!["aaa", "zzz", "mmm"]);
}

fn load_one(dir: &Path, name: &str, body: &str) -> Result<crate::config::FrozenCandidate, crate::config::ConfigErrors> {
    let f = write(dir, name, body);
    load(&LoadOptions {
        files: vec![f],
        base_env: env(),
    })
}

fn with_recovery(extra: &str) -> String {
    format!(
        "schema_version: 2\nproject_id: demo\nservices:\n  api:\n    mode: foreground\n    foreground: {{run: {{command: [/bin/true]}}}}\n    recovery: {extra}\n"
    )
}

#[test]
fn recovery_stable_window_and_backoff_decode_strictly() {
    let d = tempfile::tempdir().unwrap();
    let ok = load_one(
        d.path(),
        "ok.yaml",
        &with_recovery("{stable_reset: 30s, backoff: {fast_attempts: 2, fast_interval: 1s, slow_interval: 30s}}"),
    )
    .unwrap();
    let r = &ok.config.services["api"].recovery;
    assert_eq!(r.stable_reset.map(|m| m.0), Some(30_000));
    let b = r.backoff.as_ref().expect("backoff");
    assert_eq!((b.fast_attempts, b.fast_interval.0, b.slow_interval.0), (2, 1_000, 30_000));
    // Spacing is chosen from the attempts already consumed: 1..=fast_attempts is fast.
    assert_eq!(r.next_interval(1).0, 1_000);
    assert_eq!(r.next_interval(2).0, 1_000);
    assert_eq!(r.next_interval(3).0, 30_000);

    // A partial block is rejected rather than silently mixed with built-in defaults.
    let errs = load_one(d.path(), "p.yaml", &with_recovery("{backoff: {fast_attempts: 2}}")).unwrap_err();
    assert!(errs.0.iter().any(|e| e.code == "missing_field" && e.field.contains("backoff")), "{:?}", errs.0);

    // Reversed intervals are a configuration error.
    let errs = load_one(
        d.path(),
        "r.yaml",
        &with_recovery("{backoff: {fast_attempts: 2, fast_interval: 9s, slow_interval: 1s}}"),
    )
    .unwrap_err();
    assert!(
        errs.0.iter().any(|e| e.code == "invalid_value" && e.field.contains("slow_interval")),
        "{:?}",
        errs.0
    );
}

#[test]
fn recovery_defaults_keep_fixed_interval() {
    let d = tempfile::tempdir().unwrap();
    let ok = load_one(
        d.path(),
        "f.yaml",
        "schema_version: 2\nproject_id: demo\nservices:\n  api:\n    mode: foreground\n    foreground: {run: {command: [/bin/true]}}\n",
    )
    .unwrap();
    let r = &ok.config.services["api"].recovery;
    assert!(r.stable_reset.is_none(), "no window declared means explicit resets only");
    assert!(r.backoff.is_none());
    assert_eq!(r.next_interval(9).0, r.interval.0);
}

/// Order-only coupling and group phases: `after` orders without gating, `groups.<g>.after`
/// serialises groups, and `limits.max_parallel_starts` bounds concurrent starts.
#[test]
fn order_only_coupling_and_group_phases() {
    let d = tempfile::tempdir().unwrap();
    let body = r#"
schema_version: 2
project_id: phases
limits: {max_parallel_starts: 3}
groups:
  early: [a, b]
  late: {members: [c], after: [early]}
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  b: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  c:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
    depends_on:
      a: {coupling: after}
"#;
    let c = load_one(d.path(), "phases.yaml", body).unwrap();
    assert_eq!(c.config.groups["early"].members, vec!["a", "b"]);
    assert!(c.config.groups["early"].after.is_empty(), "a bare list declares members only");
    assert_eq!(c.config.groups["late"].members, vec!["c"]);
    assert_eq!(c.config.groups["late"].after, vec!["early"]);
    assert_eq!(c.config.services["c"].depends_on["a"], crate::config::Coupling::After);
    assert_eq!(c.config.limits.max_parallel_starts, Some(3));
    // Group selection keeps working with the mapping form.
    assert_eq!(c.config.resolve_selection(&["@late".into()]).unwrap(), vec!["c"]);
}

#[test]
fn parallel_starts_are_unlimited_by_default() {
    let d = tempfile::tempdir().unwrap();
    let c = load_one(d.path(), "b.yaml", BASE).unwrap();
    assert_eq!(c.config.limits.max_parallel_starts, None);
}

#[test]
fn group_phase_references_and_cycles_are_rejected() {
    let d = tempfile::tempdir().unwrap();
    let unknown = r#"
schema_version: 2
project_id: p
groups:
  late: {members: [a], after: [nope]}
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
"#;
    let e = load_one(d.path(), "u.yaml", unknown).unwrap_err();
    assert!(e.0.iter().any(|x| x.code == "unknown_reference"), "{e}");

    let cycle = r#"
schema_version: 2
project_id: p
groups:
  one: {members: [a], after: [two]}
  two: {members: [b], after: [one]}
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  b: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
"#;
    let e = load_one(d.path(), "gc.yaml", cycle).unwrap_err();
    assert!(e.0.iter().any(|x| x.code == "dependency_cycle"), "{e}");

    // A group phase that contradicts `depends_on` is the same cycle: `second` must start
    // before `first`, while `b` depends on `a`.
    let mixed = r#"
schema_version: 2
project_id: p
groups:
  first: {members: [a], after: [second]}
  second: [b]
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  b:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
    depends_on: {a: {coupling: strong}}
"#;
    let e = load_one(d.path(), "mx.yaml", mixed).unwrap_err();
    assert!(e.0.iter().any(|x| x.code == "dependency_cycle"), "{e}");

    let me = r#"
schema_version: 2
project_id: p
groups:
  one: {members: [a], after: [one]}
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
"#;
    let e = load_one(d.path(), "sf.yaml", me).unwrap_err();
    assert!(e.0.iter().any(|x| x.code == "dependency_cycle"), "{e}");
}

#[test]
fn group_members_and_after_are_deduplicated() {
    let d = tempfile::tempdir().unwrap();
    let body = r#"
schema_version: 2
project_id: p
groups:
  early: {members: [a, a, b], after: [late, late]}
  late: [c]
services:
  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  b: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
  c: {mode: foreground, foreground: {run: {command: [/bin/true]}}}
"#;
    let c = load_one(d.path(), "dup.yaml", body).unwrap();
    // Repeated members and phases keep their first occurrence and are not an error.
    assert_eq!(c.config.groups["early"].members, vec!["a", "b"]);
    assert_eq!(c.config.groups["early"].after, vec!["late"]);
}

#[test]
fn observe_daemon_without_mutation_commands_is_valid_but_switching_to_managed_requires_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = write(
        dir.path(),
        "observe.yaml",
        "schema_version: 2\nproject_id: observation\nservices:\n  db:\n    mode: daemon\n    management: observe\n    daemon:\n      pid_file: {path: db.pid, missing_means_absent: true}\n",
    );
    let candidate = load(&LoadOptions {
        files: vec![base.clone()],
        base_env: env(),
    })
    .unwrap();
    let daemon = candidate.config.services["db"].daemon.as_ref().unwrap();
    assert!(daemon.start.is_none());
    assert!(daemon.stop.is_none());
    assert!(candidate.config.services["db"].action_command(crate::config::ActionKind::Start).is_none());
    let overlay = write(dir.path(), "managed.yaml", "services:\n  db:\n    management: managed\n");
    let errors = load(&LoadOptions {
        files: vec![base, overlay],
        base_env: env(),
    })
    .unwrap_err()
    .to_string();
    assert!(errors.contains("daemon.start"), "{errors}");
    assert!(errors.contains("daemon.stop"), "{errors}");
}

#[test]
fn runtime_argument_permission_is_opt_in_layered_and_frozen() {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "base.yaml", BASE);
    let options = LoadOptions {
        files: vec![file.clone()],
        base_env: env(),
    };
    let original = load(&options).unwrap();
    assert!(!original.config.services["api"].allow_runtime_args);
    let overlay = write(dir.path(), "overlay.yaml", "defaults: {allow_runtime_args: false}\n");
    let layered = LoadOptions {
        files: vec![file.clone(), overlay.clone()],
        base_env: env(),
    };
    assert_eq!(load(&layered).unwrap().config_revision, original.config_revision);
    std::fs::write(&overlay, "defaults: {allow_runtime_args: true}\nservices:\n  db: {allow_runtime_args: false}\n").unwrap();
    let candidate = load(&layered).unwrap();
    assert_eq!(candidate.format, 4);
    let restored: crate::config::FrozenCandidate = serde_json::from_slice(&serde_json::to_vec(&candidate).unwrap()).unwrap();
    restored.verify().unwrap();
    assert!(restored.config.services["api"].allow_runtime_args);
    assert!(!restored.config.services["db"].allow_runtime_args);
    for (invalid, field) in [
        ("defaults: {allow_runtime_args: 'true'}", "defaults.allow_runtime_args"),
        ("services: {api: {allow_runtime_args: 1}}", "services.api.allow_runtime_args"),
    ] {
        std::fs::write(&overlay, invalid).unwrap();
        let errors = load(&layered).unwrap_err();
        assert!(errors.0.iter().any(|e| e.code == "invalid_type" && e.field == field), "{errors}");
    }
}
