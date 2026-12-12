use super::state::{Core, ExitInfo, HangState, Live, Observation, SvcRt};
use crate::config::{Management, Mode};
use crate::store::model::*;
use crate::util::now_ms;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

// Snapshot projection (API DTOs)

#[derive(Serialize, Clone, Debug)]
pub struct ServiceView {
    pub kind: &'static str,
    pub service_id: String,
    pub service_uid: Option<String>,
    pub display_name: String,
    pub sidecar: bool,
    pub allow_runtime_args: bool,
    pub runtime_arg_count: usize,
    pub mode: Mode,
    pub enabled: bool,
    pub management: Management,
    pub included: bool,
    pub desired_state: Option<Desired>,
    pub intent_revision: Option<u64>,
    pub observed_liveness: Live,
    pub observation: Observation,
    pub observation_fresh: bool,
    pub process: Option<super::resources::ProcessMetrics>,
    pub hang: Option<HangState>,
    pub instance: Option<serde_json::Value>,
    pub operation: Option<serde_json::Value>,
    pub recovery: serde_json::Value,
    pub blockers: Vec<String>,
    pub suppressions: Vec<Suppression>,
    pub safety_blocks: Vec<SafetyBlock>,
    pub depends_on: BTreeMap<String, crate::config::Coupling>,
    pub last_exit: Option<ExitInfo>,
    pub log_sources: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub config_sources: Vec<String>,
    pub capabilities: Vec<String>,
}

/// Capture a single revision without copying finished operation history, request
/// records or frozen cleanup commands. Projection and JSON encoding run unlocked.
pub(crate) struct ServiceSnapshot {
    pub(crate) cfg: Arc<crate::config::ProjectConfig>,
    pub(crate) revision: String,
    pub(crate) view_rev: u64,
    pub(crate) state_revision: u64,
    pub(crate) observed_at_ms: i64,
    pub(crate) restricted: Option<String>,
    pub(crate) exiting: Option<String>,
    pub(crate) operations: Vec<Operation>,
    pub(crate) tasks: Vec<TaskRecord>,
    services: BTreeMap<String, ServiceRecord>,
    rt: BTreeMap<String, SvcRt>,
    suppressions: Vec<Suppression>,
    safety_blocks: Vec<SafetyBlock>,
}

impl super::Manager {
    pub(crate) fn service_snapshot(&self) -> ServiceSnapshot {
        let core = self.lock();
        ServiceSnapshot::capture(&core, |id| !self.admissions.contains(id))
    }

    pub(crate) fn admission_pending(&self, id: &str) -> bool {
        self.admissions.contains(id)
    }
}

pub fn service_views(c: &Core) -> Vec<ServiceView> {
    ServiceSnapshot::capture(c, |_| true).views()
}

impl ServiceSnapshot {
    fn capture(c: &Core, visible: impl Fn(&str) -> bool) -> Self {
        Self {
            cfg: c.cfg.clone(),
            revision: c.candidate.config_revision.clone(),
            view_rev: c.view_rev,
            state_revision: c.state_revision,
            observed_at_ms: now_ms(),
            restricted: c.restricted.clone(),
            exiting: c.exiting.clone().filter(|op| visible(op)),
            operations: c.state.operations.iter().filter(|o| !o.is_terminal() && visible(&o.id)).cloned().collect(),
            tasks: c.state.tasks.clone(),
            services: c.state.services.clone(),
            rt: c.rt.clone(),
            suppressions: c.state.suppressions.clone(),
            safety_blocks: c.state.safety_blocks.clone(),
        }
    }

    pub(crate) fn views(&self) -> Vec<ServiceView> {
        let now = self.observed_at_ms;
        self.cfg
        .ordered_services()
        .map(|s| {
            let rec = self.services.get(&s.id).filter(|r| r.included);
            let rt = self.rt.get(&s.id).cloned().unwrap_or_default();
            let uid = rec.map(|r| r.uid.clone());
            let sups: Vec<Suppression> = uid.as_ref().map(|u| self.suppressions.iter().filter(|x| x.targets.contains(u)).cloned().collect()).unwrap_or_default();
            let blocks: Vec<SafetyBlock> = uid.as_ref().map(|u| self.safety_blocks.iter().filter(|x| &x.service_uid == u).cloned().collect()).unwrap_or_default();
            let fresh_window = match s.mode {
                Mode::Foreground => i64::MAX,
                Mode::Daemon => s.daemon.as_ref().map(|d| d.watch_interval.0 as i64 * 3 + 5000).unwrap_or(15000),
            };
            let fresh = rt.obs.at_ms > 0 && (s.mode == Mode::Foreground || now - rt.obs.at_ms <= fresh_window);
            let op = rt.claim.as_ref().and_then(|id| {
                if let Some(o) = self.operations.iter().find(|o| &o.id==id) {
                    Some(serde_json::json!({"kind": "operation", "operation_id": o.id, "action": o.action.name(), "source": o.source, "phase": o.phase, "started_ms": o.created_ms}))
                } else {
                    self.tasks.iter().find(|t| t.task_id == *id).map(|t| {
                        serde_json::json!({"kind": "tool", "operation_id": t.task_id, "task_id": t.task_id, "action": format!("tool:{}", t.name), "source": "manual", "phase": if t.status.contains("CleanupIncomplete") { "cleaning" } else { "executing" }, "status": t.status, "started_ms": t.created_ms})
                    })
                }
            });
            let budget = rec.map(|r| &r.budget);
            let recovery = serde_json::json!({
                "resume": rec.and_then(|r| r.resume.as_ref()),
                "enabled": s.recovery.enabled,
                "max_attempts": s.recovery.max_attempts,
                "used": budget.map(|b| b.used),
                "reserved": budget.map(|b| b.reserved.len()),
                "limit": budget.map(|b| b.limit),
                "epoch": budget.map(|b| b.epoch),
                "next_allowed_ms": budget.map(|b| b.next_allowed_ms),
                "stable_reset": s.recovery.stable_reset.map(|w| w.0),
                "backoff": s.recovery.backoff.as_ref().map(|b| serde_json::json!({
                    "fast_attempts": b.fast_attempts,
                    "fast_interval": b.fast_interval.0,
                    "slow_interval": b.slow_interval.0,
                })),
                "last_reset_source": budget.and_then(|b| b.last_reset_source),
                "last_reset_ms": budget.and_then(|b| b.last_reset_ms),
                "state": recovery_state(now, s, rec, &sups, &blocks),
                "on_hang": s.recovery.on_hang,
            });
            let mut caps = vec!["start", "stop", "restart"];
            if s.can_reload() {
                caps.push("reload");
            }
            if s.mode == Mode::Daemon && s.daemon.as_ref().map(|d| d.force_stop.is_none()).unwrap_or(false) {
                caps.push("no_force_stop");
            }
            if s.management == Management::Observe {
                caps = vec!["observe_only"];
            }
            let mut log_sources = vec![];
            if s.mode == Mode::Foreground {
                log_sources.push(format!("svc:{}", s.id));
            }
            for l in &s.logs {
                log_sources.push(format!("svc:{}:{}", s.id, l.id));
            }
            if !s.hooks.is_empty() {
                let source = format!("svc:{}:hooks", s.id);
                if !log_sources.contains(&source) {
                    log_sources.push(source);
                }
            }
            ServiceView {
                kind: "service",
                service_id: s.id.clone(),
                service_uid: uid,
                display_name: s.display_name.clone(),
                sidecar: s.sidecar,
                allow_runtime_args: s.allow_runtime_args,
                runtime_arg_count: rec.map_or(0, |r| r.runtime_args.len()),
                mode: s.mode,
                enabled: s.enabled,
                management: s.management,
                included: rec.is_some(),
                desired_state: rec.map(|r| r.desired),
                intent_revision: rec.map(|r| r.intent_revision),
                observed_liveness: rt.obs.liveness,
                observation: rt.obs.clone(),
                observation_fresh: fresh,
                process: rt.metrics.clone().filter(|p| {
                    rt.obs.liveness == Live::Alive && now - p.sampled_at_ms <= 3000
                        && rec.and_then(|r| r.instance.as_ref()).is_some_and(|i| i.instance_id == p.instance_id)
                }),
                hang: rt.hang.clone(),
                instance: rec.and_then(|r| r.instance.as_ref()).map(|i| serde_json::json!({"instance_id": i.instance_id, "generation": i.generation, "pid": i.pid, "uid": i.uid, "members": i.members.len(), "started_ms": i.started_ms, "run": i.manager_run_id})),
                operation: op,
                recovery,
                blockers: if matches!(rt.obs.liveness, Live::Absent | Live::Zombie) || rt.hang.as_ref().and_then(|h| h.confirmed_hung).unwrap_or(false) { rt.recovery_blockers.clone() } else { vec![] },
                suppressions: sups,
                safety_blocks: blocks,
                depends_on: s.depends_on.clone(),
                last_exit: rt.last_exit.clone(),
                log_sources,
                config_sources: s.configs.iter().map(|source| source.id.clone()).collect(),
                capabilities: caps.into_iter().map(String::from).collect(),
            }
        })
        .collect()
    }
}
fn recovery_state(now: i64, s: &crate::config::ServiceConfig, rec: Option<&ServiceRecord>, sups: &[Suppression], blocks: &[SafetyBlock]) -> &'static str {
    let Some(r) = rec else { return "not_included" };
    if !s.recovery.enabled || !s.enabled || s.management == Management::Observe {
        return "disabled";
    }
    if r.desired == Desired::Stopped {
        return "stopped_by_user";
    }
    if !blocks.is_empty() {
        return "blocked";
    }
    if sups.iter().any(|x| {
        matches!(
            x.kind,
            SuppressionKind::UserPause | SuppressionKind::RecoveryCancel | SuppressionKind::TaskPause
        )
    }) {
        return "paused";
    }
    if !sups.is_empty() {
        return "suppressed";
    }
    if r.resume
        .as_ref()
        .is_some_and(|ticket| ticket.intent_revision == r.intent_revision && ticket.instance_generation == r.instance_generation)
    {
        return "pending_resume";
    }
    if r.budget.exhausted() {
        return "exhausted";
    }
    if r.budget.next_allowed_ms > now {
        return "waiting_retry";
    }
    "allowed"
}

pub fn op_view(o: &Operation) -> serde_json::Value {
    serde_json::json!({
        "kind": "operation",
        "operation_id": o.id,
        "request_id": o.request_id,
        "action": o.action.name(),
        "source": o.source,
        "targets": o.targets,
        "groups": o.groups,
        "phase": if o.result_pending { Phase::Cleaning } else { o.phase },
        "outcome": if o.result_pending { None } else { o.outcome },
        "result_pending": o.result_pending,
        "items": o.items,
        "steps": o.steps.iter().map(|s| serde_json::json!({"step_id": s.step_id, "service_id": s.service_id, "action": s.action, "state": s.state, "result": s.result, "exit_code": s.exit_code, "signal": s.signal, "started_ms": s.started_ms, "ended_ms": s.ended_ms})).collect::<Vec<_>>(),
        "created_ms": o.created_ms,
        "deadline_ms": o.deadline_ms,
        "ended_ms": if o.result_pending { None } else { o.ended_ms },
        "cancel_requested": o.cancel_requested,
        "config_revision": o.config_revision,
        "manager_run_id": o.run_id,
        "error": o.error,
        "runtime_arg_counts": o.targets.iter().map(|t| (&t.service_id, o.launch_args.for_service(&t.service_id).len())).collect::<BTreeMap<_,_>>(),
        "extra": o.extra,
        "output_source": format!("op:{}", o.id),
    })
}
