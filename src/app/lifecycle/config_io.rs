//! Bound concurrent parsing, file reads and fsyncs independently of Tokio workers.
use crate::app::M;
use crate::config::FrozenCandidate;
use crate::store::Store;

type Error = (String, String);

pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let slot = SLOTS.acquire().await.expect("configuration workers never close");
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work()
    })
    .await
    .map_err(|e| ("internal_error".into(), format!("configuration worker failed: {e}")))?
}

pub(super) async fn publish(m: &M, candidate: FrozenCandidate) -> Result<FrozenCandidate, Error> {
    let dir = m.ident.state_dir.clone();
    blocking(move || {
        let bytes = serde_json::to_vec(&candidate).map_err(|e| ("internal_error".into(), e.to_string()))?;
        Store::publish_config(&dir, &candidate.candidate_digest, &bytes).map_err(|e| ("storage_unavailable".into(), format!("publish candidate: {e}")))?;
        Ok(candidate)
    })
    .await
}
