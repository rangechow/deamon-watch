use crate::terminal::{Cell as TCell, ScreenSnapshot};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

fn parse_color(s: &Option<String>) -> Option<Color> {
    let s = s.as_ref()?;
    if let Some(n) = s.strip_prefix("idx:") {
        return n.parse().ok().map(Color::Indexed);
    }
    if let Some(h) = s.strip_prefix('#') {
        let v = u32::from_str_radix(h, 16).ok()?;
        return Some(Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
    }
    None
}

/// Rows of `ScreenSnapshot` as ratatui lines; `dim` renders scrollback in a muted style.
fn screen_lines(rows: &[Vec<TCell>], take: usize, dim: bool) -> Vec<Line<'static>> {
    rows.iter()
        .take(take)
        .map(|row| {
            Line::from(
                row.iter()
                    .filter(|c| !c.t.is_empty())
                    .map(|c: &TCell| {
                        let mut st = Style::default();
                        if let Some(fg) = parse_color(&c.fg) {
                            st = st.fg(fg);
                        }
                        if let Some(bg) = parse_color(&c.bg) {
                            st = st.bg(bg);
                        }
                        if c.bold {
                            st = st.add_modifier(Modifier::BOLD);
                        }
                        if c.underline {
                            st = st.add_modifier(Modifier::UNDERLINED);
                        }
                        if c.inverse {
                            st = st.add_modifier(Modifier::REVERSED);
                        }
                        if dim {
                            st = st.add_modifier(Modifier::DIM);
                        }
                        Span::styled(c.t.clone(), st)
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

pub(super) fn render_screen(f: &mut Frame, area: Rect, t: &ScreenSnapshot) {
    // Scrollback first (muted): the newest rows sit directly above the live screen. When the
    // scrollback does not fit, the oldest rows are dropped.
    let sb_rows = t.scrollback.len().min(area.height as usize / 2);
    if sb_rows > 0 {
        let sb_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: sb_rows as u16,
        };
        let sb = screen_lines(&t.scrollback[t.scrollback.len() - sb_rows..], sb_rows, true);
        f.render_widget(Paragraph::new(sb), sb_area);
    }
    let area = Rect {
        x: area.x,
        y: area.y + sb_rows as u16,
        width: area.width,
        height: area.height.saturating_sub(sb_rows as u16),
    };
    let lines: Vec<Line> = t
        .lines
        .iter()
        .take(area.height as usize)
        .enumerate()
        .map(|(ri, row)| {
            Line::from(
                row.iter()
                    .enumerate()
                    .filter(|(_, c)| !c.t.is_empty())
                    .map(|(ci, c): (usize, &TCell)| {
                        let mut st = Style::default();
                        if let Some(fg) = parse_color(&c.fg) {
                            st = st.fg(fg);
                        }
                        if let Some(bg) = parse_color(&c.bg) {
                            st = st.bg(bg);
                        }
                        if c.bold {
                            st = st.add_modifier(Modifier::BOLD);
                        }
                        if c.underline {
                            st = st.add_modifier(Modifier::UNDERLINED);
                        }
                        if c.inverse || (t.cursor_visible && t.cursor == (ri as u16, ci as u16)) {
                            st = st.add_modifier(Modifier::REVERSED);
                        }
                        Span::styled(c.t.clone(), st)
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    f.render_widget(Paragraph::new(lines), area);
    if !t.retained {
        let note = Rect {
            x: area.x,
            y: area.y + area.height.saturating_sub(1),
            width: area.width,
            height: 1,
        };
        let _ = note;
    }
}

pub(super) fn key_bytes(k: &KeyEvent) -> Option<Vec<u8>> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    Some(match k.code {
        KeyCode::Char(c) if ctrl => {
            let b = (c.to_ascii_lowercase() as u8) & 0x1f;
            vec![b]
        }
        KeyCode::Char(c) => {
            let mut b = [0u8; 4];
            let s = c.encode_utf8(&mut b);
            if k.modifiers.contains(KeyModifiers::ALT) {
                let mut v = vec![0x1b];
                v.extend_from_slice(s.as_bytes());
                v
            } else {
                s.as_bytes().to_vec()
            }
        }
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        KeyCode::Home => b"\x1b[H".to_vec(),
        KeyCode::End => b"\x1b[F".to_vec(),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        KeyCode::Insert => b"\x1b[2~".to_vec(),
        KeyCode::F(n) if (1..=4).contains(&n) => format!("\x1bO{}", (b'P' + n - 1) as char).into_bytes(),
        KeyCode::F(n) => format!(
            "\x1b[{}~",
            [15, 17, 18, 19, 20, 21, 23, 24].get((n as usize).saturating_sub(5)).copied().unwrap_or(15)
        )
        .into_bytes(),
        _ => return None,
    })
}
