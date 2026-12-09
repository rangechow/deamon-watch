use super::*;

#[test]
fn loading_and_diagnosis_reject_invalid_revision_chains_and_newer_envelopes() {
    let d = tempfile::tempdir().unwrap();
    Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    let path = Store::state_path(d.path());
    let original: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for (key, value) in [
        ("revision", serde_json::json!("0")),
        ("previous_revision", serde_json::json!("999")),
        ("previous_revision", serde_json::json!(u64::MAX.to_string())),
        ("previous_revision", serde_json::json!("invalid")),
        ("format_version", serde_json::json!(FORMAT_VERSION + 1)),
    ] {
        let mut corrupt = original.clone();
        corrupt[key] = value;
        std::fs::write(&path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(matches!(Store::load(d.path(), "p"), LoadResult::Restricted(_)), "{corrupt}");
        assert!(Store::check(d.path(), "p").state.starts_with("unusable:"));
    }
}

#[test]
fn loading_diagnosis_and_backup_restore_share_structural_validation() {
    let d = tempfile::tempdir().unwrap();
    let (mut store, mut state) = Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    state.requests.insert(
        "bad".into(),
        model::RequestRecord {
            digest: "d".into(),
            operation_id: String::new(),
            accepted_ms: 0,
        },
    );
    store.commit(&state, 1).unwrap();
    assert!(matches!(Store::load(d.path(), "p"), LoadResult::Restricted(m) if m.contains("without operation")));
    let backup = d.path().join("backups/bad.json");
    std::fs::copy(Store::state_path(d.path()), backup).unwrap();
    let report = Store::check(d.path(), "p");
    assert!(report.state.contains("without operation"));
    assert!(!report.backups[0].valid);
    assert!(Store::restore_backup(d.path(), "p", "bad.json").is_err());
}

#[test]
fn init_commit_load_and_corruption() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("p");
    assert!(matches!(Store::load(&dir, "p"), LoadResult::New));
    let (mut st, mut state) = Store::initialize(&dir, "dep", "p", 1 << 20).unwrap();
    state.id_seq = 42;
    let ack = st.commit(&state, 1).unwrap();
    assert_eq!(ack.revision, 2);
    assert_eq!(ack.payload_bytes, serde_json::to_vec(&state).unwrap().len() as u64);
    match Store::load(&dir, "p") {
        LoadResult::Loaded { state: s, revision, .. } => {
            assert_eq!(revision, 2);
            assert_eq!(s.id_seq, 42);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(Store::load(&dir, "other"), LoadResult::Restricted(_)));
    // corrupt payload
    let sp = Store::state_path(&dir);
    let s = std::fs::read_to_string(&sp).unwrap().replace("\"id_seq\":42", "\"id_seq\":43");
    std::fs::write(&sp, s).unwrap();
    assert!(matches!(Store::load(&dir, "p"), LoadResult::Restricted(m) if m.contains("integrity")));
    // missing state with marker
    std::fs::remove_file(&sp).unwrap();
    assert!(matches!(Store::load(&dir, "p"), LoadResult::Restricted(_)));
}

#[test]
fn stale_candidate_rejected() {
    let d = tempfile::tempdir().unwrap();
    let (mut st, mut state) = Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    assert_eq!(st.revision(), 1);
    // a candidate built from a revision that is not the current one is refused and the
    // authoritative file is left alone
    state.id_seq = 9;
    assert!(matches!(st.commit(&state, 0), Err(CommitError::Rejected(ref m)) if m.contains("stale")));
    assert_eq!(st.revision(), 1);
    assert!(matches!(Store::load(d.path(), "p"), LoadResult::Loaded { revision: 1, .. }));
    // the correct revision works
    let ack = st.commit(&state, 1).unwrap();
    assert_eq!(ack.revision, 2);
}

#[test]
fn too_large_rejected() {
    let d = tempfile::tempdir().unwrap();
    let (mut st, mut state) = Store::initialize(d.path(), "dep", "p", 2000).unwrap();
    for i in 0..100 {
        state.requests.insert(
            format!("r{i}"),
            model::RequestRecord {
                digest: "x".repeat(20),
                operation_id: "o".into(),
                accepted_ms: 0,
            },
        );
    }
    assert!(matches!(st.commit(&state, 1), Err(CommitError::Rejected(_))));
    // previous state still authoritative
    assert!(matches!(Store::load(d.path(), "p"), LoadResult::Loaded { revision: 1, .. }));
}
