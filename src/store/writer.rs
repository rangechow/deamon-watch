use super::model::State;
use super::snapshot::{CommitAck, CommitError, Store};

// Dedicated writer thread

pub struct CommitRequest {
    /// Monotonic in-process mutation counter of the candidate (diagnostics/ordering).
    pub mutation_seq: u64,
    /// Revision the candidate was built from; the writer refuses a stale candidate.
    pub expected_revision: u64,
    pub state: State,
    pub reply: tokio::sync::oneshot::Sender<Result<CommitAck, CommitError>>,
}

/// Spawn the single writer thread owning `store`. Returns the request sender.
pub fn spawn_writer(mut store: Store) -> (std::sync::mpsc::SyncSender<CommitRequest>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<CommitRequest>(4);
    let h = std::thread::Builder::new()
        .name("dw-store-writer".into())
        .spawn(move || {
            while let Ok(req) = rx.recv() {
                let _ = req.mutation_seq;
                // an earlier unknown commit must be resolved before anything new is written
                if store.unknown().is_some() {
                    let _ = store.resolve_unknown();
                }
                let mut r = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.commit(&req.state, req.expected_revision))) {
                    Ok(r) => r,
                    Err(_) => Err(CommitError::Rejected("internal error while committing (writer recovered)".into())),
                };
                if let Err(CommitError::Unknown(_)) = &r
                    && let Ok(rev) = store.resolve_unknown()
                {
                    // verify the on-disk revision is ours
                    if rev == req.expected_revision + 1 {
                        r = Ok(CommitAck {
                            revision: rev,
                            commit_id: String::new(),
                            payload_bytes: serde_json::to_vec(&req.state).map(|b| b.len() as u64).unwrap_or(0),
                        });
                    }
                }
                let _ = req.reply.send(r);
            }
        })
        .expect("spawn writer");
    (tx, h)
}
