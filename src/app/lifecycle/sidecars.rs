//! Automatic inclusion and initial lifecycle starts for explicitly marked companions.
use crate::{
    app::{
        Core, Live, M,
        ops::{self, Admission, Internal},
        register_service,
    },
    config::{Management, ProjectConfig},
    store::model::*,
};
use std::collections::{BTreeMap, BTreeSet};

/// Capture only the sidecars affected by a reload; unchanged services retain their policy.
pub(super) fn reload_targets(c: &Core, next: &ProjectConfig) -> Vec<String> {
    next.ordered_services()
        .filter(|s| {
            s.sidecar
                && (!c.state.services.get(&s.id).is_some_and(|r| r.included)
                    || !c.cfg.services.get(&s.id).is_some_and(|old| old.sidecar)
                    || c.cfg.services.get(&s.id).is_some_and(|old| !old.enabled && s.enabled))
        })
        .map(|s| s.id.clone())
        .collect()
}
/// Register companions in the same durable snapshot as their configuration.
pub(super) fn include(c: &mut Core, next: &ProjectConfig) {
    for service in next.ordered_services().filter(|s| s.sidecar) {
        if !c.state.services.get(&service.id).is_some_and(|r| r.included) {
            let record = register_service(&mut c.state, &service.id, service.mode, service.recovery.max_attempts);
            c.state.services.insert(service.id.clone(), record);
        }
    }
}
pub(crate) fn initial_allowed(c: &Core, sid: &str, revision: u64) -> bool {
    let Some(service) = c
        .cfg
        .services
        .get(sid)
        .filter(|s| s.sidecar && s.enabled && s.management == Management::Managed)
    else {
        return false;
    };
    let Some(record) = c
        .state
        .services
        .get(sid)
        .filter(|r| r.included && r.mode == service.mode && r.desired == Desired::Running && r.intent_revision == revision)
    else {
        return false;
    };
    record.budget.reserved.is_empty()
        && !c.state.suppressions.iter().any(|s| s.targets.contains(&record.uid))
        && !c.state.safety_blocks.iter().any(|b| b.service_uid == record.uid)
        && !c.state.pending_cleanups.iter().any(|p| p.service_uid == record.uid)
        && !c
            .rt
            .get(sid)
            .is_some_and(|rt| rt.obs.liveness == Live::Alive || rt.claim.as_ref().is_some_and(|id| c.claim_active(id)))
}
pub(super) fn intents(c: &Core, selected: Option<&[String]>) -> BTreeMap<String, u64> {
    let selected = selected.map(|ids| ids.iter().collect::<BTreeSet<_>>());
    c.cfg
        .ordered_services()
        .filter(|s| s.sidecar && selected.as_ref().is_none_or(|ids| ids.contains(&s.id)))
        .filter_map(|s| {
            let revision = c.state.services.get(&s.id)?.intent_revision;
            initial_allowed(c, &s.id, revision).then(|| (s.id.clone(), revision))
        })
        .collect()
}
/// Reserve startup claims before dropping the reload fence or restarting observation.
pub(super) async fn activate(m: &M, selected: &[String]) -> Option<Admission> {
    let (intents, revision) = {
        let c = m.lock();
        (intents(&c, Some(selected)), c.candidate.config_revision.clone())
    };
    if intents.is_empty() {
        return None;
    }
    let targets = m
        .cfg()
        .ordered_services()
        .filter(|s| intents.contains_key(&s.id))
        .map(|s| s.id.clone())
        .collect();
    Some(ops::admit(m, Internal {action:Action::Start, source:Source::Initial, targets, attempt:false, params:Default::default(),
        extra:serde_json::json!({"reason":"sidecar configuration load","sidecar_reload":true,"sidecar_intent_revisions":intents,"admission_config_revision":revision})}, None,None,None).await)
}
