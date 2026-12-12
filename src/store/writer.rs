use super::model::State;
use super::snapshot::{CommitAck, CommitError, Store};

pub(crate) const WRITER_CAPACITY: usize = 4;

pub struct CommitRequest {
    /// Monotonic in-process mutation counter of the candidate (diagnostics/ordering).
    pub mutation_seq: u64,
    /// Revision the candidate was built from; the writer refuses a stale candidate.
    pub expected_revision: u64,
    pub state: State,
    pub reply: tokio::sync::oneshot::Sender<Result<CommitAck, CommitError>>,
}

/// Normal candidates must follow the last ACK. On an unknown result the manager
/// drains the pre-queued requests, then retries a fresh *complete* snapshot based
/// on that same ACK. Only a verified pending write may advance the disk revision
/// past that base, even if writing the fresh snapshot itself fails repeatedly.
fn write_snapshot(store: &mut Store, acknowledged: u64, req: &CommitRequest) -> Result<CommitAck, CommitError> {
    if req.expected_revision != acknowledged {
        return Err(CommitError::Rejected(format!(
            "stale candidate: built from revision {}, last acknowledged is {acknowledged}",
            req.expected_revision
        )));
    }
    if store.unknown().is_some() {
        store.resolve_pending().map_err(CommitError::Unknown)?;
    }
    match store.commit(&req.state, store.revision()) {
        Err(CommitError::Unknown(reason)) => store
            .resolve_pending()
            .map_err(|e| CommitError::Unknown(format!("{reason}; verification failed: {e}"))),
        result => result,
    }
}

/// Spawn the single writer thread owning `store`. Returns the request sender.
pub fn spawn_writer(mut store: Store) -> (std::sync::mpsc::SyncSender<CommitRequest>, std::thread::JoinHandle<()>) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<CommitRequest>(WRITER_CAPACITY);
    let h = std::thread::Builder::new()
        .name("dw-store-writer".into())
        .spawn(move || {
            let mut acknowledged = store.revision();
            while let Ok(req) = rx.recv() {
                let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write_snapshot(&mut store, acknowledged, &req))) else {
                    // A panic may be on either side of the rename. Do not let a
                    // later request overwrite evidence without a fresh load.
                    let _ = req.reply.send(Err(CommitError::Unknown("state writer stopped during commit".into())));
                    break;
                };
                if let Ok(ack) = &result {
                    acknowledged = ack.revision;
                }
                let _ = req.reply.send(result);
            }
        })
        .expect("spawn writer");
    (tx, h)
}
