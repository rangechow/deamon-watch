//! Service table projection: responsive columns, process metrics and stable scrolling.
use super::{Ui, live_color};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Cell, Row, Table};
use serde_json::Value;

#[derive(Clone, Copy)]
enum Column {
    Name,
    State,
    Pid,
    Cpu,
    Memory,
    Uptime,
    Check,
    Intent,
    Recovery,
    Operation,
}

impl Column {
    fn header(self) -> &'static str {
        match self {
            Self::Name => "NAME",
            Self::State => "STATE",
            Self::Pid => "PID",
            Self::Cpu => "CPU%",
            Self::Memory => "MEM",
            Self::Uptime => "UPTIME",
            Self::Check => "CHECK",
            Self::Intent => "INTENT",
            Self::Recovery => "RECOVERY",
            Self::Operation => "OPERATION",
        }
    }

    fn width(self) -> Constraint {
        Constraint::Length(match self {
            Self::Name => return Constraint::Min(12),
            Self::State => 10,
            Self::Pid | Self::Cpu | Self::Check => 7,
            Self::Memory => 10,
            Self::Uptime => 11,
            Self::Intent => 8,
            Self::Recovery => 14,
            Self::Operation => 20,
        })
    }

    fn cell(self, service: &Value, marked: bool) -> Cell<'static> {
        let text = match self {
            Self::Name => format!("{}{}", if marked { "● " } else { "  " }, service["service_id"].as_str().unwrap_or("")),
            Self::State => {
                let live = service["observed_liveness"].as_str().unwrap_or("-");
                format!(
                    "{}{}",
                    if live == "not_observed" { "unseen" } else { live },
                    if service["observation_fresh"] == false { "*" } else { "" }
                )
            }
            Self::Pid => service["instance"]["pid"]
                .as_i64()
                .filter(|pid| *pid > 0)
                .map(|pid| pid.to_string())
                .unwrap_or("-".into()),
            Self::Cpu => service["process"]["cpu_percent"].as_f64().map(|cpu| format!("{cpu:.1}%")).unwrap_or("-".into()),
            Self::Memory => service["process"]["rss_bytes"].as_u64().map(memory).unwrap_or("-".into()),
            Self::Uptime => service["process"]["uptime_ms"].as_u64().map(uptime).unwrap_or("-".into()),
            Self::Check => match (service["hang"]["confirmed_hung"].as_bool(), service["hang"]["status"].as_str()) {
                (Some(true), _) => "HUNG",
                (_, Some("pass")) => "ok",
                (_, Some("fail")) => "fail",
                (_, Some("unknown")) => "unknown",
                _ => "-",
            }
            .into(),
            Self::Intent => {
                if service["included"] != true {
                    "excluded"
                } else if service["management"] == "observe" {
                    "observe"
                } else {
                    service["desired_state"].as_str().unwrap_or("-")
                }
            }
            .into(),
            Self::Recovery => service["recovery"]["state"].as_str().unwrap_or("-").into(),
            Self::Operation => service["operation"]["action"]
                .as_str()
                .map(|action| format!("{action} {}", service["operation"]["phase"].as_str().unwrap_or("")))
                .unwrap_or("-".into()),
        };
        let color = match self {
            Self::State if service["observation_fresh"] == false => Color::Yellow,
            Self::State => live_color(service["observed_liveness"].as_str().unwrap_or("")),
            Self::Check if service["hang"]["confirmed_hung"] == true => Color::Red,
            Self::Check if service["hang"]["status"] == "fail" => Color::Yellow,
            Self::Check if service["hang"]["status"] == "pass" => Color::Green,
            Self::Operation if service["operation"].is_object() => Color::Yellow,
            Self::Recovery if matches!(service["recovery"]["state"].as_str(), Some("blocked" | "exhausted")) => Color::Red,
            _ => Color::Reset,
        };
        Cell::from(text).style(Style::default().fg(color))
    }
}

fn columns(width: u16) -> Vec<Column> {
    use Column::*;
    let mut columns = vec![Name, State];
    if width >= 36 {
        columns.push(Pid);
    }
    if width >= 48 {
        columns.push(Cpu);
    }
    if width >= 58 {
        columns.push(Memory);
    }
    if width >= 72 {
        columns.push(Uptime);
    }
    if width >= 80 {
        columns.push(Check);
    }
    if width >= 96 {
        columns.push(Intent);
    }
    if width >= 112 {
        columns.push(Recovery);
    }
    if width >= 128 {
        columns.push(Operation);
    }
    columns
}

fn memory(bytes: u64) -> String {
    const MIB: f64 = 1_048_576.0;
    let mib = bytes as f64 / MIB;
    if mib >= 1024.0 {
        format!("{:.1} GiB", mib / 1024.0)
    } else {
        format!("{mib:.1} MiB")
    }
}

fn uptime(ms: u64) -> String {
    let seconds = ms / 1000;
    if seconds >= 86400 {
        format!("{}d {:02}:{:02}", seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60)
    } else {
        format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    }
}

impl Ui {
    pub(super) fn draw_services(&mut self, f: &mut Frame, area: Rect) {
        let services = self.services();
        let columns = columns(area.width);
        let rows: Vec<Row> = services
            .iter()
            .map(|service| {
                let marked = self.marked.contains(service["service_id"].as_str().unwrap_or(""));
                Row::new(columns.iter().map(|column| column.cell(service, marked)).collect::<Vec<_>>())
            })
            .collect();
        let selected = self
            .selected
            .as_ref()
            .and_then(|id| services.iter().position(|service| service["service_id"].as_str() == Some(id)));
        self.table_state.select(selected);
        let title = if self.all_services().is_empty() {
            " services (empty project) ".into()
        } else {
            format!(
                " services ({}/{}) {} marked={} ",
                services.len(),
                self.all_services().len(),
                ["config order", "name", "state"][self.service_sort as usize],
                self.marked.len()
            )
        };
        let footer = format!(
            " selected: {} │ Enter detail │ o operations{} ",
            self.selected.as_deref().unwrap_or("none"),
            if services.iter().any(|s| s["observation_fresh"] == false) {
                " │ * stale observation"
            } else {
                ""
            }
        );
        let table = Table::new(rows, columns.iter().map(|column| column.width()))
            .header(Row::new(columns.iter().map(|column| column.header())).style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)))
            .column_spacing(1)
            .block(Block::default().borders(Borders::ALL).title(title).title_bottom(Line::from(footer)))
            .row_highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
            .highlight_symbol("▶ ");
        f.render_stateful_widget(table, area, &mut self.table_state);
    }
}
