//! Shared service details for the lower pane and the read-only popup.
use super::Ui;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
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
    pub(super) fn detail_lines(&self) -> Vec<Line<'static>> {
        let Some(s) = self.selected_svc() else {
            return vec![Line::from("no service selected")];
        };
        let mut lines = vec![
            Line::styled(
                format!(
                    "{} ({})  mode {}  {}  {}{}",
                    s["service_id"].as_str().unwrap_or(""),
                    s["display_name"].as_str().unwrap_or(""),
                    s["mode"].as_str().unwrap_or(""),
                    if s["enabled"] == true { "enabled" } else { "DISABLED" },
                    s["management"].as_str().unwrap_or(""),
                    if s["sidecar"] == true { "  ◆ sidecar" } else { "" }
                ),
                Style::default().fg(Color::LightCyan).add_modifier(Modifier::BOLD),
            ),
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
                    .filter(|deps| !deps.is_empty())
                    .unwrap_or_else(|| "-".into())
            )),
        ];
        if s["allow_runtime_args"] == true {
            lines.push(Line::from(format!("runtime arguments: {} saved", s["runtime_arg_count"].as_u64().unwrap_or(0))));
        }
        if let Some(op) = s["operation"].as_object() {
            lines.push(Line::styled(
                format!(
                    "operation {} {} {}",
                    op.get("operation_id").and_then(Value::as_str).unwrap_or("-"),
                    op.get("action").and_then(Value::as_str).unwrap_or("-"),
                    op.get("phase").and_then(Value::as_str).unwrap_or("-")
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
        for x in s["suppressions"].as_array().into_iter().flatten() {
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
        for b in s["safety_blocks"].as_array().into_iter().flatten() {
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
        for b in s["blockers"].as_array().into_iter().flatten() {
            lines.push(Line::styled(
                format!("recovery blocked: {}", b.as_str().unwrap_or("")),
                Style::default().fg(Color::DarkGray),
            ));
        }
        if s["last_exit"].is_object() {
            lines.push(Line::from(format!(
                "last exit code {} signal {}",
                value(&s["last_exit"]["code"]),
                value(&s["last_exit"]["signal"])
            )));
        }
        lines
    }
}
