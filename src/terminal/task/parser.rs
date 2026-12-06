use super::{Shared, WItem};

/// Upper bound for one read chunk fed to the parser, and for a partial escape sequence kept
/// for query detection. Both are part of the declared terminal capacity (§13.3).
const MAX_CHUNK_BYTES: usize = 256 * 1024;

const MAX_ESC_BYTES: usize = 64;

enum Query {
    Dsr,
    Da,
}

impl Shared {
    /// Parse a chunk, answering DSR/DA queries in stream order.
    pub(crate) fn feed(&self, bytes: &[u8]) {
        // Bounded pre-parse buffer: if the parser cannot keep up, the manager must not silently
        // lose bytes (that would make every later screen wrong without saying so). Dropping is
        // reported through `invalid` instead of a normal log gap.
        {
            let mut st = self.parser.lock().unwrap();
            if bytes.len() > MAX_CHUNK_BYTES && !st.invalid {
                st.invalid = true;
            }
        }
        let mut st = self.parser.lock().unwrap();
        let before: Vec<String> = {
            let (_, cols) = st.parser.screen().size();
            st.parser.screen().rows(0, cols.get()).collect()
        };
        let mut start = 0;
        for (i, &b) in bytes.iter().enumerate() {
            match scan_query(&mut st.esc, b) {
                Scan::Ask(q) => {
                    st.parser.process(&bytes[start..=i]);
                    start = i + 1;
                    let reply = match q {
                        Query::Dsr => {
                            let (r, c) = st.parser.screen().cursor_position();
                            format!("\x1b[{};{}R", r + 1, c + 1).into_bytes()
                        }
                        Query::Da => b"\x1b[?1;2c".to_vec(),
                    };
                    self.enqueue_reply(reply);
                }
                Scan::Overlong => {
                    // The sequence is beyond the declared bound: parsing may now diverge from
                    // what the tool intended, so the screen cannot be trusted any more.
                    st.invalid = true;
                }
                Scan::None => {}
            }
        }
        // A query detector that accumulated an over-long partial sequence cannot be trusted.
        if st.esc.len() > MAX_ESC_BYTES {
            st.esc.clear();
            st.invalid = true;
        }
        st.parser.process(&bytes[start..]);
        st.revision += 1;
        let rev = st.revision;
        let after: Vec<String> = {
            let (_, cols) = st.parser.screen().size();
            st.parser.screen().rows(0, cols.get()).collect()
        };
        st.provenance.observe(&before, &after, rev);
        let invalid = st.invalid;
        drop(st);
        self.rev_tx.send_replace(rev);
        if invalid {
            self.invalid_tx.send_replace(true);
        }
    }

    fn enqueue_reply(&self, data: Vec<u8>) {
        let mut q = self.queue.lock().unwrap();
        if q.closed {
            return;
        }
        q.items.push_back(WItem::Reply(data));
        drop(q);
        self.queue_cv.notify_one();
    }
}

/// Incremental detector for `ESC [ 6 n` (DSR) and `ESC [ c` / `ESC [ 0 c` (DA).
/// Result of the query scanner.
enum Scan {
    /// No query completed.
    None,
    /// A terminal query that must be answered.
    Ask(Query),
    /// The sequence exceeded the bound; the caller must mark the terminal state invalid.
    Overlong,
}

fn scan_query(esc: &mut Vec<u8>, b: u8) -> Scan {
    if b == 0x1b {
        esc.clear();
        esc.push(b);
        return Scan::None;
    }
    if esc.is_empty() {
        return Scan::None;
    }
    if esc.len() == 1 {
        if b == b'[' {
            esc.push(b);
        } else {
            esc.clear();
        }
        return Scan::None;
    }
    match b {
        0x20..=0x3f => {
            if esc.len() >= MAX_ESC_BYTES {
                esc.clear();
                return Scan::Overlong;
            }
            esc.push(b);
            Scan::None
        }
        0x40..=0x7e => {
            let params = &esc[2..];
            let q = match (params, b) {
                (b"6", b'n') => Some(Query::Dsr),
                (b"" | b"0", b'c') => Some(Query::Da),
                _ => None,
            };
            esc.clear();
            match q {
                Some(q) => Scan::Ask(q),
                None => Scan::None,
            }
        }
        _ => {
            esc.clear();
            Scan::None
        }
    }
}
