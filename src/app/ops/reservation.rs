//! Apply one validated admission and enqueue its snapshot in the same critical section.
use super::acceptance::{self, Undo};
use super::admission::{Admission, Internal, reject};
use super::control::apply_manual_start_intent;
use super::history::trim_history;
use super::plan::strong_groups;
use crate::app::{Core, M, register_service, svc::bump_fence};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::BTreeSet;

pub(super) struct Reservation {
    pub request_id: Option<String>,
    pub session: Option<String>,
    pub timeout_ms: Option<u64>,
    pub digest: String,
    pub launch_args: LaunchArgs,
    pub preempt: bool,
    pub blocked: bool,
    pub permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

pub(super) fn register(m: &M, c: &mut Core, int: Internal, reservation: Reservation) -> Admission {
    let Reservation {
        request_id,
        session,
        timeout_ms,
        digest,
        launch_args,
        preempt,
        blocked,
        permit,
    } = reservation;
    let Some(permit) = permit.or_else(|| m.commits.try_admit(preempt)) else {
        if matches!(int.source, Source::Resume | Source::Recovery | Source::PlannedStart) && int.extra["trigger"] != "hang" {
            m.reconsider_after_pressure();
        }
        return reject("capacity_exceeded", crate::app::commits::WRITER_BUSY);
    };
    let cfg = c.cfg.clone();
    let undo = Undo::capture(&c.state, &int.targets);
    // automatic recovery: budget reservation
    let attempt_id = if int.attempt { Some(c.state.next_id("attempt")) } else { None };
    let op_id = c.state.next_id("op");
    // Reserve the completion budget *before* registering the operation: a completion
    // result must never be dropped for lack of capacity (§3.4).
    if !m.budget.try_reserve(crate::app::budget::Class::Completion, &op_id, 1) {
        return reject(
            "capacity_exceeded",
            "completion budget exhausted: an in-flight result could not be guaranteed; retry shortly",
        );
    }
    // fences first (stop wins over in-flight starts)
    if preempt {
        bump_fence(c, &int.targets);
        let interrupted: Vec<_> = c
            .state
            .operations
            .iter()
            .filter(|o| {
                !o.is_terminal()
                    && o.targets.iter().any(|t| int.targets.contains(&t.service_id))
                    && (matches!(o.action, Action::Start | Action::Restart | Action::RecoveryReset)
                        || matches!(o.source, Source::Recovery | Source::Resume | Source::PlannedStart))
            })
            .map(|o| o.id.clone())
            .collect();
        for b in interrupted {
            if let Some(o) = c.state.op_mut(&b) {
                if !o.cancel_requested && int.action == Action::StopUntilRecovery {
                    let exempt: Vec<_> = o
                        .targets
                        .iter()
                        .filter(|t| int.targets.contains(&t.service_id))
                        .map(|t| t.uid.clone())
                        .collect();
                    if !o.extra.is_object() {
                        o.extra = serde_json::json!({});
                    }
                    o.extra["replaced_by_until_recovery"] = serde_json::json!({"operation_id":op_id,"targets":exempt});
                }
                o.cancel_requested = true;
            }
            if let Some(t) = m.op_cancel.lock().unwrap().get(&b) {
                t.cancel();
            }
        }
    }
    let groups = strong_groups(&cfg, &int.targets);
    let now = now_ms();
    let deadline = now
        + timeout_ms.unwrap_or(match &int.action {
            Action::Task(t) => cfg.actions.get(t).map(|a| a.timeout.0).unwrap_or(600_000),
            Action::Sequence(n) => cfg.sequences.get(n).map(|s| s.timeout.0).unwrap_or(600_000),
            _ => 600_000,
        }) as i64;
    let targets: Vec<TargetRef> = int
        .targets
        .iter()
        .map(|t| TargetRef {
            service_id: t.clone(),
            uid: c.state.services.get(t).map(|r| r.uid.clone()).unwrap_or_default(),
        })
        .collect();
    let op = Operation {
        id: op_id.clone(),
        request_id: request_id.clone(),
        source: int.source,
        action: int.action.clone(),
        targets: targets.clone(),
        groups,
        config_revision: c.candidate.config_revision.clone(),
        run_id: m.ident.manager_run_id.clone(),
        created_ms: now,
        deadline_ms: deadline,
        ended_ms: None,
        phase: Phase::Queued,
        outcome: None,
        result_pending: false,
        items: targets
            .iter()
            .map(|t| TargetResult {
                service_id: t.service_id.clone(),
                uid: t.uid.clone(),
                phase: Some(Phase::Queued),
                ..Default::default()
            })
            .collect(),
        steps: vec![],
        cancel_requested: false,
        attempt_id: attempt_id.clone(),
        origin_session_id: session,
        params: int.params.clone(),
        launch_args,
        error: None,
        extra: int.extra.clone(),
    };
    if int.source == Source::Resume {
        for target in &op.targets {
            if let Some(service) = c.state.services.get_mut(&target.service_id) {
                service.resume = None;
            }
        }
    }
    // durable intent changes in the same snapshot
    let mut op = op;
    match &int.action {
        Action::Start | Action::Restart if int.source == Source::Manual => {
            apply_manual_start_intent(&mut c.state, &op.targets);
            if let Some(args) = &op.launch_args.requested {
                for target in &op.targets {
                    if let Some(r) = c.state.services.get_mut(&target.service_id) {
                        r.runtime_args.clone_from(args);
                    }
                }
            }
        }
        Action::RecoveryReset | Action::StopUntilRecovery => {
            if int.action == Action::StopUntilRecovery {
                for target in &op.targets {
                    if let Some(service) = c.state.services.get_mut(&target.service_id) {
                        service.resume = None;
                    }
                }
            }
            let id = c.state.next_id("sup");
            c.state.suppressions.push(Suppression {
                id,
                kind: SuppressionKind::TaskPause,
                root_operation_id: Some(op.id.clone()),
                targets: op.targets.iter().map(|t| t.uid.clone()).collect(),
                reason: format!("{} in progress", op.action.name()),
                created_ms: now,
            });
        }
        Action::Sequence(name) if cfg.sequences.get(name).is_some_and(|s| s.pause_recovery) => {
            let targets: BTreeSet<_> = op.targets.iter().map(|t| t.uid.clone()).filter(|uid| !uid.is_empty()).collect();
            if !targets.is_empty() {
                let id = c.state.next_id("sup");
                c.state.suppressions.push(Suppression {
                    id,
                    kind: SuppressionKind::TaskPause,
                    root_operation_id: Some(op.id.clone()),
                    targets,
                    reason: format!("sequence '{name}' running"),
                    created_ms: now,
                });
            }
        }
        Action::Stop if int.source == Source::Manual => {
            for t in &op.targets {
                if let Some(r) = c.state.services.get_mut(&t.service_id) {
                    r.resume = None;
                    r.desired = Desired::Stopped;
                    r.runtime_args.clear();
                    r.intent_revision += 1;
                }
            }
        }
        Action::Include => {
            for (i, t) in int.targets.iter().enumerate() {
                let s = &cfg.services[t];
                let exists = c.state.services.get(t).map(|r| r.included).unwrap_or(false);
                if !exists {
                    let rec = register_service(&mut c.state, t, s.mode, s.recovery.max_attempts);
                    c.state.services.insert(t.clone(), rec);
                }
                let u = c.state.services[t].uid.clone();
                op.targets[i].uid = u.clone();
                op.items[i].uid = u;
            }
        }
        _ => {}
    }
    if let Some(att) = &attempt_id {
        for t in &op.targets {
            if let Some(r) = c.state.services.get_mut(&t.service_id) {
                if int.source == Source::Recovery {
                    r.budget.reserved.push(att.clone());
                }
                if int.source == Source::PlannedStart
                    && let Some(tk) = r.planned.as_mut()
                {
                    tk.state = TicketState::Reserved;
                    tk.attempt_id = Some(att.clone());
                }
            }
        }
    }
    if int.source == Source::ManagerExit {
        c.exiting = Some(op_id.clone());
    }
    c.state.operations.push(op);
    if let Some(rid) = &request_id {
        c.state.requests.insert(
            rid.clone(),
            RequestRecord {
                digest: digest.clone(),
                operation_id: op_id.clone(),
                accepted_ms: now,
            },
        );
    }
    if int.action != Action::RecoveryReset && (!preempt || !blocked) {
        for t in &int.targets {
            c.rt(t).claim = Some(op_id.clone());
        }
    }

    trim_history(c);
    m.touch(c);
    let receipt = m.enqueue(c, permit, false);
    acceptance::dispatch_after_commit(m, op_id, int, undo, receipt)
}
