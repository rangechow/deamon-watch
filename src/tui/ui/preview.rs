//! Render a bounded text preview with line numbers and display-width-aware wrapping.
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::ops::Range;

/// Display untrusted file names and text literally, including embedded control bytes.
pub(super) fn visible(s: &str) -> String {
    let mut text = String::with_capacity(s.len());
    append_visible(&mut text, s, false);
    text
}

fn append_visible(text: &mut String, s: &str, expand_tabs: bool) {
    for ch in s.chars() {
        if expand_tabs && ch == '\t' {
            text.push_str("    ");
        } else if ch.is_control() {
            text.extend(ch.escape_default());
        } else {
            text.push(ch);
        }
    }
}

pub(super) struct Preview {
    text: String,
    digits: usize,
    width: usize,
    // Byte ranges avoid allocating a String per row or wrapping the entire file on each redraw.
    rows: Vec<(Option<usize>, Range<usize>)>,
}

impl Preview {
    pub(super) fn new(raw: &str) -> Self {
        let mut text = String::with_capacity(raw.len());
        let mut count = 0usize;
        for line in raw.lines() {
            append_visible(&mut text, line, true);
            text.push('\n');
            count += 1;
        }
        Self {
            text,
            digits: count.to_string().len(),
            width: 0,
            rows: Vec::new(),
        }
    }

    fn wrap(&mut self, width: usize) {
        if width == self.width {
            return;
        }
        self.width = width;
        self.rows.clear();
        let mut end = 0;
        for (index, line) in self.text.lines().enumerate() {
            let mut number = Some(index + 1);
            let mut start = end;
            let span = Span::raw(line);
            if span.width() <= width {
                end += line.len();
            } else {
                let mut columns = 0;
                for g in span.styled_graphemes(Style::default()) {
                    let size = Span::raw(g.symbol).width();
                    if columns > 0 && columns + size > width {
                        self.rows.push((number.take(), start..end));
                        start = end;
                        columns = 0;
                    }
                    columns += size;
                    end += g.symbol.len();
                }
            }
            self.rows.push((number, start..end));
            end += 1; // newline
        }
    }

    pub(super) fn draw(&mut self, f: &mut Frame, area: Rect, scroll: &mut usize) {
        if self.text.is_empty() {
            f.render_widget(Line::from("(empty file)"), area);
            return;
        }
        let numbers = usize::from(area.width) > self.digits + 4;
        let width = area.width as usize - if numbers { self.digits + 2 } else { 0 };
        self.wrap(width);
        *scroll = (*scroll).min(self.rows.len().saturating_sub(area.height as usize));
        for (offset, (number, range)) in self.rows.iter().skip(*scroll).take(area.height as usize).enumerate() {
            let value = Span::raw(&self.text[range.clone()]);
            let line = if numbers {
                let number = number.map(|n| n.to_string()).unwrap_or_default();
                Line::from(vec![Span::styled(format!("{number:>width$}  ", width = self.digits), Color::DarkGray), value])
            } else {
                Line::from(value)
            };
            f.render_widget(
                line,
                Rect {
                    y: area.y + offset as u16,
                    height: 1,
                    ..area
                },
            );
        }
    }
}
