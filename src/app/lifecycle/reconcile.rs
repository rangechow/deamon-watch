use super::startup::{BootOpts, Handoff};
use crate::app::ops::{interrupt_sequence_progress, record_cancellation, release_finished_task_pauses};
use crate::app::{HangState, Live, M, Observation, register_service};
use crate::config::{Management, Mode};
use crate::platform::{self, ProcLookup};
use crate::store::Store;
use crate::store::model::*;
use crate::util::{now_ms, now_rfc3339};

/// Reconcile persisted control state with this new run. Returns services to start for
/// the first time.
pub(super) async fn reconcile(m: &M, opts: &BootOpts, cand: &crate::config::FrozenCandidate) -> Result<Vec<String>, String> {
    let cfg = cand.config.clone();
    let run_id = m.ident.manager_run_id.clone();
    let mut initial = vec![];
    let mut sel_err = None;
    let first_project = m.lock().state.services.is_empty() && m.lock().state.runs.is_empty();
    let selection: Option<Vec<String>> = match &opts.services {
        Some(s) if !s.is_empty() => match cfg.resolve_selection(s) {
            Ok(v) => Some(v),
            Err(e) => {
                sel_err = Some(e);
                None
            }
        },
        _ if first_project => Some(cfg.ordered_services().map(|s| s.id.clone()).collect()),
        _ => None,
    };
    if let Some(e) = sel_err {
        return Err(format!("service selection: {e}"));
    }
    let selection = Some(cfg.with_sidecars(selection.unwrap_or_default()));
    let apply_op = opts.handoff.as_ref().map(|h| h.apply_op.clone());
    let origin = opts.origin.clone();
    let nonce = opts.nonce.clone();
    let mode = opts.launch_mode;
    let digest = cand.candidate_digest.clone();
    let rev = cand.config_revision.clone();
    let mut abandoned = vec![];
    m.persist(|c| {
        let now = now_ms();
        // end previous run records
        for r in c.state.runs.iter_mut().filter(|r| r.ended_ms.is_none()) {
            r.ended_ms = Some(now);
            r.end_reason = Some("superseded by new run (previous ended without a final record or by handoff)".into());
        }
        c.state.runs.push(RunRecord { run_id: run_id.clone(), launch_mode: mode, pid: std::process::id() as i32, identity: platform::self_identity(), startup_nonce: nonce.clone(), config_digest: digest.clone(), started_ms: now, ended_ms: None, end_reason: None, origin: origin.clone() });
        if c.state.runs.len() > 50 {
            let n = c.state.runs.len() - 50;
            c.state.runs.drain(..n);
        }
        c.state.current_config = Some(ConfigRef { candidate_digest: digest.clone(), config_revision: rev.clone() });
        // Record which boot this state belongs to: external identity evidence written by a
        // service locator is only comparable inside the same boot (reboot / container
        // recreation invalidates it), see TECHNICAL-DESIGN §7.3.
        c.state.boot_generation = platform::boot_generation();
        // previous-run operations
        let prev_ops: Vec<String> = c.state.operations.iter().filter(|o| {
            o.run_id != run_id && (!o.is_terminal()
                || (matches!(o.action, Action::Exit | Action::Apply)
                    && !matches!(o.outcome, Some(Outcome::Success | Outcome::Abandoned))))
        }).map(|o| o.id.clone()).collect();
        for id in prev_ops {
            let o = c.state.op(&id).cloned().unwrap();
            // A terminal reset and its budget boundary were one committed snapshot.
            // result_pending only meant the old waiter had not received its ACK yet.
            if o.action == Action::RecoveryReset && o.phase == Phase::Terminal {
                if let Some(record) = c.state.op_mut(&id) { record.result_pending = false; }
                continue;
            }
            let is_handoff_apply = apply_op.as_deref() == Some(id.as_str());
            if is_handoff_apply {
                continue;
            }
            let mut unknown_exec = vec![];
            for s in &o.steps {
                match s.state {
                    StepState::Released | StepState::Unknown if s.ended_ms.is_none() || s.state == StepState::Unknown => {
                        if let Some(e) = &s.executor {
                            let alive = match &e.os_identity {
                                Some(id) => !matches!(platform::verify(e.pid, id), ProcLookup::Absent),
                                None => false,
                            } || e.pgid.map(platform::group_alive).unwrap_or(false);
                            // foreground run steps are the business instance itself (handled below)
                            if alive && s.action != "foreground.run" {
                                unknown_exec.push((s.service_id.clone(), e.clone()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            for (sid, e) in unknown_exec {
                if let Some(uid) = sid.as_ref().and_then(|s| c.state.services.get(s)).map(|r| r.uid.clone()) {
                    let bid = c.state.next_id("block");
                    c.state.safety_blocks.push(SafetyBlock { id: bid, service_uid: uid, kind: BlockKind::ExecutionUnknown, reason: format!("executor of step {} from previous run is still alive", e.step_id), created_ms: now, executor: Some(e) });
                }
            }
            let released = o.steps.iter().any(|s| matches!(s.state, StepState::Released | StepState::Finished | StepState::Unknown));
            if let Some(att) = &o.attempt_id {
                for t in &o.targets {
                    if let Some(r) = c.state.services.get_mut(&t.service_id) {
                        if let Some(p) = r.budget.reserved.iter().position(|a| a == att) {
                            r.budget.reserved.remove(p);
                            if released && o.source == Source::Recovery {
                                r.budget.used += 1;
                            }
                        }
                        if let Some(tk) = r.planned.as_mut()
                            && tk.attempt_id.as_deref() == Some(att.as_str()) && tk.state == TicketState::Reserved {
                                tk.state = if released { TicketState::Consumed } else { TicketState::Available };
                            }
                    }
                }
            }
            let is_exit = matches!(o.action, Action::Exit | Action::Apply);
            record_cancellation(c, &o, true);
            if let Some(op) = c.state.op_mut(&id) {
                if is_exit && op.outcome.is_some() {
                    op.extra["previous_outcome"] = serde_json::json!(op.outcome);
                    op.extra["previous_error"] = serde_json::json!(op.error);
                }
                op.phase = Phase::Terminal;
                op.result_pending = false;
                op.ended_ms = Some(now);
                op.outcome = Some(if is_exit { Outcome::Abandoned } else { Outcome::Unknown });
                op.error = Some(if is_exit { "abandoned: a new manager run started".into() } else { "manager run ended before the operation finished; results re-verified by the new run".into() });
                for it in op.items.iter_mut().filter(|i| i.outcome.is_none()) {
                    it.outcome = Some(Outcome::Unknown);
                    it.phase = Some(Phase::Terminal);
                }
                interrupt_sequence_progress(op);
            }
            if is_exit {
                abandoned.push(id.clone());
            }
        }
        // A new run releases only suppressions rooted at previous-run exits (completed,
        // failed or abandoned); other sources (user pause, cancel, group failure of other
        // roots) and safety blocks are kept.
        let prev_exits: Vec<String> = c.state.operations.iter().filter(|o| matches!(o.action, Action::Exit | Action::Apply) && o.run_id != run_id).map(|o| o.id.clone()).collect();
        c.state.suppressions.retain(|s| s.root_operation_id.as_ref().map(|r| !prev_exits.contains(r)).unwrap_or(true));
        // services: align with configuration
        let mut retire = vec![];
        for (sid, r) in c.state.services.iter_mut() {
            match cfg.services.get(sid) {
                Some(s) => {
                    r.budget.limit = s.recovery.max_attempts;
                    if r.mode != s.mode
                        && r.instance.is_none() {
                            r.mode = s.mode;
                        }
                }
                None => {
                    // removed from configuration
                    if r.mode == Mode::Daemon || r.instance.is_none() {
                        retire.push(sid.clone());
                    }
                }
            }
        }
        for sid in retire {
            if let Some(mut r) = c.state.services.remove(&sid) {
                r.included = false;
                r.runtime_args.clear();
                let uid = r.uid.clone();
                c.state.retired_services.push(r);
                for s in c.state.suppressions.iter_mut() {
                    s.targets.remove(&uid);
                }
            }
        }
        c.state.suppressions.retain(|s| !s.targets.is_empty());
        // mode changes with a live instance → block
        let mut blocks = vec![];
        for (sid, r) in &c.state.services {
            if let Some(s) = cfg.services.get(sid)
                && r.mode != s.mode && r.instance.is_some() && !c.state.safety_blocks.iter().any(|b| b.service_uid == r.uid) {
                    blocks.push((r.uid.clone(), format!("management mode changed from {:?} to {:?} while an instance is recorded; stop it first", r.mode, s.mode)));
                }
        }
        for (uid, why) in blocks {
            let id = c.state.next_id("block");
            c.state.safety_blocks.push(SafetyBlock { id, service_uid: uid, kind: BlockKind::IdentityUnknown, reason: why, created_ms: now, executor: None });
        }
        // first inclusion
        if let Some(sel) = &selection {
            for sid in sel {
                let s = &cfg.services[sid];
                let included = c.state.services.get(sid).map(|r| r.included).unwrap_or(false);
                if !included {
                    let rec = register_service(&mut c.state, sid, s.mode, s.recovery.max_attempts);
                    c.state.services.insert(sid.clone(), rec);
                    if s.enabled && s.management == Management::Managed {
                        initial.push(sid.clone());
                    }
                }
            }
        }
        // foreground instances recorded by an older run
        let mut orphans = vec![];
        for (sid, r) in c.state.services.iter_mut() {
            if r.mode != Mode::Foreground {
                continue;
            }
            if let Some(inst) = r.instance.clone() {
                if inst.manager_run_id == run_id {
                    continue;
                }
                let alive = match platform::verify(inst.pid, &inst.os_identity) {
                    ProcLookup::Absent => inst.pgid.map(platform::group_alive).unwrap_or(false),
                    _ => true,
                };
                if alive {
                    orphans.push((r.uid.clone(), sid.clone(), inst.pid));
                } else {
                    // ended: if it ended because of the abandoned exit, keep its ticket
                    r.instance = None;
                }
            }
        }
        for (uid, sid, pid) in orphans {
            if !c.state.safety_blocks.iter().any(|b| b.service_uid == uid && b.kind == BlockKind::OrphanForeground) {
                let id = c.state.next_id("block");
                c.state.safety_blocks.push(SafetyBlock { id, service_uid: uid, kind: BlockKind::OrphanForeground, reason: format!("foreground instance pid {pid} of '{sid}' from a previous run is still alive; dw cannot re-attach its stdio/wait; stop it (service stop) or re-verify"), created_ms: now, executor: None });
            }
        }
        // All executor, identity and orphan blocks are now known. Completed operation pauses
        // retain only unresolved targets; user pauses and tool-owned pauses stay untouched.
        release_finished_task_pauses(&mut c.state);
    })
    .await?;
    for a in &abandoned {
        m.event("manager", &format!("abandoned unfinished exit/apply operation {a} from a previous run"));
    }
    // seed runtime observations
    {
        let mut c = m.lock();
        let svcs: Vec<(String, bool)> = c
            .state
            .services
            .iter()
            .map(|(k, r)| (k.clone(), r.mode == Mode::Foreground && r.instance.is_none()))
            .collect();
        for (sid, fg_absent) in svcs {
            let hang_cfg = c.cfg.services.get(&sid).map(|s| s.hang_check.is_some()).unwrap_or(false);
            let rt = c.rt(&sid);
            rt.hang = Some(HangState::new(hang_cfg));
            if fg_absent {
                rt.obs = Observation {
                    liveness: Live::Absent,
                    at_ms: now_ms(),
                    reason: "not running".into(),
                    ..Default::default()
                };
            }
        }
        for (sid, r) in c.state.services.clone() {
            if r.mode == Mode::Foreground && r.instance.is_some() {
                c.rt(&sid).obs = Observation {
                    liveness: Live::Unknown,
                    at_ms: now_ms(),
                    reason: "orphan from a previous run (restricted)".into(),
                    pid: r.instance.as_ref().map(|i| i.pid),
                    ..Default::default()
                };
            }
        }
        m.touch(&mut c);
    }
    let _ = sel_err;
    Ok(initial)
}

pub(super) async fn complete_handoff(m: &M, h: &Handoff) {
    let run = m.ident.manager_run_id.clone();
    let ok = {
        let c = m.lock();
        c.state
            .op(&h.apply_op)
            .map(|o| o.extra.get("nonce").and_then(|v| v.as_str()) == Some(h.nonce.as_str()))
            .unwrap_or(false)
    };
    let digest = m.lock().candidate.candidate_digest.clone();
    let _ = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(&h.apply_op) {
                o.phase = Phase::Terminal;
                o.ended_ms = Some(now_ms());
                if ok {
                    o.outcome = Some(Outcome::Success);
                    o.extra["stage"] = serde_json::json!("applied");
                    o.extra["new_run_id"] = serde_json::json!(run);
                    o.extra["applied_candidate"] = serde_json::json!(digest);
                } else {
                    o.outcome = Some(Outcome::Failed);
                    o.error = Some("handoff nonce mismatch".into());
                }
            }
        })
        .await;
    let rec = serde_json::json!({"kind": "config_apply_handoff", "operation_id": h.apply_op, "new_run_id": run, "applied": ok, "candidate_digest": digest, "at": now_rfc3339()});
    let _ = Store::publish_receipt(&m.ident.deployment_root, &format!("../receipts/apply-{}", h.apply_op), &rec);
    m.event("apply", &format!("config apply {} completed in new run {run}: applied={ok}", h.apply_op));
}
