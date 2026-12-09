//! Streaming history queries. Cursor pages stop when full; tails read newest files first.

use super::{DiskLine, sanitize};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub fn read_persisted(dir: &Path, source_id: &str, tail: usize, run: Option<&str>) -> io::Result<Vec<DiskLine>> {
    read_persisted_at(dir, source_id, tail, run, None)
}

pub fn read_persisted_at(dir: &Path, source_id: &str, tail: usize, run: Option<&str>, after_seq: Option<u64>) -> io::Result<Vec<DiskLine>> {
    read_persisted_page(dir, source_id, tail, run, after_seq, true)
}

/// Return a newest window, or the first page after a cursor, in chronological file order.
pub fn read_persisted_page(
    dir: &Path,
    source_id: &str,
    tail: usize,
    run: Option<&str>,
    after_seq: Option<u64>,
    newest_window: bool,
) -> io::Result<Vec<DiskLine>> {
    // Preserve the existing minimum-one window; the HTTP layer separately applies limit=0.
    let tail = tail.max(1);
    let name = sanitize(source_id);
    let mut files = Vec::new();
    for i in (1..100).rev() {
        let path = dir.join(format!("{name}.ndjson.{i}"));
        if path.exists() {
            files.push(path);
        }
    }
    let base = dir.join(format!("{name}.ndjson"));
    if base.exists() {
        files.push(base);
    }
    if newest_window {
        files.reverse();
    }
    let mut out = Vec::new();
    for path in files {
        let file = File::open(path)?;
        let mut accept = |line: &[u8]| {
            if let Ok(record) = serde_json::from_slice::<DiskLine>(line)
                && record.source_id == source_id
                && run.is_none_or(|r| r == record.run)
                && after_seq.is_none_or(|a| record.seq > a)
            {
                out.push(record);
            }
            out.len() == tail
        };
        let full = if newest_window {
            let mut reader = ReverseLines::new(file)?;
            let mut full = false;
            while let Some(line) = reader.next_line()? {
                if accept(&line) {
                    full = true;
                    break;
                }
            }
            full
        } else {
            let mut full = false;
            for line in BufReader::new(file).split(b'\n') {
                if accept(&line?) {
                    full = true;
                    break;
                }
            }
            full
        };
        if full {
            break;
        }
    }
    if newest_window {
        out.reverse();
    }
    Ok(out)
}

/// Read backwards in fixed-size blocks, reconstructing UTF-8 only after finding a whole line.
struct ReverseLines {
    file: File,
    offset: u64,
    buf: [u8; 8192],
    available: usize,
}

impl ReverseLines {
    fn new(file: File) -> io::Result<Self> {
        let offset = file.metadata()?.len();
        Ok(Self {
            file,
            offset,
            buf: [0; 8192],
            available: 0,
        })
    }

    fn next_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        loop {
            if self.available == 0 {
                if self.offset == 0 {
                    return Ok((!line.is_empty()).then(|| {
                        line.reverse();
                        line
                    }));
                }
                let count = self.offset.min(self.buf.len() as u64) as usize;
                self.offset -= count as u64;
                self.file.seek(SeekFrom::Start(self.offset))?;
                self.file.read_exact(&mut self.buf[..count])?;
                self.available = count;
            }
            self.available -= 1;
            let byte = self.buf[self.available];
            if byte == b'\n' {
                line.reverse();
                return Ok(Some(line));
            }
            line.push(byte);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::StreamKind;

    fn line(seq: u64, run: &str, text: &str) -> String {
        let record = DiskLine {
            run: run.into(),
            source_id: "x".into(),
            seq,
            ts_ms: 0,
            stream: StreamKind::Stdout,
            generation: None,
            text: text.into(),
            truncated: false,
            lost: None,
        };
        format!("{}\n", serde_json::to_string(&record).unwrap())
    }

    #[test]
    fn cursor_page_stops_before_opening_later_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x.ndjson.1"), line(1, "r", "first") + &line(2, "r", "next")).unwrap();
        // Opening/reading this path fails: a full page must never reach it.
        std::fs::create_dir(d.path().join("x.ndjson")).unwrap();
        let page = read_persisted_page(d.path(), "x", 1, Some("r"), Some(1), false).unwrap();
        assert_eq!(page[0].seq, 2);
        assert!(read_persisted_page(d.path(), "x", 2, Some("r"), Some(1), false).is_err());
        assert_eq!(read_persisted_page(d.path(), "x", 0, None, None, false).unwrap()[0].seq, 1);
    }

    #[test]
    fn newest_window_skips_older_files_and_preserves_utf8_across_blocks() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("x.ndjson.1")).unwrap();
        let text = "中文".repeat(5000);
        std::fs::write(
            d.path().join("x.ndjson"),
            line(1, "r", "older") + &line(2, "r", &text) + &line(3, "other", "filtered"),
        )
        .unwrap();
        let page = read_persisted_page(d.path(), "x", 1, Some("r"), None, true).unwrap();
        assert_eq!(page[0].seq, 2);
        assert_eq!(page[0].text, text);
    }

    #[test]
    fn both_read_directions_filter_runs_cursors_and_partial_records() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x.ndjson.1"), line(1, "r", "one") + &line(2, "r", "two")).unwrap();
        std::fs::write(
            d.path().join("x.ndjson"),
            line(1, "other", "reset") + &line(3, "r", "three") + &line(4, "r", "four") + "{partial",
        )
        .unwrap();
        for newest in [false, true] {
            let page = read_persisted_page(d.path(), "x", 2, Some("r"), Some(1), newest).unwrap();
            assert_eq!(page.iter().map(|r| r.seq).collect::<Vec<_>>(), if newest { vec![3, 4] } else { vec![2, 3] });
        }
    }
}
