//! Capacity is reserved before cloning state. Two slots can carry ordinary work,
//! one is protected for stop/exit and one for ongoing work and cleanup. Permits
//! live through ACK accounting, even if the original caller goes away.
use super::{Core, Manager, RESTRICT_LOAD, RESTRICT_STORAGE, hooks};
use crate::store::{CommitAck, CommitError, CommitRequest, WRITER_CAPACITY};
use crate::util::now_ms;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::Instant;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

pub(super) const WRITER_BUSY: &str = "state writer busy; retry after pending commits complete";

pub(super) enum Writer {
    Store(mpsc::SyncSender<CommitRequest>),
    Embedded(mpsc::Sender<CommitRequest>),
}

impl Writer {
    fn send(&self, request: CommitRequest) {
        // There are at most WRITER_CAPACITY permit holders, including this sender.
        // Never wait on the filesystem while holding the core lock.
        match self {
            Self::Store(tx) => {
                if let Err(mpsc::TrySendError::Full(req)) = tx.try_send(request) {
                    let _ = req.reply.send(Err(CommitError::Rejected("state writer queue full".into())));
                }
            }
            Self::Embedded(tx) => {
                let _ = tx.send(request);
            }
        }
        // A disconnected sender drops request.reply and the ACK task reports it.
    }
}

pub(super) struct Commits {
    writer: Writer,
    next_revision: AtomicU64,
    // Read and written under Core. A retry must cover changes that arrived
    // while its snapshot was syncing before it can reopen dispatch.
    retry_dirty: AtomicBool,
    recheck_queued: AtomicBool,
    shared: Arc<Semaphore>,
    stop: Arc<Semaphore>,
    progress: Arc<Semaphore>,
    peak: AtomicU64,
    last_wait_us: AtomicU64,
    last_ack_us: AtomicU64,
}

impl Commits {
    pub(super) fn new(writer: Writer, revision: u64) -> Self {
        Self {
            writer,
            retry_dirty: AtomicBool::new(false),
            recheck_queued: AtomicBool::new(false),
            next_revision: AtomicU64::new(revision),
            shared: Arc::new(Semaphore::new(WRITER_CAPACITY - 2)),
            stop: Arc::new(Semaphore::new(1)),
            progress: Arc::new(Semaphore::new(1)),
            peak: AtomicU64::new(0),
            last_wait_us: AtomicU64::new(0),
            last_ack_us: AtomicU64::new(0),
        }
    }

    /// External submissions may wait briefly before touching Core. The caller
    /// records the target fences first. Stop and exit never queue behind this wait.
    pub(super) async fn wait_for_shared(&self) -> Option<OwnedSemaphorePermit> {
        tokio::time::timeout(std::time::Duration::from_millis(400), self.shared.clone().acquire_owned())
            .await
            .ok()?
            .ok()
    }

    pub(super) fn try_admit(&self, stopping: bool) -> Option<OwnedSemaphorePermit> {
        if stopping && let Ok(permit) = self.stop.clone().try_acquire_owned() {
            return Some(permit);
        }
        self.shared.clone().try_acquire_owned().ok()
    }

    pub(super) async fn wait_for_stop_capacity(&self) {
        tokio::select! {
            _ = self.stop.acquire() => (),
            _ = self.shared.acquire() => (),
        }
    }

    async fn progress(&self) -> OwnedSemaphorePermit {
        let start = Instant::now();
        let permit = tokio::select! {
            biased;
            result = self.progress.clone().acquire_owned() => result,
            result = self.shared.clone().acquire_owned() => result,
        }
        .expect("commit semaphores never close");
        self.last_wait_us.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        permit
    }
}

pub(super) type Receipt = oneshot::Receiver<Result<CommitAck, CommitError>>;

impl Manager {
    /// A foreground exit may be the only observation that schedules recovery.
    /// Coalesce such events while the writer is full. Re-evaluate from fresh
    /// state when a slot is free instead of replaying stale decisions.
    pub(super) fn reconsider_after_pressure(self: &Arc<Self>) {
        if self.commits.recheck_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let m = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _=m.shutdown.cancelled()=>return,
                _=m.commits.shared.acquire()=>(),
            }
            m.commits.recheck_queued.store(false, Ordering::Release);
            super::ops::spawn_reconsider(m);
        });
    }

    pub(crate) fn commit_stats(&self, c: &Core) -> serde_json::Value {
        serde_json::json!({
            "capacity": WRITER_CAPACITY,
            "in_flight": c.commits_in_flight,
            "peak": self.commits.peak.load(Ordering::Relaxed),
            "snapshot_bytes": c.snapshot_bytes,
            "estimated_in_flight_bytes": c.snapshot_bytes.saturating_mul(c.commits_in_flight),
            "last_progress_wait_us": self.commits.last_wait_us.load(Ordering::Relaxed),
            "last_ack_us": self.commits.last_ack_us.load(Ordering::Relaxed),
        })
    }
    /// Enqueue one complete-snapshot candidate.
    ///
    /// The writer serialises commits in FIFO order and the domain lock makes the enqueue order
    /// equal to the mutation order. ACK futures may resume out of order: the highest observed
    /// revision plus the number of pending waiters is therefore NOT the writer's next revision.
    pub(super) fn enqueue(self: &Arc<Self>, core: &mut Core, permit: OwnedSemaphorePermit, recovering: bool) -> Receipt {
        let started = Instant::now();
        core.mutation_seq += 1;
        let sequence = core.mutation_seq;
        let expected_revision = self.commits.next_revision.fetch_add(1, Ordering::Relaxed);
        core.commits_in_flight += 1;
        let (writer_reply, writer_ack) = oneshot::channel();
        let (reply, ack) = oneshot::channel();
        self.commits.peak.fetch_max(core.commits_in_flight, Ordering::Relaxed);
        self.commits.writer.send(CommitRequest {
            mutation_seq: sequence,
            expected_revision,
            state: core.state.clone(),
            reply: writer_reply,
        });
        // Accounting belongs to the manager, not to the lifetime of an API/worker waiter.
        // Dropping a waiting future must not leave a phantom in-flight commit forever.
        let manager = self.clone();
        tokio::spawn(async move {
            manager.hooks().point(hooks::COMMIT).await;
            manager.hooks().point(&format!("commit_ack:{sequence}")).await;
            let result = writer_ack.await.unwrap_or_else(|_| Err(CommitError::Unknown("state writer stopped".into())));
            manager.commits.last_ack_us.store(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            manager.commit_acknowledged(&result, recovering);
            drop(permit);
            let _ = reply.send(result);
        });
        ack
    }

    fn commit_acknowledged(&self, result: &Result<CommitAck, CommitError>, recovering: bool) {
        let first_failure = {
            let mut c = self.lock();
            c.commits_in_flight = c.commits_in_flight.saturating_sub(1);
            match result {
                Ok(ack) => {
                    if ack.revision >= c.state_revision {
                        c.state_revision = ack.revision;
                        if ack.payload_bytes > 0 {
                            c.snapshot_bytes = ack.payload_bytes;
                        }
                    }
                    if recovering {
                        // Reconciliation of a previously unknown commit may skip revisions.
                        self.commits.next_revision.store(ack.revision, Ordering::Relaxed);
                        if !self.commits.retry_dirty.load(Ordering::Relaxed) {
                            c.restricted = None;
                        }
                        self.touch(&mut c);
                    }
                    false
                }
                Err(error) => {
                    // Publish failure atomically with draining this ACK, so a retry cannot
                    // see zero pending ACKs and then be restricted again by this old error.
                    let first = c.restricted.is_none();
                    c.restricted = Some(format!("{RESTRICT_STORAGE}{error}"));
                    self.touch(&mut c);
                    first
                }
            }
        };
        match result {
            Ok(_) => self.last_commit_ms.store(now_ms(), Ordering::Relaxed),
            Err(error) => {
                self.event(
                    "storage",
                    &format!("state commit failed: {error}; new dispatch suspended until a full snapshot commits"),
                );
                if first_failure {
                    self.storage_retry_wake.notify_one();
                }
            }
        }
    }

    /// Apply a durable mutation and wait until it is committed. Side effects belonging to
    /// the mutation may only happen after this returns Ok.
    ///
    /// While storage is restricted the mutation is still applied in memory (facts such as
    /// "this instance stopped" must not be lost), but nothing is enqueued and Err is returned,
    /// so callers do not proceed to new side effects. The next successful full-snapshot
    /// commit (automatic retry or `dw manager storage-retry`) persists everything at once;
    /// no rollback is needed because each commit is a complete snapshot.
    pub async fn persist<R>(self: &Arc<Self>, f: impl FnOnce(&mut Core) -> R) -> Result<R, String> {
        self.persist_with_ack(f).await.map(|(result, _)| result)
    }

    /// A durable receipt must identify this exact snapshot, even if another
    /// commit has already advanced the manager's latest acknowledged revision.
    pub(super) async fn persist_with_ack<R>(self: &Arc<Self>, f: impl FnOnce(&mut Core) -> R) -> Result<(R, CommitAck), String> {
        let permit = self.commits.progress().await;
        let (r, rx) = {
            let mut c = self.lock();
            let r = f(&mut c);
            self.touch(&mut c);
            if let Some(reason) = &c.restricted {
                self.commits.retry_dirty.store(true, Ordering::Relaxed);
                return Err(format!("storage unavailable ({reason}); change kept in memory, pending commit"));
            }
            (r, self.enqueue(&mut c, permit, false))
        };
        match rx.await {
            Ok(Ok(ack)) => Ok((r, ack)),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("commit acknowledgement task stopped".into()),
        }
    }

    /// Commit the complete current in-memory snapshot again; clears a commit-time storage
    /// restriction on success. Load-time restrictions are never cleared here.
    pub async fn storage_retry(self: &Arc<Self>) -> Result<u64, String> {
        let rx = {
            let mut c = self.lock();
            if c.reloading {
                return Err("configuration reload is still settling; retry storage afterwards".into());
            }
            match &c.restricted {
                None => return Ok(c.state_revision),
                Some(r) if r.starts_with(RESTRICT_LOAD) => return Err(format!("state could not be loaded at startup ({r}); stop the manager and use 'dw state check/restore/reinit'")),
                Some(r) if r.contains("writer stopped") => return Err("the state writer thread has stopped; restart the manager (dw manager shutdown is blocked; use SIGKILL and start again — the next run reconciles)".into()),
                _ => {}
            }
            if c.commits_in_flight != 0 || !self.admissions.is_empty() {
                return Err("waiting for all previous commit acknowledgements before retrying storage".into());
            }
            let permit = self.commits.try_admit(true).ok_or("waiting for previous commit permits")?;
            self.commits.retry_dirty.store(false, Ordering::Relaxed);
            self.commits.next_revision.store(c.state_revision, Ordering::Relaxed);
            self.enqueue(&mut c, permit, true)
        };
        match rx.await {
            Ok(Ok(ack)) => {
                if self.lock().restricted.is_some() {
                    return Err("new state changes during storage recovery; retry the latest snapshot".into());
                }
                self.event(
                    "storage",
                    &format!("state committed at revision {}; restriction cleared, dispatch resumed", ack.revision),
                );
                Ok(ack.revision)
            }
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("commit acknowledgement task stopped".into()),
        }
    }
}
