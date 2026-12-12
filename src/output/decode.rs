//! Incremental UTF-8 line decoder shared by pipe readers and file tailers.

/// A decoded line (or chunk of an over-long line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedLine {
    pub text: String,
    /// True if this is a chunk of a line that exceeded `max_line_bytes`
    /// (every chunk of such a line, including the final one, is marked).
    pub truncated: bool,
}

/// Incremental decoder: keeps incomplete multibyte sequences across `feed`
/// calls, replaces invalid bytes with U+FFFD, splits on `\n` (stripping a
/// trailing `\r`) and chunks lines longer than `max_line_bytes`.
#[derive(Debug)]
pub struct LineDecoder {
    max_line_bytes: usize,
    /// Undecoded tail bytes (at most 3: an incomplete UTF-8 sequence).
    pending: Vec<u8>,
    /// Current line being assembled.
    line: String,
    /// Whether chunks of the current line were already emitted.
    in_long_line: bool,
}

impl LineDecoder {
    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.line.is_empty() && !self.in_long_line
    }

    pub fn new(max_line_bytes: usize) -> Self {
        Self {
            max_line_bytes: max_line_bytes.max(4),
            pending: Vec::new(),
            line: String::new(),
            in_long_line: false,
        }
    }

    /// Feed raw bytes; returns completed lines/chunks.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<DecodedLine>) {
        let mut buf;
        let mut input: &[u8] = if self.pending.is_empty() {
            bytes
        } else {
            buf = std::mem::take(&mut self.pending);
            buf.extend_from_slice(bytes);
            &buf[..]
        };
        // `buf` may be borrowed by `input`; work on a local copy of the slice.
        loop {
            match std::str::from_utf8(input) {
                Ok(s) => {
                    self.push_str(s, out);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    // SAFETY-free: from_utf8 guarantees the prefix is valid.
                    let s = std::str::from_utf8(&input[..valid]).unwrap_or_default();
                    self.push_str(s, out);
                    match e.error_len() {
                        Some(n) => {
                            self.push_str("\u{FFFD}", out);
                            input = &input[valid + n..];
                        }
                        None => {
                            // Incomplete sequence at the end: keep for later.
                            self.pending = input[valid..].to_vec();
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Flush at EOF: pending invalid bytes become U+FFFD; the final partial
    /// line (if any) is emitted.
    pub fn finish(&mut self, out: &mut Vec<DecodedLine>) {
        if !self.pending.is_empty() {
            self.pending.clear();
            self.push_str("\u{FFFD}", out);
        }
        if !self.line.is_empty() {
            let mut text = std::mem::take(&mut self.line);
            if text.ends_with('\r') {
                text.pop();
            }
            out.push(DecodedLine {
                text,
                truncated: self.in_long_line,
            });
        }
        self.in_long_line = false;
    }

    /// Discard any partial state (used on file truncation / switch).
    pub fn reset(&mut self) {
        self.pending.clear();
        self.line.clear();
        self.in_long_line = false;
    }

    fn push_str(&mut self, mut s: &str, out: &mut Vec<DecodedLine>) {
        while !s.is_empty() {
            let (seg, rest, newline) = match s.find('\n') {
                Some(i) => (&s[..i], &s[i + 1..], true),
                None => (s, "", false),
            };
            self.append_bounded(seg, out);
            if newline {
                let mut text = std::mem::take(&mut self.line);
                if text.ends_with('\r') {
                    text.pop();
                }
                // Skip an empty trailing chunk of a long line that ended
                // exactly on a chunk boundary.
                if !(self.in_long_line && text.is_empty()) {
                    out.push(DecodedLine {
                        text,
                        truncated: self.in_long_line,
                    });
                }
                self.in_long_line = false;
            }
            s = rest;
        }
    }

    fn append_bounded(&mut self, mut seg: &str, out: &mut Vec<DecodedLine>) {
        while !seg.is_empty() {
            let room = self.max_line_bytes - self.line.len();
            if seg.len() <= room {
                self.line.push_str(seg);
                return;
            }
            // Split at a char boundary not exceeding `room`.
            let mut cut = room;
            while cut > 0 && !seg.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut == 0 && self.line.is_empty() {
                // Should not happen with max_line_bytes >= 4.
                cut = seg.chars().next().map(char::len_utf8).unwrap_or(seg.len());
            }
            self.line.push_str(&seg[..cut]);
            seg = &seg[cut..];
            out.push(DecodedLine {
                text: std::mem::take(&mut self.line),
                truncated: true,
            });
            self.in_long_line = true;
        }
    }
}
