//! A metadata screen using the same terminal emulator as the visible screen.
//!
//! Replay terminal operations, replacing application SGR with revision colours. vt100 then
//! carries each cell's stamp through scrolling, insertion, deletion, resize and screen swaps.
//! Keeping the original text preserves Unicode width and wrapping. This avoids a second,
//! subtly different implementation of terminal movement or heuristics based on text equality.

use super::nz;

pub(super) struct Provenance {
    decoder: vte::Parser,
    screen: vt100::Parser,
}

impl Provenance {
    pub(super) fn new(rows: u16, cols: u16, scrollback: usize) -> Self {
        Self {
            decoder: vte::Parser::new(),
            screen: vt100::Parser::new(nz(rows), nz(cols), scrollback),
        }
    }

    pub(super) fn process(&mut self, bytes: &[u8], revision: u64) {
        let mut replay = Replay {
            screen: &mut self.screen,
            revision,
            stamped: false,
        };
        self.decoder.advance(&mut replay, bytes);
    }

    pub(super) fn resize(&mut self, rows: u16, cols: u16) {
        self.screen.set_size(nz(rows), nz(cols));
    }

    pub(super) fn visible(&self, row: u16, col: u16, attach: u64) -> bool {
        let Some(cell) = self.screen.screen().cell(row, col) else { return false };
        // vt100's continuation cell does not inherit the leading cell's attributes.
        let cell = if cell.is_wide_continuation() {
            self.screen.screen().cell(row, col.saturating_sub(1)).unwrap_or(cell)
        } else {
            cell
        };
        match (cell.fgcolor(), cell.bgcolor()) {
            (vt100::Color::Rgb(a, b, c), vt100::Color::Rgb(d, e, f)) => {
                let stamp = u64::from_be_bytes([0, 0, a, b, c, d, e, f]);
                stamp > attach
            }
            _ => false,
        }
    }
}

struct Replay<'a> {
    screen: &'a mut vt100::Parser,
    revision: u64,
    stamped: bool,
}

impl Replay<'_> {
    fn stamp(&mut self) {
        if self.stamped {
            return;
        }
        // Two RGB attributes provide 48 bits (over 8,000 years at 1,000 chunks/second).
        // Saturate rather than wrap: an exhausted stamp can never expose older content.
        let bytes = self.revision.min((1 << 48) - 1).to_be_bytes();
        self.screen
            .process(format!("\x1b[38;2;{};{};{};48;2;{};{};{}m", bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]).as_bytes());
        self.stamped = true;
    }
}

impl vte::Perform for Replay<'_> {
    fn print(&mut self, c: char) {
        self.stamp();
        self.screen.process(c.encode_utf8(&mut [0; 4]).as_bytes());
    }

    fn execute(&mut self, byte: u8) {
        self.screen.process(&[byte]);
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore {
            let mut seq = vec![0x1b];
            seq.extend_from_slice(intermediates);
            seq.push(byte);
            self.screen.process(&seq);
            self.stamped = false;
        }
    }

    fn csi_dispatch(&mut self, params: &vte::Params, intermediates: &[u8], ignore: bool, c: char) {
        if ignore || (intermediates.is_empty() && c == 'm') {
            return;
        }
        if intermediates.is_empty() && c == 'b' {
            self.stamp(); // REP writes copies at the current output revision.
        }
        let mut seq = String::from("\x1b[");
        // VTE reports private parameter prefixes (e.g. DEC '?') with intermediates,
        // but they precede the numeric parameters on the wire.
        for &byte in intermediates.iter().filter(|&&b| (0x3c..=0x3f).contains(&b)) {
            seq.push(char::from(byte));
        }
        for (i, group) in params.iter().enumerate() {
            if i > 0 {
                seq.push(';');
            }
            for (j, value) in group.iter().enumerate() {
                if j > 0 {
                    seq.push(':');
                }
                seq.push_str(&value.to_string());
            }
        }
        for &byte in intermediates.iter().filter(|&&b| !(0x3c..=0x3f).contains(&b)) {
            seq.push(char::from(byte));
        }
        seq.push(c);
        self.screen.process(seq.as_bytes());
        self.stamped = false;
    }
}
