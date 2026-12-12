use crate::app::M;
use crate::platform::{self, ProcLookup};
use crate::store::model::*;
use crate::terminal::TerminalTask;
use crate::util::{new_id, now_ms};
use std::sync::Arc;
use std::time::Duration;

// Tools (PTY tasks)

pub(super) async fn reconcile_tools(m: &M) {
    let previous: Vec<_> = m
        .lock()
        .state
        .tasks
        .iter()
        .filter(|t| t.run_id != m.ident.manager_run_id && (t.ended_ms.is_none() || t.status.contains("CleanupIncomplete")))
        .cloned()
        .collect();
    for task in previous {
        if recorded_tool_gone(m, &task) {
            finish_tool_record(m, &task.task_id, "Exited: previous tool scope is no longer running").await;
        } else {
            let claims = crate::app::ops::tool_concurrency_claim(&m.cfg(), &task.name);
            let _ = m
                .persist(|c| {
                    if let Some(rec) = c.state.tasks.iter_mut().find(|r| r.task_id == task.task_id) {
                        rec.ended_ms = None;
                        rec.status =
                            "CleanupIncomplete: tool from a previous manager run is still alive or unverifiable; end it externally then reverify".into();
                    }
                    for sid in &claims {
                        c.rt(sid).claim = Some(task.task_id.clone());
                    }
                })
                .await;
        }
    }
}

fn recorded_tool_gone(m: &M, task: &TaskRecord) -> bool {
    let executors: Vec<_> = m
        .lock()
        .state
        .safety_blocks
        .iter()
        .filter_map(|b| b.executor.as_ref())
        .filter(|e| e.operation_id.as_deref() == Some(task.task_id.as_str()))
        .cloned()
        .collect();
    if executors.iter().any(|e| {
        !e.os_identity
            .as_ref()
            .is_some_and(|birth| matches!(platform::verify(e.pid, birth), ProcLookup::Absent))
    }) {
        return false;
    }
    match (task.pid, task.os_identity.as_ref()) {
        (Some(pid), Some(identity)) => matches!(platform::verify(pid, identity), ProcLookup::Absent) && !platform::group_alive(pid),
        (None, _) => task.status == "preparing",
        _ => false,
    }
}

/// Release a retained tool claim only after its entire known execution scope ended.
pub(crate) async fn reverify_tools(m: &M, targets: &[String]) -> (Vec<String>, Vec<String>) {
    let records: Vec<_> = m
        .lock()
        .state
        .tasks
        .iter()
        .filter(|r| (r.ended_ms.is_none() || r.status.contains("CleanupIncomplete")) && r.targets.iter().any(|s| targets.contains(s)))
        .cloned()
        .collect();
    let mut cleared = vec![];
    let mut kept = vec![];
    for record in records {
        let live = m.tools.lock().unwrap().get(&record.task_id).cloned();
        let completed = match live {
            Some(task) => task.reverify_cleanup().map(|status| format!("{status:?}")),
            None if record.run_id != m.ident.manager_run_id && recorded_tool_gone(m, &record) => Some("Exited: cleanup reverified".into()),
            None => None, // preparation in this run may still be between durable phases
        };
        if let Some(status) = completed {
            finish_tool_record(m, &record.task_id, &status).await;
            cleared.push(record.task_id);
        } else {
            kept.push(record.task_id);
        }
    }
    (cleared, kept)
}

pub async fn start_tool(m: &M, tool: &str, session: Option<String>, confirmed_plan_id: Option<String>) -> Result<serde_json::Value, (String, String)> {
    let (manager, name) = (m.clone(), tool.to_owned());
    // A disconnected client cannot leave a prepared tool without a cleanup owner.
    tokio::spawn(async move { start_owned(&manager, &name, session, confirmed_plan_id).await })
        .await
        .map_err(|e| ("internal_error".into(), format!("tool admission worker failed: {e}")))?
}

async fn start_owned(m: &M, tool: &str, session: Option<String>, confirmed_plan_id: Option<String>) -> Result<serde_json::Value, (String, String)> {
    let cfg = m.cfg();
    let Some(t) = cfg.tools.get(tool).cloned() else {
        return Err(("not_found".into(), format!("unknown tool '{tool}'")));
    };
    crate::app::ops::validate_plan(m, &format!("tool:{tool}"), &t.targets, confirmed_plan_id.as_deref())?;
    let claims = crate::app::ops::tool_concurrency_claim(&cfg, tool);
    let task_id = new_id("tool");
    {
        let mut c = m.lock();
        if c.reloading || !Arc::ptr_eq(&cfg, &c.cfg) {
            return Err(("conflict".into(), "configuration is changing; retry the tool request".into()));
        }
        if let Some(reason) = &c.restricted {
            return Err(("manager_restricted".into(), reason.clone()));
        }
        if c.exiting.is_some() {
            return Err(("conflict".into(), "manager is exiting".into()));
        }
        if c.state
            .tasks
            .iter()
            .filter(|r| r.ended_ms.is_none() || r.status.contains("CleanupIncomplete"))
            .count() as u64
            >= cfg.limits.max_tools
        {
            return Err(("capacity_exceeded".into(), "too many tools running or awaiting cleanup".into()));
        }
        if let Some(owner) = crate::app::ops::blocking_drain(&c, &t.targets) {
            return Err(("conflict".into(), format!("budget reset {owner} is draining these targets")));
        }
        for sid in &t.targets {
            if cfg.services.get(sid).is_some_and(|s| s.management == crate::config::Management::Observe) {
                return Err(("forbidden".into(), format!("'{sid}' is observe-only")));
            }
            let Some(rec) = c.state.services.get(sid).filter(|r| r.included) else {
                return Err(("invalid_request".into(), format!("'{sid}' is not included in management")));
            };
            if c.state.safety_blocks.iter().any(|b| b.service_uid == rec.uid) {
                return Err(("conflict".into(), format!("'{sid}' has unresolved safety or cleanup restrictions")));
            }
        }
        for sid in &claims {
            if let Some(cl) = c.rt.get(sid).and_then(|r| r.claim.as_ref()).filter(|cl| c.claim_active(cl)) {
                return Err(("conflict".into(), format!("'{sid}' is busy ({cl})")));
            }
        }
        for sid in &claims {
            c.rt(sid).claim = Some(task_id.clone());
        }
        c.state.tasks.push(TaskRecord {
            task_id: task_id.clone(),
            kind: "tool".into(),
            name: tool.into(),
            operation_id: String::new(),
            run_id: m.ident.manager_run_id.clone(),
            pid: None,
            os_identity: None,
            targets: t.targets.clone(),
            created_ms: now_ms(),
            ended_ms: None,
            status: "preparing".into(),
        });
        if t.pause_recovery {
            let targets = t.targets.iter().filter_map(|sid| c.state.services.get(sid).map(|r| r.uid.clone())).collect();
            let id = c.state.next_id("sup");
            c.state.suppressions.push(Suppression {
                id,
                kind: SuppressionKind::TaskPause,
                root_operation_id: Some(task_id.clone()),
                targets,
                reason: format!("tool '{tool}' running"),
                created_ms: now_ms(),
            });
        }
    }
    // Reserve capacity, target ownership and pauses durably before even preparing a child.
    if let Err(error) = m.persist(|_| ()).await {
        let mut c = m.lock();
        c.state.tasks.retain(|r| r.task_id != task_id);
        c.state.suppressions.retain(|s| s.root_operation_id.as_deref() != Some(&task_id));
        for sid in &claims {
            if c.rt(sid).claim.as_deref() == Some(&task_id) {
                c.rt(sid).claim = None;
            }
        }
        return Err(("storage_unavailable".into(), error));
    }
    let spec = crate::terminal::ToolSpec {
        argv: t.argv.clone(),
        cwd: t.cwd.clone(),
        env: t.env.clone(),
        cols: t.cols,
        rows: t.rows,
        retain_output: t.retain_output,
        scrollback: 1000,
    };
    let mut prepared = match crate::terminal::prepare_tool(&task_id, spec).await {
        Ok(prepared) => prepared,
        Err(error) => {
            finish_tool_record(m, &task_id, &format!("NotExecuted: {error}")).await;
            return Err(("spawn_error".into(), error));
        }
    };
    let task = prepared.task.clone();
    let pid = task.pid();
    let ident = pid.and_then(|pid| match platform::proc_lookup(pid) {
        ProcLookup::Found(p) => Some(p.identity),
        _ => None,
    });
    let persisted = if ident.is_none() {
        Err("cannot verify the prepared tool process".into())
    } else {
        m.persist(|c| {
            if let Some(rec) = c.state.tasks.iter_mut().find(|r| r.task_id == task_id) {
                rec.pid = pid;
                rec.os_identity = ident.clone();
            }
        })
        .await
    };
    let release = persisted.and_then(|()| {
        let mut c = m.lock();
        if c.restricted.is_some()
            || c.exiting.is_some()
            || claims
                .iter()
                .any(|sid| c.rt.get(sid).and_then(|r| r.claim.as_deref()) != Some(task_id.as_str()))
        {
            return Err("tool permit revoked before execution".into());
        }
        prepared.release().map_err(|e| format!("tool gate: {e}"))?;
        if let Some(rec) = c.state.tasks.iter_mut().find(|r| r.task_id == task_id) {
            rec.status = "running".into();
        }
        m.tools.lock().unwrap().insert(task_id.clone(), task.clone());
        Ok(())
    });
    drop(prepared); // EOF prevents execution whenever no permit was released.
    if let Err(error) = release {
        let status = task.terminate(Duration::from_millis(100)).await;
        finish_tool_record(m, &task_id, &format!("{status:?}")).await;
        return Err(("storage_unavailable".into(), error));
    }
    let _ = m.persist(|_| ()).await;
    m.event("tool", &format!("tool '{tool}' started as {task_id} (pid {pid:?}, session {session:?})"));
    let (m2, tid, task2) = (m.clone(), task_id.clone(), task.clone());
    let mut exited = task.exited();
    tokio::spawn(async move {
        while !*exited.borrow() {
            if exited.changed().await.is_err() {
                break;
            }
        }
        // A reaped leader may leave process-group members or PTY holders behind.
        let status = task2.terminate(Duration::from_millis(100)).await;
        finish_tool_record(&m2, &tid, &format!("{status:?}")).await;
    });
    Ok(serde_json::json!({"task_id": task_id, "tool": tool, "pid": pid, "retain_output": t.retain_output}))
}

pub async fn finish_tool_record(m: &M, task_id: &str, status: &str) {
    let already = m
        .lock()
        .state
        .tasks
        .iter()
        .any(|t| t.task_id == task_id && t.ended_ms.is_some() && !t.status.contains("CleanupIncomplete"));
    if already {
        return;
    }
    let clean = !status.contains("CleanupIncomplete");
    let escaped = m.tools.lock().unwrap().get(task_id).map(|task| task.escaped_processes()).unwrap_or_default();
    let changed = m
        .persist(|c| {
            // A delayed watcher must not overwrite a cleanup already confirmed by
            // reverify or another stop request.
            if c.state
                .tasks
                .iter()
                .any(|t| t.task_id == task_id && t.ended_ms.is_some() && !t.status.contains("CleanupIncomplete"))
            {
                return false;
            }
            for t in c.state.tasks.iter_mut().filter(|t| t.task_id == task_id) {
                t.ended_ms = if clean { Some(now_ms()) } else { None };
                t.status = status.to_string();
            }
            if clean {
                c.state.suppressions.retain(|s| s.root_operation_id.as_deref() != Some(task_id));
                c.state
                    .safety_blocks
                    .retain(|b| b.executor.as_ref().and_then(|e| e.operation_id.as_deref()) != Some(task_id));
            } else {
                let targets = c
                    .state
                    .tasks
                    .iter()
                    .find(|t| t.task_id == task_id)
                    .map(|t| t.targets.clone())
                    .unwrap_or_default();
                for target in targets {
                    let Some(uid) = c.state.services.get(&target).map(|r| r.uid.clone()) else {
                        continue;
                    };
                    for (pid, birth) in &escaped {
                        if c.state
                            .safety_blocks
                            .iter()
                            .any(|b| b.service_uid == uid && b.executor.as_ref().is_some_and(|e| e.pid == *pid && e.operation_id.as_deref() == Some(task_id)))
                        {
                            continue;
                        }
                        let id = c.state.next_id("block");
                        c.state.safety_blocks.push(SafetyBlock {
                            id,
                            service_uid: uid.clone(),
                            kind: BlockKind::CleanupIncomplete,
                            reason: format!("tool {task_id} has an observed escaped descendant {pid}"),
                            created_ms: now_ms(),
                            executor: Some(ExecutorRecord {
                                pid: *pid,
                                pgid: None,
                                os_identity: Some(birth.clone()),
                                step_id: String::new(),
                                operation_id: Some(task_id.into()),
                            }),
                        });
                    }
                }
            }
            let sids: Vec<String> =
                c.rt.iter()
                    .filter(|(_, r)| r.claim.as_deref() == Some(task_id))
                    .map(|(k, _)| k.clone())
                    .collect();
            if clean {
                for s in sids {
                    c.rt(&s).claim = None;
                }
            }
            // Retain active/uncertain records; bound only confirmed finished history.
            let finished = c.state.tasks.iter().filter(|t| t.ended_ms.is_some()).count();
            let mut remove = finished.saturating_sub(200);
            c.state.tasks.retain(|t| {
                if remove > 0 && t.ended_ms.is_some() {
                    remove -= 1;
                    false
                } else {
                    true
                }
            });
            true
        })
        .await;
    if changed == Ok(false) {
        return;
    }
    m.event("tool", &format!("tool task {task_id} ended: {status}"));
    if clean {
        crate::app::ops::spawn_reconsider(m.clone());
    }
}

pub async fn tool_housekeeping(m: &M) {
    let cfg = m.cfg();
    let tools: Vec<(String, Arc<TerminalTask>)> = m.tools.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let recs: Vec<TaskRecord> = m.lock().state.tasks.clone();
    for (id, t) in tools {
        if !matches!(t.status(), crate::terminal::TaskStatus::Running) {
            continue;
        }
        let Some(rec) = recs.iter().find(|r| r.task_id == id) else { continue };
        let Some(tc) = cfg.tools.get(&rec.name) else { continue };
        let now = now_ms();
        let idle = now - t.last_input_ms().max(rec.created_ms) > tc.idle_timeout.0 as i64;
        let over = now - rec.created_ms > tc.max_runtime.0 as i64;
        if idle || over {
            m.event(
                "tool",
                &format!("tool {id} {}; terminating", if over { "reached max runtime" } else { "idle timeout" }),
            );
            let st = t.terminate(Duration::from_secs(3)).await;
            finish_tool_record(m, &id, &format!("{st:?}")).await;
        }
    }
    // drop finished tools from the live map after a while
    let mut map = m.tools.lock().unwrap();
    if map.len() > 32 {
        let done: Vec<String> = map
            .iter()
            .filter(|(_, t)| matches!(t.status(), crate::terminal::TaskStatus::Exited { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        for k in done.into_iter().take(map.len() - 32) {
            map.remove(&k);
        }
    }
}
