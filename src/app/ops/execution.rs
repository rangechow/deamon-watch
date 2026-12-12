use super::completion::finalize;
use super::dag::{Dir, finish_target, run_before, run_dag, run_restart};
use super::tasks::run_task;
use crate::app::M;
use crate::app::svc::{self, fence_of};
use crate::config::Management;
use crate::protocol::script::ScriptAction;
use crate::store::model::*;
use crate::util::now_ms;
use std::time::Duration;

pub(super) fn group_of(groups: &[Vec<String>], sid: &str) -> Option<usize> {
    groups.iter().position(|g| g.iter().any(|x| x == sid))
}

pub(super) async fn set_phase(m: &M, op_id: &str, sid: Option<&str>, phase: Phase) {
    let mut c = m.lock();
    if let Some(o) = c.state.op_mut(op_id) {
        if let Some(s) = sid {
            if let Some(it) = o.item_mut(s) {
                it.phase = Some(phase);
            }
        } else {
            o.phase = phase;
        }
    }
    m.touch(&mut c);
}

pub(super) async fn put_item(m: &M, op_id: &str, mut it: TargetResult) {
    it.phase = Some(Phase::Terminal);
    let _ = m
        .persist(|c| {
            if let Some(o) = c.state.op_mut(op_id)
                && let Some(x) = o.items.iter_mut().find(|x| x.service_id == it.service_id)
            {
                *x = it.clone();
            }
        })
        .await;
}

pub(super) async fn wait_view(m: &M, until_ms: i64) {
    let mut rx = m.view_tx.subscribe();
    let left = (until_ms - now_ms()).clamp(10, 250) as u64;
    let _ = tokio::time::timeout(Duration::from_millis(left), rx.changed()).await;
}

/// Wait until all `targets` are free (or owned by `op_id`), then claim them.
async fn acquire_claims(m: &M, op_id: &str, targets: &[String], deadline: i64) -> Result<(), String> {
    loop {
        {
            let mut c = m.lock();
            let busy: Vec<String> = targets
                .iter()
                .filter_map(|t| {
                    let cl = c.rt.get(t).and_then(|r| r.claim.clone())?;
                    if cl == op_id {
                        return None;
                    }
                    c.claim_active(&cl).then_some(cl)
                })
                .collect();
            if busy.is_empty() {
                for t in targets {
                    c.rt(t).claim = Some(op_id.to_string());
                }
                return Ok(());
            }
            if now_ms() > deadline {
                return Err(format!("timed out waiting for operations {busy:?} to finish"));
            }
        }
        wait_view(m, deadline).await;
    }
}

/// Boxed spawn boundary (breaks the admit → run_op → … → admit type cycle).
pub fn spawn_op(m: M, op_id: String) {
    let f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = Box::pin(run_op(m, op_id));
    tokio::spawn(f);
}

pub async fn run_op(m: M, op_id: String) {
    m.hooks().point(crate::app::hooks::RUN_OP).await;
    // the reserved completion slot is now in use
    m.budget.commit(crate::app::budget::Class::Completion, &op_id);
    let Some(op) = m.lock().state.op(&op_id).cloned() else { return };
    let targets: Vec<String> = op.targets.iter().map(|t| t.service_id.clone()).collect();
    if op.action == Action::RecoveryReset {
        super::drain::run(&m, &op).await;
        return;
    }
    if let Err(e) = acquire_claims(&m, &op_id, &targets, op.deadline_ms).await {
        finalize(&m, &op_id, Some(Outcome::TimedOut), Some(e)).await;
        return;
    }
    set_phase(&m, &op_id, None, Phase::Executing).await;
    let res: Option<(Outcome, String)> = match &op.action {
        Action::Start => {
            run_dag(&m, &op, &targets, Dir::Forward).await;
            None
        }
        Action::Stop | Action::StopUntilRecovery => {
            run_dag(&m, &op, &targets, Dir::Reverse).await;
            None
        }
        Action::Restart => {
            run_restart(&m, &op, &targets).await;
            None
        }
        Action::Reload => {
            // reload is a single step per target; its own steps expand once each
            let mut hs = vec![];
            for t in &targets {
                let (m2, id, t2) = (m.clone(), op_id.clone(), t.clone());
                hs.push(tokio::spawn(async move {
                    // A75: reload runs the reload command's own steps, nothing else.
                    let cmd = m2
                        .cfg()
                        .services
                        .get(&t2)
                        .and_then(|s| s.action_command(crate::config::ActionKind::Reload))
                        .cloned();
                    let uid = svc::uid_of(&m2, &t2);
                    let before = run_before(&m2, &id, &t2, cmd.as_ref(), false).await;
                    let before_ok = before.is_ok();
                    let mut it = match before {
                        Ok(()) => {
                            let f = fence_of(&m2, &t2);
                            svc::daemon_simple_action(&m2, &id, &t2, ScriptAction::Reload, f).await
                        }
                        Err(e) => TargetResult {
                            service_id: t2.clone(),
                            uid,
                            outcome: Some(Outcome::Failed),
                            message: Some(e),
                            ..Default::default()
                        },
                    };
                    finish_target(&m2, &id, &t2, cmd.as_ref(), &mut it, before_ok).await;
                    put_item(&m2, &id, it).await;
                }));
            }
            for h in hs {
                let _ = h.await;
            }
            None
        }
        Action::Include => {
            crate::app::observe::sync_file_logs(&m, &targets).await;
            // first inclusion of enabled services: start them
            let cfg = m.cfg();
            let to_start: Vec<String> = targets
                .iter()
                .filter(|t| cfg.services[*t].enabled && cfg.services[*t].management == Management::Managed)
                .cloned()
                .collect();
            for t in &targets {
                if !to_start.contains(t) {
                    let uid = svc::uid_of(&m, t);
                    put_item(
                        &m,
                        &op_id,
                        TargetResult {
                            service_id: t.clone(),
                            uid,
                            outcome: Some(Outcome::Success),
                            message: Some("included (not started: disabled or observe-only)".into()),
                            ..Default::default()
                        },
                    )
                    .await;
                }
            }
            if !to_start.is_empty() {
                run_dag(&m, &op, &to_start, Dir::Forward).await;
            }
            None
        }
        Action::Exclude => {
            let _ = m
                .persist(|c| {
                    for t in &targets {
                        if let Some(mut r) = c.state.services.remove(t) {
                            r.included = false;
                            r.runtime_args.clear();
                            let uid = r.uid.clone();
                            c.state.retired_services.push(r);
                            for s in c.state.suppressions.iter_mut() {
                                s.targets.remove(&uid);
                            }
                        }
                        if let Some(o) = c.state.op_mut(&op_id)
                            && let Some(it) = o.item_mut(t)
                        {
                            it.outcome = Some(Outcome::Success);
                            it.message = Some("management relationship removed; business process not touched".into());
                        }
                    }
                    c.state.suppressions.retain(|s| !s.targets.is_empty());
                })
                .await;
            crate::app::observe::sync_file_logs(&m, &targets).await;
            None
        }
        Action::Task(name) => Some(run_task(&m, &op, name).await),
        Action::Sequence(name) => Some(super::sequences::run_sequence(&m, &op, name).await),
        Action::Exit => {
            crate::app::lifecycle::run_exit(&m, &op).await;
            // exit/apply终态由其自身流程提交；这里只归还完成额度
            m.budget.finish(crate::app::budget::Class::Completion, &op_id);
            return;
        }
        Action::Apply => {
            crate::app::lifecycle::run_apply(&m, &op).await;
            m.budget.finish(crate::app::budget::Class::Completion, &op_id);
            return;
        }
        Action::Tool(_) | Action::RecoveryReset => None,
    };
    if op.source == Source::Recovery && op.extra.get("trigger").and_then(|v| v.as_str()) == Some("hang") {
        crate::app::observe::confirm_hang_recovery(&m, &op_id, &targets).await;
    }
    let (o, e) = res
        .map(|(o, e)| (Some(o), if o == Outcome::Success { None } else { Some(e) }))
        .unwrap_or((None, None));
    finalize(&m, &op_id, o, e).await;
}
