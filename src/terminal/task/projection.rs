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
}
