//! Validate public operation requests and resolve names against one configuration revision.
use super::admission::{Admission, Internal, admit_inner, reject, replay, request_digest};
use super::{StoredPlan, runtime_args};
use crate::app::{Core, M, budget::Class};
use crate::store::model::{Action, Source, StopMode};
use std::collections::BTreeMap;
use tokio::sync::OwnedSemaphorePermit;

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitReq {
    pub request_id: Option<String>,
    pub project_id: Option<String>,
    pub manager_run_id: Option<String>,
    pub expected_config_revision: Option<String>,
    pub action: String,
    #[serde(default, deserialize_with = "runtime_args::decode_request_args")]
    pub runtime_args: Option<Vec<String>>,
    #[serde(default)]
    pub stop_mode: Option<StopMode>,
    /// service ids and/or group names (`@group`)
    pub targets: Vec<String>,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    pub confirmed_plan_id: Option<String>,
    pub origin_session_id: Option<String>,
    pub timeout_ms: Option<u64>,
}

pub(super) struct PublicInput {
    pub plan: Option<StoredPlan>,
    pub runtime_args: Option<Vec<String>>,
    pub permit: Option<OwnedSemaphorePermit>,
    pub fences: Option<Vec<u64>>,
}

struct Waiting<'a>(&'a M);
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.budget.leave(Class::Control);
    }
}

pub(super) fn target_epochs(c: &Core, targets: &[String]) -> Vec<u64> {
    targets.iter().map(|sid| c.rt.get(sid).map_or(0, |rt| rt.epoch)).collect()
}

impl PublicInput {
    async fn reserve(&mut self, m: &M, int: &Internal) -> Result<(), Admission> {
        if matches!(int.action, Action::Stop | Action::StopUntilRecovery) {
            return Ok(());
        }
        if let Some(permit) = m.commits.try_admit(false) {
            self.permit = Some(permit);
            return Ok(());
        }
        {
            let c = m.lock();
            // Duplicates, merges and conflicts are handled immediately by
            // admit_locked, without waiting for the owner to finish.
            if c.reloading
                || c.restricted.is_some()
                || c.exiting.is_some()
                || int
                    .targets
                    .iter()
                    .any(|sid| c.rt.get(sid).and_then(|r| r.claim.as_deref()).is_some_and(|id| c.claim_active(id)))
            {
                return Ok(());
            }
            self.fences = Some(target_epochs(&c, &int.targets));
        }
        if !m.budget.enter(Class::Control) {
            return Err(reject("capacity_exceeded", "too many submissions waiting for storage"));
        }
        let _waiting = Waiting(m);
        self.permit = m.commits.wait_for_shared().await;
        if self.permit.is_none() {
            return Err(reject("capacity_exceeded", "state writer busy; retry after pending commits complete"));
        }
        Ok(())
    }
}

/// Public admission for API requests.
pub async fn submit(m: &M, req: SubmitReq, source: Source) -> Admission {
    let (resolved, resolved_revision) = {
        let c = m.lock();
        (super::verbs::resolve(&c.cfg, &req.action), c.candidate.config_revision.clone())
    };
    let Some(mut action) = resolved else {
        return reject("invalid_request", format!("unknown action '{}'", req.action));
    };
    if let Some(mode) = req.stop_mode {
        if action != Action::Stop {
            return reject("invalid_request", "stop_mode requires action=stop");
        }
        if mode == StopMode::UntilRecovery {
            action = Action::StopUntilRecovery;
        }
    }
    if matches!(action, Action::Tool(_)) {
        return reject("invalid_request", "create tool tasks through the tools endpoint");
    }
    if let Some(p) = &req.project_id
        && p != &m.ident.project_id
    {
        return reject("conflict", format!("project mismatch: manager manages '{}'", m.ident.project_id));
    }
    if let Some(r) = &req.manager_run_id
        && r != &m.ident.manager_run_id
    {
        return reject("stale_run", format!("manager run changed (now {})", m.ident.manager_run_id));
    }
    let config_revision;
    let targets = {
        let c = m.lock();
        config_revision = c.candidate.config_revision.clone();
        if config_revision != resolved_revision {
            return reject("stale_plan", "configuration changed during name resolution");
        }
        if let Some(e) = &req.expected_config_revision
            && e != &c.candidate.config_revision
        {
            return reject("stale_plan", format!("config revision changed (now {})", c.candidate.config_revision));
        }
        if let Action::Task(t) = &action {
            match c.cfg.actions.get(t) {
                // A74: `runtime` takes the caller's targets; `config` keeps the static list.
                Some(a) => match a.targets_from {
                    crate::config::TargetsFrom::Config => a.targets.clone(),
                    crate::config::TargetsFrom::Runtime => {
                        // Nothing to resolve means the caller forgot the targets; say so
                        // instead of surfacing a bare "empty selection".
                        if req.targets.is_empty() {
                            return reject("invalid_request", format!("task '{t}' takes its targets at call time; pass at least one"));
                        }
                        match c.resolve_included_selection(&req.targets) {
                            Ok(t) if !t.is_empty() => t,
                            Ok(_) => {
                                return reject("invalid_request", format!("task '{t}' takes its targets at call time; pass at least one"));
                            }
                            Err(e) => return reject("invalid_request", e),
                        }
                    }
                },
                None => return reject("invalid_request", format!("unknown task '{t}'")),
            }
        } else if let Action::Sequence(name) = &action {
            // A sequence's stages must all act on the same target set, so the set is fixed
            // once, here, from the caller's selection. Sequences are always `runtime`.
            let Some(_seq) = c.cfg.sequences.get(name) else {
                return reject("invalid_request", format!("unknown sequence '{name}'"));
            };
            if req.targets.is_empty() {
                return reject(
                    "invalid_request",
                    format!("sequence '{name}' takes its targets at call time; pass at least one"),
                );
            }
            match c.resolve_included_selection(&req.targets) {
                Ok(t) if !t.is_empty() => t,
                Ok(_) => {
                    return reject(
                        "invalid_request",
                        format!("sequence '{name}' takes its targets at call time; pass at least one"),
                    );
                }
                Err(e) => return reject("invalid_request", e),
            }
        } else {
            match super::verbs::resolve_service_targets(&c, &action, &req.targets) {
                Ok(t) => t,
                Err(e) => return reject("invalid_request", e),
            }
        }
    };
    if let Some(rid) = &req.request_id {
        let genr = rid.split(':').next().and_then(|g| g.parse::<u64>().ok());
        let cur = m.lock().state.request_generation;
        match genr {
            Some(g) if g == cur => {}
            Some(g) if g < cur => {
                let c = m.lock();
                if !c.state.requests.contains_key(rid) {
                    // A generation at or below the published watermark is definitively
                    // reclaimed; anything newer must still have a record, so its absence means
                    // the id was never accepted.
                    let wm = c.state.request_generation_watermark;
                    return if g <= wm {
                        reject(
                            "request_expired",
                            format!("request generation {g} is closed (watermark {wm}); the result cannot be confirmed"),
                        )
                    } else {
                        reject("not_found", format!("request from generation {g} was never accepted"))
                    };
                }
            }
            _ => {
                return reject(
                    "invalid_request",
                    "request_id must be '<request_generation>:<random>' with a published generation",
                );
            }
        }
    }
    let int = Internal {
        action,
        source,
        targets,
        attempt: false,
        params: req.params,
        extra: serde_json::json!({"admission_config_revision": config_revision}),
    };
    // A retry must not re-inspect a daemon after an accepted operation changed the
    // instance, or require its plan to be replayed. Admission checks again under lock.
    let existing = {
        let c = m.lock();
        req.request_id.as_ref().and_then(|id| c.state.requests.get(id)).map(|record| {
            m.admissions.track(replay(
                &c,
                record,
                &request_digest(m, &int, &config_revision, req.timeout_ms, req.runtime_args.as_deref()),
            ))
        })
    };
    if let Some(response) = existing {
        return response.resolve().await;
    }
    {
        let c = m.lock();
        if let Some(args) = &req.runtime_args {
            if let Err(e) = runtime_args::snapshot(&c, &int.action, &int.targets, Some(args)) {
                return reject("invalid_request", e);
            }
            if c.reloading || c.exiting.is_some() || c.restricted.is_some() {
                return reject("conflict", "manager cannot currently admit a launch");
            }
        }
    }
    let plan = match &req.confirmed_plan_id {
        Some(id) => match m.plans.lock().unwrap().get(id).cloned() {
            Some(plan) => Some(plan),
            None => return reject("stale_plan", "unknown or expired plan; preview again"),
        },
        None => None,
    };
    if int.action == Action::Start
        && let Some(args) = &req.runtime_args
        && let Err(reason) = runtime_args::check_daemons(m, &int.targets, args).await
    {
        return reject("conflict", reason);
    }
    let mut input = PublicInput {
        plan,
        runtime_args: req.runtime_args,
        permit: None,
        fences: None,
    };
    if let Err(rejection) = input.reserve(m, &int).await {
        return rejection;
    }
    admit_inner(m, int, req.request_id, req.origin_session_id, req.timeout_ms, Some(input)).await
}
