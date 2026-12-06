use crate::app::M;
use crate::platform::{self, ProcLookup};
use crate::store::model::*;
use crate::terminal::TerminalTask;
use crate::util::{new_id, now_ms};
use std::sync::Arc;
use std::time::Duration;

// Tools (PTY tasks)

pub async fn start_tool(m: &M, tool: &str, session: Option<String>) -> Result<serde_json::Value, (String, String)> {
    let cfg = m.cfg();
    let Some(t) = cfg.tools.get(tool).cloned() else {
        return Err(("not_found".into(), format!("unknown tool '{tool}'")));
    };
    if m.lock().exiting.is_some() {
        return Err(("conflict".into(), "manager is exiting".into()));
    }
    if m.tools
        .lock()
        .unwrap()
        .values()
        .filter(|x| matches!(x.status(), crate::terminal::TaskStatus::Running))
        .count() as u64
        >= cfg.limits.max_tools
    {
        return Err(("capacity_exceeded".into(), "too many tools running".into()));
    }
    // exclusive tools claim their targets for their lifetime
    let claims = crate::app::ops::tool_concurrency_claim(&cfg, tool);
    let task_id = new_id("tool");
    {
        let mut c = m.lock();
        for s in &claims {
            if let Some(cl) = c.rt.get(s).and_then(|r| r.claim.clone())
                && (c.state.op(&cl).map(|o| !o.is_terminal()).unwrap_or(false) || cl.starts_with("tool-"))
            {
                return Err(("conflict".into(), format!("'{s}' is busy ({cl})")));
            }
        }
        for s in &claims {
            c.rt(s).claim = Some(task_id.clone());
        }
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
    let task = match crate::terminal::spawn_tool(&task_id, spec) {
        Ok(x) => x,
        Err(e) => {
            let mut c = m.lock();
            for s in &claims {
                c.rt(s).claim = None;
            }
            return Err(("spawn_error".into(), e));
        }
    };
    let uids: std::collections::BTreeSet<String> = {
        let c = m.lock();
        t.targets.iter().filter_map(|s| c.state.services.get(s).map(|r| r.uid.clone())).collect()
    };
    let pid = task.pid();
    let ident = pid.and_then(|p| match platform::proc_lookup(p) {
        ProcLookup::Found(i) => Some(i.identity),
        _ => None,
    });
    let run = m.ident.manager_run_id.clone();
    let r = m
        .persist(|c| {
            c.state.tasks.push(TaskRecord {
                task_id: task_id.clone(),
                kind: "tool".into(),
                name: tool.into(),
                operation_id: String::new(),
                run_id: run.clone(),
                pid,
                os_identity: ident.clone(),
                targets: t.targets.clone(),
                created_ms: now_ms(),
                ended_ms: None,
                status: "running".into(),
            });
            if c.state.tasks.len() > 200 {
                let idx = c.state.tasks.iter().position(|x| x.ended_ms.is_some());
                if let Some(i) = idx {
                    c.state.tasks.remove(i);
                }
            }
            if t.pause_recovery && !uids.is_empty() {
                let id = c.state.next_id("sup");
                c.state.suppressions.push(Suppression {
                    id,
                    kind: SuppressionKind::TaskPause,
                    root_operation_id: Some(task_id.clone()),
                    targets: uids.clone(),
                    reason: format!("tool '{tool}' running"),
                    created_ms: now_ms(),
                });
            }
        })
        .await;
    if let Err(e) = r {
        let _ = task.terminate(Duration::from_secs(2)).await;
        return Err(("storage_unavailable".into(), e));
    }
    m.tools.lock().unwrap().insert(task_id.clone(), task.clone());
    m.event("tool", &format!("tool '{tool}' started as {task_id} (pid {pid:?}, session {session:?})"));
    // watch for exit
    let (m2, tid) = (m.clone(), task_id.clone());
    let mut ex = task.exited();
    tokio::spawn(async move {
        while !*ex.borrow() {
            if ex.changed().await.is_err() {
                break;
            }
        }
        let st = m2.tools.lock().unwrap().get(&tid).map(|t| format!("{:?}", t.status()));
        finish_tool_record(&m2, &tid, &st.unwrap_or_default()).await;
    });
    Ok(serde_json::json!({"task_id": task_id, "tool": tool, "pid": pid, "retain_output": t.retain_output}))
}

pub async fn finish_tool_record(m: &M, task_id: &str, status: &str) {
    let already = m.lock().state.tasks.iter().any(|t| t.task_id == task_id && t.ended_ms.is_some());
    if already {
        return;
    }
    let clean = !status.contains("CleanupIncomplete");
    let _ = m
        .persist(|c| {
            for t in c.state.tasks.iter_mut().filter(|t| t.task_id == task_id) {
                t.ended_ms = Some(now_ms());
                t.status = status.to_string();
            }
            if clean {
                c.state.suppressions.retain(|s| s.root_operation_id.as_deref() != Some(task_id));
            }
            let sids: Vec<String> =
                c.rt.iter()
                    .filter(|(_, r)| r.claim.as_deref() == Some(task_id))
                    .map(|(k, _)| k.clone())
                    .collect();
            for s in sids {
                c.rt(&s).claim = None;
            }
        })
        .await;
    m.event("tool", &format!("tool task {task_id} ended: {status}"));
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
            .filter(|(_, t)| !matches!(t.status(), crate::terminal::TaskStatus::Running))
            .map(|(k, _)| k.clone())
            .collect();
        for k in done.into_iter().take(map.len() - 32) {
            map.remove(&k);
        }
    }
}
