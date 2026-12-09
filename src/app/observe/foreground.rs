//! Foreground exit observation and cleanup of its recorded process-group boundary.

use super::recovery::reconsider;
use crate::app::{ExitInfo, Live, M, Observation, svc};
use crate::store::model::*;
use crate::util::now_ms;
use std::time::Duration;

/// Called by the unique exit waiter of a foreground instance.
pub async fn on_foreground_exit(m: &M, sid: &str, instance_id: &str, info: ExitInfo) {
    let expected = {
        let mut c = m.lock();
        let rt = c.rt(sid);
        let is_current = rt.fg.as_ref().map(|f| f.instance_id == instance_id).unwrap_or(false);
        if is_current {
            rt.obs = Observation {
                liveness: Live::Absent,
                at_ms: now_ms(),
                reason: format!("exited (code {:?}, signal {:?})", info.code, info.signal),
                instance_id: Some(instance_id.into()),
                pid: None,
                source: "foreground".into(),
            };
            rt.last_exit = Some(info.clone());
            rt.fg = None;
        }
        m.touch(&mut c);
        c.state
            .services
            .get(sid)
            .and_then(|r| r.instance.as_ref())
            .filter(|i| i.instance_id == instance_id)
            .and_then(|i| i.expected_end.clone())
    };
    m.logs.source(&format!("svc:{sid}")).push(
        crate::output::StreamKind::Event,
        Some(instance_id),
        &format!(
            "[dw] process exited code={:?} signal={:?}{}",
            info.code,
            info.signal,
            if expected.is_some() { " (expected)" } else { "" }
        ),
        false,
    );
    if expected.is_none() {
        m.event(
            "exit",
            &format!("{sid}: unexpected exit of {instance_id} (code {:?}, signal {:?})", info.code, info.signal),
        );
        // Wait until the whole process group we created is gone before clearing.
        let pg = { m.lock().state.services.get(sid).and_then(|r| r.instance.as_ref()).and_then(|i| i.pgid) };
        if let Some(pg) = pg {
            for _ in 0..20 {
                if !crate::platform::group_alive(pg) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if crate::platform::group_alive(pg) {
                // leftover members: the old instance boundary is retained
                let uid = svc::uid_of(m, sid);
                let _ = m
                    .persist(|c| {
                        let id = c.state.next_id("block");
                        c.state.safety_blocks.push(SafetyBlock {
                            id,
                            service_uid: uid.clone(),
                            kind: BlockKind::CleanupIncomplete,
                            reason: "main process exited but process-group members remain".into(),
                            created_ms: now_ms(),
                            executor: Some(ExecutorRecord {
                                pid: 0,
                                pgid: Some(pg),
                                os_identity: None,
                                step_id: String::new(),
                                operation_id: None,
                            }),
                        });
                    })
                    .await;
                return;
            }
        }
        let _ = m
            .persist(|c| {
                if let Some(r) = c.state.services.get_mut(sid)
                    && r.instance.as_ref().map(|i| i.instance_id == instance_id).unwrap_or(false)
                {
                    r.instance = None;
                }
            })
            .await;
        reconsider(m, sid).await;
    }
}
