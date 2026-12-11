//! A successful temporary stop authorizes one explicit start, independently of the
//! failure budget. Admission consumes the ticket durably, including failed launches.
use super::Internal;
use crate::{app::Core, store::model::*};

pub(super) fn grant(c: &mut Core, op: &Operation) {
    if op.cancel_requested {
        return;
    }
    for item in &op.items {
        if item.outcome != Some(Outcome::Success) || item.observed.as_deref() != Some("absent") || item.cleanup.as_deref() == Some("incomplete") {
            continue;
        }
        if let Some(service) = c
            .state
            .services
            .get_mut(&item.service_id)
            .filter(|r| r.uid == item.uid && r.included && r.desired == Desired::Running)
        {
            service.resume = Some(ResumeTicket {
                stop_operation_id: op.id.clone(),
                intent_revision: service.intent_revision,
                instance_generation: service.instance_generation,
            });
        }
    }
}

pub(super) fn validate(c: &Core, request: &Internal) -> Result<(), String> {
    if request.action != Action::Start || request.attempt || request.targets.len() != 1 {
        return Err("invalid temporary-stop continuation".into());
    }
    let sid = &request.targets[0];
    let service = c.state.services.get(sid).ok_or("service no longer registered")?;
    let ticket = service.resume.as_ref().ok_or("temporary-start ticket already consumed")?;
    if request.extra["resume_stop_operation_id"].as_str() != Some(&ticket.stop_operation_id)
        || ticket.intent_revision != service.intent_revision
        || ticket.instance_generation != service.instance_generation
        || service.desired != Desired::Running
        || !service.included
    {
        return Err("temporary-start ticket superseded".into());
    }
    let config = &c.cfg.services[sid];
    if c.reloading
        || c.bootstrapping
        || c.exiting.is_some()
        || !config.enabled
        || !config.recovery.enabled
        || !service.budget.reserved.is_empty()
        || c.state.suppressions.iter().any(|s| s.targets.contains(&service.uid))
        || c.state.safety_blocks.iter().any(|b| b.service_uid == service.uid)
    {
        return Err("temporary start is currently blocked".into());
    }
    Ok(())
}
