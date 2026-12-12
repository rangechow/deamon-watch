//! Embedded successor with an explicitly acknowledged writer, no OS manager needed.
use super::*;
use crate::app::{Core, Manager, ManagerIdent, op_view};
use crate::config::{LoadOptions, load};
use crate::store::model::{Source, State};
use crate::store::{CommitAck, CommitError, CommitRequest};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

fn successor() -> (tempfile::TempDir, M, mpsc::Receiver<CommitRequest>, Handoff) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("receipts")).unwrap();
    let file = dir.path().join("config.yaml");
    std::fs::write(
        &file,
        "schema_version: 2\nproject_id: p\nservices:\n  a: {mode: foreground, foreground: {run: {command: [/bin/true]}}}\n",
    )
    .unwrap();
    let candidate = load(&LoadOptions {
        files: vec![file],
        base_env: Default::default(),
    })
    .unwrap();
    let handoff = Handoff {
        apply_op: "op-1".into(),
        nonce: "test-nonce".into(),
        lock_fds: None,
    };
    let mut state = State::new("dep", "p", "store");
    state.operations.push(Operation {
        id: handoff.apply_op.clone(),
        request_id: None,
        source: Source::ManagerExit,
        action: Action::Apply,
        targets: vec![],
        groups: vec![],
        config_revision: "old".into(),
        run_id: "old-run".into(),
        created_ms: 1,
        deadline_ms: i64::MAX,
        ended_ms: None,
        phase: Phase::Cleaning,
        outcome: None,
        result_pending: false,
        items: vec![],
        steps: vec![],
        cancel_requested: false,
        attempt_id: None,
        origin_session_id: None,
        params: Default::default(),
        launch_args: Default::default(),
        error: None,
        extra: json!({
            "stage":"awaiting_handoff", "nonce":handoff.nonce,
            "launch_mode":"detached", "handoff_kind":"process_exit",
            "apply":{"candidate_digest":candidate.candidate_digest,"old_run_id":"old-run"},
        }),
    });
    let core = Core {
        reloading: false,
        bootstrapping: false,
        cfg: Arc::new(candidate.config.clone()),
        candidate: Arc::new(candidate),
        state,
        rt: Default::default(),
        restricted: None,
        view_rev: 0,
        mutation_seq: 0,
        commits_in_flight: 0,
        snapshot_bytes: 0,
        exiting: None,
        state_revision: 1,
    };
    let ident = ManagerIdent {
        deployment_id: "dep".into(),
        deployment_scope: "test".into(),
        project_id: "p".into(),
        store_id: "store".into(),
        manager_run_id: "new-run".into(),
        launch_mode: LaunchMode::Detached,
        pid: std::process::id() as i32,
        process_identity: None,
        build_version: env!("CARGO_PKG_VERSION").into(),
        state_dir: dir.path().to_path_buf(),
        deployment_root: dir.path().to_path_buf(),
        read_socket: dir.path().join("read.sock"),
        control_socket: dir.path().join("control.sock"),
        uid: crate::platform::current_uid(),
        started_ms: now_ms(),
    };
    let (tx, rx) = mpsc::channel();
    (dir, Manager::new(core, tx, ident, Default::default()), rx, handoff)
}

fn run(m: &M, handoff: Handoff) -> tokio::task::JoinHandle<()> {
    let m = m.clone();
    tokio::spawn(async move { complete_handoff(&m, &handoff).await })
}

fn confirm(req: CommitRequest) {
    req.reply
        .send(Ok(CommitAck {
            revision: req.expected_revision + 1,
            commit_id: "handoff-commit".into(),
            payload_bytes: 100,
        }))
        .unwrap();
}

fn assert_unpublished(m: &M) {
    let c = m.lock();
    let op = &c.state.operations[0];
    assert!(!op.is_terminal());
    let view = op_view(op);
    assert!(view["outcome"].is_null());
    assert_ne!(view["extra"]["stage"], "applied");
    assert_ne!(view["phase"], "terminal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn success_is_hidden_until_ack_and_receipt_and_bound_to_original_handoff() {
    let (dir, m, rx, h) = successor();
    m.hooks().arm("apply_result_before_receipt");
    let task = run(&m, h);
    let req = rx.recv_timeout(TIMEOUT).unwrap();
    let durable = req.state.clone();
    assert_unpublished(&m);
    confirm(req);
    assert!(m.hooks().wait_arrived("apply_result_before_receipt", 1, TIMEOUT));
    assert_unpublished(&m);
    assert!(Store::read_receipt(dir.path(), "apply-op-1").is_none());
    assert!(interrupted_publications(&m)[0].1.is_err());
    m.hooks().release("apply_result_before_receipt");
    task.await.unwrap();
    let op = m.lock().state.operations[0].clone();
    assert!(op.is_terminal());
    assert_eq!(op.outcome, Some(Outcome::Success));
    assert_eq!(op.extra["stage"], "applied");
    let mut rec = Store::read_receipt(dir.path(), "apply-op-1").unwrap();
    assert_eq!(rec["state_revision"], 2);
    assert_eq!(rec["commit_id"], "handoff-commit");
    // The on-disk operation at the crash boundary is resolved only by the
    // receipt for this exact deployment, store, run, candidate and nonce.
    m.lock().state = durable;
    assert!(interrupted_publications(&m)[0].1.is_ok());
    rec["new_run_id"] = json!("unrelated-run");
    Store::publish_receipt(dir.path(), "apply-op-1", &rec).unwrap();
    assert!(interrupted_publications(&m)[0].1.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_handoff_snapshot_never_writes_a_success_receipt() {
    let (dir, m, rx, h) = successor();
    let task = run(&m, h);
    let req = rx.recv_timeout(TIMEOUT).unwrap();
    req.reply.send(Err(CommitError::Rejected("injected".into()))).unwrap();
    task.await.unwrap();
    let op = m.lock().state.operations[0].clone();
    assert!(op.is_terminal());
    assert_eq!(op.outcome, Some(Outcome::Unknown));
    assert!(op.error.unwrap().contains("durably saved"));
    assert!(Store::read_receipt(dir.path(), "apply-op-1").is_none());
    assert!(m.is_restricted().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_receipt_is_recorded_instead_of_publishing_success() {
    let (dir, m, rx, h) = successor();
    std::fs::create_dir(dir.path().join("receipts/apply-op-1.json")).unwrap();
    let task = run(&m, h);
    confirm(rx.recv_timeout(TIMEOUT).unwrap());
    let failure = rx.recv_timeout(TIMEOUT).unwrap();
    assert_unpublished(&m);
    assert_eq!(failure.state.operations[0].outcome, Some(Outcome::Unknown));
    confirm(failure);
    task.await.unwrap();
    let op = m.lock().state.operations[0].clone();
    assert!(op.is_terminal());
    assert_eq!(op.outcome, Some(Outcome::Unknown));
    assert!(op.error.unwrap().contains("receipt publication failed"));
    assert!(op.extra["applied_candidate"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_nonce_or_wrong_candidate_does_not_verify_a_successor() {
    for mismatch in ["nonce", "candidate", "mode", "old_run"] {
        let (dir, m, rx, mut h) = successor();
        {
            let mut c = m.lock();
            let extra = &mut c.state.operations[0].extra;
            match mismatch {
                "nonce" => h.nonce = "unrelated".into(),
                "candidate" => extra["apply"]["candidate_digest"] = json!("other"),
                "mode" => extra["handoff_kind"] = json!("exec_replacement"),
                _ => extra["apply"]["old_run_id"] = json!("wrong-run"),
            }
        }
        let task = run(&m, h);
        let req = rx.recv_timeout(TIMEOUT).unwrap();
        assert_unpublished(&m);
        assert_eq!(req.state.operations[0].outcome, Some(Outcome::Failed));
        confirm(req);
        tokio::time::timeout(TIMEOUT, task).await.unwrap().unwrap();
        let op = m.lock().state.operations[0].clone();
        assert!(op.is_terminal());
        assert_eq!(op.outcome, Some(Outcome::Failed), "{mismatch}");
        assert_eq!(op.extra["stage"], "handoff_failed");
        assert!(Store::read_receipt(dir.path(), "apply-op-1").is_none());
    }
}
