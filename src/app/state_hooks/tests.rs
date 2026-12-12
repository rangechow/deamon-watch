use super::Dispatcher;
use super::model::{Kind, Snapshot};
use crate::app::Live;
use crate::util::Millis;
use std::time::{Duration, Instant};

fn snapshot(live: Live) -> Snapshot {
    static CONFIG: std::sync::OnceLock<std::sync::Arc<crate::config::ProjectConfig>> = std::sync::OnceLock::new();
    let config = CONFIG
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hooks.yaml");
            std::fs::write(
                &path,
                r#"
schema_version: 2
project_id: hooks
services:
  s:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
    hooks:
      on_up: {command: [/bin/true]}
      on_down: {command: [/bin/true]}
      on_hang: {command: [/bin/true]}
      on_recovery_exhausted: {command: [/bin/true]}
"#,
            )
            .unwrap();
            std::sync::Arc::new(
                crate::config::load(&crate::config::LoadOptions {
                    files: vec![path],
                    base_env: Default::default(),
                })
                .unwrap()
                .config,
            )
        })
        .clone();
    Snapshot {
        sid: "s".into(),
        uid: "uid".into(),
        config,
        live,
        instance: Some("instance-1".into()),
        pid: Some(123),
        reason: "observation".into(),
        hang_reason: "confirmed hung".into(),
        used: 0,
        limit: 3,
        budget_epoch: 1,
        suppressed: false,
        expected_down: false,
        lifecycle_busy: false,
        hung: Some(false),
        exhausted: Some(false),
    }
}

fn hooks_mut(s: &mut Snapshot) -> &mut crate::config::ServiceHooks {
    &mut std::sync::Arc::make_mut(&mut s.config).services.get_mut("s").unwrap().hooks
}

#[test]
fn repeated_checks_and_unknown_do_not_duplicate_up() {
    let d = Dispatcher::default();
    let now = Instant::now();
    d.feed(vec![snapshot(Live::Alive)], now);
    let first = d.drain();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, Kind::Up);
    d.started(&first[0]);
    d.complete(&first[0], true, true);
    d.feed(vec![snapshot(Live::Unknown)], now);
    d.feed(vec![snapshot(Live::Alive)], now);
    assert!(d.queued().is_empty());
}

#[test]
fn rapid_down_then_up_keeps_both_ordered_notifications() {
    let d = Dispatcher::default();
    let now = Instant::now();
    d.feed(vec![snapshot(Live::Alive)], now);
    d.drain();
    d.feed(vec![snapshot(Live::Absent)], now);
    d.feed(vec![snapshot(Live::Alive)], now);
    assert_eq!(d.queued().iter().map(|n| n.kind).collect::<Vec<_>>(), vec![Kind::Down, Kind::Up]);
}

#[test]
fn replacing_alive_instance_is_a_new_up() {
    let d = Dispatcher::default();
    let now = Instant::now();
    d.feed(vec![snapshot(Live::Alive)], now);
    d.drain();
    let mut s = snapshot(Live::Alive);
    s.instance = Some("instance-2".into());
    d.feed(vec![s], now);
    assert_eq!(d.queued().len(), 1);
    assert_eq!(d.queued()[0].kind, Kind::Up);
}

#[test]
fn repeat_waits_for_completion_and_unknown_suspends_repeats() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Absent);
    hooks_mut(&mut s).on_down.as_mut().unwrap().repeat_interval = Some(Millis(1000));
    d.feed(vec![s.clone()], now);
    let first = d.drain().remove(0);
    d.feed(vec![s.clone()], now + Duration::from_secs(5));
    assert!(d.queued().is_empty(), "in-flight notification cannot repeat");
    d.started(&first);
    d.complete(&first, true, true);
    let mut unknown = s.clone();
    unknown.live = Live::Unknown;
    d.feed(vec![unknown], now + Duration::from_secs(10));
    assert!(d.queued().is_empty());
    d.feed(vec![s], now + Duration::from_secs(10));
    assert!(d.queued()[0].repeat);
}

#[test]
fn pause_discards_queued_alerts_and_resume_reassesses_down() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Absent);
    d.feed(vec![s.clone()], now);
    let fence = d.queued()[0].fence;
    s.suppressed = true;
    d.feed(vec![s.clone()], now);
    assert!(d.queued().is_empty());
    s.suppressed = false;
    d.feed(vec![s], now);
    let resumed = d.queued();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].kind, Kind::Down);
    assert!(!resumed[0].repeat);
    assert_ne!(resumed[0].fence, fence);
}

#[test]
fn pause_does_not_repeat_up_already_delivered_for_same_instance() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Alive);
    d.feed(vec![s.clone()], now);
    let up = d.drain().remove(0);
    d.started(&up);
    d.complete(&up, true, true);
    s.suppressed = true;
    d.feed(vec![s.clone()], now);
    s.suppressed = false;
    d.feed(vec![s], now);
    assert!(d.queued().is_empty());
}

#[test]
fn up_observed_during_pause_is_delivered_on_resume() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Alive);
    s.suppressed = true;
    d.feed(vec![s.clone()], now);
    assert!(d.queued().is_empty());
    s.suppressed = false;
    d.feed(vec![s], now);
    assert_eq!(d.queued()[0].kind, Kind::Up);
}

#[test]
fn recovery_expected_stop_does_not_erase_captured_hang_or_generate_down() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Alive);
    s.hung = Some(true);
    d.feed(vec![s.clone()], now);
    s.expected_down = true;
    s.live = Live::Absent;
    s.hung = Some(false);
    d.feed(vec![s], now);
    let queued = d.queued();
    assert_eq!(queued.iter().map(|n| n.kind).collect::<Vec<_>>(), vec![Kind::Up, Kind::Hang]);
}

#[test]
fn hang_rearms_after_confirmed_healthy_but_not_after_unknown() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Alive);
    s.hung = Some(true);
    d.feed(vec![s.clone()], now);
    d.drain();
    s.hung = None;
    d.feed(vec![s.clone()], now);
    s.hung = Some(true);
    d.feed(vec![s.clone()], now);
    assert!(d.queued().is_empty());
    s.hung = Some(false);
    d.feed(vec![s.clone()], now);
    s.hung = Some(true);
    d.feed(vec![s], now);
    assert_eq!(d.queued()[0].kind, Kind::Hang);
}

#[test]
fn queue_is_bounded_under_repeated_transitions() {
    let d = Dispatcher::default();
    let now = Instant::now();
    for _ in 0..100 {
        d.feed(vec![snapshot(Live::Alive)], now);
        d.feed(vec![snapshot(Live::Absent)], now);
    }
    assert_eq!(d.queued().len(), 16);
    assert!(d.take_dropped() > 0);
}

#[test]
fn replacing_down_configuration_does_not_repeat_unchanged_up() {
    let d = Dispatcher::default();
    let now = Instant::now();
    let mut s = snapshot(Live::Alive);
    d.feed(vec![s.clone()], now);
    let up = d.drain().remove(0);
    d.started(&up);
    d.complete(&up, true, true);
    hooks_mut(&mut s).on_down.as_mut().unwrap().command.argv = vec!["/bin/false".into()];
    d.feed(vec![s], now);
    assert!(d.queued().is_empty());
}

fn core_with_down_service() -> crate::app::Core {
    use crate::app::{Core, Observation, SvcRt, register_service};
    use crate::config::{FrozenCandidate, Mode};
    use crate::store::model::State;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    let cfg = snapshot(Live::Absent).config;
    let mut state = State::new("deployment", "hooks", "store");
    let rec = register_service(&mut state, "s", Mode::Foreground, 3);
    state.services.insert("s".into(), rec);
    let rt = SvcRt {
        obs: Observation {
            liveness: Live::Absent,
            ..Default::default()
        },
        ..Default::default()
    };
    Core {
        reloading: false,
        bootstrapping: false,
        cfg: cfg.clone(),
        candidate: Arc::new(FrozenCandidate {
            format: 1,
            config: (*cfg).clone(),
            config_revision: cfg.revision(),
            sources: vec![],
            candidate_digest: "unused".into(),
        }),
        state,
        rt: BTreeMap::from([("s".into(), rt)]),
        restricted: None,
        view_rev: 0,
        mutation_seq: 0,
        commits_in_flight: 0,
        snapshot_bytes: 0,
        exiting: None,
        state_revision: 0,
    }
}

#[test]
fn exhaustion_requires_consumed_budget_and_enabled_managed_recovery() {
    use crate::config::Management;
    let mut core = core_with_down_service();
    {
        let budget = &mut core.state.services.get_mut("s").unwrap().budget;
        budget.reserved = vec!["r1".into(), "r2".into(), "r3".into()];
    }
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(false));
    core.state.services.get_mut("s").unwrap().budget.used = 3;
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(true));
    std::sync::Arc::make_mut(&mut core.cfg).services.get_mut("s").unwrap().enabled = false;
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(false));
    let cfg = std::sync::Arc::make_mut(&mut core.cfg).services.get_mut("s").unwrap();
    cfg.enabled = true;
    cfg.management = Management::Observe;
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(false));
    let cfg = std::sync::Arc::make_mut(&mut core.cfg).services.get_mut("s").unwrap();
    cfg.management = Management::Managed;
    cfg.recovery.enabled = false;
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(false));
}

#[test]
fn successful_last_recovery_does_not_signal_exhaustion() {
    let mut core = core_with_down_service();
    core.state.services.get_mut("s").unwrap().budget.used = 3;
    core.rt.get_mut("s").unwrap().obs.liveness = Live::Alive;
    assert_eq!(Snapshot::read(&core, "s").unwrap().exhausted, Some(false));
}

#[test]
fn old_hang_confirmation_is_not_attached_to_a_new_observed_instance() {
    use crate::app::{HangState, HangStatus};
    use crate::config::{CheckKind, HangCheck};
    let mut core = core_with_down_service();
    std::sync::Arc::make_mut(&mut core.cfg).services.get_mut("s").unwrap().hang_check = Some(HangCheck {
        kind: CheckKind::Http {
            url: "http://localhost/".into(),
            expect_status: vec![200],
            body_contains: None,
        },
        interval: Millis(100),
        timeout: Millis(100),
        failure_threshold: 3,
        success_threshold: 3,
        startup_grace: Millis(0),
    });
    let rt = core.rt.get_mut("s").unwrap();
    rt.obs.liveness = Live::Alive;
    rt.obs.instance_id = Some("old".into());
    let mut hang = HangState::new(true);
    hang.status = HangStatus::Fail;
    hang.confirmed_hung = Some(true);
    hang.confirmed_instance_id = Some("old".into());
    rt.hang = Some(hang);
    assert_eq!(Snapshot::read(&core, "s").unwrap().hung, Some(true));
    // The new observation is published before the persistent instance is replaced.
    // Stale confirmed_hung/status must not notify in that gap, even with zero grace.
    core.rt.get_mut("s").unwrap().obs.instance_id = Some("new".into());
    assert_eq!(Snapshot::read(&core, "s").unwrap().hung, None);
    let hang = core.rt.get_mut("s").unwrap().hang.as_mut().unwrap();
    hang.status = HangStatus::Pass;
    hang.success_streak = 1;
    assert_eq!(Snapshot::read(&core, "s").unwrap().hung, None, "a partial pass cannot confirm the replacement");
    let hang = core.rt.get_mut("s").unwrap().hang.as_mut().unwrap();
    hang.status = HangStatus::Fail;
    hang.confirmed_instance_id = Some("new".into());
    assert_eq!(Snapshot::read(&core, "s").unwrap().hung, Some(true));
}

fn completed_down_with_repeat() -> (Dispatcher, crate::app::Core, Instant) {
    let mut core = core_with_down_service();
    std::sync::Arc::make_mut(&mut core.cfg)
        .services
        .get_mut("s")
        .unwrap()
        .hooks
        .on_down
        .as_mut()
        .unwrap()
        .repeat_interval = Some(Millis(100));
    let dispatcher = Dispatcher::default();
    dispatcher.record(&core);
    let first = dispatcher.take(&core).unwrap();
    assert_eq!(first.kind, Kind::Down);
    assert!(!first.repeat);
    assert!(dispatcher.permit(&core, &first));
    dispatcher.started(&first);
    dispatcher.complete(&first, true, true);
    let after_interval = Instant::now() + Duration::from_secs(1);
    dispatcher.feed(vec![Snapshot::read(&core, "s").unwrap()], after_interval);
    (dispatcher, core, after_interval)
}

#[test]
fn queued_repeat_discarded_by_unknown_rearms_when_absent_is_confirmed_again() {
    let (d, mut core, after_interval) = completed_down_with_repeat();
    assert!(d.queued()[0].repeat);
    core.rt.get_mut("s").unwrap().obs.liveness = Live::Unknown;
    d.record(&core);
    assert!(d.take(&core).is_none(), "queued repeat is no longer supported by a confirmed observation");
    core.rt.get_mut("s").unwrap().obs.liveness = Live::Absent;
    d.feed(vec![Snapshot::read(&core, "s").unwrap()], after_interval);
    let resumed = d.take(&core).expect("Unknown must not erase the repeat clock");
    assert_eq!(resumed.kind, Kind::Down);
    assert!(resumed.repeat, "the same confirmed outage remains one episode");
    assert!(d.permit(&core, &resumed));
}

#[test]
fn prepared_repeat_rejected_by_unknown_preserves_the_repeat_clock() {
    let (d, mut core, after_interval) = completed_down_with_repeat();
    let prepared = d.take(&core).unwrap();
    assert!(prepared.repeat);
    core.rt.get_mut("s").unwrap().obs.liveness = Live::Unknown;
    d.record(&core);
    assert!(!d.permit(&core, &prepared));
    d.complete(&prepared, false, true);
    core.rt.get_mut("s").unwrap().obs.liveness = Live::Absent;
    d.feed(vec![Snapshot::read(&core, "s").unwrap()], after_interval);
    let resumed = d.take(&core).expect("a skipped repeat must remain eligible after reconfirmation");
    assert!(resumed.repeat);
    assert_eq!(resumed.episode, prepared.episode);
    assert!(d.permit(&core, &resumed));
}

#[test]
fn lifecycle_gaps_are_suppressed_but_unpaused_sequence_tasks_are_not() {
    use crate::store::model::{Action, Operation, Phase, Source, TargetRef};
    let mut core = core_with_down_service();
    core.state.operations.push(Operation {
        id: "sequence".into(),
        request_id: None,
        source: Source::Maintenance,
        action: Action::Sequence("work".into()),
        targets: vec![TargetRef {
            service_id: "s".into(),
            uid: core.state.services["s"].uid.clone(),
        }],
        groups: vec![vec!["s".into()]],
        config_revision: "cfg".into(),
        run_id: "run".into(),
        created_ms: 1,
        deadline_ms: i64::MAX,
        ended_ms: None,
        phase: Phase::Executing,
        outcome: None,
        result_pending: false,
        items: vec![],
        steps: vec![],
        cancel_requested: false,
        attempt_id: None,
        origin_session_id: None,
        launch_args: Default::default(),
        params: Default::default(),
        error: None,
        extra: serde_json::json!({"stage_running":{"kind":"task","name":"work"}}),
    });
    assert!(!Snapshot::read(&core, "s").unwrap().blocked(Kind::Down));
    core.state.operations[0].extra["stage_running"]["kind"] = "operation".into();
    assert!(Snapshot::read(&core, "s").unwrap().blocked(Kind::Down));
    assert!(!Snapshot::read(&core, "s").unwrap().blocked(Kind::Up));
    // Include runs the initial start inside the include operation rather than submitting
    // a separate Start; its pre-start inspect must not report an unexpected outage.
    core.state.operations[0].action = Action::Include;
    core.state.operations[0].extra = serde_json::json!({});
    assert!(Snapshot::read(&core, "s").unwrap().blocked(Kind::Down));
    assert!(!Snapshot::read(&core, "s").unwrap().blocked(Kind::Up));
}
