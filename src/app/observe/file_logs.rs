//! File log readers belong to included services. Stop and drain each old reader
//! before the same source can be installed again, without closing its history.

use crate::app::M;
use crate::config::{LogSourceConfig, ProjectConfig};
use crate::output::{LogSource, spawn_file_set_tailer, spawn_file_tailer};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct FileLogs(BTreeMap<(String, String), Tailer>);

struct Tailer {
    source: Arc<LogSource>,
    config: LogSourceConfig,
    max_line_bytes: usize,
    cancel: CancellationToken,
    worker: JoinHandle<()>,
}

impl FileLogs {
    /// The watcher slot serializes startup with any early membership changes.
    pub(super) fn install(&mut self, m: &M, cfg: &ProjectConfig) {
        let included: Vec<_> = m.lock().state.services.values().filter(|r| r.included).map(|r| r.service_id.clone()).collect();
        for sid in included {
            self.start(m, cfg, &sid);
        }
    }

    fn start(&mut self, m: &M, cfg: &ProjectConfig, sid: &str) {
        let Some(service) = cfg.services.get(sid) else { return };
        for log in &service.logs {
            self.0.entry((sid.to_owned(), log.id.clone())).or_insert_with(|| {
                let source = m.logs.source(&format!("svc:{sid}:{}", log.id));
                source.set_status("starting");
                let cancel = m.shutdown.child_token();
                let max_line_bytes = cfg.limits.max_line_bytes as usize;
                let poll = Duration::from_millis(500);
                let worker = match &log.path {
                    Some(path) => spawn_file_tailer(source.clone(), path.clone(), max_line_bytes, poll, cancel.clone()),
                    None => spawn_file_set_tailer(source.clone(), log.paths.clone(), log.exclude.clone(), max_line_bytes, poll, cancel.clone()),
                };
                Tailer {
                    source,
                    config: log.clone(),
                    max_line_bytes,
                    cancel,
                    worker,
                }
            });
        }
    }

    /// Reload fences membership operations. Retain the reader itself, including
    /// its cursor and any partial line, when its configuration is unchanged.
    pub(super) async fn retain_unchanged(&mut self, m: &M) {
        let cfg = m.cfg();
        let included: BTreeSet<_> = m.lock().state.services.values().filter(|r| r.included).map(|r| r.service_id.clone()).collect();
        let mut removed = Vec::new();
        for (key, tailer) in std::mem::take(&mut self.0) {
            let sid = &key.0;
            if included.contains(sid)
                && cfg.services.get(sid).is_some_and(|s| s.logs.contains(&tailer.config))
                && cfg.limits.max_line_bytes as usize == tailer.max_line_bytes
            {
                self.0.insert(key, tailer);
            } else {
                removed.push(tailer);
            }
        }
        drain(m, removed, "removed").await;
    }
}

/// Membership operations hold the target claims until this function returns.
/// Other services' observers and file readers continue without interruption.
pub(crate) async fn sync_file_logs(m: &M, targets: &[String]) {
    let mut removed = Vec::new();
    {
        let mut slot = m.watchers.lock().unwrap();
        let Some(watchers) = slot.as_mut() else { return };
        let cfg = m.cfg();
        for sid in targets {
            if m.lock().svc(sid).is_some_and(|r| r.included) {
                watchers.file_logs.start(m, &cfg, sid);
            } else if let Some(service) = cfg.services.get(sid) {
                for log in &service.logs {
                    if let Some(tailer) = watchers.file_logs.0.remove(&(sid.clone(), log.id.clone())) {
                        removed.push(tailer);
                    }
                }
            }
        }
    }
    drain(m, removed, "excluded").await;
}

async fn drain(m: &M, removed: Vec<Tailer>, status: &str) {
    for tailer in &removed {
        tailer.cancel.cancel();
    }
    for tailer in removed {
        if let Err(error) = tailer.worker.await {
            m.event("observe", &format!("log tailer ended unexpectedly while draining: {error}"));
        }
        tailer.source.set_status(status);
    }
}
