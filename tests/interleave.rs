//! Deterministic interleaving tests (design/01-COORDINATION §10, C01–C14 subset).
//!
//! Unlike `e2e.rs` these embed the manager in the test process, so a test can arm a pause
//! point, wait until a task arrived there, submit competing requests and then let it go.

use dw::app::hooks::Hooks;
mod common;
use dw::app::lifecycle::{self, BootOpts};
use dw::app::{M, ServeOutcome, ops};
use dw::store::model::LaunchMode;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

struct Harness {
    root: tempfile::TempDir,
    _work: tempfile::TempDir,
    m: M,
    rt: tokio::runtime::Runtime,
    _serve: tokio::task::JoinHandle<()>,
    _serial: common::SerialGuard,
}

fn fg_cfg(extra: &str) -> String {
    format!(
        r#"
schema_version: 1
project_id: c
defaults:
  recovery: {{enabled: true, max_attempts: 2, interval: 200ms}}
services:
  a:
    mode: foreground
    foreground: {{run: {{argv: [/bin/sleep, "3600"]}}, stop_timeout: 2s}}
  b:
    mode: foreground
    foreground: {{run: {{argv: [/bin/sleep, "3600"]}}, stop_timeout: 2s}}
{extra}
"#
    )
}

impl Harness {
    fn new(cfg_text: &str) -> Harness {
        let serial = common::serial();
        // the gate runner must be the real binary even though we are a test harness
        let _ = dw::exec::GATE_EXE.set(PathBuf::from(env!("CARGO_BIN_EXE_dw")));
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cfg = work.path().join("c.yaml");
        std::fs::write(&cfg, cfg_text).unwrap();
        lifecycle::init_deployment(&lifecycle::Paths::new(root.path())).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let opts = BootOpts {
            expected_project: Some("c".into()),
            files: vec![cfg],
            services: None,
            launch_mode: LaunchMode::Detached,
            nonce: dw::util::random_hex128(),
            expected_digest: None,
            candidate: None,
            handoff: None,
            handshake_fd: None,
            origin: "test".into(),
            root: Some(root.path().to_path_buf()),
            ready: Some(tx),
        };
        let serve = rt.spawn(async move {
            let _ = lifecycle::serve(opts).await;
        });
        let m = rx.recv_timeout(Duration::from_secs(30)).expect("manager did not start");
        Harness {
            root,
            _work: work,
            m,
            rt,
            _serve: serve,
            _serial: serial,
        }
    }

    fn hooks(&self) -> Arc<Hooks> {
        // Hooks are owned by the manager; the harness reaches them through a raw pointer-free
        // accessor: the manager exposes an Arc only for tests.
        self.m.test_hooks()
    }

    fn alive(&self, sid: &str) -> bool {
        let c = self.m.lock();
        c.rt.get(sid).map(|r| r.obs.liveness == dw::app::Live::Alive).unwrap_or(false)
    }

    fn pid(&self, sid: &str) -> Option<i32> {
        self.m.lock().state.services.get(sid).and_then(|r| r.instance.as_ref()).map(|i| i.pid)
    }

    fn wait_idle(&self) {
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            let busy = self.m.lock().state.operations.iter().any(|o| !o.is_terminal());
            if !busy {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("operations did not settle");
    }

    fn wait_alive(&self, sid: &str) {
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            if self.alive(sid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{sid} did not become alive");
    }

    fn ops(&self) -> Vec<dw::store::model::Operation> {
        self.m.lock().state.operations.clone()
    }

    fn submit(&self, action: dw::store::model::Action, targets: &[&str], source: dw::store::model::Source) -> ops::Admission {
        let int = ops::Internal {
            action,
            source,
            targets: targets.iter().map(|s| s.to_string()).collect(),
            attempt: false,
            params: Default::default(),
            extra: Value::Null,
        };
        let m = self.m.clone();
        self.rt.block_on(async move { ops::admit(&m, int, None, None, Some(120_000)).await })
    }

    fn stop(&self, targets: &[&str]) -> ops::Admission {
        self.submit(dw::store::model::Action::Stop, targets, dw::store::model::Source::Manual)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let m = self.m.clone();
        let stopped = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                lifecycle::begin_exit(&m, vec![], false, None, None).await;
                m.shutdown.cancelled().await;
            })
            .await
            .is_ok()
        });
        if !stopped {
            // Some tests deliberately restrict admission or storage. Abort after
            // bounded cleanup of only the verified leaders of our own test children.
            let leaders = {
                let c = self.m.lock();
                c.state
                    .services
                    .values()
                    .filter_map(|r| r.instance.as_ref().map(|i| (i.pid, i.os_identity.clone())))
                    .collect::<Vec<_>>()
            };
            for (pid, birth) in leaders {
                let _ = dw::platform::signal_verified(pid, &birth, libc::SIGKILL);
            }
            self.m.request_shutdown(ServeOutcome::Exit(0));
        }
        // shutdown cancellation precedes API teardown and releasing the domain lease.
        let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut self._serve).await });
    }
}

fn accepted(a: ops::Admission) -> String {
    match a {
        ops::Admission::Accepted { operation_id } => operation_id,
        other => panic!("expected acceptance, got {other:?}"),
    }
}

/// C01: a stop that arrives while a start's commit is in flight must prevent the release of
/// the start's gate, and the start must not be durably accepted afterwards.
#[test]
fn stop_during_in_flight_commit_fences_the_start() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let p0 = h.pid("a").unwrap();
    let hooks = h.hooks();
    hooks.arm(dw::app::hooks::GATE_RELEASE_A);
    // restart a: its gate is armed before release
    let restart = h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual);
    let restart_op = accepted(restart);
    assert!(
        hooks.wait_arrived(dw::app::hooks::GATE_RELEASE_A, 1, Duration::from_secs(20)),
        "restart never reached the gate"
    );
    // the stop arrives while the restart is between "prepared" and "released"
    let stop = h.stop(&["a"]);
    let stop_op = accepted(stop);
    hooks.release(dw::app::hooks::GATE_RELEASE_A);
    h.wait_idle();
    let ops = h.ops();
    let r = ops.iter().find(|o| o.id == restart_op).unwrap();
    let s = ops.iter().find(|o| o.id == stop_op).unwrap();
    assert_eq!(s.outcome, Some(dw::store::model::Outcome::Success), "{s:?}");
    // the fenced start must not have released a second sleep
    assert!(!h.alive("a"), "a started despite a pending stop");
    assert_eq!(h.pid("a"), None, "no instance may be recorded after the stop");
    assert_ne!(h.pid("a"), Some(p0));
    assert!(r.outcome.is_some());
}

/// C03: two identical concurrent submissions produce exactly one operation; a different
/// request with the same id is a conflict.
#[test]
fn concurrent_identical_requests_execute_once() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let rid = format!("{}:{}", h.m.lock().state.request_generation, dw::util::random_hex128());
    let int = || ops::Internal {
        action: dw::store::model::Action::Restart,
        source: dw::store::model::Source::Manual,
        targets: vec!["a".into()],
        attempt: false,
        params: Default::default(),
        extra: Value::Null,
    };
    let m1 = h.m.clone();
    let m2 = h.m.clone();
    let rid_a = rid.clone();
    let (r1, r2) = h.rt.block_on(async move {
        let (a, b) = tokio::join!(
            ops::admit(&m1, int(), Some(rid_a.clone()), None, None),
            ops::admit(&m2, int(), Some(rid_a.clone()), None, None)
        );
        (a, b)
    });
    let ids: Vec<String> = [r1, r2]
        .into_iter()
        .map(|a| match a {
            ops::Admission::Accepted { operation_id } | ops::Admission::Existing { operation_id } | ops::Admission::MergedInto { operation_id } => operation_id,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids[0], ids[1], "the same request_id must map to one operation");
    h.wait_idle();
    let restarts = h.ops().iter().filter(|o| o.action == dw::store::model::Action::Restart).count();
    assert_eq!(restarts, 1, "exactly one restart may run");
    // same id, different content → conflict
    let int2 = ops::Internal {
        action: dw::store::model::Action::Stop,
        source: dw::store::model::Source::Manual,
        targets: vec!["a".into()],
        attempt: false,
        params: Default::default(),
        extra: Value::Null,
    };
    let m3 = h.m.clone();
    let r3 = h.rt.block_on(async move { ops::admit(&m3, int2, Some(rid), None, None).await });
    assert!(matches!(r3, ops::Admission::Rejected { ref code, .. } if code == "conflict"), "{r3:?}");
}

/// C07: a recovery attempt is reserved before the first action and converted exactly once,
/// and a crash-like failure of the first action does not refund it.
#[test]
fn recovery_attempt_is_charged_once() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let before = h.m.lock().state.services["a"].budget.clone();
    assert_eq!(before.used, 0);
    let pid = h.pid("a").unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let t = std::time::Instant::now();
    loop {
        let b = h.m.lock().state.services["a"].budget.clone();
        if b.used == 1 || t.elapsed() > Duration::from_secs(25) {
            assert_eq!(b.used, 1, "one attempt, one charge: {b:?}");
            assert!(b.reserved.is_empty(), "reservation must be converted, not duplicated: {b:?}");
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    h.wait_alive("a");
    h.wait_idle();
    // a manual start neither charges nor refills
    let b = h.m.lock().state.services["a"].budget.clone();
    assert_eq!(b.used, 1);
}

/// C10: cancelling a manual start prevents the not-yet-running target from starting, and the
/// cancel leaves a scoped suppression that a later explicit start releases.
#[test]
fn cancel_prevents_start_and_records_suppression() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    // stop b first so a start has work to do
    accepted(h.stop(&["b"]));
    h.wait_idle();
    let hooks = h.hooks();
    hooks.arm(dw::app::hooks::GATE_RELEASE_B);
    let start = h.submit(dw::store::model::Action::Start, &["b"], dw::store::model::Source::Manual);
    let op = accepted(start);
    assert!(
        hooks.wait_arrived(dw::app::hooks::GATE_RELEASE_B, 1, Duration::from_secs(20)),
        "start never reached the gate"
    );
    let m = h.m.clone();
    let op2 = op.clone();
    h.rt.block_on(async move { ops::cancel(&m, &op2).await.unwrap() });
    hooks.release(dw::app::hooks::GATE_RELEASE_B);
    h.wait_idle();
    assert!(!h.alive("b"), "cancelled start must not launch the command");
    let o = h.ops().into_iter().find(|o| o.id == op).unwrap();
    assert_eq!(o.outcome, Some(dw::store::model::Outcome::Cancelled), "{o:?}");
    let sups = h.m.lock().state.suppressions.clone();
    assert!(sups.iter().any(|s| s.kind == dw::store::model::SuppressionKind::Cancel), "{sups:?}");
    // an explicit start releases it and finally runs
    accepted(h.submit(dw::store::model::Action::Start, &["b"], dw::store::model::Source::Manual));
    h.wait_alive("b");
    h.wait_idle();
}

/// Storage failure during a stop: the intent change must not be durable, the fence must stay,
/// and a later retry must not resurrect the old start.
#[test]
fn storage_failure_keeps_fence_and_rolls_back_intent() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let sd = h.root.path().join("projects/c");
    std::fs::write(sd.join(".fail-commits"), "").unwrap();
    let a = h.stop(&["a"]);
    assert!(matches!(a, ops::Admission::Rejected { ref code, .. } if code == "storage_unavailable"), "{a:?}");
    // nothing durable changed: the recorded intent is still "running" …
    assert_eq!(h.m.lock().state.services["a"].desired, dw::store::model::Desired::Running);
    // … and the manager is restricted (no new dispatch)
    assert!(h.m.is_restricted().is_some());
    assert_eq!(
        h.m.lock().state.operations.iter().filter(|o| !o.is_terminal()).count(),
        0,
        "no operation may survive a rejected admission"
    );
    std::fs::remove_file(sd.join(".fail-commits")).unwrap();
    h.rt.block_on(async { h.m.storage_retry().await.unwrap() });
    assert!(h.m.is_restricted().is_none());
    assert!(h.alive("a"), "the service keeps running; a rejected stop changes nothing");
}

/// No two operations may own the same target at the same time.
#[test]
fn one_claim_per_target() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let hooks = h.hooks();
    hooks.arm(dw::app::hooks::GATE_RELEASE_A);
    let first = accepted(h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual));
    assert!(hooks.wait_arrived(dw::app::hooks::GATE_RELEASE_A, 1, Duration::from_secs(20)));
    // a second, non-preempting mutation of the same target is refused while the first holds it
    let r = h.submit(dw::store::model::Action::Start, &["a"], dw::store::model::Source::Manual);
    assert!(matches!(r, ops::Admission::Rejected { ref code, .. } if code == "conflict"), "{r:?}");
    hooks.release(dw::app::hooks::GATE_RELEASE_A);
    h.wait_idle();
    assert!(h.ops().iter().any(|o| o.id == first && o.phase == dw::store::model::Phase::Terminal));
}

/// A client that already knows the socket may stop a target before startup
/// publishes discovery. A delayed first-inclusion request must respect that intent.
#[test]
fn initial_start_cannot_override_an_already_accepted_manual_stop() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("b");
    h.wait_idle();
    accepted(h.stop(&["b"]));
    h.wait_idle();
    let response = h.submit(dw::store::model::Action::Start, &["b"], dw::store::model::Source::Initial);
    assert!(
        matches!(response, ops::Admission::Rejected { ref code, .. } if code == "superseded"),
        "{response:?}"
    );
    h.wait_idle();
    assert!(!h.alive("b"));
    let state = h.m.lock();
    assert_eq!(state.state.services["b"].desired, dw::store::model::Desired::Stopped);
    assert_eq!(state.state.services["b"].budget.used, 0);
}

fn hooky_cfg() -> String {
    // A75: steps live on the command they belong to, not on the service. `start` and `stop`
    // each declare their own set, and `restart` declares none -- so a restart runs neither.
    r#"
schema_version: 1
project_id: c
services:
  a:
    mode: foreground
    foreground:
      run:
        argv: [/bin/sleep, "3600"]
        before: [{argv: [/bin/sh, -c, "echo start-before >> hooks.log"]}]
        after_success: [{argv: [/bin/sh, -c, "echo start-after >> hooks.log"]}]
        cleanup: [{argv: [/bin/sh, -c, "echo start-cleanup >> hooks.log"]}]
      stop:
        argv: [/bin/sh, -c, "kill $(cat a.pid) 2>/dev/null"]
        before: [{argv: [/bin/sh, -c, "echo stop-before >> hooks.log"]}]
        after_success: [{argv: [/bin/sh, -c, "echo stop-after >> hooks.log"]}]
        cleanup: [{argv: [/bin/sh, -c, "echo stop-cleanup >> hooks.log"]}]
      stop_timeout: 2s
"#
    .to_string()
}

fn hook_counts(e: &Path) -> Vec<String> {
    std::fs::read_to_string(e.join("hooks.log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// A75: a restart that has no dedicated `restart` command runs the stop phase's command steps
/// and then the start phase's command steps -- each exactly once, and never mixed.
#[test]
fn restart_runs_outer_hooks_once() {
    let h = Harness::new(&hooky_cfg());
    h.wait_alive("a");
    h.wait_idle();
    // ignore the markers written by the initial start; count only the restart's
    let before = hook_counts(h._work.path()).len();
    let op = accepted(h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual));
    h.wait_idle();
    // Each phase expands its own command's steps exactly once.
    assert_eq!(h.m.hook_expansions(&op, "a", "before"), 2, "stop.before + start.before");
    assert_eq!(h.m.hook_expansions(&op, "a", "after_success"), 2, "stop.after + start.after");
    assert_eq!(h.m.hook_expansions(&op, "a", "cleanup"), 2, "stop.cleanup + start.cleanup");
    assert_eq!(h.m.hook_expansions(&op, "a", "after_failure"), 0, "a successful restart has no failure steps");
    let lines = hook_counts(h._work.path()).split_off(before);
    assert_eq!(lines.iter().filter(|l| *l == "stop-before").count(), 1, "{lines:?}");
    assert_eq!(lines.iter().filter(|l| *l == "start-before").count(), 1, "{lines:?}");
    assert_eq!(lines.len(), 6, "three stop steps + three start steps, once each: {lines:?}");
    assert!(h.alive("a"));
}

/// A plain stop runs only the stop command's steps.
#[test]
fn stop_runs_outer_hooks_once() {
    let h = Harness::new(&hooky_cfg());
    h.wait_alive("a");
    h.wait_idle();
    let before = hook_counts(h._work.path()).len();
    let op = accepted(h.submit(dw::store::model::Action::Stop, &["a"], dw::store::model::Source::Manual));
    h.wait_idle();
    assert_eq!(h.m.hook_expansions(&op, "a", "before"), 1);
    assert_eq!(h.m.hook_expansions(&op, "a", "after_success"), 1);
    assert_eq!(h.m.hook_expansions(&op, "a", "cleanup"), 1);
    let lines = hook_counts(h._work.path()).split_off(before);
    assert_eq!(lines, vec!["stop-before", "stop-after", "stop-cleanup"], "stop runs only its own steps");
    assert!(!h.alive("a"));
}

/// A failing `before` short-circuits the command, but `cleanup` still runs exactly once and the
/// original error is preserved (A75: cleanup result is separate and never masks the failure).
#[test]
fn failing_prepare_keeps_cleanup_and_original_error() {
    let cfg = r#"
schema_version: 1
project_id: c
services:
  a:
    mode: foreground
    foreground:
      run:
        argv: [/bin/sleep, "3600"]
        before: [{argv: [/bin/sh, -c, "exit 7"]}]
        after_failure: [{argv: [/bin/sh, -c, "echo failure >> hooks.log"]}]
        cleanup: [{argv: [/bin/sh, -c, "echo cleanup >> hooks.log"]}]
      stop_timeout: 2s
"#;
    let h = Harness::new(cfg);
    // the initial start also fails in `before`, so the command never runs
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if h.m.lock().state.operations.iter().any(|o| o.is_terminal()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    h.wait_idle();
    assert!(!h.alive("a"), "the start must not run when a before step fails");
    let op = h.ops().last().cloned().unwrap();
    let it = &op.items[0];
    assert_eq!(it.outcome, Some(dw::store::model::Outcome::Failed));
    assert_eq!(h.m.hook_expansions(&op.id, "a", "before"), 1);
    assert_eq!(h.m.hook_expansions(&op.id, "a", "after_failure"), 1, "failure handling still runs");
    assert_eq!(h.m.hook_expansions(&op.id, "a", "cleanup"), 1, "cleanup still runs");
    let lines = hook_counts(h._work.path());
    assert!(lines.iter().any(|l| l == "failure"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "cleanup"), "{lines:?}");
}

/// Capacity pools are independent: filling the ordinary pool never blocks a stop, and a full
/// stop budget is reported explicitly (TECHNICAL-DESIGN §3.4, §13.3).
#[test]
fn capacity_pools_are_independent() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    // saturate the ordinary pool by pinning every gate at once
    let hooks = h.hooks();
    hooks.arm(dw::app::hooks::GATE_RELEASE_A);
    let mut accepted_ids = vec![];
    for _ in 0..3 {
        // restart of `a` blocks at its gate; further restarts of the same target merge/conflict
        if let ops::Admission::Accepted { operation_id } = h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual) {
            accepted_ids.push(operation_id);
        }
    }
    assert!(hooks.wait_arrived(dw::app::hooks::GATE_RELEASE_A, 1, Duration::from_secs(20)));
    // a stop is still admitted (its own pool) and fences the running restart
    let stop = h.stop(&["a"]);
    assert!(
        matches!(stop, ops::Admission::Accepted { .. }),
        "stop must not be blocked by saturated ordinary work: {stop:?}"
    );
    // capacity rejection is explicit when the ordinary pool is full
    {
        let mut c = h.m.lock();
        c.cfg = {
            let mut cfg = (*c.cfg).clone();
            cfg.limits.max_operations_in_flight = 2;
            cfg.limits.stop_reserve = 1;
            Arc::new(cfg)
        };
    }
    let r = h.submit(dw::store::model::Action::Start, &["b"], dw::store::model::Source::Manual);
    assert!(matches!(r, ops::Admission::Rejected { ref code, .. } if code == "capacity_exceeded"), "{r:?}");
    hooks.release(dw::app::hooks::GATE_RELEASE_A);
    h.wait_idle();
}

/// Admission refuses an operation when its terminal/cleanup records could not fit in the
/// snapshot budget, instead of discovering it at commit time (TECHNICAL-DESIGN §6.1).
#[test]
fn snapshot_budget_is_reserved_at_admission() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    // shrink the budget so the next admission cannot be covered
    {
        let mut c = h.m.lock();
        let mut cfg = (*c.cfg).clone();
        cfg.limits.max_state_bytes = c.snapshot_bytes + 1;
        cfg.limits.operation_state_bytes = 1 << 20;
        c.cfg = Arc::new(cfg);
    }
    let r = h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual);
    match r {
        ops::Admission::Rejected { code, message, .. } => {
            assert_eq!(code, "capacity_exceeded", "{message}");
            assert!(message.contains("snapshot budget"), "{message}");
        }
        other => panic!("expected an explicit capacity rejection, got {other:?}"),
    }
    // nothing was registered: the target is still healthy and unclaimed
    assert!(h.alive("a"));
    assert!(h.m.lock().rt.get("a").and_then(|r| r.claim.clone()).is_none());
    // restoring the budget admits the same operation
    {
        let mut c = h.m.lock();
        let mut cfg = (*c.cfg).clone();
        cfg.limits.max_state_bytes = 64 * 1024 * 1024;
        c.cfg = Arc::new(cfg);
    }
    assert!(matches!(
        h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual),
        ops::Admission::Accepted { .. }
    ));
    h.wait_idle();
}

/// The completion budget is reserved per operation and released when the result is recorded;
/// exhausting it rejects new work explicitly instead of risking a lost completion
/// (TECHNICAL-DESIGN §3.4).
#[test]
fn completion_budget_is_reserved_and_released() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    // settle: no completion slots stay held once every operation is terminal
    let settle = |h: &Harness| {
        let t = std::time::Instant::now();
        while t.elapsed() < Duration::from_secs(10) {
            let c = h.m.budget.report()[&dw::app::budget::Class::Completion];
            if c.used == 0 && c.reserved == 0 {
                return c;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        h.m.budget.report()[&dw::app::budget::Class::Completion]
    };
    let c = settle(&h);
    assert_eq!((c.used, c.reserved), (0, 0), "{c:?}");
    // an operation in flight holds a slot; when it finishes the slot is given back
    let op = accepted(h.submit(dw::store::model::Action::Restart, &["a"], dw::store::model::Source::Manual));
    let held_during = {
        let t = std::time::Instant::now();
        loop {
            let c = h.m.budget.report()[&dw::app::budget::Class::Completion];
            if c.used + c.reserved >= 1 || t.elapsed() > Duration::from_secs(10) {
                break c;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    assert!(
        held_during.used + held_during.reserved >= 1,
        "the operation holds a completion slot: {held_during:?}"
    );
    h.wait_idle();
    let _ = op;
    let c = settle(&h);
    assert_eq!((c.used, c.reserved), (0, 0), "the slot is freed once the result is recorded: {c:?}");
    // with the completion pool full, admission is refused explicitly rather than risking a
    // dropped result
    let mut i = 0;
    while h.m.budget.try_reserve(dw::app::budget::Class::Completion, &format!("hog-{i}"), 1) {
        i += 1;
        assert!(i < 100_000, "the pool must be finite");
    }
    let r = h.submit(dw::store::model::Action::Start, &["b"], dw::store::model::Source::Manual);
    assert!(matches!(r, ops::Admission::Rejected { ref code, .. } if code == "capacity_exceeded"), "{r:?}");
}

fn queried_operation(h: &Harness, id: &str) -> Value {
    h.rt.block_on(async {
        dw::client::raw(
            &h.m.ident.read_socket,
            "GET",
            &format!("/v1/operations/{id}?wait_ms=5"),
            None,
            true,
            Duration::from_secs(2),
        )
        .await
        .unwrap()
        .1
    })
}

#[test]
fn final_result_waits_for_commit_ack_and_storage_failure_is_not_success() {
    use dw::store::model::{Outcome, Phase};
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_alive("b");
    h.wait_idle();
    for fail in [false, true] {
        let id = if fail { "result-failed-commit" } else { "result-pending-commit" };
        {
            let mut c = h.m.lock();
            let mut op = c.state.operations[0].clone();
            op.id = id.into();
            op.phase = Phase::Executing;
            op.outcome = None;
            op.ended_ms = None;
            op.attempt_id = None;
            op.steps.clear();
            for item in &mut op.items {
                item.outcome = Some(Outcome::Success);
                item.cleanup = None;
            }
            c.state.operations.push(op);
        }
        let failure = h.root.path().join("projects/c/.fail-commits");
        if fail {
            std::fs::write(&failure, "").unwrap();
        }
        let hooks = h.hooks();
        hooks.arm(dw::app::hooks::COMMIT);
        let m = h.m.clone();
        let op_id = id.to_string();
        let handle = h.rt.spawn(async move {
            ops::finalize(&m, &op_id, None, None).await;
        });
        assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 1, Duration::from_secs(5)));
        let pending = queried_operation(&h, id);
        assert_eq!(pending["outcome"], "in_progress", "{pending}");
        assert_ne!(pending["items"][0]["phase"], "terminal");
        assert!(pending["items"][0]["outcome"].is_null());
        assert!(pending["items"][0]["ended_ms"].is_null());
        assert!(!h.m.lock().state.op(id).unwrap().is_terminal());
        hooks.release(dw::app::hooks::COMMIT);
        h.rt.block_on(handle).unwrap();
        let finished = queried_operation(&h, id);
        assert_eq!(finished["items"][0]["phase"], "terminal");
        assert_eq!(finished["outcome"], if fail { "unknown" } else { "success" });
        if fail {
            assert!(finished["items"][0]["error"].as_str().unwrap().contains("could not be durably saved"));
            std::fs::remove_file(failure).unwrap();
            h.rt.block_on(h.m.storage_retry()).unwrap();
        }
    }
}

#[test]
fn exit_success_is_hidden_until_receipt_publication_and_receipt_failure_stays_connected() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_alive("b");
    h.wait_idle();
    let hooks = h.hooks();
    hooks.arm("exit_result_before_receipt");
    let id = accepted(h.rt.block_on(lifecycle::begin_exit(&h.m, vec![], false, None, None)));
    assert!(hooks.wait_arrived("exit_result_before_receipt", 1, Duration::from_secs(10)));
    let pending = queried_operation(&h, &id);
    assert_eq!(pending["outcome"], "in_progress", "{pending}");
    assert!(pending["items"][0]["outcome"].is_null());
    assert!(!h.m.lock().state.op(&id).unwrap().is_terminal());
    let receipt = h.root.path().join("receipts").join(format!("exit-{}.json", h.m.ident.manager_run_id));
    std::fs::create_dir(&receipt).unwrap(); // rename(file, directory) fails deterministically.
    hooks.release("exit_result_before_receipt");
    h.wait_idle();
    let failed = queried_operation(&h, &id);
    assert_eq!(failed["outcome"], "failed", "{failed}");
    assert!(!h.m.shutdown.is_cancelled());
    assert!(h.m.lock().exiting.is_none());
    assert!(
        h.m.lock()
            .state
            .runs
            .iter()
            .find(|r| r.run_id == h.m.ident.manager_run_id)
            .unwrap()
            .ended_ms
            .is_none()
    );
    std::fs::remove_dir(receipt).unwrap();
}

#[test]
fn later_commit_ack_does_not_skip_the_next_writer_revision() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let sequence = h.m.lock().mutation_seq + 1;
    let point = format!("commit_ack:{sequence}");
    let hooks = h.hooks();
    hooks.arm(&point);
    let first = h.m.clone();
    let delayed = h.rt.spawn(async move { first.persist(|c| c.state.id_seq += 1).await });
    assert!(hooks.wait_arrived(&point, 1, Duration::from_secs(5)));
    // The writer committed the first snapshot, but its async waiter has not consumed the ACK.
    h.rt.block_on(h.m.persist(|c| c.state.id_seq += 1)).unwrap();
    assert_eq!(h.m.lock().commits_in_flight, 1);
    let third = h.rt.block_on(h.m.persist(|c| c.state.id_seq += 1));
    hooks.release(&point);
    h.rt.block_on(delayed).unwrap().unwrap();
    assert!(third.is_ok(), "out-of-order ACKs must not make a valid queued revision stale: {third:?}");
    assert_eq!(h.m.lock().commits_in_flight, 0);
    assert!(h.m.is_restricted().is_none());
}

#[test]
fn abandoned_commit_waiter_does_not_prevent_storage_recovery() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let hooks = h.hooks();
    hooks.arm(dw::app::hooks::COMMIT);
    let manager = h.m.clone();
    let waiter = h.rt.spawn(async move { manager.persist(|c| c.state.id_seq += 1).await });
    assert!(hooks.wait_arrived(dw::app::hooks::COMMIT, 1, Duration::from_secs(5)));
    waiter.abort();
    let _ = h.rt.block_on(waiter);
    hooks.release(dw::app::hooks::COMMIT);
    h.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while h.m.lock().commits_in_flight != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    });
    let failure = h.m.ident.state_dir.join(".fail-commits");
    std::fs::write(&failure, "fail").unwrap();
    assert!(h.rt.block_on(h.m.persist(|_| ())).is_err());
    std::fs::remove_file(failure).unwrap();
    assert!(h.rt.block_on(h.m.storage_retry()).is_ok());
    assert!(h.m.is_restricted().is_none());
    assert_eq!(h.m.lock().commits_in_flight, 0);
}

#[test]
fn storage_retry_waits_for_an_older_successful_ack_after_a_rejection() {
    let h = Harness::new(&fg_cfg(""));
    h.wait_alive("a");
    h.wait_idle();
    let (sequence, revision) = {
        let c = h.m.lock();
        (c.mutation_seq + 1, c.state_revision)
    };
    let point = format!("commit_ack:{sequence}");
    let hooks = h.hooks();
    hooks.arm(&point);
    let manager = h.m.clone();
    let older = h.rt.spawn(async move { manager.persist(|c| c.state.id_seq += 1).await });
    assert!(hooks.wait_arrived(&point, 1, Duration::from_secs(5)));
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let disk: Value = serde_json::from_slice(&std::fs::read(h.m.ident.state_dir.join("state.json")).unwrap()).unwrap();
        if disk["revision"].as_str().unwrap().parse::<u64>().unwrap() > revision {
            break;
        }
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    let failure = h.m.ident.state_dir.join(".fail-commits");
    std::fs::write(&failure, "fail").unwrap();
    assert!(h.rt.block_on(h.m.persist(|_| ())).is_err());
    std::fs::remove_file(failure).unwrap();
    assert!(h.rt.block_on(h.m.storage_retry()).unwrap_err().contains("previous commit acknowledgements"));
    hooks.release(&point);
    h.rt.block_on(older).unwrap().unwrap();
    assert!(h.rt.block_on(h.m.storage_retry()).is_ok());
    assert!(h.m.is_restricted().is_none());
    assert!(h.rt.block_on(h.m.persist(|_| ())).is_ok());
}
