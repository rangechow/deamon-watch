use super::execution::{group_of, put_item, set_phase, wait_view};
use super::plan::{components, strong_groups};
use crate::app::svc::{self, bump_fence, fence_of};
use crate::app::{Live, M};
use crate::config::{ActionKind, CommandSpec, Coupling};
use crate::protocol::script::ScriptAction;
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dir {
    Forward,
    Reverse,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Done {
    Ok,
    Failed,
    /// A71 `alive_overrides_command: error`: the target's own action failed, but downstream
    /// starts are not blocked by it. It never counts as success in the summary.
    FailedOpen,
}

/// Execute start (forward: after in-scope dependencies) or stop (reverse: after in-scope
/// dependents) for each target, honouring strong-group abort semantics.
/// Every target expands the steps of the command its action runs. A composite restart uses the
/// same entry for each phase, so the stop phase runs the stop command's steps and the start
/// phase runs the start command's steps.
///
/// Concurrency is decided by three independent things: `depends_on` edges (with `order`/`strong`
/// gating), group phases (ordering only, §A78), and `limits.max_parallel_starts` (a per-pass cap
/// on running start commands; stops are never held back so they stay preemptive).
pub(super) async fn run_dag(m: &M, op: &Operation, targets: &[String], dir: Dir) -> HashMap<String, Done> {
    let cfg = m.cfg();
    let groups = strong_groups(&cfg, targets);
    let state: Arc<Mutex<HashMap<String, Done>>> = Arc::new(Mutex::new(HashMap::new()));
    let failed_groups: Arc<Mutex<BTreeSet<usize>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let notify = Arc::new(tokio::sync::Notify::new());
    // `None` keeps the historical unbounded behaviour; stops never take a slot.
    let slots: Option<Arc<tokio::sync::Semaphore>> = cfg.limits.max_parallel_starts.map(|n| Arc::new(tokio::sync::Semaphore::new(n.max(1) as usize)));
    let mut hs = vec![];
    for t in targets {
        let (m2, op2, t2, st, fg, nt, cfg2, groups2, targets2, slots2) = (
            m.clone(),
            op.clone(),
            t.clone(),
            state.clone(),
            failed_groups.clone(),
            notify.clone(),
            cfg.clone(),
            groups.clone(),
            targets.to_vec(),
            slots.clone(),
        );
        hs.push(tokio::spawn(async move {
            let my_group = group_of(&groups2, &t2);
            // predecessors in scope
            let preds: Vec<(String, Coupling)> = match dir {
                Dir::Forward => cfg2.services[&t2]
                    .depends_on
                    .iter()
                    .filter(|(d, _)| targets2.contains(d))
                    .map(|(d, c)| (d.clone(), *c))
                    .collect(),
                Dir::Reverse => cfg2
                    .services
                    .iter()
                    .filter(|(s, sc)| targets2.contains(s) && sc.depends_on.contains_key(&t2))
                    .map(|(s, sc)| (s.clone(), sc.depends_on[&t2]))
                    .collect(),
            };
            // Group phases constrain the same order as dependencies, but never gate on a
            // result: the peers only have to finish their attempt.
            let peers = phase_peers(&cfg2, &t2, &targets2, dir);
            let uid = svc::uid_of(&m2, &t2);
            let mut it = TargetResult {
                service_id: t2.clone(),
                uid,
                ..Default::default()
            };
            let external_preconditions = dir == Dir::Forward
                && cfg2.services[&t2]
                    .depends_on
                    .iter()
                    .any(|(d, coupling)| !targets2.contains(d) && *coupling != Coupling::After);
            if !preds.is_empty() || !peers.is_empty() || external_preconditions {
                set_phase(&m2, &op2.id, Some(&t2), Phase::WaitingDependencies).await;
            }
            // wait for predecessors
            let blocked: Option<String> = loop {
                let notified = nt.notified();
                if let Some(g) = my_group
                    && fg.lock().unwrap().contains(&g)
                {
                    break Some("strong group failed; step not executed".into());
                }
                let snap = st.lock().unwrap().clone();
                let mut pending = peers.iter().any(|p| !snap.contains_key(p));
                let mut fail = None;
                for (p, c) in &preds {
                    match snap.get(p) {
                        None => pending = true,
                        // A77: `after` is an ordering-only edge, so a failed predecessor that
                        // already finished must not block this target.
                        Some(Done::Failed) if dir == Dir::Forward && *c != Coupling::After => fail = Some(format!("dependency '{p}' failed to start")),
                        Some(Done::Failed) if *c == Coupling::Strong => fail = Some(format!("strong dependent '{p}' failed to stop")),
                        _ => {}
                    }
                }
                if fail.is_some() {
                    break fail;
                }
                if !pending {
                    break None;
                }
                if m2.lock().state.op(&op2.id).map(|o| o.cancel_requested).unwrap_or(true) && dir == Dir::Forward {
                    break Some("cancelled before execution".into());
                }
                let _ = tokio::time::timeout(Duration::from_millis(500), notified).await;
            };
            let done;
            if let Some(b) = blocked {
                it.outcome = Some(if b.contains("cancel") { Outcome::Cancelled } else { Outcome::Skipped });
                it.message = Some(b);
                done = Done::Failed;
            } else {
                // out-of-scope dependencies must be alive (forward only). `after` edges are
                // excluded: an ordering hint says nothing about a service outside this pass.
                let mut pre_fail = None;
                if dir == Dir::Forward {
                    for (d, c) in cfg2.services[&t2].depends_on.iter().filter(|(d, _)| !targets2.contains(*d)) {
                        if *c == Coupling::After {
                            continue;
                        }
                        if let Err(e) = wait_alive(&m2, d, op2.deadline_ms, &op2.id).await {
                            pre_fail = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = pre_fail {
                    it.outcome = Some(Outcome::Failed);
                    it.message = Some(e);
                    done = Done::Failed;
                } else {
                    set_phase(&m2, &op2.id, Some(&t2), Phase::Executing).await;
                    // A77 capacity: at most `limits.max_parallel_starts` start commands run at
                    // once within this pass. Held across the command and its confirmation.
                    let _slot = match (slots2.as_ref(), dir) {
                        (Some(sem), Dir::Forward) => sem.acquire().await.ok(),
                        _ => None,
                    };
                    it = exec_target(&m2, &op2, &t2, dir).await;
                    // A71 `error`: the action failed but the instance is alive, so downstream
                    // may start. It is still reported as a failure, never as success.
                    // `message` is preserved by `finish_target`, unlike `action_result`.
                    let failed_open = it.message.as_deref().map(|m| m.contains("alive_overrides_command: error")).unwrap_or(false);
                    done = match it.outcome {
                        Some(Outcome::Success) => Done::Ok,
                        _ if failed_open => Done::FailedOpen,
                        _ => Done::Failed,
                    };
                }
            }
            if done == Done::Failed
                && let Some(g) = my_group
            {
                let first = fg.lock().unwrap().insert(g);
                if first {
                    // group fence: block not-yet-released steps of other members
                    let mut c = m2.lock();
                    bump_fence(&mut c, &groups2[g]);
                }
            }
            put_item(&m2, &op2.id, it).await;
            st.lock().unwrap().insert(t2.clone(), done);
            nt.notify_waiters();
        }));
    }
    for h in hs {
        let _ = h.await;
    }
    // strong group failure suppressions for not-running members (start direction)
    let fgs = failed_groups.lock().unwrap().clone();
    if dir == Dir::Forward && !fgs.is_empty() {
        let mut sup_targets = BTreeSet::new();
        {
            let c = m.lock();
            for g in &fgs {
                for sid in &groups[*g] {
                    let alive = c.rt.get(sid).map(|r| r.obs.liveness == Live::Alive).unwrap_or(false);
                    if !alive && let Some(r) = c.state.services.get(sid) {
                        sup_targets.insert(r.uid.clone());
                    }
                }
            }
        }
        if !sup_targets.is_empty() {
            let root = op
                .extra
                .get("root_operation_id")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or(op.id.clone());
            let _ = m
                .persist(|c| {
                    let id = c.state.next_id("sup");
                    c.state.suppressions.push(Suppression {
                        id,
                        kind: SuppressionKind::GroupFailure,
                        root_operation_id: Some(root.clone()),
                        targets: sup_targets.clone(),
                        reason: format!("strong dependency group failed in operation {}", op.id),
                        created_ms: now_ms(),
                    });
                })
                .await;
        }
    }

    state.lock().unwrap().clone()
}

/// Peers contributed by group phases: services that must finish their attempt first.
///
/// Forward (`start`) a target waits for the members of the groups its own group is declared
/// `after`; reverse (`stop`) it waits for the members of the groups declared `after` its own,
/// which reverses the phase order. Only targets of the current pass are considered, so a group
/// phase never reaches outside the operation. Results never gate — see [`Coupling::After`].
fn phase_peers(cfg: &crate::config::ProjectConfig, sid: &str, targets: &[String], dir: Dir) -> Vec<String> {
    let mut out = BTreeSet::new();
    for (g, gr) in &cfg.groups {
        if !gr.members.iter().any(|m| m == sid) {
            continue;
        }
        match dir {
            Dir::Forward => {
                for a in &gr.after {
                    let Some(ag) = cfg.groups.get(a) else { continue };
                    for m in &ag.members {
                        if m != sid && targets.contains(m) {
                            out.insert(m.clone());
                        }
                    }
                }
            }
            Dir::Reverse => {
                for hr in cfg.groups.values() {
                    if !hr.after.iter().any(|x| x == g) {
                        continue;
                    }
                    for m in &hr.members {
                        if m != sid && targets.contains(m) {
                            out.insert(m.clone());
                        }
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

/// Wait for an out-of-scope dependency to be alive (read-only; never starts it).
async fn wait_alive(m: &M, dep: &str, deadline: i64, op_id: &str) -> Result<(), String> {
    loop {
        {
            let c = m.lock();
            let rt = c.rt.get(dep).cloned().unwrap_or_default();
            match rt.obs.liveness {
                Live::Alive => return Ok(()),
                Live::Absent | Live::Zombie if rt.obs.at_ms > 0 => {
                    return Err(format!("out-of-scope dependency '{dep}' is not running ({})", rt.obs.liveness.as_str()));
                }
                _ => {}
            }
            if c.state.op(op_id).map(|o| o.cancel_requested).unwrap_or(true) {
                return Err("cancelled".into());
            }
        }
        if now_ms() > deadline {
            return Err(format!("dependency '{dep}' state unknown until deadline"));
        }
        wait_view(m, deadline).await;
    }
}

/// Which hooks a phase runs.
/// Run the `before` steps of one command. A failure there means the command itself must not
/// run; the caller still has to run [`finish_target`] so `cleanup` executes.
pub(super) async fn run_before(m: &M, op_id: &str, sid: &str, cmd: Option<&CommandSpec>, cancellable: bool) -> Result<(), String> {
    let Some(cmd) = cmd else { return Ok(()) };
    svc::run_steps(m, op_id, Some(sid), "before", &cmd.before, cancellable).await
}

/// Run the closing steps of one command: `after_success` or `after_failure` according to the
/// outcome, then `cleanup`, which always runs and records its own result.
///
/// A75: which lists apply is decided by the command this action ran, never by the service.
pub(super) async fn finish_target(m: &M, op_id: &str, sid: &str, cmd: Option<&CommandSpec>, it: &mut TargetResult, before_ok: bool) {
    if let Some(cmd) = cmd {
        svc::finish_command(m, op_id, sid, "command", cmd, it).await;
    } else if !before_ok {
        // Nothing to close: the target failed before any command was chosen.
    }
}

/// Execute one target with its command's steps expanded exactly once.
async fn exec_target(m: &M, op: &Operation, sid: &str, dir: Dir) -> TargetResult {
    // Stops own their command steps below the DAG boundary, including manager exit callers.
    // Daemon stop closes the normal command before expanding a distinct force_stop command.
    if dir == Dir::Reverse {
        return svc::stop_service(m, &op.id, sid).await;
    }
    if let Some(result) = super::runtime_args::running_noop(&m.lock(), op, sid) {
        return result;
    }
    let cmd = m.cfg().services[sid].action_command(ActionKind::Start).cloned();
    let uid = svc::uid_of(m, sid);
    let before = run_before(m, &op.id, sid, cmd.as_ref(), dir == Dir::Reverse).await;
    let before_ok = before.is_ok();
    let mut it = match before {
        Ok(()) => run_action(m, op, sid, dir).await,
        Err(e) => TargetResult {
            service_id: sid.into(),
            uid,
            outcome: Some(Outcome::Failed),
            message: Some(e),
            ..Default::default()
        },
    };
    finish_target(m, &op.id, sid, cmd.as_ref(), &mut it, before_ok).await;
    it
}

/// Run the action itself; the caller already expanded the command's steps.
async fn run_action(m: &M, op: &Operation, sid: &str, dir: Dir) -> TargetResult {
    let fence = fence_of(m, sid);
    match dir {
        Dir::Forward => svc::start_service(m, &op.id, sid, fence).await,
        Dir::Reverse => svc::stop_service(m, &op.id, sid).await,
    }
}

/// Restart: per weakly connected component, stop phase (reverse) then start phase
/// (forward); strong groups start only if every member stop succeeded.
pub(super) async fn run_restart(m: &M, op: &Operation, targets: &[String]) {
    let cfg = m.cfg();
    // dedicated single-target daemon restart
    if targets.len() == 1 {
        let t = &targets[0];
        let s = &cfg.services[t];
        if s.daemon.as_ref().map(|d| d.restart.is_some()).unwrap_or(false) {
            // A declared restart is one step. A75: only *this* command's steps run -- the stop
            // and start commands' steps are not expanded, because neither command is invoked.
            let uid = svc::uid_of(m, t);
            let cmd = s.action_command(ActionKind::Restart).cloned();
            let before = run_before(m, &op.id, t, cmd.as_ref(), false).await;
            let before_ok = before.is_ok();
            let mut it = match before {
                Ok(()) => {
                    let f = fence_of(m, t);
                    svc::daemon_simple_action(m, &op.id, t, ScriptAction::Restart, f).await
                }
                Err(e) => TargetResult {
                    service_id: t.clone(),
                    uid,
                    outcome: Some(Outcome::Failed),
                    message: Some(e),
                    ..Default::default()
                },
            };
            finish_target(m, &op.id, t, cmd.as_ref(), &mut it, before_ok).await;
            put_item(m, &op.id, it).await;
            return;
        }
    }
    let comps = components(&cfg, targets, false);
    let mut hs = vec![];
    for comp in comps {
        let (m2, op2, cfg2) = (m.clone(), op.clone(), cfg.clone());
        hs.push(tokio::spawn(async move {
            // A75: a composite restart runs the stop command's steps in the stop phase and the
            // start command's steps in the start phase. There is no outer step set any more,
            // so each phase expands exactly its own command.
            let runnable: Vec<String> = comp.clone();
            let stops = run_dag(&m2, &op2, &runnable, Dir::Reverse).await;
            let groups = strong_groups(&cfg2, &runnable);
            let mut startable = vec![];
            for t in &runnable {
                let own_ok = stops.get(t) == Some(&Done::Ok);
                let grp_ok = group_of(&groups, t)
                    .map(|g| groups[g].iter().all(|x| stops.get(x) == Some(&Done::Ok)))
                    .unwrap_or(true);
                let cancelled = m2.lock().state.op(&op2.id).map(|o| o.cancel_requested).unwrap_or(true);
                if own_ok && grp_ok && !cancelled {
                    startable.push(t.clone());
                } else if own_ok {
                    let uid = svc::uid_of(&m2, t);
                    put_item(
                        &m2,
                        &op2.id,
                        TargetResult {
                            service_id: t.clone(),
                            uid,
                            outcome: Some(if cancelled { Outcome::Cancelled } else { Outcome::Skipped }),
                            observed: Some("absent".into()),
                            message: Some(if cancelled {
                                "cancelled after stop".into()
                            } else {
                                "strong group stop barrier failed; not started".into()
                            }),
                            ..Default::default()
                        },
                    )
                    .await;
                }
            }
            // stop results for failed targets are already recorded; start the rest
            if !startable.is_empty() {
                {
                    let mut c = m2.lock();
                    for t in &startable {
                        if let Some(o) = c.state.op_mut(&op2.id)
                            && let Some(i) = o.item_mut(t)
                        {
                            i.phase = Some(Phase::Executing);
                        }
                    }
                }
                run_dag(&m2, &op2, &startable, Dir::Forward).await;
            }
            // group-failure suppression for stop-barrier failures
            let failed_members: Vec<String> = groups
                .iter()
                .filter(|g| !g.iter().all(|x| stops.get(x) == Some(&Done::Ok)))
                .flatten()
                .cloned()
                .collect();
            if !failed_members.is_empty() {
                let uids: BTreeSet<String> = {
                    let c = m2.lock();
                    failed_members
                        .iter()
                        .filter(|s| c.rt.get(*s).map(|r| r.obs.liveness != Live::Alive).unwrap_or(true))
                        .filter_map(|s| c.state.services.get(s).map(|r| r.uid.clone()))
                        .collect()
                };
                if !uids.is_empty() {
                    let _ = m2
                        .persist(|c| {
                            let id = c.state.next_id("sup");
                            c.state.suppressions.push(Suppression {
                                id,
                                kind: SuppressionKind::GroupFailure,
                                root_operation_id: Some(op2.id.clone()),
                                targets: uids.clone(),
                                reason: "strong group stop barrier failed during restart".into(),
                                created_ms: now_ms(),
                            });
                        })
                        .await;
                }
            }
        }));
    }
    for h in hs {
        let _ = h.await;
    }
}
