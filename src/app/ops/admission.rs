use super::control::apply_manual_start_intent;
use super::execution::spawn_op;
use super::plan::{impact, strong_groups};
use super::recovery::undo_admission;
use super::runtime_args;
use super::submission::PublicInput;
use crate::app::svc::bump_fence;
use crate::app::{Core, M, register_service};
use crate::config::{Management, Mode};
use crate::store::model::*;
use crate::util::now_ms;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Admission {
    Accepted {
        operation_id: String,
    },
    Existing {
        operation_id: String,
    },
    MergedInto {
        operation_id: String,
    },
    Rejected {
        code: String,
        message: String,
        blocking_operation: Option<String>,
    },
}

pub(super) fn reject(code: &str, msg: impl Into<String>) -> Admission {
    Admission::Rejected {
        code: code.into(),
        message: msg.into(),
        blocking_operation: None,
    }
}

/// Resolve a request's action token.
///
/// Built-in lifecycle verbs are unprefixed. Maintenance work is namespaced so that a declared
/// `actions.<name>` and a declared `sequences.<name>` can never be confused with each other or
/// with a lifecycle verb: `task:<name>` and `sequence:<name>`. The shared resolver also
/// maps bare configured verbs using the active configuration.
pub fn parse_action(s: &str) -> Option<Action> {
    Some(match s {
        "start" => Action::Start,
        "stop" => Action::Stop,
        "stop_until_recovery" => Action::StopUntilRecovery,
        "recovery_reset" => Action::RecoveryReset,
        "restart" => Action::Restart,
        "reload" => Action::Reload,
        "include" => Action::Include,
        "exclude" => Action::Exclude,
        other if other.starts_with("tool:") => Action::Tool(other[5..].into()),
        other if other.starts_with("task:") => Action::Task(other[5..].into()),
        other if other.starts_with("sequence:") => Action::Sequence(other[9..].into()),
        _ => return None,
    })
}

pub(super) fn request_digest(m: &M, int: &Internal, cfg_rev: &str, timeout_ms: Option<u64>, runtime_args: Option<&[String]>) -> String {
    let mut v =
        serde_json::json!({"p": m.ident.project_id, "r": m.ident.manager_run_id, "a": int.action.name(), "t": int.targets, "params": int.params, "c": cfg_rev});
    if let Some(args) = runtime_args {
        v["runtime_args"] = serde_json::json!(args);
    }
    if let Some(timeout) = timeout_ms {
        v["timeout_ms"] = timeout.into();
    }
    crate::util::sha256_hex(v.to_string().as_bytes())
}

pub(super) fn replay(record: &RequestRecord, digest: &str) -> Admission {
    if record.digest == digest {
        Admission::Existing {
            operation_id: record.operation_id.clone(),
        }
    } else {
        reject("conflict", "request_id reused with different content")
    }
}

pub struct Internal {
    pub action: Action,
    pub source: Source,
    pub targets: Vec<String>,
    pub attempt: bool,
    pub params: BTreeMap<String, String>,
    pub extra: serde_json::Value,
}

/// Core admission: validation, dedupe, claims and intent, persisted atomically.
pub async fn admit(m: &M, int: Internal, request_id: Option<String>, session: Option<String>, timeout_ms: Option<u64>) -> Admission {
    admit_inner(m, int, request_id, session, timeout_ms, None).await
}

pub(super) async fn admit_inner(
    m: &M,
    mut int: Internal,
    request_id: Option<String>,
    session: Option<String>,
    timeout_ms: Option<u64>,
    public: Option<PublicInput>,
) -> Admission {
    let args = public.as_ref().and_then(|p| p.runtime_args.as_deref());
    if let Action::Sequence(name) = &int.action
        && !int.params.is_empty()
    {
        return reject(
            "invalid_request",
            format!("sequence '{name}' does not accept parameters; invoke the declared task directly"),
        );
    }
    let op_id;
    let before_state;
    {
        let mut c = m.lock();
        let sidecar_reload = int.source == Source::Initial
            && int.action == Action::Start
            && int.extra["sidecar_reload"] == true
            && int.extra["admission_config_revision"].as_str() == Some(&c.candidate.config_revision)
            && int.targets.iter().all(|sid| c.cfg.services.get(sid).is_some_and(|s| s.sidecar));
        if c.reloading && !sidecar_reload {
            return reject("conflict", "configuration reload in progress; retry afterwards");
        }
        for key in ["admission_config_revision", "recovery_config_revision"] {
            if let Some(revision) = int.extra[key].as_str()
                && revision != c.candidate.config_revision
            {
                return reject("stale_plan", "configuration changed before admission; retry with the current configuration");
            }
        }
        if let Some(extra) = int.extra.as_object_mut() {
            extra.remove("admission_config_revision");
            extra.remove("recovery_config_revision");
            if extra.is_empty() {
                int.extra = serde_json::Value::Null;
            }
        }
        if int.source == Source::Initial {
            // A raw client may know the socket before discovery is published. Any
            // already accepted manual choice supersedes the startup default.
            int.targets.retain(|sid| {
                c.state.services.get(sid).is_some_and(|r| {
                    r.included
                        && r.desired == Desired::Running
                        && if c.cfg.services.get(sid).is_some_and(|service| service.sidecar) {
                            int.extra["sidecar_intent_revisions"][sid]
                                .as_u64()
                                .is_some_and(|revision| crate::app::lifecycle::sidecar_initial_allowed(&c, sid, revision))
                        } else {
                            r.intent_revision == 1
                        }
                }) && !c.rt.get(sid).and_then(|rt| rt.claim.as_ref()).is_some_and(|owner| c.claim_active(owner))
            });
            if int.targets.is_empty() {
                return reject("superseded", "initial startup targets were superseded by explicit control");
            }
        }
        let cfg = c.cfg.clone();
        let run = m.ident.manager_run_id.clone();
        let digest = request_digest(m, &int, &c.candidate.config_revision, timeout_ms, args);
        if let Some(r) = request_id.as_ref().and_then(|id| c.state.requests.get(id)) {
            return replay(r, &digest);
        }
        let launch_args = match runtime_args::snapshot(&c, &int.action, &int.targets, args) {
            Ok(snapshot) => snapshot,
            Err(reason) => return reject("invalid_request", reason),
        };
        if let Some(input) = &public {
            let (digest, requires) = impact(&c, &int.action, &int.targets, &launch_args);
            match &input.plan {
                Some(p) if p.expires_ms <= now_ms() || p.action != int.action.name() || p.targets != int.targets || p.impact_digest != digest => {
                    return reject(
                        "stale_plan",
                        "plan expired or impact changed (action, targets, arguments, running state or configuration); preview again",
                    );
                }
                None if requires => {
                    return reject(
                        "confirmation_required",
                        "this operation interrupts several running services or running dependents; preview it (POST /v1/plans) and submit with confirmed_plan_id",
                    );
                }
                _ => {}
            }
        }
        if let Some(r) = &c.restricted {
            return reject("manager_restricted", r.clone());
        }
        if let Some(owner) = super::drain::blocking_drain(&c, &int.targets) {
            if !matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit) && int.source != Source::ManagerExit {
                return Admission::Rejected {
                    code: "conflict".into(),
                    message: "budget reset is draining these targets".into(),
                    blocking_operation: Some(owner),
                };
            }
        }
        // Capacity is checked before the operation is registered: refusing here keeps the
        // failure explicit instead of turning it into a failed commit later (§6.1, §13.3).
        if let Some(e) = crate::app::manager::capacity_error_for_locked(&c, matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit)) {
            return reject("capacity_exceeded", e);
        }
        if c.exiting.is_some() && !matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit) && int.source != Source::ManagerExit {
            return reject("conflict", "manager is exiting; new mutations are rejected");
        }
        // Capacity is split into independent pools so one overloaded class cannot starve the
        // others (TECHNICAL-DESIGN §3.4): ordinary mutations, a reserved stop/cancel budget,
        // maintenance/tool tasks, and the per-target claims checked below.
        let inflight = c.state.operations.iter().filter(|o| !o.is_terminal());
        let (mut ordinary, mut stops, mut tasks) = (0u64, 0u64, 0u64);
        for o in inflight {
            match o.action {
                Action::Stop | Action::StopUntilRecovery | Action::Exit | Action::Apply => stops += 1,
                Action::Task(_) | Action::Sequence(_) | Action::Tool(_) => tasks += 1,
                _ => ordinary += 1,
            }
        }
        match &int.action {
            // preemptive control work may always use its reserved slots
            Action::Stop | Action::StopUntilRecovery | Action::Exit | Action::Apply => {
                if stops >= cfg.limits.stop_reserve.max(1) {
                    return reject(
                        "capacity_exceeded",
                        format!("stop/cancel capacity exhausted ({} in flight)", cfg.limits.stop_reserve),
                    );
                }
            }
            Action::Task(_) | Action::Sequence(_) | Action::Tool(_) => {
                if tasks >= cfg.limits.max_operations_in_flight {
                    return reject("capacity_exceeded", "too many maintenance tasks in flight");
                }
            }
            _ => {
                if ordinary + cfg.limits.stop_reserve >= cfg.limits.max_operations_in_flight && ordinary >= 1 {
                    return reject("capacity_exceeded", "too many operations in flight (stop capacity is reserved)");
                }
            }
        }
        // per-target validation
        for t in &int.targets {
            let Some(s) = cfg.services.get(t) else {
                return reject("invalid_request", format!("unknown service '{t}'"));
            };
            let rec = c.state.services.get(t).filter(|r| r.included);
            if !matches!(
                int.action,
                Action::RecoveryReset | Action::Stop | Action::StopUntilRecovery | Action::Exit | Action::Apply
            ) && rec.is_some_and(|r| {
                c.state
                    .safety_blocks
                    .iter()
                    .any(|b| b.service_uid == r.uid && b.kind == BlockKind::DeclaredCleanup)
            }) {
                return reject("conflict", format!("'{t}' has unfinished declared cleanup; run recovery retry-cleanup first"));
            }
            match &int.action {
                Action::Include => {}
                Action::Exclude => {
                    if rec.is_none() {
                        return reject("invalid_request", format!("'{t}' is not included"));
                    }
                    if s.mode == Mode::Foreground && rec.and_then(|r| r.instance.as_ref()).is_some() {
                        return reject("conflict", format!("foreground service '{t}' must be stopped before it can be excluded"));
                    }
                }
                Action::Task(_) | Action::Sequence(_) | Action::Tool(_) => {
                    if rec.is_none() {
                        return reject("invalid_request", format!("'{t}' is not included in management"));
                    }
                    if s.management == Management::Observe {
                        return reject("forbidden", format!("'{t}' is observe-only"));
                    }
                }
                _ => {
                    if rec.is_none() {
                        return reject("invalid_request", format!("'{t}' is not included in management (use 'service include')"));
                    }
                    if s.management == Management::Observe {
                        return reject("forbidden", format!("'{t}' is observe-only"));
                    }
                    if int.action == Action::Reload && !s.can_reload() {
                        return reject("unsupported", format!("'{t}' does not declare reload"));
                    }
                }
            }
            // A manager exit is preemptive: it fences and waits for owners instead of being refused.
            if int.source != Source::Manual && int.source != Source::Initial && int.source != Source::ManagerExit {
                // automatic: claims must be free
                if let Some(cl) = c.rt.get(t).and_then(|r| r.claim.clone())
                    && c.claim_active(&cl)
                {
                    return reject("conflict", format!("'{t}' is busy"));
                }
            }
        }
        if matches!(int.source, Source::Recovery | Source::PlannedStart)
            && int.extra["trigger"] != "hang"
            && int.targets.iter().any(|sid| {
                c.state.services.get(sid).is_some_and(|r| {
                    r.desired == Desired::Running
                        && r.resume
                            .as_ref()
                            .is_some_and(|ticket| ticket.intent_revision == r.intent_revision && ticket.instance_generation == r.instance_generation)
                })
            })
        {
            return reject("superseded", "temporary-start ticket takes precedence; reconsider recovery");
        }
        if int.source == Source::Resume {
            if let Err(reason) = super::resume::validate(&c, &int) {
                return reject("superseded", reason);
            }
        }
        // claims & merge
        let mut blocking = None;
        for t in int.targets.iter().filter(|_| int.action != Action::RecoveryReset) {
            if let Some(cl) = c.rt.get(t).and_then(|r| r.claim.clone()).filter(|cl| c.claim_active(cl)) {
                let Some(o) = c.state.op(&cl) else {
                    // A service stop cannot cancel a PTY task through op_cancel. The
                    // caller must end that task explicitly; manager exit drains tools.
                    if int.source != Source::ManagerExit {
                        return Admission::Rejected {
                            code: "conflict".into(),
                            message: format!("'{t}' is owned by tool task {cl}; end the tool before changing the service"),
                            blocking_operation: Some(cl),
                        };
                    }
                    continue;
                };
                if o.action.is_maintenance() && int.source != Source::ManagerExit {
                    // Maintenance owns its frozen scope until completion or explicit
                    // cancellation/cleanup. A service stop is not task cancellation.
                    let identical = o.action == int.action
                        && o.source == int.source
                        && o.params == int.params
                        && o.targets.iter().map(|x| &x.service_id).eq(int.targets.iter());
                    if !identical {
                        return Admission::Rejected {
                            code: "conflict".into(),
                            message: format!("target is owned by operation {} (maintenance task)", o.id),
                            blocking_operation: Some(o.id.clone()),
                        };
                    }
                }
                let same = o.action == int.action
                    && o.source == int.source
                    && o.params == int.params
                    && o.launch_args == launch_args
                    && o.targets.iter().map(|x| &x.service_id).collect::<Vec<_>>() == int.targets.iter().collect::<Vec<_>>();
                if same && int.source == Source::Manual {
                    return Admission::MergedInto { operation_id: o.id.clone() };
                }
                blocking = Some(o.id.clone());
            }
        }
        let preempt = matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit) || int.source == Source::ManagerExit;

        if let Some(b) = &blocking
            && !preempt
        {
            return Admission::Rejected {
                code: "conflict".into(),
                message: format!("target is owned by operation {b}"),
                blocking_operation: Some(b.clone()),
            };
        }
        if int.action == Action::Start
            && let Some(args) = args
            && let Err(reason) = runtime_args::check_running(&c, &int.targets, args)
        {
            return reject("conflict", reason);
        }
        if let Err(message) = runtime_args::check_capacity(&c, &launch_args, int.targets.len()) {
            return reject("capacity_exceeded", message);
        }
        before_state = c.state.clone();
        // automatic recovery: budget reservation
        let attempt_id = if int.attempt { Some(c.state.next_id("attempt")) } else { None };
        op_id = c.state.next_id("op");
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
            bump_fence(&mut c, &int.targets);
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
            groups: groups.clone(),
            config_revision: c.candidate.config_revision.clone(),
            run_id: run.clone(),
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
        if int.action != Action::RecoveryReset && (!preempt || blocking.is_none()) {
            for t in &int.targets {
                c.rt(t).claim = Some(op_id.clone());
            }
        }
        trim_history(&mut c);
    }
    // commit the snapshot (the mutation above was applied under the lock; persist with a no-op)
    if let Err(e) = m.persist(|_| ()).await {
        // Not durably accepted: restore the pre-admission control state (intent, budget
        // reservations, request index, operation). The in-memory dispatch fence bumped for a
        // stop is deliberately kept: an unconfirmed stop must still block old starts.
        let mut c = m.lock();
        undo_admission(&mut c, &before_state, &op_id, &int.targets, request_id.as_deref());
        m.budget.release(crate::app::budget::Class::Completion, &op_id);
        for t in &int.targets {
            if c.rt(t).claim.as_deref() == Some(&op_id) {
                c.rt(t).claim = None;
            }
        }
        return reject("storage_unavailable", e);
    }
    m.event(
        "operation",
        &format!("accepted {} {} {:?} targets={:?}", op_id, int.action.name(), int.source, int.targets),
    );
    let m2 = m.clone();
    let id2 = op_id.clone();
    spawn_op(m2, id2);
    Admission::Accepted { operation_id: op_id }
}

fn trim_history(c: &mut Core) {
    let max = c.cfg.limits.operation_history as usize;
    let terminal = c.state.operations.iter().filter(|o| o.is_terminal()).count();
    if terminal > max {
        let mut drop_n = terminal - max;
        // keep operations referenced by live suppressions / tickets
        let keep: BTreeSet<String> = c
            .state
            .suppressions
            .iter()
            .filter_map(|s| s.root_operation_id.clone())
            .chain(
                c.state
                    .services
                    .values()
                    .filter_map(|r| r.planned.as_ref().map(|t| t.exit_operation_id.clone())),
            )
            .chain(c.state.services.values().filter_map(|r| r.resume.as_ref().map(|t| t.stop_operation_id.clone())))
            .chain(c.state.pending_cleanups.iter().map(|p| p.operation_id.clone()))
            .collect();
        c.state.operations.retain(|o| {
            if drop_n > 0 && o.is_terminal() && !keep.contains(&o.id) {
                drop_n -= 1;
                false
            } else {
                true
            }
        });
    }
    // Request-generation rotation (§6.2): the new generation and its closed watermark are
    // published *first* (they are part of this very snapshot), and only then may records of
    // earlier generations be reclaimed. Pending requests are never dropped.
    let maxr = c.cfg.limits.request_retention as usize;
    if c.state.requests.len() > maxr {
        let old_generation = c.state.request_generation;
        c.state.request_generation = old_generation + 1;
        c.state.request_generation_watermark = old_generation;
        // Reclaim oldest first; anything still pending stays regardless of age.
        let mut v: Vec<_> = c.state.requests.iter().map(|(k, r)| (r.accepted_ms, k.clone())).collect();
        v.sort();
        let mut over = c.state.requests.len().saturating_sub(maxr);
        for (_, k) in v {
            if over == 0 {
                break;
            }
            let pending = c
                .state
                .requests
                .get(&k)
                .and_then(|r| c.state.op(&r.operation_id))
                .map(|o| !o.is_terminal())
                .unwrap_or(false);
            if !pending {
                c.state.requests.remove(&k);
                over -= 1;
            }
        }
    }
}
