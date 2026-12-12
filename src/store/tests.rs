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

#[test]
fn only_empty_scaffolding_is_new_after_both_primary_files_disappear() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Store::ensure_dirs(root).unwrap();
    std::fs::write(root.join("project.lock"), "").unwrap();
    assert!(matches!(Store::load(root, "p"), LoadResult::New));

    Store::initialize(root, "dep", "p", 1 << 20).unwrap();
    let backup = root.join("backups/state.000000000001.json");
    std::fs::rename(Store::state_path(root), &backup).unwrap();
    std::fs::remove_file(Store::marker_path(root)).unwrap();
    assert!(matches!(Store::load(root, "p"), LoadResult::Restricted(_)));
    assert!(Store::initialize(root, "dep", "p", 1 << 20).is_err());
    assert!(Store::check(root, "p").state.starts_with("unusable"));
    assert!(!Store::marker_path(root).exists());
    assert!(!Store::state_path(root).exists());

    for name in [
        "receipts/old.json",
        "configs/old.json",
        ".state.json.tmp-1",
        "invocations/old.json",
        "output/events.ndjson",
    ] {
        let record = root.join(name);
        std::fs::rename(&backup, &record).unwrap();
        assert!(matches!(Store::load(root, "p"), LoadResult::Restricted(_)), "{name}");
        std::fs::rename(&record, &backup).unwrap();
    }
    std::fs::remove_file(&backup).unwrap();
    std::fs::remove_dir(root.join("backups")).unwrap();
    // read_dir must fail deterministically even when the test runs as root.
    std::fs::write(root.join("backups"), "bad directory").unwrap();
    assert!(matches!(Store::load(root, "p"), LoadResult::Restricted(r) if r.contains("cannot rule out")));
}

fn write_candidate(tx: &std::sync::mpsc::SyncSender<CommitRequest>, state: &model::State, expected_revision: u64) -> Result<CommitAck, CommitError> {
    let (reply, rx) = tokio::sync::oneshot::channel();
    tx.send(CommitRequest {
        mutation_seq: state.id_seq,
        expected_revision,
        state: state.clone(),
        reply,
    })
    .unwrap();
    rx.blocking_recv().unwrap()
}

#[test]
fn immediate_directory_sync_retry_returns_original_commit_identity() {
    let d = tempfile::tempdir().unwrap();
    let (mut store, state) = Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    store.fail_directory_syncs = 1;
    let (tx, worker) = spawn_writer(store);
    let ack = write_candidate(&tx, &state, 1).unwrap();
    let LoadResult::Loaded { revision, commit_id, .. } = Store::load(d.path(), "p") else {
        panic!("written state could not be loaded");
    };
    assert_eq!(revision, 2);
    assert_eq!(ack.revision, revision);
    assert_eq!(ack.commit_id, commit_id);
    assert_eq!(ack.payload_bytes, serde_json::to_vec(&state).unwrap().len() as u64);
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn delayed_directory_sync_reconciles_revision_and_commits_latest_snapshot() {
    let d = tempfile::tempdir().unwrap();
    let (mut store, mut state) = Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    store.fail_directory_syncs = 3;
    let (tx, worker) = spawn_writer(store);
    state.id_seq = 1;
    assert!(matches!(write_candidate(&tx, &state, 1), Err(CommitError::Unknown(_))));
    // A queued candidate depended on the missing ACK. It must not be promoted.
    state.id_seq = 2;
    assert!(matches!(write_candidate(&tx, &state, 2), Err(CommitError::Rejected(_))));
    assert!(matches!(Store::load(d.path(), "p"), LoadResult::Loaded { state, revision: 2, .. } if state.id_seq == 1));
    state.id_seq = 3;
    assert!(matches!(write_candidate(&tx, &state, 1), Err(CommitError::Unknown(_))));
    // Verification now succeeds, but the fresh write fails. A further retry
    // must still be possible from the manager's last acknowledged revision.
    let fault = d.path().join(".fail-commits");
    std::fs::write(&fault, "").unwrap();
    state.id_seq = 4;
    assert!(matches!(write_candidate(&tx, &state, 1), Err(CommitError::Rejected(e)) if e.contains("injected")));
    std::fs::remove_file(fault).unwrap();
    state.id_seq = 5;
    let ack = write_candidate(&tx, &state, 1).unwrap();
    assert_eq!(ack.revision, 3);
    assert!(matches!(Store::load(d.path(), "p"), LoadResult::Loaded { state, commit_id, .. } if state.id_seq == 5 && ack.commit_id == commit_id));
    state.id_seq = 6;
    assert_eq!(write_candidate(&tx, &state, 3).unwrap().revision, 4);
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn unknown_commit_rejects_same_revision_with_different_id_or_payload() {
    let d = tempfile::tempdir().unwrap();
    let (mut store, state) = Store::initialize(d.path(), "dep", "p", 1 << 20).unwrap();
    store.fail_directory_syncs = 1;
    assert!(matches!(store.commit(&state, 1), Err(CommitError::Unknown(_))));
    let path = Store::state_path(d.path());
    let original = std::fs::read(&path).unwrap();
    let mut env: serde_json::Value = serde_json::from_slice(&original).unwrap();
    env["commit_id"] = "different".into();
    std::fs::write(&path, serde_json::to_vec(&env).unwrap()).unwrap();
    assert!(store.resolve_unknown().unwrap_err().contains("does not match"));
    assert_eq!(store.revision(), 1);
    assert!(store.unknown().is_some());

    let mut env: serde_json::Value = serde_json::from_slice(&original).unwrap();
    env["payload"]["id_seq"] = 9.into();
    let raw = serde_json::to_vec(&env["payload"]).unwrap();
    env["payload_bytes"] = raw.len().into();
    env["payload_sha256"] = crate::util::sha256_hex(&raw).into();
    std::fs::write(&path, serde_json::to_vec(&env).unwrap()).unwrap();
    assert!(store.resolve_unknown().unwrap_err().contains("does not match"));
    assert!(store.unknown().is_some());
    std::fs::write(path, original).unwrap();
    assert_eq!(store.resolve_unknown().unwrap(), 2);
    assert!(store.unknown().is_none());
}
