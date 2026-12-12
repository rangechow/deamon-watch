use super::plan::impact;
use super::reservation::{self, Reservation};
use super::runtime_args;
use super::submission::PublicInput;
use crate::app::{Core, M};
use crate::config::{Management, Mode};
use crate::store::model::*;
use crate::util::now_ms;
use serde::Serialize;
use std::collections::BTreeMap;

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

pub(super) fn replay(c: &Core, record: &RequestRecord, digest: &str) -> Admission {
    if c.restricted.is_some() && c.state.op(&record.operation_id).is_some_and(|o| o.outcome == Some(Outcome::Unknown)) {
        return reject("storage_unavailable", "request outcome is awaiting storage verification");
    }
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
    int: Internal,
    request_id: Option<String>,
    session: Option<String>,
    timeout_ms: Option<u64>,
    public: Option<PublicInput>,
) -> Admission {
    let response = {
        let mut c = m.lock();
        let result = admit_locked(m, &mut c, int, request_id, session, timeout_ms, public);
        m.admissions.track(result)
    };
    response.resolve().await
}

pub(crate) fn reserve_exit(m: &M, c: &mut Core, int: Internal, request_id: Option<String>) -> super::acceptance::Response {
    let result = match &c.exiting {
        Some(id) => Admission::Existing { operation_id: id.clone() },
        None => admit_locked(m, c, int, request_id, None, Some(15 * 60_000), None),
    };
    m.admissions.track(result)
}

fn admit_locked(
    m: &M,
    c: &mut Core,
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
                            .is_some_and(|revision| crate::app::lifecycle::sidecar_initial_allowed(c, sid, revision))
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
    let digest = request_digest(m, &int, &c.candidate.config_revision, timeout_ms, args);
    if let Some(r) = request_id.as_ref().and_then(|id| c.state.requests.get(id)) {
        return replay(c, r, &digest);
    }
    let launch_args = match runtime_args::snapshot(c, &int.action, &int.targets, args) {
        Ok(snapshot) => snapshot,
        Err(reason) => return reject("invalid_request", reason),
    };
    if let Some(input) = &public {
        if input
            .fences
            .as_ref()
            .is_some_and(|epochs| *epochs != super::submission::target_epochs(c, &int.targets))
        {
            return reject("superseded", "stop or cancellation superseded the request while waiting for storage");
        }
        if request_id
            .as_ref()
            .is_some_and(|id| id.split(':').next().and_then(|s| s.parse::<u64>().ok()) != Some(c.state.request_generation))
        {
            return reject("request_expired", "request generation closed before admission");
        }
        let (digest, requires) = impact(c, &int.action, &int.targets, &launch_args);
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
    if let Some(owner) = super::drain::blocking_drain(c, &int.targets)
        && !matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit)
        && int.source != Source::ManagerExit
    {
        return Admission::Rejected {
            code: "conflict".into(),
            message: "budget reset is draining these targets".into(),
            blocking_operation: Some(owner),
        };
    }
    // Capacity is checked before the operation is registered: refusing here keeps the
    // failure explicit instead of turning it into a failed commit later (§6.1, §13.3).
    if let Some(e) = crate::app::manager::capacity_error_for_locked(c, matches!(int.action, Action::Stop | Action::StopUntilRecovery | Action::Exit)) {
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
    if int.source == Source::Recovery && !crate::app::observe::hang_admissible(c, &int) {
        return reject("superseded", "hang evidence no longer current");
    }
    if int.source == Source::Resume
        && let Err(reason) = super::resume::validate(c, &int)
    {
        return reject("superseded", reason);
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
        && let Err(reason) = runtime_args::check_running(c, &int.targets, args)
    {
        return reject("conflict", reason);
    }
    if let Err(message) = runtime_args::check_capacity(c, &launch_args, int.targets.len()) {
        return reject("capacity_exceeded", message);
    }
    reservation::register(
        m,
        c,
        int,
        Reservation {
            request_id,
            session,
            timeout_ms,
            digest,
            launch_args,
            preempt,
            blocked: blocking.is_some(),
            permit: public.and_then(|input| input.permit),
        },
    )
}
