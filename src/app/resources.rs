//! Periodic main-process sampling, independent of scripts and API readers.

use super::{Live, M};
use crate::platform::{ProcessSample, sample_process};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

#[derive(Clone, Debug, Serialize)]
pub struct ProcessMetrics {
    pub instance_id: String,
    pub pid: i32,
    pub name: String,
    pub uid: u32,
    /// One CPU core at full utilization is 100%; multithreaded processes can exceed it.
    pub cpu_percent: Option<f64>,
    pub rss_bytes: u64,
    pub uptime_ms: u64,
    pub sampled_at_ms: i64,
}

fn cpu_percent(previous: Option<&ProcessSample>, current: &ProcessSample) -> Option<f64> {
    let previous = previous.filter(|p| p.pid == current.pid && p.identity == current.identity)?;
    let elapsed = current.at.checked_duration_since(previous.at)?.as_secs_f64();
    let delta = current.cpu_time_ns.checked_sub(previous.cpu_time_ns)?;
    (elapsed > 0.0).then(|| delta as f64 / 1_000_000_000.0 / elapsed * 100.0)
}

pub(super) fn spawn_sampler(m: &M) {
    let m = m.clone();
    tokio::spawn(async move {
        let mut previous = BTreeMap::<String, ProcessSample>::new();
        loop {
            tokio::select! {
                _ = m.shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            let targets: Vec<_> = {
                let c = m.lock();
                c.state
                    .services
                    .iter()
                    .filter_map(|(sid, record)| {
                        let rt = c.rt.get(sid)?;
                        let instance = record.instance.as_ref()?;
                        (record.included && rt.obs.liveness == Live::Alive && rt.obs.instance_id.as_ref() == Some(&instance.instance_id))
                            .then(|| (sid.clone(), instance.clone()))
                    })
                    .collect()
            };
            let active: BTreeSet<_> = targets.iter().map(|(sid, _)| sid.clone()).collect();
            previous.retain(|sid, _| active.contains(sid));
            let results = tokio::task::spawn_blocking(move || {
                targets
                    .into_iter()
                    .map(|(sid, instance)| {
                        let sample = sample_process(instance.pid, &instance.os_identity);
                        (sid, instance, sample)
                    })
                    .collect::<Vec<_>>()
            })
            .await;
            let Ok(results) = results else { continue };
            let mut c = m.lock();
            for rt in c.rt.values_mut() {
                rt.metrics = None;
            }
            for (sid, instance, sample) in results {
                let matches = c
                    .state
                    .services
                    .get(&sid)
                    .filter(|r| r.included)
                    .and_then(|r| r.instance.as_ref())
                    .is_some_and(|i| i.instance_id == instance.instance_id && i.os_identity == instance.os_identity)
                    && c.rt.get(&sid).is_some_and(|rt| rt.obs.liveness == Live::Alive);
                let Ok(sample) = sample else {
                    previous.remove(&sid);
                    continue;
                };
                if !matches || sample.uid != instance.uid {
                    previous.remove(&sid);
                    continue;
                }
                c.rt(&sid).metrics = Some(ProcessMetrics {
                    instance_id: instance.instance_id,
                    pid: sample.pid,
                    name: sample.name.clone(),
                    uid: sample.uid,
                    cpu_percent: cpu_percent(previous.get(&sid), &sample),
                    rss_bytes: sample.rss_bytes,
                    uptime_ms: sample.uptime_ms,
                    sampled_at_ms: sample.sampled_at_ms,
                });
                previous.insert(sid, sample);
            }
            m.notify_view(&mut c);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_uses_intervals_and_resets_for_new_identity() {
        let pid = std::process::id() as i32;
        let identity = crate::platform::self_identity().unwrap();
        let mut before = sample_process(pid, &identity).unwrap();
        before.cpu_time_ns = 1_000_000_000;
        let mut after = before.clone();
        after.at += Duration::from_secs(2);
        after.cpu_time_ns += 1_000_000_000;
        assert_eq!(cpu_percent(None, &after), None);
        assert_eq!(cpu_percent(Some(&before), &after), Some(50.0));
        after.pid += 1;
        assert_eq!(cpu_percent(Some(&before), &after), None);
        after.pid = before.pid;
        match &mut after.identity {
            crate::platform::OsIdentity::Macos { start_sec, .. } => *start_sec = "0".into(),
            crate::platform::OsIdentity::Linux { start_ticks, .. } => *start_ticks = "0".into(),
        }
        assert_eq!(cpu_percent(Some(&before), &after), None);
    }
}
