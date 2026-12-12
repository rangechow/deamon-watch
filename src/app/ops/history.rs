//! Trim only records that are no longer required by active operations or recovery.
use crate::app::Core;
use crate::store::model::State;
use std::collections::BTreeSet;

/// Retention for the control snapshot and disk output must agree about
/// operations with outstanding ownership, tickets or recovery responsibilities.
pub(crate) fn protected_operations(state: &State) -> BTreeSet<String> {
    let mut keep = BTreeSet::new();
    keep.extend(state.operations.iter().filter(|o| !o.is_terminal()).map(|o| o.id.clone()));
    keep.extend(state.suppressions.iter().filter_map(|s| s.root_operation_id.clone()));
    for service in state.services.values() {
        if let Some(ticket) = &service.planned {
            keep.insert(ticket.exit_operation_id.clone());
        }
        if let Some(ticket) = &service.resume {
            keep.insert(ticket.stop_operation_id.clone());
        }
    }
    keep.extend(state.pending_cleanups.iter().map(|p| p.operation_id.clone()));
    keep.extend(state.safety_blocks.iter().filter_map(|b| b.executor.as_ref()?.operation_id.clone()));
    keep
}

pub(super) fn trim_history(c: &mut Core) {
    let max = c.cfg.limits.operation_history as usize;
    let terminal = c.state.operations.iter().filter(|o| o.is_terminal()).count();
    if terminal > max {
        let mut drop_n = terminal - max;
        let keep = protected_operations(&c.state);
        c.state.operations.retain(|o| {
            if drop_n > 0 && o.is_terminal() && !keep.contains(&o.id) {
                drop_n -= 1;
                false
            } else {
                true
            }
        });
    }
    // Request-generation rotation (§6.2): the new generation and its closed watermark are
    // published *first* (they are part of this very snapshot), and only then may records of
    // earlier generations be reclaimed. Pending requests are never dropped.
    let maxr = c.cfg.limits.request_retention as usize;
    if c.state.requests.len() > maxr {
        let old_generation = c.state.request_generation;
        c.state.request_generation = old_generation + 1;
        c.state.request_generation_watermark = old_generation;
        // Reclaim oldest first; anything still pending stays regardless of age.
        let mut v: Vec<_> = c.state.requests.iter().map(|(k, r)| (r.accepted_ms, k.clone())).collect();
        v.sort();
        let mut over = c.state.requests.len().saturating_sub(maxr);
        for (_, k) in v {
            if over == 0 {
                break;
            }
            let pending = c
                .state
                .requests
                .get(&k)
                .and_then(|r| c.state.op(&r.operation_id))
                .map(|o| !o.is_terminal())
                .unwrap_or(false);
            if !pending {
                c.state.requests.remove(&k);
                over -= 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::model::{BlockKind, ExecutorRecord, PlannedTicket, ResumeTicket, SafetyBlock, Suppression, SuppressionKind, TicketState};

    #[test]
    fn unresolved_recovery_references_keep_their_operation_history() {
        let mut state = State::new("deployment", "project", "store");
        let mut service = crate::app::register_service(&mut state, "a", crate::config::Mode::Foreground, 3);
        service.planned = Some(PlannedTicket {
            exit_operation_id: "op-1".into(),
            instance_generation: 1,
            state: TicketState::Available,
            attempt_id: None,
        });
        service.resume = Some(ResumeTicket {
            stop_operation_id: "op-2".into(),
            intent_revision: 1,
            instance_generation: 1,
        });
        state.safety_blocks.push(SafetyBlock {
            id: "block-1".into(),
            service_uid: service.uid.clone(),
            kind: BlockKind::ExecutionUnknown,
            reason: "unknown".into(),
            created_ms: 0,
            executor: Some(ExecutorRecord {
                pid: 1,
                pgid: None,
                os_identity: None,
                step_id: "step-1".into(),
                operation_id: Some("op-3".into()),
            }),
        });
        state.suppressions.push(Suppression {
            id: "sup-1".into(),
            kind: SuppressionKind::Cancel,
            root_operation_id: Some("op-4".into()),
            targets: BTreeSet::from([service.uid.clone()]),
            reason: "cancelled".into(),
            created_ms: 0,
        });
        state.services.insert("a".into(), service);
        assert_eq!(
            protected_operations(&state),
            BTreeSet::from(["op-1".into(), "op-2".into(), "op-3".into(), "op-4".into()])
        );
    }
}
