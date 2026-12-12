//! Publish an apply result only once both the successor snapshot and the
//! corresponding receipt are durable. Never replay business commands here.

use crate::app::M;
use crate::app::lifecycle::Handoff;
use crate::store::Store;
use crate::store::model::{Action, LaunchMode, Operation, Outcome, Phase};
use crate::util::{now_ms, now_rfc3339, sha256_hex};
use serde_json::{Value, json};

const PUBLISHING: &str = "publishing_handoff";

fn receipt_fields(m: &M, op: &Operation) -> Value {
    json!({
        "kind": "config_apply_handoff",
        "format": 1,
        "deployment_id": m.ident.deployment_id,
        "project_id": m.ident.project_id,
        "store_id": m.ident.store_id,
        "operation_id": op.id,
        "old_run_id": op.run_id,
        "new_run_id": op.extra["new_run_id"],
        "handoff_kind": op.extra["handoff_kind"],
        "launch_mode": op.extra["launch_mode"],
        "nonce_sha256": sha256_hex(op.extra["nonce"].as_str().unwrap_or_default().as_bytes()),
        "candidate_digest": op.extra["apply"]["candidate_digest"],
        "applied": true,
    })
}

/// result_pending is local to one run. A retained publication stage on disk
/// requires matching proof even if an unrelated later snapshot also included it.
pub(super) fn interrupted_publications(m: &M) -> Vec<(String, Result<(), String>)> {
    let (pending, revision) = {
        let c = m.lock();
        let pending: Vec<_> = c
            .state
            .operations
            .iter()
            .filter(|op| op.action == Action::Apply && op.extra["stage"] == PUBLISHING)
            .map(|op| (op.id.clone(), receipt_fields(m, op)))
            .collect();
        (pending, c.state_revision)
    };
    pending
        .into_iter()
        .map(|(id, expected)| {
            let receipt = Store::read_receipt(&m.ident.deployment_root, &format!("apply-{id}"));
            let confirmed = receipt.is_some_and(|r| {
                expected.as_object().unwrap().iter().all(|(key, value)| r[key] == *value)
                    && r["commit_id"].as_str().is_some_and(|id| !id.is_empty())
                    && r["state_revision"].as_u64().is_some_and(|rev| (1..=revision).contains(&rev))
            });
            (
                id,
                confirmed
                    .then_some(())
                    .ok_or_else(|| "handoff receipt missing or mismatched after restart".into()),
            )
        })
        .collect()
}

pub(super) fn settle(op: &mut Operation, result: Result<(), String>) {
    match result {
        Ok(()) => {
            op.extra["stage"] = json!("applied");
            op.extra["applied_candidate"] = op.extra["apply"]["candidate_digest"].clone();
        }
        Err(error) => {
            op.extra["stage"] = json!("handoff_incomplete");
            op.outcome = Some(Outcome::Unknown);
            op.error = Some(error);
        }
    }
}

pub(in crate::app::lifecycle) async fn complete_handoff(m: &M, h: &Handoff) {
    let id = &h.apply_op;
    let run = &m.ident.manager_run_id;
    let handoff_kind = match m.ident.launch_mode {
        LaunchMode::Foreground => "exec_replacement",
        LaunchMode::Detached => "process_exit",
    };
    let committed = m
        .persist_with_ack(|c| {
            let op = c.state.op_mut(id).filter(|op| op.action == Action::Apply && !op.is_terminal())?;
            op.result_pending = true;
            op.phase = Phase::Terminal;
            op.ended_ms = Some(now_ms());
            if h.nonce.is_empty()
                || op.extra["nonce"] != h.nonce
                || op.extra["stage"] != "awaiting_handoff"
                || op.extra["apply"]["candidate_digest"] != c.candidate.candidate_digest
                || op.extra["apply"]["old_run_id"] != op.run_id
                || op.run_id == *run
                || op.extra["handoff_kind"] != handoff_kind
                || op.extra["launch_mode"] != json!(m.ident.launch_mode)
            {
                op.outcome = Some(Outcome::Failed);
                op.error = Some("handoff identity or candidate mismatch".into());
                op.extra["stage"] = json!("handoff_failed");
                return None;
            }
            op.outcome = Some(Outcome::Success);
            op.extra["stage"] = json!(PUBLISHING);
            op.extra["new_run_id"] = json!(run);
            Some(receipt_fields(m, op))
        })
        .await;

    let publishing = matches!(committed, Ok((Some(_), _)));
    let result = match committed {
        Ok((Some(mut receipt), ack)) => {
            m.hooks().point("apply_result_before_receipt").await;
            receipt["state_revision"] = json!(ack.revision);
            receipt["commit_id"] = json!(ack.commit_id);
            receipt["at"] = json!(now_rfc3339());
            let root = m.ident.deployment_root.clone();
            let name = format!("apply-{id}");
            tokio::task::spawn_blocking(move || Store::publish_receipt(&root, &name, &receipt))
                .await
                .map_err(|e| format!("handoff receipt worker failed: {e}"))
                .and_then(|r| r.map(|_| ()).map_err(|e| format!("handoff receipt publication failed: {e}")))
        }
        Ok((None, _)) => Err("handoff operation missing, already completed or mismatched".into()),
        Err(e) => Err(format!("handoff state could not be durably saved: {e}")),
    };

    if let Err(error) = &result {
        m.event("apply", &format!("config apply {id} not confirmed in new run {run}: {error}"));
        // Persist an explicit failure when the receipt could not be published.
        // The durable stage also protects against a crash or a second write failure.
        if publishing
            && let Err(e) = m
                .persist(|c| {
                    if let Some(op) = c
                        .state
                        .op_mut(id)
                        .filter(|op| op.result_pending && op.action == Action::Apply && op.outcome == Some(Outcome::Success))
                    {
                        settle(op, Err(error.clone()));
                    }
                })
                .await
        {
            m.event("apply", &format!("config apply {id} failure pending storage recovery: {e}"));
        }
    }
    {
        let mut c = m.lock();
        if let Some(op) = c.state.op_mut(id).filter(|op| op.action == Action::Apply && op.result_pending) {
            // A failed snapshot has already restricted storage. Keep its
            // unconfirmed result in memory for the full-state retry.
            if op.outcome == Some(Outcome::Success) {
                settle(op, result.clone());
            }
            op.result_pending = false;
        }
        m.touch(&mut c);
    }
    if result.is_ok() {
        m.event("apply", &format!("config apply {id} completed in new run {run}: applied=true"));
    }
}

#[cfg(test)]
mod tests;
