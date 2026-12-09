use super::{AttachHandle, TerminalTask};
use crate::terminal::screen::{Cell, ScreenDelta, ScreenSnapshot, build_snapshot_with_scrollback, screen_row_hashes};
use std::sync::Arc;

impl TerminalTask {
    pub fn retain_output(&self) -> bool {
        self.retain_output
    }

    /// Create a view binding; see [`AttachHandle`] for the
    /// `retain_output=false` projection.
    pub fn attach(&self) -> AttachHandle {
        let st = self.shared.parser.lock().unwrap();
        let hidden = if self.retain_output {
            None
        } else {
            Some(Arc::new(screen_row_hashes(st.parser.screen())))
        };
        AttachHandle {
            attach_id: uuid::Uuid::new_v4().to_string(),
            attach_output_seq: st.revision,
            hidden,
        }
    }

    pub fn snapshot(&self, attach: &AttachHandle) -> ScreenSnapshot {
        self.snapshot_with_scrollback(attach, 500)
    }

    /// Snapshot including at most `rows` scrollback lines. A `retain_output=false` handle never
    /// exposes scrollback written before the attach.
    pub fn snapshot_with_scrollback(&self, attach: &AttachHandle, rows: usize) -> ScreenSnapshot {
        let st = self.shared.parser.lock().unwrap();
        let rows = if attach.hidden.is_some() { 0 } else { rows };
        let mut snap = build_snapshot_with_scrollback(&self.shared.task_id, st.revision, st.parser.screen(), None, st.invalid, rows);
        if attach.hidden.is_some() {
            // `retain_output=false`: hide exactly the cells written before this attach, so a
            // partly overwritten row shows only its new text (TECHNICAL-DESIGN §12.3).
            for (r, line) in snap.lines.iter_mut().enumerate() {
                for (c, cell) in line.iter_mut().enumerate() {
                    if !st.provenance.visible(r as u16, c as u16, attach.attach_output_seq) {
                        *cell = Cell::blank();
                    }
                }
            }
            snap.retained = false;
            snap.scrollback.clear();
            snap.scrollback_total = 0;
        }
        snap
    }

    /// Changed rows since `base` (a snapshot taken through the same handle).
    pub fn diff(&self, attach: &AttachHandle, base: &ScreenSnapshot) -> Option<ScreenDelta> {
        self.snapshot(attach).delta_from(base)
    }

    /// Advance the sender's baseline to exactly the snapshot represented by its delta.
    pub fn advance(&self, attach: &AttachHandle, base: &mut ScreenSnapshot) -> Option<ScreenDelta> {
        let next = self.snapshot(attach);
        let delta = next.delta_from(base);
        if delta.is_some() {
            *base = next;
        }
        delta
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LeaseState, Shared};
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

    #[test]
    fn invisible_output_does_not_advance_the_clients_baseline() {
        let shared = Shared::for_test("no-change", 2, 10, 0);
        let task = task(shared.clone());
        let attach = task.attach();
        let mut baseline = task.snapshot(&attach);
        let client_revision = baseline.revision;
        // A split escape sequence, a redundant visibility mode, and SGR have no delta.
        for bytes in [&b"\x1b["[..], &b"?25h"[..], &b"\x1b[31m"[..]] {
            shared.feed(bytes);
            assert!(task.advance(&attach, &mut baseline).is_none());
            assert_eq!(baseline.revision, client_revision);
        }
        shared.feed(b"B");
        let delta = task.advance(&attach, &mut baseline).unwrap();
        assert_eq!(delta.base_revision, client_revision);
        assert_eq!(delta.revision, baseline.revision);
        assert_eq!(baseline.text_lines()[0], "B");
    }

    fn task(shared: Arc<Shared>) -> TerminalTask {
        TerminalTask {
            shared,
            pid: None,
            retain_output: true,
            master: Mutex::new(None),
            lease: Mutex::new(LeaseState {
                holder: None,
                generation: 0,
                last_seq: 0,
            }),
            terminating: AtomicBool::new(false),
            last_input_ms: AtomicI64::new(0),
            escaped: Mutex::new(Default::default()),
        }
    }

    #[test]
    fn streamed_delta_baseline_matches_exactly_what_client_received_during_output() {
        let shared = Shared::for_test("projection", 12, 60, 20);
        let task = TerminalTask {
            shared: shared.clone(),
            pid: None,
            retain_output: true,
            master: Mutex::new(None),
            lease: Mutex::new(LeaseState {
                holder: None,
                generation: 0,
                last_seq: 0,
            }),
            terminating: AtomicBool::new(false),
            last_input_ms: AtomicI64::new(0),
            escaped: Mutex::new(Default::default()),
        };
        let attach = task.attach();
        let mut server = task.snapshot(&attach);
        let mut client = server.clone();
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        let producer = std::thread::spawn(move || {
            for i in 0..1500 {
                shared.feed(format!("line {i}\r\n").as_bytes());
                std::thread::yield_now();
            }
            finished.store(true, Ordering::SeqCst);
        });
        loop {
            if let Some(delta) = task.advance(&attach, &mut server) {
                assert_eq!(delta.base_revision, client.revision);
                assert_eq!(delta.revision, server.revision);
                for (row, cells) in delta.changed {
                    client.lines[row as usize] = cells;
                }
                client.revision = delta.revision;
                client.cursor = delta.cursor;
                assert_eq!(client.lines, server.lines);
                assert_eq!(client.cursor, server.cursor);
            }
            if done.load(Ordering::SeqCst) && server.revision == task.snapshot(&attach).revision {
                break;
            }
        }
        producer.join().unwrap();
    }
}
