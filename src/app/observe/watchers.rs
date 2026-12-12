//! Replaceable configuration-dependent observers. A reload drains the previous workers
//! before installing a new generation, so old checks cannot publish into the new config.

use super::checks::{apply_verdict, run_check};
use super::recovery::{maybe_reset_stable_window, reconsider};
use crate::app::{HangState, HangStatus, Live, M, svc};
use crate::config::model::LogSourceConfig;
use crate::protocol::script::Verdict;
use crate::util::now_ms;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub struct Watchers {
    cancel: CancellationToken,
    workers: Vec<JoinHandle<()>>,
    state_hooks: Option<JoinHandle<()>>,
    tailers: Vec<Tailer>,
}

struct Tailer {
    source: String,
    config: LogSourceConfig,
    max_line_bytes: usize,
    cancel: CancellationToken,
    worker: JoinHandle<()>,
}

/// Start the run-wide sampler once, then its replaceable configuration observers.
pub fn spawn_watchers(m: &M) {
    crate::app::resources::spawn_sampler(m);
    install_watchers(m, Vec::new());
}

/// Stop scheduling checks and wait for any running script to finish and be reaped.
/// Dropping or aborting an in-flight readonly executor would lose that cleanup guarantee.
pub async fn stop_watchers(m: &M) {
    let previous = m.watchers.lock().unwrap().take();
    if let Some(mut previous) = previous {
        previous.cancel.cancel();
        if let Some(worker) = previous.state_hooks.take()
            && let Err(error) = worker.await
        {
            m.event("hook", &format!("notification dispatcher ended unexpectedly while draining: {error}"));
        }
        for worker in previous.workers.drain(..) {
            if let Err(error) = worker.await {
                m.event("observe", &format!("observer ended unexpectedly while draining: {error}"));
            }
        }
        // Keep unchanged tails running through the config transaction, preserving their
        // offsets, decoder state, and file-rotation identity.
        *m.watchers.lock().unwrap() = Some(previous);
    }
}

/// After the manager shutdown token is cancelled, join notification cleanup before the
/// runtime ends. Existing check shutdown timing is independent of notification scripts.
pub(crate) async fn drain_state_hooks(m: &M) {
    let worker = m.watchers.lock().unwrap().as_mut().and_then(|w| w.state_hooks.take());
    if let Some(worker) = worker
        && let Err(error) = worker.await
    {
        m.event("hook", &format!("notification dispatcher ended unexpectedly during shutdown: {error}"));
    }
}

/// Install observers after the previous check generation has drained. Only changed or
/// removed log sources are restarted; their old task finishes before its replacement opens.
pub async fn restart_watchers(m: &M) {
    let previous = m.watchers.lock().unwrap().take();
    let cfg = m.cfg();
    let mut retained = Vec::new();
    if let Some(previous) = previous {
        assert!(previous.workers.is_empty(), "stop old observers before replacing them");
        let mut removed = Vec::new();
        for tailer in previous.tailers {
            let unchanged = cfg.services.iter().any(|(sid, service)| {
                service
                    .logs
                    .iter()
                    .any(|log| format!("svc:{sid}:{}", log.id) == tailer.source && log == &tailer.config)
            }) && cfg.limits.max_line_bytes as usize == tailer.max_line_bytes;
            if unchanged {
                retained.push(tailer);
            } else {
                tailer.cancel.cancel();
                removed.push(tailer.worker);
            }
        }
        for worker in removed {
            if let Err(error) = worker.await {
                m.event("observe", &format!("log tailer ended unexpectedly while draining: {error}"));
            }
        }
    }
    install_watchers(m, retained);
}

fn install_watchers(m: &M, mut tailers: Vec<Tailer>) {
    let mut slot = m.watchers.lock().unwrap();
    assert!(slot.is_none(), "stop old observers before replacing them");
    let cfg = m.cfg();
    let cancel = m.shutdown.child_token();
    let state_hooks = Some(crate::app::state_hooks::spawn(m, cancel.child_token()));
    let mut workers = Vec::new();
    let sids: Vec<String> = cfg
        .services
        .iter()
        .filter(|(_, service)| service.recovery.stable_reset.is_some())
        .map(|(sid, _)| sid.clone())
        .collect();
    if !sids.is_empty() {
        let manager = m.clone();
        let token = cancel.child_token();
        workers.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                for sid in &sids {
                    if token.is_cancelled() {
                        return;
                    }
                    if !manager.lock().reloading {
                        maybe_reset_stable_window(&manager, sid).await;
                    }
                }
            }
        }));
    }
    let permits = Arc::new(tokio::sync::Semaphore::new(cfg.limits.check_concurrency.max(1) as usize));
    for (sid, service) in &cfg.services {
        for log in &service.logs {
            let source = format!("svc:{sid}:{}", log.id);
            if tailers.iter().any(|tailer| tailer.source == source) {
                continue;
            }
            let token = m.shutdown.child_token();
            let worker = match &log.path {
                Some(path) => crate::output::spawn_file_tailer(
                    m.logs.source(&source),
                    path.clone(),
                    cfg.limits.max_line_bytes as usize,
                    Duration::from_millis(500),
                    token.clone(),
                ),
                None => crate::output::spawn_file_set_tailer(
                    m.logs.source(&source),
                    log.paths.clone(),
                    log.exclude.clone(),
                    cfg.limits.max_line_bytes as usize,
                    Duration::from_millis(500),
                    token.clone(),
                ),
            };
            tailers.push(Tailer {
                source,
                config: log.clone(),
                max_line_bytes: cfg.limits.max_line_bytes as usize,
                cancel: token,
                worker,
            });
        }
        if let Some(daemon) = &service.daemon {
            let (manager, sid, daemon) = (m.clone(), sid.clone(), daemon.clone());
            let token = cancel.child_token();
            workers.push(tokio::spawn(async move {
                let mut first = true;
                let mut changes = manager.view_tx.subscribe();
                loop {
                    // A replacement generation is installed while admission is still
                    // fenced. Wait for publication to finish instead of consuming its
                    // first inspection and then sleeping for a whole watch interval.
                    while manager.lock().reloading {
                        tokio::select! {
                            biased;
                            _ = token.cancelled() => return,
                            changed = changes.changed() => if changed.is_err() { return; },
                        }
                    }
                    if !first {
                        tokio::select! {
                            biased;
                            _ = token.cancelled() => return,
                            _ = tokio::time::sleep(daemon.watch_interval.dur()) => {}
                        }
                    }
                    first = false;
                    if token.is_cancelled() {
                        return;
                    }
                    let ready = {
                        let core = manager.lock();
                        !core.reloading
                            && core.state.services.get(&sid).is_some_and(|record| record.included)
                            && core.rt.get(&sid).and_then(|runtime| runtime.claim.as_ref()).is_none()
                    };
                    if !ready {
                        continue;
                    }
                    let inspection = svc::inspect_daemon(&manager, &sid, &daemon, None).await;
                    if token.is_cancelled() || manager.lock().reloading {
                        return;
                    }
                    let previous = manager.lock().rt.get(&sid).map(|runtime| runtime.obs.liveness).unwrap_or(Live::NotObserved);
                    svc::record_inspection(&manager, &sid, &inspection, None).await;
                    if previous != inspection.live {
                        manager.event(
                            "observe",
                            &format!("{sid}: {} -> {} ({})", previous.as_str(), inspection.live.as_str(), inspection.reason),
                        );
                    }
                    if !token.is_cancelled() && matches!(inspection.live, Live::Absent | Live::Zombie) {
                        reconsider(&manager, &sid).await;
                    }
                }
            }));
        }
        if let Some(check) = &service.hang_check {
            let (manager, sid, check) = (m.clone(), sid.clone(), check.clone());
            let permits = permits.clone();
            let token = cancel.child_token();
            m.lock().rt(&sid).hang.get_or_insert_with(|| HangState::new(true));
            workers.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => return,
                        _ = tokio::time::sleep(check.interval.dur()) => {}
                    }
                    if token.is_cancelled() || manager.lock().reloading {
                        continue;
                    }
                    let instance = {
                        let core = manager.lock();
                        let alive = core.rt.get(&sid).is_some_and(|runtime| runtime.obs.liveness == Live::Alive);
                        core.state.services.get(&sid).filter(|record| record.included && alive).and_then(|record| record.instance.clone())
                    };
                    let Some(instance) = instance else {
                        if let Some(hang) = manager.lock().rt(&sid).hang.as_mut() {
                            hang.status = HangStatus::Unknown;
                            hang.last_reason = "no live instance".into();
                        }
                        continue;
                    };
                    {
                        let mut c = manager.lock();
                        if let Some(owner) = c.rt.get(&sid).and_then(|runtime| runtime.claim.as_ref()) {
                            // While the recovery owns the check, retain its evidence for
                            // the final stop permit and leave confirmation to that operation.
                            if c.state.op(owner).is_none_or(|o| o.extra.get("hang_evidence").is_none())
                                && let Some(hang) = c.rt(&sid).hang.as_mut()
                            {
                                hang.status = HangStatus::Unknown;
                                hang.last_reason = "target is busy with an operation".into();
                                hang.last_at_ms = now_ms();
                            }
                            continue;
                        }
                    }
                    let generation = manager.lock().rt(&sid).hang.as_ref().map(|hang| hang.generation).unwrap_or(0);
                    let Ok(_permit) = permits.try_acquire() else {
                        manager.budget.record_drop(crate::app::budget::Class::Check, 1);
                        if let Some(hang) = manager.lock().rt(&sid).hang.as_mut() {
                            hang.status = HangStatus::Unknown;
                            hang.fail_streak = 0;
                            hang.success_streak = 0;
                            hang.last_reason = "check capacity exhausted; observation delayed".into();
                            hang.last_at_ms = now_ms();
                        }
                        continue;
                    };
                    let verdict = run_check(&manager, &sid, &check.kind, &instance, check.timeout.dur()).await;
                    if token.is_cancelled() || manager.lock().reloading {
                        return;
                    }
                    let verdict = if matches!(crate::platform::verify(instance.pid, &instance.os_identity), crate::platform::ProcLookup::Found(process) if !process.zombie && process.uid == instance.uid) {
                        verdict
                    } else {
                        (Verdict::Unknown, "check instance disappeared or changed while the check ran".into())
                    };
                    apply_verdict(&manager, &sid, &instance, generation, verdict, &check).await;
                }
            }));
        }
    }
    *slot = Some(Watchers {
        cancel,
        workers,
        state_hooks,
        tailers,
    });
}
