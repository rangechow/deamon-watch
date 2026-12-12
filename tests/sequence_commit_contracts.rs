//! Deterministic writer failures at sequence admission and stage boundaries.
//!
//! The manager is embedded without serve(), sockets or a machine lease. Its writer keeps the
//! last acknowledged snapshot and rejects one selected candidate, exercising the production
//! commit/rollback paths without filesystem timing races or production fault switches.

use dw::app::{Core, M, Manager, ManagerIdent, ops};
use dw::config::{self, LoadOptions};
use dw::store::model::*;
use dw::store::{CommitAck, CommitError, CommitRequest};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum Fault {
    RejectStart,
    UnknownStop,
    Admission,
    LifecyclePreparation,
    CompletedStage,
}

impl Fault {
    fn matches(self, state: &State) -> bool {
        state.operations.iter().any(|op| {
            if matches!(self, Self::RejectStart) {
                return op.action == Action::Start;
            }
            if matches!(self, Self::UnknownStop) {
                return op.action == Action::Stop;
            }
            if !matches!(op.action, Action::Sequence(_)) {
                return false;
            }
            match self {
                Self::RejectStart | Self::UnknownStop => unreachable!(),
                Self::Admission => op.phase == Phase::Queued,
                Self::LifecyclePreparation => op.extra["stage_running"]["kind"] == "operation",
                Self::CompletedStage => op.extra["stages"][0]["outcome"] == "success" && op.extra["stage_running"].is_null(),
            }
        })
    }
}

struct WriterState {
    fault: Option<Fault>,
    rejected: Option<State>,
    committed: State,
    revision: u64,
}

struct Harness {
    dir: tempfile::TempDir,
    m: M,
    rt: tokio::runtime::Runtime,
    writer: Arc<Mutex<WriterState>>,
}

impl Harness {
    fn new(fault: Fault) -> Self {
        let _ = dw::exec::GATE_EXE.set(PathBuf::from(env!("CARGO_BIN_EXE_dw")));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("invocations")).unwrap();
        let file = dir.path().join("config.yaml");
        std::fs::write(
            &file,
            r#"schema_version: 2
project_id: sequence_commit
services:
  svc:
    mode: foreground
    foreground:
      run:
        command: [/bin/sh, -c, 'touch start_ran; exec /bin/sleep 120']
      stop_timeout: 100ms
    recovery: {enabled: false}
  other:
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '120']}, stop_timeout: 100ms}
    recovery: {enabled: false}
actions:
  first:
    targets_from: runtime
    steps: [{command: [/bin/sh, -c, 'touch first_ran']}]
  second:
    targets_from: runtime
    steps: [{command: [/bin/sh, -c, 'touch second_ran']}]
sequences:
  start_seq:
    stages: [{operation: start}]
  tasks_seq:
    on_stage_failure: continue
    stages: [{task: first}, {task: second}]
"#,
        )
        .unwrap();
        let candidate = config::load(&LoadOptions::from_process_env(vec![file])).unwrap();
        let mut state = State::new("sequence_commit", "sequence_commit", "sequence_commit");
        for sid in ["svc", "other"] {
            let mut service = dw::app::register_service(&mut state, sid, config::Mode::Foreground, 0);
            service.desired = Desired::Stopped;
            state.services.insert(sid.into(), service);
        }
        // Shared suppressions verify that undo restores only this stage's target membership,
        // without losing unrelated targets or an unrelated kind of pause.
        let targets: BTreeSet<_> = state.services.values().map(|s| s.uid.clone()).collect();
        for (index, kind) in [
            SuppressionKind::Cancel,
            SuppressionKind::GroupFailure,
            SuppressionKind::ManagerExit,
            SuppressionKind::UserPause,
        ]
        .into_iter()
        .enumerate()
        {
            state.suppressions.push(Suppression {
                id: format!("previous-{index}"),
                kind,
                root_operation_id: None,
                targets: targets.clone(),
                reason: "pre-existing control state".into(),
                created_ms: 1,
            });
        }
        let writer = Arc::new(Mutex::new(WriterState {
            fault: Some(fault),
            rejected: None,
            committed: state.clone(),
            revision: 0,
        }));
        let (tx, rx) = std::sync::mpsc::channel::<CommitRequest>();
        let writer_thread = writer.clone();
        std::thread::spawn(move || {
            while let Ok(request) = rx.recv() {
                let result = {
                    let mut writer = writer_thread.lock().unwrap();
                    if request.expected_revision != writer.revision {
                        Err(CommitError::Rejected("unexpected writer revision".into()))
                    } else if writer.fault.is_some_and(|fault| fault.matches(&request.state)) {
                        let fault = writer.fault.take().unwrap();
                        writer.rejected = Some(request.state);
                        if matches!(fault, Fault::UnknownStop) {
                            Err(CommitError::Unknown("directory sync pending".into()))
                        } else {
                            Err(CommitError::Rejected(format!("injected {fault:?} failure")))
                        }
                    } else {
                        writer.revision += 1;
                        writer.committed = request.state;
                        Ok(CommitAck {
                            revision: writer.revision,
                            commit_id: format!("memory-{}", writer.revision),
                            payload_bytes: 0,
                        })
                    }
                };
                let _ = request.reply.send(result);
            }
        });
        let core = Core {
            reloading: false,
            bootstrapping: false,
            cfg: Arc::new(candidate.config.clone()),
            candidate: Arc::new(candidate),
            state,
            rt: BTreeMap::new(),
            restricted: None,
            view_rev: 0,
            mutation_seq: 0,
            commits_in_flight: 0,
            snapshot_bytes: 0,
            exiting: None,
            state_revision: 0,
        };
        let ident = ManagerIdent {
            deployment_id: "sequence_commit".into(),
            deployment_scope: "isolated-test".into(),
            project_id: "sequence_commit".into(),
            store_id: "sequence_commit".into(),
            manager_run_id: "sequence_commit".into(),
            launch_mode: LaunchMode::Detached,
            pid: std::process::id() as i32,
            process_identity: None,
            build_version: env!("CARGO_PKG_VERSION").into(),
            state_dir: dir.path().to_path_buf(),
            deployment_root: dir.path().to_path_buf(),
            read_socket: dir.path().join("unused-read.sock"),
            control_socket: dir.path().join("unused-control.sock"),
            uid: dw::platform::current_uid(),
            started_ms: dw::util::now_ms(),
        };
        let m = Manager::new(core, tx, ident, std::env::vars().collect());
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        Self { dir, m, rt, writer }
    }

    fn submit(&self, name: &str) -> ops::Admission {
        self.rt.block_on(ops::admit(
            &self.m,
            ops::Internal {
                action: Action::Sequence(name.into()),
                source: Source::Manual,
                targets: vec!["svc".into()],
                attempt: false,
                params: BTreeMap::new(),
                extra: serde_json::Value::Null,
            },
            Some("sequence-request".into()),
            None,
            None,
        ))
    }

    fn terminal(&self, id: &str) -> Operation {
        self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let op = self.m.lock().state.op(id).unwrap().clone();
                    let budget = self.m.budget.report()[&dw::app::budget::Class::Completion];
                    if op.is_terminal() && budget.used == 0 && budget.reserved == 0 {
                        return op;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("operation did not finish")
        })
    }

    fn retry_storage(&self) {
        self.rt.block_on(self.m.storage_retry()).unwrap();
        assert!(self.m.lock().restricted.is_none());
    }

    fn committed(&self) -> State {
        self.writer.lock().unwrap().committed.clone()
    }

    fn rejected(&self) -> State {
        self.writer.lock().unwrap().rejected.clone().expect("the selected commit must have failed")
    }

    fn marker(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }

    fn assert_released(&self) {
        let c = self.m.lock();
        assert!(c.rt.get("svc").and_then(|r| r.claim.as_ref()).is_none());
        assert!(c.state.suppressions.iter().all(|s| s.kind != SuppressionKind::TaskPause));
        let budget = self.m.budget.report()[&dw::app::budget::Class::Completion];
        assert_eq!((budget.used, budget.reserved), (0, 0));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.m.shutdown.cancel();
        for token in self.m.op_cancel.lock().unwrap().values() {
            token.cancel();
        }
        // Failures must not leak a process if a regression accidentally releases a gate.
        let c = self.m.lock();
        for instance in c.state.services.values().filter_map(|s| s.instance.as_ref()) {
            let _ = dw::platform::signal_verified(instance.pid, &instance.os_identity, libc::SIGKILL);
        }
        for executor in c.state.operations.iter().flat_map(|o| &o.steps).filter_map(|s| s.executor.as_ref()) {
            if let Some(identity) = &executor.os_identity {
                let _ = dw::platform::signal_verified(executor.pid, identity, libc::SIGKILL);
            }
        }
    }
}

fn accepted(admission: ops::Admission) -> String {
    match admission {
        ops::Admission::Accepted { operation_id } => operation_id,
        other => panic!("expected accepted operation: {other:?}"),
    }
}

#[test]
fn rejected_sequence_admission_rolls_back_pause_claim_and_request() {
    let h = Harness::new(Fault::Admission);
    let before = h.m.lock().state.clone();
    let admission = h.submit("tasks_seq");
    assert!(
        matches!(admission, ops::Admission::Rejected { ref code, .. } if code == "storage_unavailable"),
        "{admission:?}"
    );
    let attempted = h.rejected();
    assert!(attempted.suppressions.iter().any(|s| s.kind == SuppressionKind::TaskPause));
    h.assert_released();
    {
        let c = h.m.lock();
        assert!(c.state.operations.is_empty());
        assert!(c.state.requests.is_empty());
        assert_eq!(c.state.suppressions, before.suppressions);
        assert_eq!(c.state.services, before.services);
    }
    assert!(!h.marker("first_ran"));
    h.retry_storage();
    assert!(h.committed().operations.is_empty());
    assert_eq!(h.committed().suppressions, before.suppressions);
    // Reusing the same request after a proven rejection must execute normally, rather than
    // attaching to a phantom operation or conflicting with a leaked claim.
    let id = accepted(h.submit("tasks_seq"));
    assert_eq!(h.terminal(&id).outcome, Some(Outcome::Success));
    assert!(h.marker("first_ran") && h.marker("second_ran"));
    h.assert_released();
}

#[test]
fn rejected_lifecycle_boundary_restores_intent_and_suppressions_before_storage_retry() {
    let h = Harness::new(Fault::LifecyclePreparation);
    let before = h.m.lock().state.clone();
    let id = accepted(h.submit("start_seq"));
    let op = h.terminal(&id);
    assert_eq!(op.outcome, Some(Outcome::Unknown), "{op:?}");
    let attempted = h.rejected();
    assert_eq!(attempted.services["svc"].desired, Desired::Running);
    assert_eq!(attempted.services["svc"].intent_revision, before.services["svc"].intent_revision + 1);
    assert_eq!(attempted.op(&id).unwrap().extra["lifecycle_started"], true);
    {
        let c = h.m.lock();
        assert_eq!(c.state.services, before.services);
        assert_eq!(c.state.suppressions, before.suppressions);
        assert!(c.state.op(&id).unwrap().extra["lifecycle_started"].is_null());
        assert!(c.state.op(&id).unwrap().extra["stage_running"].is_null());
    }
    assert!(op.steps.is_empty(), "no start executor may be prepared before its intent commits");
    assert!(!h.marker("start_ran"));
    h.assert_released();
    h.retry_storage();
    let saved = h.committed();
    assert_eq!(saved.services, before.services);
    assert_eq!(saved.suppressions, before.suppressions);
    assert!(saved.op(&id).unwrap().extra["lifecycle_started"].is_null());
    assert!(!h.marker("start_ran"), "storage recovery must not publish an uncommitted start intent");
}

#[test]
fn rejected_completed_stage_checkpoint_never_releases_the_next_stage() {
    let h = Harness::new(Fault::CompletedStage);
    let id = accepted(h.submit("tasks_seq"));
    let op = h.terminal(&id);
    assert_eq!(op.outcome, Some(Outcome::Unknown), "{op:?}");
    let rejected = h.rejected();
    assert_eq!(rejected.op(&id).unwrap().extra["stages"][0]["outcome"], "success");
    assert!(h.marker("first_ran"));
    assert!(!h.marker("second_ran"), "continue policy must not bypass an unconfirmed checkpoint");
    assert_eq!(op.steps.len(), 1, "the next stage must not even prepare a command");
    h.assert_released();
    h.retry_storage();
    let saved = h.committed();
    let saved_op = saved.op(&id).unwrap();
    assert!(saved_op.is_terminal());
    assert_eq!(saved_op.outcome, Some(Outcome::Unknown));
    assert_eq!(saved_op.extra["stages"][0]["outcome"], "success");
    assert!(!h.marker("second_ran"), "storage recovery must not resume an unfinished sequence");
}

fn request(action: &str) -> ops::SubmitReq {
    ops::SubmitReq {
        action: action.into(),
        targets: vec!["svc".into()],
        request_id: Some("1:paused".into()),
        ..Default::default()
    }
}

fn submit_async(h: &Harness, req: ops::SubmitReq) -> tokio::task::JoinHandle<ops::Admission> {
    let m = h.m.clone();
    h.rt.spawn(async move { ops::submit(&m, req, Source::Manual).await })
}

#[test]
fn detached_submitter_does_not_strand_a_queued_operation() {
    let h = Harness::new(Fault::Admission);
    h.writer.lock().unwrap().fault = None;
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let req = request("stop");
    let submitter = submit_async(&h, req.clone());
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 1, Duration::from_secs(3)));
    submitter.abort();
    assert!(h.rt.block_on(submitter).unwrap_err().is_cancelled());
    let retry = submit_async(&h, req.clone());
    let merged = submit_async(
        &h,
        ops::SubmitReq {
            request_id: Some("1:second".into()),
            ..req
        },
    );
    std::thread::sleep(Duration::from_millis(50));
    let premature = retry.is_finished() || merged.is_finished();
    hooks.release(dw::app::hooks::COMMIT);
    assert!(!premature, "neither dedupe nor merging may acknowledge an uncommitted operation");
    let ops::Admission::Existing { operation_id } = h.rt.block_on(retry).unwrap() else {
        panic!("missing accepted operation")
    };
    assert!(matches!(h.rt.block_on(merged).unwrap(), ops::Admission::MergedInto { operation_id: id } if id == operation_id));
    assert_eq!(h.terminal(&operation_id).outcome, Some(Outcome::Success));
    let c = h.m.lock();
    assert_eq!(c.state.operations.len(), 1);
    assert!(c.rt["svc"].claim.is_none());
    assert_eq!(c.commits_in_flight, 0);
}

#[test]
fn duplicate_waits_for_the_same_failed_admission() {
    let h = Harness::new(Fault::Admission);
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let req = request("sequence:start_seq");
    let first = submit_async(&h, req.clone());
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 1, Duration::from_secs(3)));
    let retry = submit_async(&h, req);
    std::thread::sleep(Duration::from_millis(50));
    let premature = retry.is_finished();
    hooks.release(dw::app::hooks::COMMIT);
    assert!(!premature);
    for call in [first, retry] {
        let result = h.rt.block_on(call).unwrap();
        assert!(
            matches!(&result, ops::Admission::Rejected{ code, .. } if code == "storage_unavailable"),
            "{result:?}"
        );
    }
    let c = h.m.lock();
    assert!(c.state.requests.is_empty() && c.state.operations.is_empty());
    assert!(c.rt["svc"].claim.is_none());
}

#[test]
fn slow_ack_bounds_snapshots_and_keeps_stop_capacity() {
    let h = Harness::new(Fault::Admission);
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let tasks: Vec<_> = (0..32)
        .map(|_| {
            let m = h.m.clone();
            h.rt.spawn(async move { m.persist(|c| c.state.id_seq += 1).await })
        })
        .collect();
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 3, Duration::from_secs(3)));
    let stop = submit_async(&h, request("stop"));
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 4, Duration::from_secs(3)));
    std::thread::sleep(Duration::from_millis(50));
    let outstanding = h.m.lock().commits_in_flight;
    let reserved = h.m.lock().state.requests.contains_key("1:paused");
    hooks.release(dw::app::hooks::COMMIT);
    assert_eq!(outstanding, 4);
    assert!(reserved, "stop needs a separate commit slot");
    for task in tasks {
        h.rt.block_on(task).unwrap().unwrap();
    }
    let ops::Admission::Accepted { operation_id } = h.rt.block_on(stop).unwrap() else {
        panic!("stop refused")
    };
    h.terminal(&operation_id);
    assert!(h.m.is_restricted().is_none());
}

#[test]
fn unknown_stop_keeps_stop_intent_and_request_identity_without_dispatch() {
    let h = Harness::new(Fault::UnknownStop);
    h.m.lock().state.services.get_mut("svc").unwrap().desired = Desired::Running;
    let req = request("stop");
    for _ in 0..2 {
        let result = h.rt.block_on(ops::submit(&h.m, req.clone(), Source::Manual));
        assert!(matches!(&result,ops::Admission::Rejected{code,..} if code=="storage_unavailable"), "{result:?}");
    }
    assert!(h.m.is_restricted().is_some());
    h.rt.block_on(h.m.storage_retry()).unwrap();
    let ops::Admission::Existing { operation_id } = h.rt.block_on(ops::submit(&h.m, req, Source::Manual)) else {
        panic!("lost original request")
    };
    let c = h.m.lock();
    let op = c.state.op(&operation_id).unwrap();
    assert_eq!(op.outcome, Some(Outcome::Unknown));
    assert!(op.is_terminal() && op.steps.is_empty());
    assert_eq!(c.state.services["svc"].desired, Desired::Stopped);
    assert!(c.rt["svc"].claim.is_none());
    assert_eq!(c.state, h.writer.lock().unwrap().committed);
}

#[test]
fn stop_preempts_a_launch_waiting_for_writer_capacity() {
    use dw::app::budget::Class;
    let h = Harness::new(Fault::Admission);
    let hooks = h.m.test_hooks();
    let writes = occupy_writer(&h);
    let launch = submit_async(
        &h,
        ops::SubmitReq {
            request_id: Some("1:start".into()),
            ..request("start")
        },
    );
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while h.m.budget.report()[&Class::Control].used == 0 {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
    let stop = submit_async(&h, request("stop"));
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 4, Duration::from_secs(2)));
    hooks.release(dw::app::hooks::COMMIT);
    for write in writes {
        h.rt.block_on(write).unwrap().unwrap();
    }
    let answer = h.rt.block_on(launch).unwrap();
    assert!(matches!(&answer,ops::Admission::Rejected{code,..} if code=="superseded"), "{answer:?}");
    let ops::Admission::Accepted { operation_id } = h.rt.block_on(stop).unwrap() else {
        panic!("stop refused")
    };
    h.terminal(&operation_id);
    assert_eq!(h.m.budget.report()[&Class::Control].used, 0);
    assert_eq!(h.m.lock().state.operations.len(), 1);
    assert_eq!(h.m.lock().state.services["svc"].desired, Desired::Stopped);
}

#[test]
fn storage_reopens_only_after_changes_during_retry_are_durable() {
    let h = Harness::new(Fault::Admission);
    assert!(matches!(h.submit("start_seq"), ops::Admission::Rejected { .. }));
    let m = h.m.clone();
    let hooks = m.test_hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let retry = h.rt.spawn(async move { m.storage_retry().await });
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 1, Duration::from_secs(2)));
    assert!(h.rt.block_on(h.m.persist(|c| c.state.id_seq += 1)).is_err());
    hooks.release(dw::app::hooks::COMMIT);
    assert!(h.rt.block_on(retry).unwrap().is_err());
    assert!(h.m.is_restricted().is_some());
    h.rt.block_on(h.m.storage_retry()).unwrap();
    assert!(h.m.is_restricted().is_none());
    assert_eq!(h.m.lock().state, h.writer.lock().unwrap().committed);
}

#[test]
fn overlapping_refusals_restore_intent_in_reverse_order() {
    let h = Harness::new(Fault::RejectStart);
    let before = h.m.lock().state.services["svc"].clone();
    let hooks = h.m.test_hooks();
    hooks.arm("commit_ack:1");
    hooks.arm("commit_ack:2");
    let start = submit_async(
        &h,
        ops::SubmitReq {
            request_id: Some("1:first".into()),
            ..request("start")
        },
    );
    assert!(hooks.wait_arrived("commit_ack:1", 1, Duration::from_secs(2)));
    let stop = submit_async(&h, request("stop"));
    assert!(hooks.wait_arrived("commit_ack:2", 1, Duration::from_secs(2)));
    hooks.release("commit_ack:1");
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while h.m.is_restricted().is_none() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
    hooks.release("commit_ack:2");
    for call in [start, stop] {
        assert!(matches!(h.rt.block_on(call).unwrap(),ops::Admission::Rejected{code,..} if code=="storage_unavailable"));
    }
    h.retry_storage();
    assert_eq!(h.committed().services["svc"], before);
    assert!(h.committed().requests.is_empty());
    h.assert_released();
}

fn occupy_writer(h: &Harness) -> Vec<tokio::task::JoinHandle<Result<(), String>>> {
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let writes: Vec<_> = (0..3)
        .map(|_| {
            let m = h.m.clone();
            h.rt.spawn(async move { m.persist(|c| c.state.id_seq += 1).await })
        })
        .collect();
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 3, Duration::from_secs(2)));
    writes
}

#[test]
fn one_unexpected_exit_is_reconsidered_after_writer_pressure() {
    let h = Harness::new(Fault::Admission);
    {
        let mut c = h.m.lock();
        let recovery = &mut Arc::make_mut(&mut c.cfg).services.get_mut("svc").unwrap().recovery;
        recovery.enabled = true;
        recovery.max_attempts = 2;
        let svc = c.state.services.get_mut("svc").unwrap();
        svc.desired = Desired::Running;
        svc.budget.limit = 2;
        c.state.suppressions.clear();
        c.rt("svc").obs.liveness = dw::app::Live::Absent;
    }
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::RUN_OP);
    let writes = occupy_writer(&h);
    h.rt.block_on(dw::app::observe::reconsider(&h.m, "svc"));
    assert!(h.m.lock().state.operations.is_empty());
    hooks.release(dw::app::hooks::COMMIT);
    for write in writes {
        h.rt.block_on(write).unwrap().unwrap();
    }
    assert!(hooks.wait_arrived(dw::app::hooks::RUN_OP, 1, Duration::from_secs(2)));
    let c = h.m.lock();
    assert_eq!(c.state.operations.len(), 1);
    assert_eq!(c.state.operations[0].source, Source::Recovery);
}

#[test]
fn one_exit_signal_survives_full_writer() {
    let h = Harness::new(Fault::Admission);
    let hooks = h.m.test_hooks();
    hooks.arm(dw::app::hooks::RUN_OP);
    let writes = occupy_writer(&h);
    let stop = submit_async(&h, request("stop"));
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 4, Duration::from_secs(2)));
    hooks.arm("signal_waiting_for_storage");
    let m = h.m.clone();
    let signal = h.rt.spawn(async move { dw::app::lifecycle::begin_signal_exit(&m).await });
    assert!(hooks.wait_arrived("signal_waiting_for_storage", 1, Duration::from_secs(2)));
    hooks.release("signal_waiting_for_storage");
    assert!(!signal.is_finished());
    hooks.release(dw::app::hooks::COMMIT);
    for write in writes {
        h.rt.block_on(write).unwrap().unwrap();
    }
    accepted(h.rt.block_on(stop).unwrap());
    let exit = accepted(h.rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), signal).await.unwrap().unwrap() }));
    assert_eq!(h.m.lock().exiting, Some(exit));
}
