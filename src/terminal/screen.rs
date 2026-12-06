//! Screen projection types and vt100 → cell conversion.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::{Deserialize, Serialize};

/// One screen cell.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Grapheme text; `" "` for a blank cell, `""` for the continuation
    /// half of a wide character.
    pub t: String,
    /// `"idx:N"` or `"#rrggbb"`; `None` = default color.
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

impl Cell {
    pub fn blank() -> Self {
        Cell {
            t: " ".into(),
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
        }
    }
}

/// Full visible screen (scrollback is never included).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ScreenSnapshot {
    pub task_id: String,
    pub revision: u64,
    pub cols: u16,
    pub rows: u16,
    /// (row, col), 0-based.
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub alternate: bool,
    pub lines: Vec<Vec<Cell>>,
    /// Scrollback rows above the visible screen, oldest first (bounded by the parser's
    /// configured scrollback). Empty on the alternate screen and when nothing scrolled off.
    #[serde(default)]
    pub scrollback: Vec<Vec<Cell>>,
    /// Number of scrollback rows the terminal still holds (may exceed `scrollback.len()`
    /// when the client asked for a bounded projection).
    #[serde(default)]
    pub scrollback_total: usize,
    /// False when the `retain_output=false` projection is applied.
    pub retained: bool,
    /// Terminal state is known to be unreliable; clients must not treat it
    /// as a valid full screen.
    pub invalid: bool,
}

/// Changed rows relative to a base snapshot.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ScreenDelta {
    pub task_id: String,
    pub base_revision: u64,
    pub revision: u64,
    /// Current size. If it differs from the base, every row is included
    /// (clients may also simply request a resync).
    pub cols: u16,
    pub rows: u16,
    pub cursor: (u16, u16),
    pub cursor_visible: bool,
    pub alternate: bool,
    pub changed: Vec<(u16, Vec<Cell>)>,
}

fn color(c: vt100::Color) -> Option<String> {
    match c {
        vt100::Color::Default => None,
        vt100::Color::Idx(n) => Some(format!("idx:{n}")),
        vt100::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

/// Hash of a row's plain text (trailing blanks trimmed); `None` if blank.
pub(crate) fn row_hash(text: &str) -> Option<u64> {
    let t = text.trim_end();
    if t.is_empty() {
        return None;
    }
    let mut h = DefaultHasher::new();
    t.hash(&mut h);
    Some(h.finish())
}

/// Hashes of all non-blank visible rows.
/// Per-cell output provenance: `grid[row][col]` is the revision (output sequence) that last
/// wrote that cell. Scroll and reflow are handled by re-marking the cells that changed, so old
/// text never acquires a new sequence number (TECHNICAL-DESIGN §12.3).
#[derive(Clone, Debug, Default)]
pub struct Provenance {
    pub cols: u16,
    pub rows: u16,
    pub grid: Vec<Vec<u64>>,
}

impl Provenance {
    pub fn new(rows: u16, cols: u16) -> Provenance {
        Provenance {
            cols,
            rows,
            grid: vec![vec![0; cols as usize]; rows as usize],
        }
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        if self.rows == rows && self.cols == cols {
            return;
        }
        let mut g = vec![vec![0u64; cols as usize]; rows as usize];
        for (r, row) in g.iter_mut().enumerate() {
            for (c, cell) in row.iter_mut().enumerate() {
                *cell = self.grid.get(r).and_then(|x| x.get(c)).copied().unwrap_or(0);
            }
        }
        self.rows = rows;
        self.cols = cols;
        self.grid = g;
    }

    /// Mark every cell whose *rendered text* differs between `before` and `after` as written at
    /// `revision`. Cells that merely scrolled keep their original revision because the texts
    /// compare equal at their new position.
    pub fn observe(&mut self, before: &[String], now: &[String], revision: u64) {
        let rows = now.len().max(before.len()) as u16;
        let cols = now.iter().chain(before.iter()).map(|s| s.chars().count()).max().unwrap_or(0) as u16;
        self.resize(rows.max(self.rows), cols.max(self.cols));
        let cell_at = |row: &Option<&String>, c: usize| -> char { row.and_then(|s| s.chars().nth(c)).unwrap_or(' ') };
        for r in 0..rows as usize {
            let a = before.get(r);
            let b = now.get(r);
            if a == b {
                continue;
            }
            // Compare cell by cell: only characters that actually changed acquire the new
            // revision, so the untouched tail of a partly rewritten row keeps its old one.
            for c in 0..self.cols as usize {
                if cell_at(&a, c) != cell_at(&b, c)
                    && let Some(cell) = self.grid.get_mut(r).and_then(|x| x.get_mut(c))
                {
                    *cell = revision;
                }
            }
        }
    }

    /// A cell is visible to a subscriber only if it was written *after* its attach point.
    /// `attach_output_seq` is the revision observed at attach time, so content published in
    /// exactly that revision was written before the subscriber arrived.
    pub fn visible(&self, row: u16, col: u16, attach_seq: u64) -> bool {
        self.grid
            .get(row as usize)
            .and_then(|r| r.get(col as usize))
            .map(|v| *v > attach_seq)
            .unwrap_or(false)
    }
}

pub(crate) fn screen_row_hashes(screen: &vt100::Screen) -> HashSet<u64> {
    let (_, cols) = screen.size();
    screen.rows(0, cols.get()).filter_map(|r| row_hash(&r)).collect()
}

/// Build a snapshot; rows whose text hash is in `hidden` are blanked.
/// `scrollback_rows`: how many scrollback rows to include (0 = none).
pub(crate) fn build_snapshot_with_scrollback(
    task_id: &str,
    revision: u64,
    screen: &vt100::Screen,
    hidden: Option<&HashSet<u64>>,
    invalid: bool,
    scrollback_rows: usize,
) -> ScreenSnapshot {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let texts: Vec<String> = screen.rows(0, cols).collect();
    let mut lines = Vec::with_capacity(rows as usize);
    for r in 0..rows {
        let hide = hidden
            .zip(texts.get(r as usize))
            .and_then(|(set, t)| row_hash(t).map(|h| set.contains(&h)))
            .unwrap_or(false);
        let mut line = Vec::with_capacity(cols as usize);
        for c in 0..cols {
            if hide {
                line.push(Cell::blank());
                continue;
            }
            let cell = match screen.cell(r, c) {
                Some(cell) => {
                    let t = if cell.is_wide_continuation() {
                        String::new()
                    } else if cell.has_contents() {
                        cell.contents().to_string()
                    } else {
                        " ".to_string()
                    };
                    Cell {
                        t,
                        fg: color(cell.fgcolor()),
                        bg: color(cell.bgcolor()),
                        bold: cell.bold(),
                        italic: cell.italic(),
                        underline: cell.underline(),
                        inverse: cell.inverse(),
                    }
                }
                None => Cell::blank(),
            };
            line.push(cell);
        }
        lines.push(line);
    }
    // Scrollback (not on the alternate screen). vt100 exposes it as extra rows above the
    // visible area; the newest `scrollback_rows` of them are returned, oldest first.
    let mut scrollback: Vec<Vec<Cell>> = vec![];
    let total = if screen.alternate_screen() { 0 } else { screen.scrollback() };
    if scrollback_rows > 0 && total > 0 {
        let take = scrollback_rows.min(total);
        let first = total - take;
        let texts: Vec<String> = screen.rows(first as u16, cols).collect();
        for r in 0..take {
            let hide = hidden
                .zip(texts.get(r))
                .and_then(|(set, t)| row_hash(t).map(|h| set.contains(&h)))
                .unwrap_or(false);
            let mut line = Vec::with_capacity(cols as usize);
            for c in 0..cols {
                if hide {
                    line.push(Cell::blank());
                    continue;
                }
                match screen.cell(first as u16 + r as u16, c) {
                    Some(cell) => {
                        let t = if cell.is_wide_continuation() {
                            String::new()
                        } else if cell.has_contents() {
                            cell.contents().to_string()
                        } else {
                            " ".to_string()
                        };
                        line.push(Cell {
                            t,
                            fg: color(cell.fgcolor()),
                            bg: color(cell.bgcolor()),
                            bold: cell.bold(),
                            italic: cell.italic(),
                            underline: cell.underline(),
                            inverse: cell.inverse(),
                        });
                    }
                    None => line.push(Cell::blank()),
                }
            }
            scrollback.push(line);
        }
    }
    ScreenSnapshot {
        task_id: task_id.to_string(),
        revision,
        cols,
        rows,
        cursor: screen.cursor_position(),
        cursor_visible: !screen.hide_cursor(),
        alternate: screen.alternate_screen(),
        lines,
        scrollback,
        scrollback_total: total,
        retained: hidden.is_none(),
        invalid,
    }
}

impl ScreenSnapshot {
    /// Plain text of each line (wide continuations skipped, trailing blanks trimmed).
    pub fn text_lines(&self) -> Vec<String> {
        self.lines
            .iter()
            .map(|l| {
                let s: String = l.iter().map(|c| c.t.as_str()).collect();
                s.trim_end().to_string()
            })
            .collect()
    }

    /// Delta from `base` to `self`; `None` if nothing visible changed.
    pub fn delta_from(&self, base: &ScreenSnapshot) -> Option<ScreenDelta> {
        let resized = base.cols != self.cols || base.rows != self.rows;
        let changed: Vec<(u16, Vec<Cell>)> = self
            .lines
            .iter()
            .enumerate()
            .filter(|(i, l)| resized || base.lines.get(*i) != Some(l))
            .map(|(i, l)| (i as u16, l.clone()))
            .collect();
        if changed.is_empty() && self.cursor == base.cursor && self.cursor_visible == base.cursor_visible && self.alternate == base.alternate {
            return None;
        }
        Some(ScreenDelta {
            task_id: self.task_id.clone(),
            base_revision: base.revision,
            revision: self.revision,
            cols: self.cols,
            rows: self.rows,
            cursor: self.cursor,
            cursor_visible: self.cursor_visible,
            alternate: self.alternate,
            changed,
        })
    }
}
