use super::handoff::spawn_handoff_helper;
use super::tools::finish_tool_record;
use crate::app::ops::{Admission, Internal, reserve_exit};
use crate::app::{Core, M, ServeOutcome, svc};
use crate::config::Mode;
use crate::store::model::*;
use crate::terminal::TerminalTask;
use crate::util::{now_ms, now_rfc3339, random_hex128};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

// Exit

/// Expand the requested exit scope into an explicit set of background service ids.
///
/// `--stop-daemons` accepts stable ids and `@group` names; `--all-daemons` means every
/// included background service. The two are mutually exclusive. Errors are returned as
/// `(code, message)` so the caller rejects the exit instead of degrading it to "stop all".
fn resolve_exit_scope(
    cfg: &crate::config::ProjectConfig,
    requested: &[String],
    all: bool,
    included: impl Fn(&str) -> bool,
) -> Result<Vec<String>, (String, String)> {
    if all && !requested.is_empty() {
        return Err(("invalid_request".into(), "--stop-daemons and --all-daemons are mutually exclusive".into()));
    }
    if all {
        return Ok(cfg
            .services
            .iter()
            .filter(|(sid, s)| s.mode == Mode::Daemon && included(sid))
            .map(|(sid, _)| sid.clone())
            .collect());
    }
    if requested.is_empty() {
        return Ok(vec![]);
    }
    if requested.iter().any(|name| name.trim().is_empty()) {
        return Err(("invalid_request".into(), "empty entry in --stop-daemons".into()));
    }
    let mut out = cfg
        .resolve_selection_with_all_filter(requested, included)
        .map_err(|message| ("invalid_request".into(), message))?;
    if let Some(d) = out.iter().find(|d| !cfg.services.contains_key(*d)) {
        return Err(("invalid_request".into(), format!("unknown service '{d}'")));
    }
    // Preserve the historical exit-scope ordering; normal selections keep declaration order.
    out.sort();
    Ok(out)
}

/// Begin a normal manager exit (optionally as part of a config apply).
pub async fn begin_exit(m: &M, stop_daemons: Vec<String>, all_daemons: bool, apply: Option<serde_json::Value>, request_id: Option<String>) -> Admission {
    begin_checked_exit(m, stop_daemons, all_daemons, apply, request_id, None).await
}

/// Final apply validation must share the lock that fences new manual launches.
pub(super) async fn begin_checked_exit(
    m: &M,
    stop_daemons: Vec<String>,
    all_daemons: bool,
    apply: Option<serde_json::Value>,
    request_id: Option<String>,
    next_config: Option<&crate::config::ProjectConfig>,
) -> Admission {
    try_begin_exit(m, stop_daemons, all_daemons, apply, request_id, next_config)
        .await
        .unwrap_or_else(|()| Admission::Rejected {
            code: "conflict".into(),
            message: "configuration is changing; retry shutdown after reload".into(),
            blocking_operation: None,
        })
}

/// Keep configuration races distinct from other admission failures: a received signal
/// must survive a reload, while ordinary API requests still return an explicit conflict.
pub(super) async fn try_begin_exit(
    m: &M,
    stop_daemons: Vec<String>,
    all_daemons: bool,
    apply: Option<serde_json::Value>,
    request_id: Option<String>,
    next_config: Option<&crate::config::ProjectConfig>,
) -> Result<Admission, ()> {
    let response = {
        let mut c = m.lock();
        if c.reloading {
            return Err(());
        }
        // Expand and validate against the same configuration and membership as the exit reservation.
        let cfg = &c.cfg;
        let requested = match resolve_exit_scope(cfg, &stop_daemons, all_daemons, |sid| c.svc(sid).is_some_and(|r| r.included)) {
            Ok(v) => v,
            Err((code, message)) => {
                return Ok(Admission::Rejected {
                    code,
                    message,
                    blocking_operation: None,
                });
            }
        };
        let (targets, keep, stop_list) = {
            let mut t = vec![];
            let mut keep = vec![];
            let mut stop_list = vec![];
            for (sid, r) in &c.state.services {
                if !r.included {
                    continue;
                }
                let is_fg = cfg.services.get(sid).map(|s| s.mode == Mode::Foreground).unwrap_or(r.mode == Mode::Foreground);
                if is_fg {
                    t.push(sid.clone());
                } else if requested.iter().any(|d| d == sid) {
                    t.push(sid.clone());
                    stop_list.push(sid.clone());
                } else {
                    keep.push(sid.clone());
                }
            }
            // A requested id that is not an included background service cannot be honoured; the
            // expansion must match the current scope exactly rather than quietly stop something
            // else (or nothing).
            for d in &requested {
                let ok = cfg.services.get(d).map(|s| s.mode == Mode::Daemon).unwrap_or(false) && c.state.services.get(d).map(|r| r.included).unwrap_or(false);
                if !ok {
                    return Ok(Admission::Rejected {
                        code: "invalid_request".into(),
                        message: format!("'{d}' is not an included background service"),
                        blocking_operation: None,
                    });
                }
            }
            (t, keep, stop_list)
        };
        let action = if apply.is_some() { Action::Apply } else { Action::Exit };
        // Freeze the *expanded* per-service list into the operation snapshot: anything newly
        // included after this point is not part of this exit.
        let extra = serde_json::json!({
            "stop_foreground": targets.iter().filter(|t| !stop_list.contains(t)).collect::<Vec<_>>(),
            "stop_daemons": stop_list,
            "keep_daemons": keep,
            "stage": "exit_preparing",
            "apply": apply,
            "nonce": random_hex128(),
            "launch_mode": m.ident.launch_mode,
        });
        let int = Internal {
            action,
            source: Source::ManagerExit,
            targets,
            attempt: false,
            params: BTreeMap::new(),
            extra,
        };
        if let Some(next) = next_config
            && let Err(message) = crate::app::ops::check_config(&c.state, next)
        {
            return Ok(Admission::Rejected {
                code: "conflict".into(),
                message,
                blocking_operation: None,
            });
        }
        // Claims, dispatch fences, exiting ID and the durable snapshot share one lock.
        reserve_exit(m, &mut c, int, request_id)
    };
    Ok(response.resolve().await)
}

pub async fn run_exit(m: &M, op: &Operation) {
    exit_flow(m, op).await
}

pub async fn run_apply(m: &M, op: &Operation) {
    exit_flow(m, op).await
}

async fn set_stage(m: &M, op_id: &str, stage: &str) {
    let _ = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(op_id) {
                o.extra["stage"] = serde_json::json!(stage);
            }
        })
        .await;
}

async fn exit_flow(m: &M, op: &Operation) {
    let op_id = op.id.clone();
    let targets: Vec<String> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    let all_uids: std::collections::BTreeSet<String> = { m.lock().state.services.values().filter(|r| r.included).map(|r| r.uid.clone()).collect() };
    let explicit_daemons: Vec<String> = op
        .extra
        .get("stop_daemons")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    // 1. exit suppression rooted at this operation + explicit daemon stop intent
    let _ = m
        .persist(|c| {
            if !all_uids.is_empty() {
                let id = c.state.next_id("sup");
                c.state.suppressions.push(Suppression {
                    id,
                    kind: SuppressionKind::ManagerExit,
                    root_operation_id: Some(op_id.clone()),
                    targets: all_uids.clone(),
                    reason: format!("manager exit {op_id}"),
                    created_ms: now_ms(),
                });
            }
            for d in &explicit_daemons {
                if let Some(r) = c.state.services.get_mut(d) {
                    r.desired = Desired::Stopped;
                    r.runtime_args.clear();
                    r.intent_revision += 1;
                }
            }
            if let Some(o) = c.state.op_mut(&op_id) {
                o.extra["stage"] = serde_json::json!("exit_draining");
            }
        })
        .await;
    // 2. drain conflicting operations (cancel and wait)
    let others: Vec<String> = {
        m.lock()
            .state
            .operations
            .iter()
            .filter(|o| !o.is_terminal() && o.id != op_id)
            .map(|o| o.id.clone())
            .collect()
    };
    for o in &others {
        let _ = crate::app::ops::cancel(m, o).await;
    }
    let drain_deadline = op.deadline_ms.min(now_ms() + 15_000);
    loop {
        let pending = {
            m.lock()
                .state
                .operations
                .iter()
                .any(|o| !o.is_terminal() && o.id != op_id && others.contains(&o.id))
        };
        if !pending || now_ms() > drain_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let still_pending = { m.lock().state.operations.iter().any(|o| !o.is_terminal() && o.id != op_id) };
    if still_pending {
        m.event(
            "exit",
            "some operations did not finish while draining; their results stay unknown and their claims are kept",
        );
    }
    // 3. tools
    let tools: Vec<Arc<TerminalTask>> = m.tools.lock().unwrap().values().cloned().collect();
    let mut tools_ok = true;
    for t in tools {
        let st = t.terminate(Duration::from_secs(3)).await;
        if matches!(st, crate::terminal::TaskStatus::CleanupIncomplete { .. }) {
            tools_ok = false;
        }
        finish_tool_record(m, t.task_id(), &format!("{st:?}")).await;
    }
    // A finished executor is not proof that required application cleanup completed.
    // Old-run tools can be absent from the live map while their durable claim remains.
    let mut blocked = std::collections::BTreeSet::new();
    {
        let c = m.lock();
        if !c.state.pending_cleanups.is_empty() || c.state.tasks.iter().any(|t| t.ended_ms.is_none() || t.status.contains("CleanupIncomplete")) || still_pending
        {
            tools_ok = false;
        }
        for target in &targets {
            let uid = c.state.services.get(target).map(|s| s.uid.as_str());
            let unfinished_tool = c
                .state
                .tasks
                .iter()
                .any(|t| (t.ended_ms.is_none() || t.status.contains("CleanupIncomplete")) && t.targets.contains(target));
            let unfinished_op = c
                .state
                .operations
                .iter()
                .any(|o| o.id != op_id && !o.is_terminal() && o.targets.iter().any(|t| &t.service_id == target));
            let unresolved = c
                .state
                .safety_blocks
                .iter()
                .any(|b| Some(b.service_uid.as_str()) == uid && b.kind != BlockKind::OrphanForeground);
            if unfinished_tool || unfinished_op || unresolved {
                blocked.insert(target.clone());
            }
        }
    }
    // A blocked member aborts the selected strong group, while independent groups continue.
    for group in crate::app::ops::strong_groups(&m.cfg(), &targets) {
        if group.iter().any(|s| blocked.contains(s)) {
            blocked.extend(group);
        }
    }
    let eligible: Vec<String> = targets.iter().filter(|t| !blocked.contains(*t)).cloned().collect();
    // 4. Stop only targets whose previous owners and required cleanup have ended.
    set_stage(m, &op_id, "exit_stopping").await;
    {
        let mut c = m.lock();
        for t in &eligible {
            c.rt(t).claim = Some(op_id.clone());
        }
        if let Some(exit) = c.state.op_mut(&op_id) {
            for item in exit.items.iter_mut().filter(|i| blocked.contains(&i.service_id)) {
                item.phase = Some(Phase::Terminal);
                item.outcome = Some(Outcome::Skipped);
                item.cleanup = Some("incomplete".into());
                item.message = Some("previous operation/tool or required cleanup is unresolved; complete or re-verify it before retrying exit".into());
            }
        }
    }
    let mut results = stop_for_exit(m, op, &eligible).await;
    results.extend(blocked.into_iter().map(|s| (s, false)));
    let failed: Vec<String> = results.iter().filter(|(_, ok)| !ok).map(|(s, _)| s.clone()).collect();
    // Stopping a service can itself introduce a failed declared cleanup.
    tools_ok &= m.lock().state.pending_cleanups.is_empty();
    if failed.is_empty() && tools_ok {
        set_stage(m, &op_id, "exit_committing").await;
        let is_apply = op.action == Action::Apply;
        let fg_handoff = is_apply && m.ident.launch_mode == LaunchMode::Foreground;
        let commit = m
            .persist(|c| {
                if let Some(o) = c.state.op_mut(&op_id) {
                    o.extra["stage"] = serde_json::json!(if is_apply { "awaiting_handoff" } else { "terminating" });
                    if !is_apply {
                        o.result_pending = true;
                        o.phase = Phase::Terminal;
                        o.outcome = Some(Outcome::Success);
                        o.ended_ms = Some(now_ms());
                    } else {
                        o.extra["handoff_kind"] = serde_json::json!(if fg_handoff { "exec_replacement" } else { "process_exit" });
                    }
                    for it in o.items.iter_mut() {
                        it.phase = Some(Phase::Terminal);
                    }
                }
                let run = m.ident.manager_run_id.clone();
                for r in c.state.runs.iter_mut().filter(|r| r.run_id == run) {
                    r.ended_ms = Some(now_ms());
                    r.end_reason = Some(if is_apply {
                        format!("config apply {op_id}")
                    } else {
                        format!("normal exit {op_id}")
                    });
                }
            })
            .await;
        if let Err(e) = commit {
            m.event("exit", &format!("exit state could not be saved: {e}; staying connected"));
            let mut c = m.lock();
            fail_exit(&mut c, &op_id, "exit state was not durably saved");
            m.touch(&mut c);
            return;
        }
        m.hooks().point("exit_result_before_receipt").await;
        let receipt_kind = if fg_handoff { "exec_handoff_prepared" } else { "exit" };
        let receipt = serde_json::json!({
            "kind": receipt_kind,
            "format": 1,
            "deployment_id": m.ident.deployment_id,
            "project_id": m.ident.project_id,
            "store_id": m.ident.store_id,
            "manager_run_id": m.ident.manager_run_id,
            "operation_id": op_id,
            "state_revision": m.lock().state_revision,
            "pid": m.ident.pid,
            "process_identity": m.ident.process_identity,
            "launch_mode": m.ident.launch_mode,
            "result": "success",
            "at": now_rfc3339(),
        });
        let rname = format!("{receipt_kind}-{}", m.ident.manager_run_id);
        if let Err(e) = crate::util::atomic_write(
            &m.ident.deployment_root.join("receipts").join(format!("{rname}.json")),
            &serde_json::to_vec_pretty(&receipt).unwrap(),
            0o644,
        ) {
            m.event("exit", &format!("receipt publication failed: {e}; staying up"));
            let _ = m.persist(|c| fail_exit(c, &op_id, "receipt publication failed")).await;
            return;
        }
        {
            let mut c = m.lock();
            if let Some(o) = c.state.op_mut(&op_id) {
                o.result_pending = false;
            }
            m.touch(&mut c);
        }
        m.event(
            "exit",
            &format!(
                "exit {op_id} complete; daemons kept: {}",
                op.extra.get("keep_daemons").map(|v| v.to_string()).unwrap_or_default()
            ),
        );
        // grace period so waiters can observe the terminal state
        tokio::time::sleep(Duration::from_millis(300)).await;
        if is_apply {
            let digest = op.extra["apply"]["candidate_digest"].as_str().unwrap_or_default().to_string();
            let nonce = op.extra["nonce"].as_str().unwrap_or_default().to_string();
            if fg_handoff {
                let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "dw".into());
                let fds = m.lock_fds.lock().unwrap().clone();
                let argv = vec![
                    exe,
                    "__successor".into(),
                    "--root".into(),
                    m.ident.deployment_root.display().to_string(),
                    "--project".into(),
                    m.ident.project_id.clone(),
                    "--candidate".into(),
                    digest,
                    "--apply-op".into(),
                    op_id.clone(),
                    "--nonce".into(),
                    nonce,
                    "--lock-fds".into(),
                    fds.iter().map(|fd| fd.to_string()).collect::<Vec<_>>().join(","),
                    "--launch-mode".into(),
                    "foreground".into(),
                ];
                m.request_shutdown(ServeOutcome::Exec { argv, keep_fds: fds });
            } else {
                match spawn_handoff_helper(m, &digest, &op_id, &nonce) {
                    Ok(()) => m.request_shutdown(ServeOutcome::Exit(0)),
                    Err(e) => {
                        let _ = m.persist(|c| fail_exit(c, &op_id, &format!("cannot start handoff helper: {e}"))).await;
                    }
                }
            }
        } else {
            m.request_shutdown(ServeOutcome::Exit(0));
        }
    } else {
        let msg = format!(
            "exit failed: targets not confirmed stopped: {failed:?}{}",
            if tools_ok { "" } else { "; tool cleanup incomplete" }
        );
        m.event("exit", &msg);
        let _ = m.persist(|c| fail_exit(c, &op_id, &msg)).await;
        {
            let mut c = m.lock();
            for t in &targets {
                if c.rt(t).claim.as_deref() == Some(&op_id) {
                    c.rt(t).claim = None;
                }
            }
        }
    }
}

fn fail_exit(c: &mut Core, op_id: &str, msg: &str) {
    // Exit-rooted suppressions stay in place after a failure: nothing restarts until the user
    // either retries `manager shutdown` or explicitly recovers with `manager recover`.
    c.exiting = None;
    let run_id = c.state.op(op_id).map(|o| o.run_id.clone());
    for run in c.state.runs.iter_mut().filter(|r| Some(&r.run_id) == run_id.as_ref()) {
        run.ended_ms = None;
        run.end_reason = None;
    }
    if let Some(o) = c.state.op_mut(op_id) {
        o.result_pending = false;
        o.phase = Phase::Terminal;
        o.outcome = Some(Outcome::Failed);
        o.ended_ms = Some(now_ms());
        o.error = Some(msg.to_string());
        o.extra["stage"] = serde_json::json!("exit_failed");
        for it in o.items.iter_mut() {
            if it.outcome.is_none() {
                it.outcome = Some(Outcome::Unknown);
            }
            it.phase = Some(Phase::Terminal);
        }
    }
}

/// Explicitly abandon a failed exit operation and resume management.
///
/// Only suppressions *rooted at that exit operation* are released (including group-failure
/// suppressions derived from it). User pauses, cancel suppressions of other roots, manual
/// stop intents, budgets and safety blocks are untouched (TECHNICAL-DESIGN §10.3).
pub async fn recover_from_failed_exit(m: &M, force: bool) -> Result<serde_json::Value, (String, String)> {
    let (op_id, stage) = {
        let c = m.lock();
        if let Some(active) = &c.exiting {
            return Err(("conflict".into(), format!("exit {active} is still in progress")));
        }
        // Only the most recent exit-like operation can be recovered, and only while it is the
        // failed one (a later successful exit supersedes it).
        let failed = c
            .state
            .operations
            .iter()
            .rev()
            .find(|o| matches!(o.action, Action::Exit | Action::Apply))
            .filter(|o| o.outcome == Some(Outcome::Failed) && o.extra["stage"] == "exit_failed");
        match failed {
            Some(o) => (o.id.clone(), "exit_failed"),
            None => return Err(("not_found".into(), "there is no failed exit to recover from".into())),
        }
    };
    // An unfinished cleanup or an unresolved executor must not be released by this action.
    let blocking: Vec<String> = {
        let c = m.lock();
        c.state
            .safety_blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::CleanupIncomplete | BlockKind::ExecutionUnknown))
            .map(|b| format!("{} ({:?}): {}", b.id, b.kind, b.reason))
            .collect()
    };
    if !blocking.is_empty() && !force {
        return Err((
            "conflict".into(),
            format!(
                "unresolved executor/cleanup facts remain: {}; re-verify first (dw recovery reverify) or pass --force to resume anyway (those targets stay blocked)",
                blocking.join("; ")
            ),
        ));
    }
    let _ = stage;
    let r = m
        .persist(|c| {
            let before = c.state.suppressions.len();
            c.state.suppressions.retain(|s| s.root_operation_id.as_deref() != Some(op_id.as_str()));
            let released = before - c.state.suppressions.len();
            // mark the exit as recovered so a second recover is rejected
            if let Some(o) = c.state.op_mut(&op_id) {
                o.extra["stage"] = json!("recovered");
            }
            let remaining: Vec<_> = c
                .state
                .suppressions
                .iter()
                .map(|s| serde_json::json!({"id": s.id, "kind": s.kind, "targets": s.targets}))
                .collect();
            serde_json::json!({
                "exit_operation": op_id,
                "released_suppressions": released,
                "still_active": remaining,
                "safety_blocks": c.state.safety_blocks.iter().map(|b| json!({"id": b.id, "kind": b.kind, "reason": b.reason})).collect::<Vec<_>>(),
            })
        })
        .await
        .map_err(|e| ("storage_unavailable".to_string(), e))?;
    m.event(
        "exit",
        &format!("recovered management after failed exit {op_id} (exit-rooted suppressions released)"),
    );
    crate::app::ops::spawn_reconsider(m.clone());
    Ok(r)
}

/// Stop exit targets in reverse dependency order; each confirmed foreground stop commits its
/// planned-start ticket immediately (so other targets' failures cannot lose it).
async fn stop_for_exit(m: &M, op: &Operation, targets: &[String]) -> Vec<(String, bool)> {
    let cfg = m.cfg();
    let done: Arc<Mutex<BTreeMap<String, bool>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let notify = Arc::new(tokio::sync::Notify::new());
    let groups = crate::app::ops::strong_groups(&cfg, targets);
    let mut hs = vec![];
    for t in targets {
        let (m2, op2, t2, done2, nt, cfg2, tg, groups2) = (
            m.clone(),
            op.clone(),
            t.clone(),
            done.clone(),
            notify.clone(),
            cfg.clone(),
            targets.to_vec(),
            groups.clone(),
        );
        hs.push(tokio::spawn(async move {
            // dependents in scope must be stopped first
            let deps: Vec<(String, crate::config::Coupling)> = cfg2
                .services
                .iter()
                .filter(|(s, sc)| tg.contains(s) && sc.depends_on.contains_key(&t2))
                .map(|(s, sc)| (s.clone(), sc.depends_on[&t2]))
                .collect();
            let mut aborted = None;
            loop {
                if now_ms() >= op2.deadline_ms {
                    aborted = Some("manager exit deadline reached while waiting for dependencies".into());
                    break;
                }
                let n = nt.notified();
                let d = done2.lock().unwrap().clone();
                if deps.iter().all(|(x, _)| d.contains_key(x)) {
                    if let Some((x, _)) = deps.iter().find(|(x, c)| *c == crate::config::Coupling::Strong && d.get(x) == Some(&false)) {
                        aborted = Some(format!("strong dependent '{x}' failed to stop"));
                    }
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_millis(500), n).await;
            }
            let uid = svc::uid_of(&m2, &t2);
            let it = match aborted {
                Some(why) => TargetResult {
                    service_id: t2.clone(),
                    uid,
                    outcome: Some(Outcome::Skipped),
                    message: Some(why),
                    ..Default::default()
                },
                None => svc::stop_service(&m2, &op2.id, &t2).await,
            };
            let ok = it.outcome == Some(Outcome::Success);
            let is_fg = cfg2.services.get(&t2).map(|s| s.mode == Mode::Foreground).unwrap_or(false);
            let genr = { m2.lock().state.services.get(&t2).map(|r| r.instance_generation).unwrap_or(0) };
            let opid = op2.id.clone();
            let _ = m2
                .persist(|c| {
                    if let Some(o) = c.state.op_mut(&opid)
                        && let Some(x) = o.items.iter_mut().find(|x| x.service_id == t2)
                    {
                        *x = it.clone();
                        x.phase = Some(Phase::Terminal);
                    }
                    if ok
                        && is_fg
                        && let Some(r) = c.state.services.get_mut(&t2)
                        && r.desired == Desired::Running
                        && it.action_result.as_deref() != Some("noop")
                    {
                        r.planned = Some(PlannedTicket {
                            exit_operation_id: opid.clone(),
                            instance_generation: genr,
                            state: TicketState::Available,
                            attempt_id: None,
                        });
                    }
                })
                .await;
            if !ok && let Some(g) = groups2.iter().find(|g| g.contains(&t2)) {
                let mut c = m2.lock();
                svc::bump_fence(&mut c, g);
            }
            done2.lock().unwrap().insert(t2.clone(), ok);
            nt.notify_waiters();
        }));
    }
    for h in hs {
        let _ = h.await;
    }
    let r = done.lock().unwrap().clone();
    r.into_iter().collect()
}

#[cfg(test)]
mod scope_tests {
    use super::resolve_exit_scope;
    use crate::config::{FrozenCandidate, LoadOptions, load};
    use std::collections::BTreeMap;
    use std::io::Write;

    fn cfg_of(yaml: &str) -> crate::config::ProjectConfig {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.yaml");
        std::fs::File::create(&path).unwrap().write_all(yaml.as_bytes()).unwrap();
        let env: BTreeMap<String, String> = [("PATH".to_string(), "/usr/bin:/bin".to_string())].into_iter().collect();
        let FrozenCandidate { config, .. } = load(&LoadOptions {
            files: vec![path],
            base_env: env,
        })
        .unwrap();
        config
    }

    const YAML: &str = r#"
schema_version: 2
project_id: demo
groups:
  backend: [db, cache]
  empty: []
  mixed: [db, api]
services:
  db:
    mode: daemon
    daemon:
      pid_file: {path: run/db.pid}
      start: {command: [/bin/true], response: exit_code}
      stop: {command: [/bin/true], response: exit_code}
  cache:
    mode: daemon
    daemon:
      pid_file: {path: run/cache.pid}
      start: {command: [/bin/true], response: exit_code}
      stop: {command: [/bin/true], response: exit_code}
  api:
    mode: foreground
    foreground: {run: {command: [/bin/true]}}
"#;

    #[test]
    fn expands_groups_ids_and_all() {
        let cfg = cfg_of(YAML);
        let resolve = |names: &[String], all| resolve_exit_scope(&cfg, names, all, |_| true);
        // Explicit ids and @group union, deduplicated and sorted.
        let v = resolve(&["db".into(), "@backend".into()], false).unwrap();
        assert_eq!(v, vec!["cache".to_string(), "db".to_string()]);
        // `group:` spelling is accepted too.
        let v = resolve(&["group:backend".into()], false).unwrap();
        assert_eq!(v, vec!["cache".to_string(), "db".to_string()]);
        // Built-in all includes foreground entries; the caller still validates daemon scope.
        assert_eq!(resolve(&["@all".into()], false).unwrap(), ["api", "cache", "db"]);
        assert_eq!(resolve(&["group:all".into()], false).unwrap(), ["api", "cache", "db"]);
        // --all-daemons means every daemon, never a foreground service.
        let v = resolve(&[], true).unwrap();
        assert_eq!(v, vec!["cache".to_string(), "db".to_string()]);
        // Neither flag: nothing extra is stopped.
        assert!(resolve(&[], false).unwrap().is_empty());
        // The two forms are mutually exclusive.
        assert!(resolve(&["db".into()], true).is_err());
    }

    #[test]
    fn partial_scope_filters_only_implicit_targets() {
        let cfg = cfg_of(YAML);
        let included = |sid: &str| sid != "cache";
        assert_eq!(resolve_exit_scope(&cfg, &[], true, included).unwrap(), ["db"]);
        assert!(resolve_exit_scope(&cfg, &[], true, |sid| sid == "api").unwrap().is_empty());
        for all in ["@all", "group:all"] {
            // The included foreground service still reaches the caller's daemon check.
            assert_eq!(resolve_exit_scope(&cfg, &[all.into()], false, included).unwrap(), ["api", "db"]);
            assert_eq!(resolve_exit_scope(&cfg, &[all.into()], false, |sid| sid == "db").unwrap(), ["db"]);
            assert!(resolve_exit_scope(&cfg, &[all.into()], false, |_| false).is_err());
        }
        assert_eq!(resolve_exit_scope(&cfg, &["@backend".into()], false, included).unwrap(), ["cache", "db"]);
        assert_eq!(
            resolve_exit_scope(&cfg, &["@all".into(), "cache".into()], false, included).unwrap(),
            ["api", "cache", "db"]
        );
    }

    #[test]
    fn bad_scopes_are_rejected_not_degraded() {
        let cfg = cfg_of(YAML);
        let resolve = |name: &str| resolve_exit_scope(&cfg, &[name.into()], false, |_| true);
        // Unknown group, unknown service, empty group: all explicit errors.
        for name in ["@nope", "nope", "@empty", ""] {
            assert!(resolve(name).is_err());
        }
        // A group may name a foreground service; expansion still returns it, and the caller
        // rejects it because it is not an included background service (no silent widening).
        let v = resolve("@mixed").unwrap();
        assert!(v.contains(&"api".to_string()));
    }
}
