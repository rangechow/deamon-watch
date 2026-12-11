use super::model::Notice;
use crate::app::M;
use crate::exec::{self, Release, StdioMode};
use crate::output::StreamKind;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

const CONCURRENCY: usize = 8;

/// This worker belongs to the replaceable observer generation. Cancellation drains every
/// hook executor, including its process group, before reload/shutdown can finish.
pub(crate) fn spawn(m: &M, cancel: CancellationToken) -> JoinHandle<()> {
    let m = m.clone();
    tokio::spawn(async move {
        let mut jobs = JoinSet::new();
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if cancel.is_cancelled() {
                break;
            }
            {
                let core = m.lock();
                m.state_hooks.record(&core);
            }
            let dropped = m.state_hooks.take_dropped();
            if dropped > 0 {
                m.event(
                    "hook",
                    &serde_json::json!({"phase":"overflow", "dropped":dropped,
                    "reason":"state notification queue is full"})
                    .to_string(),
                );
            }
            while jobs.len() < CONCURRENCY && !cancel.is_cancelled() {
                let next = {
                    let core = m.lock();
                    m.state_hooks.take(&core)
                };
                let Some(notice) = next else { break };
                let manager = m.clone();
                let token = cancel.child_token();
                jobs.spawn(async move {
                    let (attempted, cleaned) = run(&manager, &notice, token).await;
                    (notice, attempted, cleaned)
                });
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                result = jobs.join_next(), if !jobs.is_empty() => finish(&m, result),
                _ = m.state_hooks.wake.notified() => {},
                _ = tick.tick() => {},
            }
        }
        cancel.cancel();
        while let Some(result) = jobs.join_next().await {
            finish(&m, Some(result));
        }
    })
}

fn finish(m: &M, result: Option<Result<(Notice, bool, bool), tokio::task::JoinError>>) {
    match result {
        Some(Ok((notice, attempted, cleaned))) => m.state_hooks.complete(&notice, attempted, cleaned),
        Some(Err(e)) => m.event("hook", &format!("notification worker failed: {e}")),
        None => {}
    }
}

fn environment(m: &M, n: &Notice) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("DW_PROJECT_ID".into(), m.ident.project_id.clone()),
        ("DW_SERVICE_ID".into(), n.snapshot.sid.clone()),
        ("DW_SERVICE_UID".into(), n.snapshot.uid.clone()),
        ("DW_MANAGER_RUN_ID".into(), m.ident.manager_run_id.clone()),
        ("DW_HOOK_EVENT".into(), n.kind.name().into()),
        ("DW_HOOK_EVENT_ID".into(), format!("{}:{}", m.ident.manager_run_id, n.id)),
        ("DW_HOOK_REPEAT".into(), n.repeat.to_string()),
        ("DW_HOOK_REASON".into(), n.reason()),
        ("DW_HOOK_LIVENESS".into(), n.snapshot.live.as_str().into()),
        ("DW_INSTANCE_ID".into(), n.snapshot.instance.clone().unwrap_or_default()),
        ("DW_PID".into(), n.snapshot.pid.map(|p| p.to_string()).unwrap_or_default()),
        ("DW_ATTEMPT_USED".into(), n.snapshot.used.to_string()),
        ("DW_ATTEMPT_LIMIT".into(), n.snapshot.limit.to_string()),
    ])
}

fn event(m: &M, n: &Notice, phase: &str, extra: serde_json::Value) {
    m.event(
        "hook",
        &serde_json::json!({
            "event_id":format!("{}:{}", m.ident.manager_run_id, n.id),
            "service_id":n.snapshot.sid, "service_uid":n.snapshot.uid,
            "hook":n.kind.name(), "phase":phase, "repeat":n.repeat,
            "instance_id":n.snapshot.instance, "liveness":n.snapshot.live.as_str(),
            "reason":n.reason(), "used":n.snapshot.used, "limit":n.snapshot.limit,
            "result":extra,
        })
        .to_string(),
    );
}

async fn run(m: &M, n: &Notice, cancel: CancellationToken) -> (bool, bool) {
    let mut prepared = match exec::prepare(&n.hook().command, &environment(m, n), StdioMode::Piped) {
        Ok(p) => p,
        Err(e) => {
            event(m, n, "completed", serde_json::json!({"success":false,"error":format!("spawn_error: {e}")}));
            return (true, true);
        }
    };
    // Tests can pause after the process exists but before the gate opens. A pause, stop,
    // reload or shutdown received here must prevent the notification command from running.
    let release_point = format!("state_hook_release:{}", n.snapshot.sid);
    tokio::select! {
        _ = cancel.cancelled() => {},
        _ = m.hooks().point(&release_point) => {},
    }
    let released = loop {
        let release = {
            let core = m.lock();
            if cancel.is_cancelled() || m.shutdown.is_cancelled() {
                Release::NotReleased("notification generation stopped".into())
            } else if core.commits_in_flight != 0 && core.restricted.is_none() && !core.reloading && core.exiting.is_none() {
                Release::Deferred
            } else if !m.state_hooks.permit(&core, n) {
                Release::NotReleased("notification suppressed or superseded".into())
            } else {
                let result = prepared.gate.try_release();
                if result == Release::Released {
                    m.state_hooks.started(n);
                }
                result
            }
        };
        match release {
            Release::Released => break true,
            Release::Deferred => {
                tokio::select! {
                    _ = cancel.cancelled() => {},
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {},
                }
            }
            other => {
                prepared.gate.abandon();
                event(m, n, "skipped", serde_json::json!({"reason":format!("{other:?}")}));
                break false;
            }
        }
    };
    if released {
        event(m, n, "started", serde_json::Value::Null);
    }
    let source = m.logs.source(&format!("svc:{}:hooks", n.snapshot.sid));
    let label = n.kind.name();
    let result = exec::finish_finite(
        prepared,
        n.hook().command.timeout_or(30_000).dur(),
        false,
        Box::new(move |line, err| {
            source.push(
                if err { StreamKind::Stderr } else { StreamKind::Stdout },
                None,
                &format!("[{label}] {line}"),
                false,
            );
        }),
        cancel,
        false,
    )
    .await;
    if released {
        event(
            m,
            n,
            "completed",
            serde_json::json!({
                "success":result.success(&n.hook().command.success_exit_codes),
                "description":result.describe(), "exit_code":result.exit_code,
                "signal":result.signal,"timed_out":result.timed_out,
                "cancelled":result.cancelled,"cleaned":result.cleaned,
            }),
        );
    }
    if !result.cleaned {
        event(
            m,
            n,
            "cleanup_incomplete",
            serde_json::json!({
                "reason":"further notifications for this service are blocked while the executor remains unconfirmed",
            }),
        );
    }
    (released, result.cleaned)
}
