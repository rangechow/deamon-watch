//! Temporary, read-only lower pane. Only the underlying log/detail view is saved in a session.
use super::preview::{Preview, visible};
use super::{Cmd, Panel, Ui};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc::Sender;

#[derive(Deserialize)]
struct Entry {
    name: String,
    directory: bool,
}

enum Page {
    Loading,
    Error(String),
    Directory(Vec<Entry>),
    File(Preview),
}

pub(super) struct Browser {
    service: String,
    sources: Vec<String>,
    index: usize,
    root: String,
    path: String,
    page: Page,
    truncated: bool,
    cursor: usize,
    page_size: usize,
    reselect: Option<String>,
}

impl Ui {
    pub(super) fn open_browser(&mut self, cmd: &Sender<Cmd>) {
        if self.stale.is_some() {
            self.notice("manager disconnected; cannot open configs".into());
            return;
        }
        let Some(s) = self.selected_svc() else {
            self.notice("select a service first".into());
            return;
        };
        let sources: Vec<_> = s["config_sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        if sources.is_empty() {
            self.notice("no config sources for this service; declare configs in dw.yaml".into());
            return;
        }
        self.browser = Some(Browser {
            service: s["service_id"].as_str().unwrap_or_default().into(),
            sources,
            index: 0,
            root: String::new(),
            path: String::new(),
            page: Page::Loading,
            truncated: false,
            cursor: 0,
            page_size: 1,
            reselect: None,
        });
        self.request_config(cmd);
    }

    fn request_config(&mut self, cmd: &Sender<Cmd>) {
        let Some(b) = &mut self.browser else { return };
        self.browse_generation += 1;
        b.truncated = false;
        b.page = Page::Loading;
        if cmd
            .try_send(Cmd::Browse {
                generation: self.browse_generation,
                service: b.service.clone(),
                source: b.sources[b.index].clone(),
                revision: self.snap["config_revision"].as_str().unwrap_or_default().into(),
                path: b.path.clone(),
            })
            .is_err()
        {
            b.page = Page::Error("command queue unavailable; press R to retry".into());
        }
    }

    pub(super) fn browser_key(&mut self, key: KeyCode, cmd: &Sender<Cmd>) {
        let Some(b) = &mut self.browser else { return };
        let step = b.page_size.saturating_sub(1).max(1);
        match key {
            KeyCode::Esc | KeyCode::Char('c') | KeyCode::Left | KeyCode::Right => {
                self.browser = None;
                match key {
                    KeyCode::Left => self.panel = Panel::Logs,
                    KeyCode::Right => self.panel = Panel::Detail,
                    _ => {}
                }
            }
            KeyCode::Up | KeyCode::Char('k') => b.cursor = b.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => b.cursor = b.cursor.saturating_add(1),
            KeyCode::PageUp => b.cursor = b.cursor.saturating_sub(step),
            KeyCode::PageDown => b.cursor = b.cursor.saturating_add(step),
            KeyCode::Home => b.cursor = 0,
            KeyCode::End => b.cursor = usize::MAX,
            KeyCode::Tab => {
                b.index = (b.index + 1) % b.sources.len();
                b.root.clear();
                b.path.clear();
                b.reselect = None;
                b.cursor = 0;
                self.request_config(cmd);
            }
            KeyCode::Char('R') => {
                if let Page::Directory(entries) = &b.page {
                    b.reselect = entries.get(b.cursor).map(|e| e.name.clone());
                }
                self.request_config(cmd);
            }
            KeyCode::Enter => {
                let Page::Directory(entries) = &b.page else { return };
                let Some(entry) = entries.get(b.cursor) else { return };
                if !b.path.is_empty() {
                    b.path.push('/');
                }
                b.path.push_str(&entry.name);
                b.cursor = 0;
                self.request_config(cmd);
            }
            KeyCode::Backspace if !b.path.is_empty() => {
                let (parent, name) = b.path.rsplit_once('/').unwrap_or(("", &b.path));
                b.reselect = Some(name.into());
                b.path.truncate(parent.len());
                b.cursor = 0;
                self.request_config(cmd);
            }
            _ => {}
        }
    }
}

impl Browser {
    pub(super) fn apply(&mut self, result: Result<Value, String>) {
        let mut item = match result {
            Ok(item) => item,
            Err(message) => {
                self.page = Page::Error(visible(&message));
                return;
            }
        };
        self.root = item["root"].as_str().unwrap_or_default().to_owned();
        self.truncated = item["truncated"] == true;
        let reselect = self.reselect.take();
        self.page = match item["kind"].as_str() {
            Some("directory") => match serde_json::from_value::<Vec<Entry>>(item["entries"].take()) {
                Ok(entries) => {
                    if let Some(name) = reselect {
                        self.cursor = entries.iter().position(|e| e.name == name).unwrap_or(0);
                    }
                    Page::Directory(entries)
                }
                Err(_) => Page::Error("invalid config directory response".into()),
            },
            Some("file") if item["text"].is_string() => Page::File(Preview::new(item["text"].as_str().unwrap())),
            _ => Page::Error("invalid config response".into()),
        };
    }

    pub(super) fn title(&self) -> String {
        let source = &self.sources[self.index];
        let position = if self.sources.len() > 1 {
            format!(" {}/{}", self.index + 1, self.sources.len())
        } else {
            String::new()
        };
        let warning = if self.truncated { "[truncated] " } else { "" };
        format!(" {warning}config: {}:{source}{position} ", self.service)
    }

    pub(super) fn draw(&mut self, f: &mut Frame, mut area: Rect) {
        if area.is_empty() {
            return;
        }
        if area.height > 1 && !self.root.is_empty() {
            let mut full = std::path::PathBuf::from(&self.root);
            if !self.path.is_empty() {
                full.push(&self.path);
            }
            let line = Line::styled(visible(&full.to_string_lossy()), Color::LightCyan);
            let line = if line.width() > area.width as usize { line.right_aligned() } else { line };
            f.render_widget(line, Rect { height: 1, ..area });
            area.y += 1;
            area.height -= 1;
        }
        self.page_size = area.height as usize;
        match &mut self.page {
            Page::Loading => f.render_widget(Line::from("loading…"), area),
            Page::Error(message) => f.render_widget(Paragraph::new(message.as_str()).style(Color::Yellow).wrap(Wrap { trim: false }), area),
            Page::Directory(entries) if entries.is_empty() => f.render_widget(Line::from("(empty directory)"), area),
            Page::Directory(entries) => {
                self.cursor = self.cursor.min(entries.len() - 1);
                let start = self.cursor.saturating_sub(self.page_size / 2).min(entries.len().saturating_sub(self.page_size));
                for (offset, entry) in entries.iter().skip(start).take(self.page_size).enumerate() {
                    let selected = start + offset == self.cursor;
                    let prefix = if selected { "▶ " } else { "  " };
                    let suffix = if entry.directory { "/" } else { "" };
                    let style = if selected {
                        Style::default().fg(Color::Black).bg(Color::LightCyan).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(if entry.directory { Color::LightCyan } else { Color::Reset })
                    };
                    let name = format!("{prefix}{}{suffix}", visible(&entry.name));
                    f.render_widget(
                        Line::styled(name, style),
                        Rect {
                            y: area.y + offset as u16,
                            height: 1,
                            ..area
                        },
                    );
                }
            }
            Page::File(file) => file.draw(f, area, &mut self.cursor),
        }
    }
}
