//! Scrollable, read-only information popups; opening one never changes service targets.
use super::{Focus, Ui};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use serde_json::Value;

fn value(value: &Value) -> String {
    if value.is_null() {
        "-".into()
    } else if let Some(text) = value.as_str() {
        text.into()
    } else {
        value.to_string()
    }
}

impl Ui {
    pub(super) fn open_popup(&mut self, focus: Focus) {
        self.focus = focus;
        self.popup_scroll = 0;
    }

    pub(super) fn popup_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.focus = Focus::List,
            KeyCode::Down | KeyCode::Char('j') => self.popup_scroll = self.popup_scroll.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.popup_scroll = self.popup_scroll.saturating_sub(1),
            KeyCode::PageDown => self.popup_scroll = self.popup_scroll.saturating_add(10),
            KeyCode::PageUp => self.popup_scroll = self.popup_scroll.saturating_sub(10),
            KeyCode::Home => self.popup_scroll = 0,
            KeyCode::End => self.popup_scroll = u16::MAX,
            KeyCode::Char('d') if self.focus == Focus::Detail => self.focus = Focus::List,
            KeyCode::Char('d') => self.open_popup(Focus::Detail),
            KeyCode::Char('o') if self.focus == Focus::Operations => self.focus = Focus::List,
            KeyCode::Char('o') => self.open_popup(Focus::Operations),
            KeyCode::Char('?') | KeyCode::F(1) if self.focus == Focus::Help => self.focus = Focus::List,
            KeyCode::Char('?') | KeyCode::F(1) => self.open_popup(Focus::Help),
            _ => {}
        }
    }

    pub(super) fn draw_popup(&mut self, f: &mut Frame, area: Rect) {
        let (title, lines) = match self.focus {
            Focus::Detail => (format!(" detail: {} ", self.selected.as_deref().unwrap_or("none")), self.detail_lines()),
            Focus::Operations => (" operations / last result ".into(), self.operation_lines()),
            Focus::Help => (" help ".into(), HELP.lines().map(|line| Line::from(line.to_string())).collect()),
            _ => return,
        };
        let width = area.width.saturating_sub(2).min(112);
        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        let line_count = paragraph.line_count(width.saturating_sub(2));
        let height = line_count.saturating_add(2).clamp(5, 30).min(area.height.saturating_sub(2) as usize) as u16;
        let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(title)
            .title_bottom(" ↑↓/PgUp/PgDn scroll │ Esc close ");
        let inner = block.inner(rect);
        let max_scroll = line_count.saturating_sub(inner.height as usize).min(u16::MAX as usize) as u16;
        self.popup_scroll = self.popup_scroll.min(max_scroll);
        f.render_widget(Clear, rect);
        f.render_widget(block, rect);
        f.render_widget(paragraph.scroll((self.popup_scroll, 0)), inner);
    }

    fn detail_lines(&self) -> Vec<Line<'static>> {
        let Some(s) = self.selected_svc() else {
            return vec![Line::from("no service selected")];
        };
        let mut lines = vec![
            Line::from(format!(
                "{} ({})  mode {}  {}  {}",
                s["service_id"].as_str().unwrap_or(""),
                s["display_name"].as_str().unwrap_or(""),
                s["mode"].as_str().unwrap_or(""),
                if s["enabled"] == true { "enabled" } else { "DISABLED" },
                s["management"].as_str().unwrap_or("")
            )),
            Line::from(format!(
                "intent {}  liveness {}{}  pid {}  ({})",
                s["desired_state"].as_str().unwrap_or("-"),
                s["observed_liveness"].as_str().unwrap_or(""),
                if s["observation_fresh"] == false { " (stale)" } else { "" },
                s["instance"]["pid"].as_i64().map(|p| p.to_string()).unwrap_or("-".into()),
                s["observation"]["reason"].as_str().unwrap_or("")
            )),
            Line::from(format!(
                "CPU {}%  RSS {} MiB  uptime {}s  {}  uid {}",
                s["process"]["cpu_percent"].as_f64().map(|n| format!("{n:.1}")).unwrap_or("-".into()),
                s["process"]["rss_bytes"]
                    .as_u64()
                    .map(|n| format!("{:.1}", n as f64 / 1_048_576.0))
                    .unwrap_or("-".into()),
                s["process"]["uptime_ms"].as_u64().map(|n| (n / 1000).to_string()).unwrap_or("-".into()),
                s["process"]["name"].as_str().unwrap_or("-"),
                s["process"]["uid"].as_u64().map(|n| n.to_string()).unwrap_or("-".into()),
            )),
            Line::from(format!(
                "hang check {}  fail {} pass {}  confirmed {}  {}",
                s["hang"]["status"].as_str().unwrap_or("-"),
                value(&s["hang"]["fail_streak"]),
                value(&s["hang"]["success_streak"]),
                match s["hang"]["confirmed_hung"].as_bool() {
                    Some(true) => "HUNG",
                    Some(false) => "not hung",
                    None => "-",
                },
                s["hang"]["last_reason"].as_str().unwrap_or("")
            )),
            Line::from(format!(
                "recovery {}  used {}/{} reserved {}  on_hang {}",
                s["recovery"]["state"].as_str().unwrap_or(""),
                value(&s["recovery"]["used"]),
                value(&s["recovery"]["limit"]),
                value(&s["recovery"]["reserved"]),
                s["recovery"]["on_hang"].as_str().unwrap_or("")
            )),
            Line::from(format!(
                "depends on: {}",
                s["depends_on"]
                    .as_object()
                    .map(|m| m
                        .iter()
                        .map(|(k, v)| format!("{k}({})", v.as_str().unwrap_or("")))
                        .collect::<Vec<_>>()
                        .join(", "))
                    .unwrap_or_default()
            )),
        ];
        if let Some(op) = s["operation"].as_object() {
            lines.push(Line::styled(
                format!(
                    "operation {} {} {}",
                    op["operation_id"].as_str().unwrap_or(""),
                    op["action"].as_str().unwrap_or(""),
                    op["phase"].as_str().unwrap_or("")
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
        for x in s["suppressions"].as_array().cloned().unwrap_or_default() {
            lines.push(Line::styled(
                format!(
                    "suppression {} {}: {}",
                    x["id"].as_str().unwrap_or(""),
                    x["kind"].as_str().unwrap_or(""),
                    x["reason"].as_str().unwrap_or("")
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
        for b in s["safety_blocks"].as_array().cloned().unwrap_or_default() {
            lines.push(Line::styled(
                format!(
                    "BLOCK {} {}: {}",
                    b["id"].as_str().unwrap_or(""),
                    b["kind"].as_str().unwrap_or(""),
                    b["reason"].as_str().unwrap_or("")
                ),
                Style::default().fg(Color::Red),
            ));
        }
        for b in s["blockers"].as_array().cloned().unwrap_or_default() {
            lines.push(Line::styled(
                format!("recovery blocked: {}", b.as_str().unwrap_or("")),
                Style::default().fg(Color::DarkGray),
            ));
        }
        if let Some(x) = s["last_exit"].as_object() {
            lines.push(Line::from(format!("last exit code {} signal {}", value(&x["code"]), value(&x["signal"]))));
        }
        lines
    }

    fn operation_lines(&self) -> Vec<Line<'static>> {
        let mut ops = self.snap["active_operations"].as_array().cloned().unwrap_or_default();
        if let Some(last) = &self.last_operation
            && !ops.iter().any(|o| o["operation_id"] == last["operation_id"])
        {
            ops.push(last.clone());
        }
        let lines: Vec<Line> = if ops.is_empty() {
            vec![Line::from("no active operations")]
        } else {
            ops.iter()
                .flat_map(|o| {
                    let mut lines = vec![Line::from(format!(
                        "{} {} {} {} {}",
                        o["operation_id"].as_str().unwrap_or(""),
                        o["action"].as_str().unwrap_or(""),
                        o["source"].as_str().unwrap_or(""),
                        o["outcome"].as_str().or(o["phase"].as_str()).unwrap_or(""),
                        o["targets"]
                            .as_array()
                            .map(|t| t.iter().filter_map(|x| x["service_id"].as_str()).collect::<Vec<_>>().join(","))
                            .unwrap_or_default()
                    ))];
                    for item in o["items"].as_array().into_iter().flatten() {
                        lines.push(Line::from(format!(
                            "  {}: {} {} cleanup={} {}",
                            item["service_id"].as_str().unwrap_or(""),
                            item["phase"].as_str().unwrap_or(""),
                            item["outcome"].as_str().unwrap_or("pending"),
                            item["cleanup"],
                            item["message"].as_str().unwrap_or("")
                        )));
                    }
                    lines
                })
                .collect()
        };
        lines
    }
}

const HELP: &str = "Service list keys\n  ↑/↓ j/k  select (selection follows the service id)\n  g / S    filter services (@group, tag, state) / change sort\n  space    mark/unmark for batch actions\n  s/x/r/L  start / stop / restart / reload (confirmation shows exact targets)\n  p/P      pause / resume automatic recovery\n  B        reset recovery budget\n  X        cancel the selected service's current operation\n  Tab      switch log source (business output, files, actions, events)\n  f        pause/resume following  │  PgUp/PgDn scroll\n  w        wrap long lines │ C clear local view (server history kept)\n  Enter/d  service detail popup (checks, recovery, dependencies, blockers)\n  o        operations and last result popup\n  /        filter log lines (Esc or empty clears) │ + / - grow/shrink logs (maximum = full screen)\n  m        operation menu (unavailable reasons shown)\n  a        choose maintenance command and enter its parameters\n  t / T    choose declared tool / choose tool task to attach\n  E        end a tool task  │ Q end this frontend session\n  q        quit this client (manager and tasks keep running)\n\nPopups: arrows/PgUp/PgDn scroll; Home/End; Esc closes.\nTool view: Ctrl-A Esc returns; all other keys go to the tool.";
