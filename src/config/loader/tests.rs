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
schema_version: 1
project_id: demo
defaults:
  recovery: {enabled: true, max_attempts: 3, interval: 5s}
services:
  api:
    mode: foreground
    foreground:
      run: {argv: [./bin/api, "--name=a b", "${HOME_X}"]}
    logs:
      - {id: main, path: logs/api.log}
  db:
    mode: daemon
    daemon:
      inspect: {argv: [./db, inspect], response: dw-script-v1}
      start: {argv: [./db, start], response: dw-script-v1, timeout: 20s}
      stop: {argv: [./db, stop], response: exit_code}
    depends_on: {}
"#;

fn env() -> BTreeMap<String, String> {
    [("HOME_X".to_string(), "/h".to_string()), ("PATH".into(), "/usr/bin:/bin".into())]
        .into_iter()
        .collect()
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
schema_version: 1
project_id: p
services:
  a: {mode: foreground, foreground: {run: {argv: [/bin/true]}}, depends_on: {b: {coupling: strong}}}
  b: {mode: foreground, foreground: {run: {argv: [/bin/true]}}, depends_on: {a: null}}
  c:
    mode: daemon
    daemon:
      start: {argv: [/bin/true]}
      stop: {argv: [/bin/true], response: exit_code}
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
    assert_eq!(
        c1.config.resolve_selection(&["db".into(), "api".into(), "db".into()]).unwrap(),
        vec!["api", "db"]
    );
    assert!(c1.config.resolve_selection(&[]).is_err());
    assert!(c1.config.resolve_selection(&["nope".into()]).is_err());
}
