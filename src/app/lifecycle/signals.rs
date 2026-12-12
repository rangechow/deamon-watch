//! OS signal handling and exit requests retained across configuration replacement.

use super::shutdown::try_begin_exit;
use crate::app::ops::Admission;
use crate::app::{M, ServeOutcome};

/// Request normal exit after any in-progress reload. Embedded managers can use this
/// when their host owns signal delivery. Retain signals across a reload or a full writer.
pub async fn begin_signal_exit(m: &M) -> Admission {
    let mut views = m.view_tx.subscribe();
    loop {
        while m.lock().reloading {
            if views.changed().await.is_err() {
                return Admission::Rejected {
                    code: "conflict".into(),
                    message: "manager stopped while waiting for configuration reload".into(),
                    blocking_operation: None,
                };
            }
        }
        m.hooks().point("signal_exit_admission").await;
        // A reload can win after the wait above, including one that finishes before
        // admission locks the core. Retry with its current config instead of consuming
        // the signal and leaving the manager running.
        if let Ok(admission) = try_begin_exit(m, vec![], false, None, None, None).await {
            if matches!(&admission, Admission::Rejected{code,message,..} if code=="capacity_exceeded" && message==crate::app::commits::WRITER_BUSY) {
                m.hooks().point("signal_waiting_for_storage").await;
                tokio::select! {
                    _=m.shutdown.cancelled()=>return admission,
                    _=m.commits.wait_for_stop_capacity()=>continue,
                }
            }
            return admission;
        }
        m.hooks().point("signal_exit_retry").await;
    }
}

pub(super) fn spawn_signal_handler(m: &M) {
    let m = m.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("sigterm");
        let mut int = signal(SignalKind::interrupt()).expect("sigint");
        let mut hup = signal(SignalKind::hangup()).expect("sighup");
        loop {
            let name = tokio::select! {
                _ = term.recv() => "SIGTERM",
                _ = int.recv() => "SIGINT",
                _ = hup.recv() => "SIGHUP",
            };
            let exiting = m.lock().exiting.clone();
            if let Some(op) = exiting {
                m.event("signal", &format!("{name}: exit {op} already in progress"));
                continue;
            }
            m.event("signal", &format!("{name}: starting normal manager exit"));
            if m.is_restricted().is_some() && m.lock().state.services.is_empty() {
                m.request_shutdown(ServeOutcome::Exit(0));
                return;
            }
            let r = begin_signal_exit(&m).await;
            // A reload awaited above may itself have failed its commit. Preserve the
            // empty restricted manager's signal-only escape path in that case too.
            if matches!(&r, Admission::Rejected { code, .. } if code == "manager_restricted") && m.lock().state.services.is_empty() {
                m.request_shutdown(ServeOutcome::Exit(0));
                return;
            }
            m.event("signal", &format!("exit request: {r:?}"));
        }
    });
}
