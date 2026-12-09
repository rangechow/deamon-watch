use super::{INPUT_QUEUE_BYTES, InputError, InputLease, LeaseError, LeaseState, TaskStatus, TerminalTask, WItem, now_ms, nz};
use portable_pty::PtySize;
use std::sync::atomic::Ordering;

impl TerminalTask {
    fn interactive(&self) -> bool {
        !self.terminating.load(Ordering::SeqCst) && matches!(*self.shared.status.lock().unwrap(), TaskStatus::Running)
    }

    /// Acquire the single input lease. Re-acquiring by the current holder
    /// (same session and connection) returns the existing lease.
    pub fn acquire_lease(&self, session_id: &str, conn_id: &str) -> Result<InputLease, LeaseError> {
        if !self.interactive() {
            return Err(LeaseError::NotInteractive);
        }
        let mut l = self.lease.lock().unwrap();
        if let Some(h) = &l.holder {
            if h.session_id == session_id && h.conn_id == conn_id {
                return Ok(h.clone());
            }
            return Err(LeaseError::Busy {
                owner_session: h.session_id.clone(),
            });
        }
        l.generation += 1;
        l.last_seq = 0;
        let lease = InputLease {
            task_id: self.shared.task_id.clone(),
            session_id: session_id.to_string(),
            conn_id: conn_id.to_string(),
            generation: l.generation,
        };
        l.holder = Some(lease.clone());
        self.shared.lease_gen.store(l.generation, Ordering::SeqCst);
        Ok(lease)
    }

    /// Current holder, if any.
    pub fn lease_holder(&self) -> Option<InputLease> {
        self.lease.lock().unwrap().holder.clone()
    }

    /// Release `lease` if it is still current; queued unwritten input of
    /// that lease is discarded.
    pub fn release_lease(&self, lease: &InputLease) {
        let mut l = self.lease.lock().unwrap();
        if l.holder.as_ref() == Some(lease) {
            l.holder = None;
            l.generation += 1;
            self.shared.lease_gen.store(l.generation, Ordering::SeqCst);
        }
    }

    /// Revoke any lease (generation bump discards queued input).
    pub fn revoke_all_leases(&self) {
        let mut l = self.lease.lock().unwrap();
        l.holder = None;
        l.generation += 1;
        self.shared.lease_gen.store(l.generation, Ordering::SeqCst);
    }

    fn check_lease(&self, l: &LeaseState, lease: &InputLease) -> Result<(), InputError> {
        if !self.interactive() {
            return Err(InputError::NotInteractive);
        }
        if l.holder.as_ref() != Some(lease) {
            return Err(InputError::StaleLease);
        }
        Ok(())
    }

    /// Queue human input. `seq` must strictly increase per lease.
    pub fn write_input(&self, lease: &InputLease, seq: u64, bytes: &[u8]) -> Result<(), InputError> {
        let mut l = self.lease.lock().unwrap();
        self.check_lease(&l, lease)?;
        if seq <= l.last_seq {
            return Err(InputError::OutOfOrder);
        }
        {
            let mut q = self.shared.queue.lock().unwrap();
            if q.closed {
                return Err(InputError::NotInteractive);
            }
            if q.input_bytes + bytes.len() > INPUT_QUEUE_BYTES {
                return Err(InputError::QueueFull);
            }
            q.input_bytes += bytes.len();
            q.items.push_back(WItem::Input {
                generation: lease.generation,
                data: bytes.to_vec(),
            });
        }
        self.shared.queue_cv.notify_one();
        l.last_seq = seq;
        self.last_input_ms.store(now_ms(), Ordering::SeqCst);
        Ok(())
    }

    /// Resize PTY and parser (lease holder only).
    pub fn resize(&self, lease: &InputLease, cols: u16, rows: u16) -> Result<(), InputError> {
        let l = self.lease.lock().unwrap();
        self.check_lease(&l, lease)?;
        let (cols, rows) = (cols.max(1), rows.max(1));
        {
            let m = self.master.lock().unwrap();
            let _ = m.as_ref().map(|m| {
                m.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
            });
        }
        {
            let mut state = self.shared.parser.lock().unwrap();
            state.parser.set_size(nz(rows), nz(cols));
            state.provenance.resize(rows, cols);
        }
        self.shared.bump_revision();
        self.last_input_ms.store(now_ms(), Ordering::SeqCst);
        Ok(())
    }

    /// Unix ms of the last accepted human input (or creation time).
    pub fn last_input_ms(&self) -> i64 {
        self.last_input_ms.load(Ordering::SeqCst)
    }
}
