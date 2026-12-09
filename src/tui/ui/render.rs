use super::{Focus, Ui, live_color};
use crate::tui::screen::render_screen;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::time::Duration;

fn centered(a: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(a.width);
    let h = h.min(a.height);
    Rect {
        x: a.x + (a.width - w) / 2,
        y: a.y + (a.height - h) / 2,
        width: w,
        height: h,
    }
}

impl Ui {
    pub(super) fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Min(5), Constraint::Length(1)])
            .split(area);
        // header
        let status = self.snap["manager_status"].as_str().unwrap_or("connecting");
        let hdr = format!(
            " dw │ project {} │ run {} │ {} │ {} │ {}{}",
            self.snap["project_id"].as_str().or(self.project.as_deref()).unwrap_or("?"),
            self.snap["manager_run_id"].as_str().unwrap_or("?"),
            self.snap["launch_mode"].as_str().unwrap_or("?"),
            if self.read_only { "READ-ONLY" } else { "control" },
            status,
            self.stale.as_ref().map(|e| format!(" │ STALE: {e}")).unwrap_or_default()
        );
        f.render_widget(
            Paragraph::new(format!(
                "{hdr}\n session {} │ idle {}s │ lifetime {}s │ Q end session / q detach",
                self.session["session_id"].as_str().unwrap_or("?"),
                self.session["idle_deadline_ms"]
                    .as_i64()
                    .map(|v| (v - crate::util::now_ms()).max(0) / 1000)
                    .unwrap_or(0),
                self.session["max_deadline_ms"]
                    .as_i64()
                    .map(|v| (v - crate::util::now_ms()).max(0) / 1000)
                    .unwrap_or(0)
            ))
            .style(
                Style::default()
                    .fg(Color::Black)
                    .bg(if self.stale.is_some() { Color::Red } else { Color::Cyan }),
            ),
            rows[0],
        );
        if self.focus == Focus::Tool {
            self.draw_tool(f, rows[1]);
        } else {
            // zoom widens the right-hand column (log pane) at the expense of the list/detail
            let left = 38u16.saturating_sub(self.zoom as u16 * 8).max(18);
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(left), Constraint::Percentage(100 - left)])
                .split(rows[1]);
            self.draw_list(f, cols[0]);
            let right = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(12), Constraint::Min(3)])
                .split(cols[1]);
            if self.show_ops {
                self.draw_ops(f, right[0]);
            } else {
                self.draw_detail(f, right[0]);
            }
            self.draw_logs(f, right[1]);
        }
        // footer: notices or help line
        let foot = match self.notices.back() {
            Some((t, n)) if t.elapsed() < Duration::from_secs(6) => n.clone(),
            _ => match self.focus {
                Focus::Tool => " Ctrl-A Esc: back to dw │ Ctrl-A Ctrl-A: send Ctrl-A │ keys go to the tool".into(),
                _ => " ↑↓ select │ space mark │ g filter/S sort │ m menu │ s/x/r/L control │ a tasks │ t/T tools │ E end tool │ Q end session │ / filter │ +/- zoom │ Esc clear │ Tab source │ f follow │ w wrap │ o ops │ t/T tool │ ? help │ q quit".into(),
            },
        };
        f.render_widget(Paragraph::new(foot).style(Style::default().fg(Color::White).bg(Color::DarkGray)), rows[2]);
        if self.focus == Focus::Confirm
            && let Some((a, t, params, p)) = &self.confirm
        {
            let r = centered(area, 90, 18);
            f.render_widget(Clear, r);
            let issues: Vec<String> = p["targets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|x| x["issues"].as_array().map(|i| !i.is_empty()).unwrap_or(false))
                        .map(|x| format!("{}: {}", x["service_id"].as_str().unwrap_or(""), x["issues"]))
                        .collect()
                })
                .unwrap_or_default();
            let down: Vec<&str> = p["affected_downstream"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x["service"].as_str()).collect())
                .unwrap_or_default();
            let groups = p["strong_groups"].as_array().map(|g| g.len()).unwrap_or(0);
            f.render_widget(
                Paragraph::new(format!(
                    "{a} → {}\n\nstrong groups in scope: {groups}\ndependents outside the selection: {}\n{}\n{}\nparameters: {}\nimpact: {}\ny = confirm, other key = cancel.",
                    t.join(", "),
                    if down.is_empty() { "none".to_string() } else { down.join(", ") },
                    if issues.is_empty() { String::new() } else { format!("problems: {}", issues.join("; ")) },
                    p["description"].as_str().unwrap_or("The displayed target list is fixed for this request."),
                    params.keys().cloned().collect::<Vec<_>>().join(", "),
                    self.impact_description(a, p)
                ))
                .block(Block::default().borders(Borders::ALL).title(" confirm "))
                .wrap(Wrap { trim: true }),
                r,
            );
        }
        if self.focus == Focus::Menu {
            let r = centered(area, 90, (self.menu.len() as u16 + 4).min(22));
            f.render_widget(Clear, r);
            let items: Vec<ListItem> = self
                .menu
                .iter()
                .map(|m| {
                    ListItem::new(format!(
                        "{}{}",
                        m.label,
                        m.disabled.as_ref().map(|s| format!(" — unavailable: {s}")).unwrap_or_default()
                    ))
                    .style(Style::default().fg(if m.disabled.is_some() { Color::DarkGray } else { Color::White }))
                })
                .collect();
            let mut state = ListState::default();
            state.select(Some(self.menu_index));
            f.render_stateful_widget(
                List::new(items)
                    .block(Block::default().borders(Borders::ALL).title(format!(" {} (↑↓ Enter, Esc) ", self.menu_title)))
                    .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
                r,
                &mut state,
            );
        }
        if self.focus == Focus::TaskForm
            && let Some(form) = &self.form
        {
            let r = centered(area, 90, (form.fields.len() as u16 * 2 + 5).min(26));
            f.render_widget(Clear, r);
            let lines: Vec<Line> = form
                .fields
                .iter()
                .enumerate()
                .flat_map(|(i, field)| {
                    [
                        Line::styled(
                            format!(
                                "{} {} {} allowed={}",
                                if i == form.index { "▶" } else { " " },
                                field.name,
                                if field.spec["required"] == true { "(required)" } else { "(optional)" },
                                field.spec["allowed"]
                            ),
                            Style::default().fg(if i == form.index { Color::Yellow } else { Color::Gray }),
                        ),
                        Line::from(format!("  {}", field.value)),
                    ]
                })
                .collect();
            f.render_widget(
                Paragraph::new(lines)
                    .scroll(((form.index * 2).saturating_sub(r.height.saturating_sub(5) as usize) as u16, 0))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title(format!(" task {} — Tab fields, Enter next/preview, Esc cancel ", form.name)),
                    ),
                r,
            );
        }
        if matches!(self.focus, Focus::Filter | Focus::ServiceFilter) {
            let r = Rect {
                x: area.x + 1,
                y: area.y + area.height.saturating_sub(3),
                width: area.width.saturating_sub(2),
                height: 1,
            };
            f.render_widget(
                Paragraph::new(if self.focus == Focus::ServiceFilter {
                    format!("services (@group, tag, name, state): {}", self.service_query)
                } else {
                    format!("/{}", self.filter_input)
                })
                .style(Style::default().fg(Color::Black).bg(Color::Yellow)),
                r,
            );
        }
        if self.focus == Focus::Help {
            let r = centered(area, 70, 18);
            f.render_widget(Clear, r);
            let text = "Service list keys\n  ↑/↓ j/k  select (selection follows the service id)\n  g / S    filter services (@group, tag, state) / change sort\n  space    mark/unmark for batch actions\n  s/x/r/L  start / stop / restart / reload (confirmation shows exact targets)\n  p/P      pause / resume automatic recovery\n  B        reset recovery budget\n  X        cancel the selected service's current operation\n  Tab      switch log source (business output, files, actions, events)\n  f        pause/resume following  │  PgUp/PgDn scroll\n  w        wrap long lines │ C clear local view (server history kept)\n  o        toggle active operations view\n  /        filter log lines (Esc or empty clears) │ + / - zoom the log pane\n  m        operation menu (unavailable reasons shown)\n  a        choose maintenance command and enter its parameters\n  t / T    choose declared tool / choose tool task to attach\n  E        end a tool task  │ Q end this frontend session\n  q        quit this client (manager and tasks keep running)\n\nTool view: Ctrl-A Esc returns; all other keys go to the tool.";
            f.render_widget(Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(" help ")), r);
        }
    }

    fn impact_description(&self, action: &str, plan: &serde_json::Value) -> String {
        let declared = action
            .strip_prefix("tool:")
            .map(|n| &self.config["tools"][n])
            .or_else(|| action.strip_prefix("task:").map(|n| &self.config["actions"][n]));
        if let Some(d) = declared {
            format!(
                "concurrency={}, pause recovery={}, timeout={}, idle={}, max runtime={}",
                d["concurrency"], d["pause_recovery"], d["timeout"], d["idle_timeout"], d["max_runtime"]
            )
        } else {
            plan["impact"].as_str().unwrap_or("only the displayed targets are changed").into()
        }
    }

    fn draw_list(&self, f: &mut Frame, area: Rect) {
        let svcs = self.services();
        let items: Vec<ListItem> = svcs
            .iter()
            .map(|s| {
                let id = s["service_id"].as_str().unwrap_or("");
                let live = s["observed_liveness"].as_str().unwrap_or("");
                let mark = if self.marked.contains(id) { "●" } else { " " };
                let intent = if s["included"] != true {
                    "excl".to_string()
                } else if s["management"] == "observe" {
                    "obs".into()
                } else {
                    s["desired_state"].as_str().unwrap_or("").chars().take(4).collect()
                };
                let hang = match s["hang"]["status"].as_str() {
                    Some("fail") => "HUNG?",
                    Some("pass") => "ok",
                    Some("unknown") => "?",
                    _ => "",
                };
                let op = s["operation"]["action"].as_str().map(|a| format!(" [{a}]")).unwrap_or_default();
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{mark}{id:<14} ")),
                    Span::styled(format!("{:<8}", live), Style::default().fg(live_color(live))),
                    Span::raw(format!(" {intent:<5} {hang}{op}")),
                ]))
            })
            .collect();
        let mut state = ListState::default();
        state.select(
            self.selected
                .as_ref()
                .and_then(|s| svcs.iter().position(|x| x["service_id"].as_str() == Some(s))),
        );
        let title = if svcs.is_empty() {
            " services (empty project) ".to_string()
        } else {
            format!(
                " services ({}/{}) {} marked={} ",
                svcs.len(),
                self.all_services().len(),
                ["config order", "name", "state"][self.service_sort as usize],
                self.marked.len()
            )
        };
        f.render_stateful_widget(
            List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
            area,
            &mut state,
        );
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let Some(s) = self.selected_svc() else {
            f.render_widget(
                Paragraph::new("no service selected").block(Block::default().borders(Borders::ALL).title(" detail ")),
                area,
            );
            return;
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
                s["hang"]["fail_streak"],
                s["hang"]["success_streak"],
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
                s["recovery"]["used"],
                s["recovery"]["limit"],
                s["recovery"]["reserved"],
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
            lines.push(Line::from(format!("last exit code {} signal {}", x["code"], x["signal"])));
        }
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: true })
                .block(Block::default().borders(Borders::ALL).title(" detail ")),
            area,
        );
    }

    fn draw_ops(&self, f: &mut Frame, area: Rect) {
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
        f.render_widget(
            Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" operations / last result ")),
            area,
        );
    }

    fn draw_logs(&self, f: &mut Frame, area: Rect) {
        let h = area.height.saturating_sub(2) as usize;
        // the filter applies to what is displayed; the retained history is untouched
        let matched: Vec<&Line<'static>> = match &self.filter {
            Some(f) if !f.is_empty() => {
                let needle = f.to_lowercase();
                self.log_lines
                    .iter()
                    .filter(|l| {
                        let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect::<String>().to_lowercase();
                        text.contains(&needle)
                    })
                    .collect()
            }
            _ => self.log_lines.iter().collect(),
        };
        let n = matched.len();
        let end = n.saturating_sub(self.log_scroll.min(n));
        let start = end.saturating_sub(h);
        let lines: Vec<Line> = matched[start..end].iter().map(|l| (*l).clone()).collect();
        let title = format!(
            " log: {} {}{}{}{} ",
            self.current_source(),
            if self.log_paused { "[paused]" } else { "[follow]" },
            if self.log_wrap { " [wrap]" } else { "" },
            self.filter.as_ref().map(|f| format!(" [filter: {f} — {n} line(s)]")).unwrap_or_default(),
            if self.zoom > 0 { format!(" [zoom {}]", self.zoom) } else { String::new() }
        );
        let mut p = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(title));
        if self.log_wrap {
            p = p.wrap(Wrap { trim: false });
        }
        f.render_widget(p, area);
    }

    fn draw_tool(&self, f: &mut Frame, area: Rect) {
        let title = format!(" tool {} │ {} ", self.term_task.as_deref().unwrap_or(""), self.term_status);
        let block = Block::default().borders(Borders::ALL).title(title);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if let Some(t) = &self.term {
            render_screen(f, inner, t);
        }
    }
}
