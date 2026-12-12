//! Admission is a manager-owned transaction. Duplicate requests subscribe while
//! Core is locked, then release it before waiting for the original disposition.
use super::{Admission, Internal, admission::reject, execution::spawn_op};
use crate::app::{Core, M, budget::Class, commits::Receipt};
use crate::store::CommitError;
use crate::store::model::{Action, Outcome, Phase, ServiceRecord, State, Suppression, SuppressionKind, TicketState};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use tokio::sync::watch;

type Disposition = Option<Result<(), String>>;

#[derive(Default)]
pub(crate) struct PendingAdmissions(Mutex<BTreeMap<String, watch::Sender<Disposition>>>);

pub(crate) struct Response {
    answer: Admission,
    waiting: Option<watch::Receiver<Disposition>>,
}

impl Response {
    pub(crate) async fn resolve(self) -> Admission {
        if let Some(mut rx) = self.waiting {
            if rx.changed().await.is_err() {
                return reject("storage_unavailable", "admission worker stopped before confirmation");
            }
            if let Some(Err(reason)) = &*rx.borrow() {
                return reject("storage_unavailable", reason.clone());
            }
        }
        self.answer
    }
}

impl PendingAdmissions {
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    /// If an earlier snapshot failed, every already-queued successor based on
    /// it is stale. Unwind overlapping edits newest first regardless of ACK order.
    fn later_edits(&self, c: &Core, id: &str, targets: &[String]) -> Vec<watch::Receiver<Disposition>> {
        let pending = self.0.lock().unwrap();
        c.state
            .operations
            .iter()
            .rev()
            .take_while(|op| op.id != id)
            .filter(|op| op.targets.iter().any(|t| targets.contains(&t.service_id)))
            .filter_map(|op| pending.get(&op.id).map(watch::Sender::subscribe))
            .collect()
    }

    pub(crate) fn track(&self, answer: Admission) -> Response {
        let waiting = match &answer {
            Admission::Accepted { operation_id } | Admission::Existing { operation_id } | Admission::MergedInto { operation_id } => {
                self.0.lock().unwrap().get(operation_id).map(watch::Sender::subscribe)
            }
            Admission::Rejected { .. } => None,
        };
        Response { answer, waiting }
    }
}

/// Only the affected control records can need undo. In particular, do not copy
/// the entire operation history, frozen step arguments and request index again.
pub(super) struct Undo {
    services: BTreeMap<String, ServiceRecord>,
    suppressions: Vec<Suppression>,
}

impl Undo {
    pub(super) fn capture(state: &State, targets: &[String]) -> Self {
        let services: BTreeMap<_, _> = targets
            .iter()
            .filter_map(|sid| state.services.get(sid).map(|s| (sid.clone(), s.clone())))
            .collect();
        let uids: BTreeSet<_> = services.values().map(|s| &s.uid).collect();
        let suppressions = state
            .suppressions
            .iter()
            .filter(|s| matches!(s.kind, SuppressionKind::Cancel | SuppressionKind::GroupFailure | SuppressionKind::ManagerExit))
            .filter_map(|s| {
                let affected: BTreeSet<_> = s.targets.iter().filter(|uid| uids.contains(uid)).cloned().collect();
                (!affected.is_empty()).then(|| Suppression {
                    targets: affected,
                    ..s.clone()
                })
            })
            .collect();
        Self { services, suppressions }
    }

    fn restore(self, c: &mut Core, id: &str, targets: &[String]) {
        let Some(i) = c.state.operations.iter().position(|o| o.id == id) else {
            return;
        };
        let op = c.state.operations.remove(i);
        if c.exiting.as_deref() == Some(id) {
            c.exiting = None;
        }
        c.state
            .suppressions
            .retain(|s| s.kind != SuppressionKind::TaskPause || s.root_operation_id.as_deref() != Some(id));
        if let Some(rid) = op.request_id {
            c.state.requests.remove(&rid);
        }
        for sid in targets {
            if c.rt(sid).claim.as_deref() == Some(id) {
                c.rt(sid).claim = None;
            }
            let Some(old) = self.services.get(sid) else {
                c.state.services.remove(sid);
                continue;
            };
            if let Some(r) = c.state.services.get_mut(sid) {
                r.desired = old.desired;
                r.intent_revision = old.intent_revision;
                r.runtime_args.clone_from(&old.runtime_args);
                r.resume.clone_from(&old.resume);
                if let Some(attempt) = &op.attempt_id {
                    r.budget.reserved.retain(|x| x != attempt);
                    if r.planned.as_ref().and_then(|p| p.attempt_id.as_ref()) == Some(attempt) {
                        r.planned.clone_from(&old.planned);
                    }
                }
            }
        }
        for entry in self.suppressions {
            match c.state.suppressions.iter_mut().find(|s| s.id == entry.id) {
                Some(found) => found.targets.extend(entry.targets),
                None => c.state.suppressions.push(entry),
            }
        }
    }
}

/// An uncertain rename is not a rejected request. Keep the request identity and
/// intent (especially a manual stop), with a non-replayable Unknown result. No
/// command was released. The writer must verify the candidate before storage can
/// resume and persist these facts.
fn close_unconfirmed(c: &mut Core, id: &str, reason: &str) {
    let Some(op) = c.state.op_mut(id) else { return };
    op.phase = Phase::Terminal;
    op.outcome = Some(Outcome::Unknown);
    op.ended_ms = Some(crate::util::now_ms());
    op.error = Some(format!("admission not confirmed, no command dispatched: {reason}"));
    for item in &mut op.items {
        item.phase = Some(Phase::Terminal);
        item.outcome = Some(Outcome::Unknown);
    }
    let mut stopped = op.clone();
    if matches!(stopped.action, Action::Start | Action::Restart) {
        stopped.cancel_requested = true;
        super::control::record_cancellation(c, &stopped, true);
    }
    if c.exiting.as_deref() == Some(id) {
        c.exiting = None;
    }
    for target in &stopped.targets {
        if c.rt(&target.service_id).claim.as_deref() == Some(id) {
            c.rt(&target.service_id).claim = None;
        }
        if let Some(attempt) = &stopped.attempt_id
            && let Some(record) = c.state.services.get_mut(&target.service_id)
        {
            record.budget.reserved.retain(|x| x != attempt);
            if let Some(ticket) = &mut record.planned
                && ticket.attempt_id.as_ref() == Some(attempt)
            {
                ticket.attempt_id = None;
                ticket.state = TicketState::Available;
            }
        }
    }
    super::control::release_finished_task_pauses(&mut c.state);
}

/// Called under Core, with the exact snapshot already enqueued. No cancellation
/// point exists between registering the claim and transferring its ownership.
pub(super) fn dispatch_after_commit(m: &M, id: String, int: Internal, undo: Undo, receipt: Receipt) -> Admission {
    let (tx, _) = watch::channel(None);
    m.admissions.0.lock().unwrap().insert(id.clone(), tx);
    let manager = m.clone();
    let operation_id = id.clone();
    tokio::spawn(async move {
        let ack = receipt
            .await
            .unwrap_or_else(|_| Err(CommitError::Unknown("commit acknowledgement task stopped".into())));
        let result = ack.as_ref().map(|_| ()).map_err(ToString::to_string);
        if result.is_err() {
            let later = manager.admissions.later_edits(&manager.lock(), &id, &int.targets);
            for mut waiter in later {
                let _ = waiter.changed().await;
            }
        }
        {
            let mut c = manager.lock();
            if result.is_err() {
                // Keep stop/cancel fences: an unsuccessful write must not authorize
                // a launch that a preempting stop has already revoked.
                if let Err(CommitError::Unknown(reason)) = &ack {
                    close_unconfirmed(&mut c, &id, reason);
                } else {
                    undo.restore(&mut c, &id, &int.targets);
                }
                manager.budget.release(Class::Completion, &id);
            }
            let tx = manager.admissions.0.lock().unwrap().remove(&id).expect("pending admission");
            manager.touch(&mut c);
            tx.send_replace(Some(result.clone()));
        }
        if result.is_ok() {
            manager.event(
                "operation",
                &format!("accepted {} {} {:?} targets={:?}", id, int.action.name(), int.source, int.targets),
            );
            spawn_op(manager, id);
        }
    });
    Admission::Accepted { operation_id }
}
