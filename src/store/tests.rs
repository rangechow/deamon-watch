use super::*;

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
