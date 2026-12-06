use super::execution::{group_of, put_item, set_phase, wait_view};
use super::plan::{components, strong_groups};
use crate::app::svc::{self, bump_fence, fence_of};
use crate::app::{Live, M};
use crate::config::Coupling;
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
}

/// Execute start (forward: after in-scope dependencies) or stop (reverse: after in-scope
/// dependents) for each target, honouring strong-group abort semantics.
pub(super) async fn run_dag(m: &M, op: &Operation, targets: &[String], dir: Dir) -> HashMap<String, Done> {
    run_dag_mode(m, op, targets, dir, HookMode::Full).await
}

/// `mode` selects whether each target runs the root-level outer hooks (`Full`) or only the
/// action itself (`None`, used by the two phases of a restart).
async fn run_dag_mode(m: &M, op: &Operation, targets: &[String], dir: Dir, mode: HookMode) -> HashMap<String, Done> {
    let cfg = m.cfg();
    let groups = strong_groups(&cfg, targets);
    let state: Arc<Mutex<HashMap<String, Done>>> = Arc::new(Mutex::new(HashMap::new()));
    let failed_groups: Arc<Mutex<BTreeSet<usize>>> = Arc::new(Mutex::new(BTreeSet::new()));
    let notify = Arc::new(tokio::sync::Notify::new());
    let mut hs = vec![];
    for t in targets {
        let mode2 = mode;
        let (m2, op2, t2, st, fg, nt, cfg2, groups2, targets2) = (
            m.clone(),
            op.clone(),
            t.clone(),
            state.clone(),
            failed_groups.clone(),
            notify.clone(),
            cfg.clone(),
            groups.clone(),
            targets.to_vec(),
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
            let uid = svc::uid_of(&m2, &t2);
            let mut it = TargetResult {
                service_id: t2.clone(),
                uid,
                ..Default::default()
            };
            if !preds.is_empty() {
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
                let mut pending = false;
                let mut fail = None;
                for (p, c) in &preds {
                    match snap.get(p) {
                        None => pending = true,
                        Some(Done::Failed) if dir == Dir::Forward => fail = Some(format!("dependency '{p}' failed to start")),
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
                // out-of-scope dependencies must be alive (forward only)
                let mut pre_fail = None;
                if dir == Dir::Forward {
                    for d in cfg2.services[&t2].depends_on.keys().filter(|d| !targets2.contains(d)) {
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
                    it = match mode2 {
                        HookMode::Full => exec_target(&m2, &op2, &t2, dir).await,
                        HookMode::None => run_action(&m2, &op2, &t2, dir).await,
                    };
                    done = if it.outcome == Some(Outcome::Success) { Done::Ok } else { Done::Failed };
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
///
/// The design (TECHNICAL-DESIGN §5.2) requires that every declared step of a root operation
/// is expanded once per target: `prepare` / `after_success` / `on_failure` / `cleanup` belong
/// to the *root* operation, so a restart — which internally has a stop and a start phase —
/// must run them once around both phases, not once per phase.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HookMode {
    /// Run the outer hooks around this action (start / stop / reload / dedicated restart).
    Full,
    /// Only run the action; the caller owns the outer hooks (restart phases).
    None,
}

/// Run the root-level `prepare` hooks. On failure the caller must call [`finish_target`].
pub(super) async fn run_prepare(m: &M, op_id: &str, sid: &str, hooks: &crate::config::Hooks, cancellable: bool) -> Result<(), String> {
    svc::run_hooks(m, op_id, Some(sid), "prepare", &hooks.prepare, cancellable).await
}

/// Run the root-level closing hooks (`after_success`/`on_failure` then `cleanup`) once and
/// fold their results into `it`.
pub(super) async fn finish_target(m: &M, op_id: &str, sid: &str, hooks: &crate::config::Hooks, it: &mut TargetResult, prepared_ok: bool) {
    if prepared_ok {
        let ok = it.outcome == Some(Outcome::Success);
        let r = if ok {
            svc::run_hooks(m, op_id, Some(sid), "after_success", &hooks.after_success, true).await
        } else {
            svc::run_hooks(m, op_id, Some(sid), "on_failure", &hooks.on_failure, true).await
        };
        if let Err(e) = r {
            it.message = Some(format!("{}; hook: {e}", it.message.clone().unwrap_or_default()));
        }
    } else {
        let _ = svc::run_hooks(m, op_id, Some(sid), "on_failure", &hooks.on_failure, true).await;
    }
    // cleanup always runs (also after a failed prepare) and records its own result
    if let Err(e) = svc::run_hooks(m, op_id, Some(sid), "cleanup", &hooks.cleanup, true).await {
        it.cleanup = Some("incomplete".into());
        it.message = Some(format!("{}; cleanup: {e}", it.message.clone().unwrap_or_default()));
    }
}

/// Execute one target with the outer hooks expanded exactly once.
async fn exec_target(m: &M, op: &Operation, sid: &str, dir: Dir) -> TargetResult {
    let cfg = m.cfg();
    let hooks = cfg.services[sid].hooks.clone();
    let uid = svc::uid_of(m, sid);
    let prepared = run_prepare(m, &op.id, sid, &hooks, dir == Dir::Reverse).await;
    let prepared_ok = prepared.is_ok();
    let mut it = match prepared {
        Ok(()) => run_action(m, op, sid, dir).await,
        Err(e) => TargetResult {
            service_id: sid.into(),
            uid,
            outcome: Some(Outcome::Failed),
            message: Some(e),
            ..Default::default()
        },
    };
    finish_target(m, &op.id, sid, &hooks, &mut it, prepared_ok).await;
    it
}

/// Start or stop one target without the outer hooks.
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
            // a declared restart is one step: outer hooks expand once around it
            let uid = svc::uid_of(m, t);
            let hooks = s.hooks.clone();
            let mut it = match run_prepare(m, &op.id, t, &hooks, false).await {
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
            finish_target(m, &op.id, t, &hooks, &mut it, true).await;
            put_item(m, &op.id, it).await;
            return;
        }
    }
    let comps = components(&cfg, targets, false);
    let mut hs = vec![];
    for comp in comps {
        let (m2, op2, cfg2) = (m.clone(), op.clone(), cfg.clone());
        hs.push(tokio::spawn(async move {
            // Outer hooks (`prepare`/`after_success`/`on_failure`/`cleanup`) belong to the root
            // operation: run them once per target around the whole stop+start restart, not
            // once per phase.
            let mut hooks_ok: std::collections::BTreeMap<String, bool> = Default::default();
            for t in &comp {
                let hooks = m2.cfg().services.get(t).map(|s| s.hooks.clone()).unwrap_or_default();
                match run_prepare(&m2, &op2.id, t, &hooks, false).await {
                    Ok(()) => {
                        hooks_ok.insert(t.clone(), true);
                    }
                    Err(e) => {
                        let uid = svc::uid_of(&m2, t);
                        let mut it = TargetResult {
                            service_id: t.clone(),
                            uid,
                            outcome: Some(Outcome::Failed),
                            message: Some(e),
                            ..Default::default()
                        };
                        finish_target(&m2, &op2.id, t, &hooks, &mut it, false).await;
                        put_item(&m2, &op2.id, it).await;
                        hooks_ok.insert(t.clone(), false);
                    }
                }
            }
            let runnable: Vec<String> = comp.iter().filter(|t| hooks_ok.get(*t).copied().unwrap_or(false)).cloned().collect();
            let stops = run_dag_mode(&m2, &op2, &runnable, Dir::Reverse, HookMode::None).await;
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
                run_dag_mode(&m2, &op2, &startable, Dir::Forward, HookMode::None).await;
            }
            // closing hooks once per target (success or failure of the whole restart)
            for t in &runnable {
                let hooks = m2.cfg().services.get(t).map(|s| s.hooks.clone()).unwrap_or_default();
                let mut it = {
                    let c = m2.lock();
                    // NB: compute the fallback outside the guard — uid_of() takes the lock again.
                    match c.state.op(&op2.id).and_then(|o| o.items.iter().find(|i| &i.service_id == t).cloned()) {
                        Some(x) => x,
                        None => {
                            drop(c);
                            TargetResult {
                                service_id: t.clone(),
                                uid: svc::uid_of(&m2, t),
                                ..Default::default()
                            }
                        }
                    }
                };
                finish_target(&m2, &op2.id, t, &hooks, &mut it, true).await;
                let mut c = m2.lock();
                if let Some(o) = c.state.op_mut(&op2.id)
                    && let Some(x) = o.items.iter_mut().find(|x| &x.service_id == t)
                {
                    x.message = it.message;
                    x.cleanup = it.cleanup;
                }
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
