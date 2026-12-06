use super::background::{Cmd, Msg, background};
use crate::client::Client;
use crate::terminal::{ScreenSnapshot, TermClientFrame, TermFrame};
use ratatui::crossterm::event::{self, Event};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

mod input;
mod render;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Focus {
    List,
    Tool,
    Confirm,
    Help,
    /// Typing a log filter (`/`); the pattern applies to incoming and stored lines.
    Filter,
    /// Choosing a running tool task to attach (`T`).
    ToolPicker,
}

struct Ui {
    project: Option<String>,
    read_only: bool,
    snap: Value,
    stale: Option<String>,
    selected: Option<String>,
    marked: std::collections::BTreeSet<String>,
    log_source_idx: usize,
    log_generation: u64,
    log_lines: VecDeque<Line<'static>>,
    log_paused: bool,
    log_wrap: bool,
    log_scroll: usize,
    notices: VecDeque<(Instant, String)>,
    focus: Focus,
    /// (action, targets, plan returned by the manager)
    confirm: Option<(String, Vec<String>, Value)>,
    term: Option<ScreenSnapshot>,
    term_task: Option<String>,
    term_generation: u64,
    term_status: String,
    term_lease: bool,
    ctrl_a: bool,
    input_seq: u64,
    show_ops: bool,
    /// Case-insensitive substring filter applied to log lines (`None` = show everything).
    filter: Option<String>,
    filter_input: String,
    /// Log zoom: number of extra columns used for the log pane (0 = default layout).
    zoom: u8,
    /// Candidate tool tasks for the picker: (task_id, tool name, pid).
    tool_candidates: Vec<(String, String, Option<i64>)>,
    tool_picker_idx: usize,
}

pub fn run(project: Option<String>, read_only: bool) -> i32 {
    if unsafe { libc::isatty(0) } != 1 || unsafe { libc::isatty(1) } != 1 {
        eprintln!("dw tui requires an interactive terminal; use the CLI in non-interactive environments");
        return 2;
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let client = match rt.block_on(Client::connect(project.as_deref(), !read_only)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dw: {e}");
            return e.exit_code();
        }
    };
    let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    // session (display context only)
    let session = rt
        .block_on(client.post("/v1/frontend-sessions", &json!({})))
        .ok()
        .and_then(|(_, v)| v["items"][0]["session_id"].as_str().map(String::from));
    rt.spawn(background(client.clone(), msg_tx, cmd_rx, session.clone()));
    let mut terminal = ratatui::init();
    let mut ui = Ui {
        project,
        read_only,
        snap: Value::Null,
        stale: None,
        selected: None,
        marked: Default::default(),
        log_source_idx: 0,
        log_generation: 0,
        log_lines: VecDeque::new(),
        log_paused: false,
        log_wrap: false,
        log_scroll: 0,
        notices: VecDeque::new(),
        focus: Focus::List,
        confirm: None,
        term: None,
        term_task: None,
        term_generation: 0,
        term_status: String::new(),
        term_lease: false,
        ctrl_a: false,
        input_seq: 0,
        show_ops: false,
        filter: None,
        filter_input: String::new(),
        zoom: 0,
        tool_candidates: Vec::new(),
        tool_picker_idx: 0,
    };
    let mut last_source = String::new();
    let code = loop {
        while let Ok(m) = msg_rx.try_recv() {
            ui.apply(m);
        }
        // (re)subscribe logs when the selection or source changes
        let src = ui.current_source();
        if src != last_source && !src.is_empty() {
            ui.log_generation += 1;
            ui.log_lines.clear();
            ui.log_scroll = 0;
            let _ = cmd_tx.send(Cmd::Follow {
                generation: ui.log_generation,
                source: src.clone(),
            });
            last_source = src;
        }
        let _ = terminal.draw(|f| ui.draw(f));
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(k)) => {
                    if k.kind != event::KeyEventKind::Press {
                        continue;
                    }
                    if let Some(c) = ui.on_key(k, &cmd_tx) {
                        break c;
                    }
                }
                Ok(Event::Resize(c, r)) if ui.focus == Focus::Tool && ui.term_lease => {
                    let _ = cmd_tx.send(Cmd::TermSend(TermClientFrame::Resize {
                        cols: c.saturating_sub(2),
                        rows: r.saturating_sub(4),
                    }));
                }
                _ => {}
            }
        }
    };
    ratatui::restore();
    if let Some(s) = session {
        let _ = rt.block_on(client.delete(&format!("/v1/frontend-sessions/{s}")));
    }
    rt.shutdown_timeout(Duration::from_secs(1));
    code
}

fn live_color(s: &str) -> Color {
    match s {
        "alive" => Color::Green,
        "absent" => Color::DarkGray,
        "zombie" => Color::Magenta,
        "unknown" => Color::Yellow,
        _ => Color::Gray,
    }
}

impl Ui {
    fn services(&self) -> Vec<Value> {
        self.snap["items"].as_array().cloned().unwrap_or_default()
    }

    fn selected_svc(&self) -> Option<Value> {
        let sel = self.selected.as_ref()?;
        self.services().into_iter().find(|s| s["service_id"].as_str() == Some(sel))
    }

    fn sources(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .selected_svc()
            .and_then(|s| {
                s["log_sources"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            })
            .unwrap_or_default();
        if let Some(s) = &self.selected {
            v.push(format!("svc:{s}:actions"));
        }
        v.push("events".into());
        v
    }

    fn current_source(&self) -> String {
        let s = self.sources();
        s.get(self.log_source_idx % s.len().max(1)).cloned().unwrap_or_default()
    }

    fn targets(&self) -> Vec<String> {
        if !self.marked.is_empty() {
            return self.marked.iter().cloned().collect();
        }
        self.selected.clone().into_iter().collect()
    }

    fn notice(&mut self, s: String) {
        self.notices.push_back((Instant::now(), s));
        while self.notices.len() > 3 {
            self.notices.pop_front();
        }
    }

    fn apply(&mut self, m: Msg) {
        match m {
            Msg::Snapshot(v) => {
                self.snap = v;
                self.stale = None;
                let ids: Vec<String> = self.services().iter().filter_map(|s| s["service_id"].as_str().map(String::from)).collect();
                // stable selection by service id; never silently move to a neighbour
                match &self.selected {
                    Some(s) if ids.contains(s) => {}
                    Some(s) => {
                        let s = s.clone();
                        self.notice(format!("selected service '{s}' no longer exists; selection cleared"));
                        self.selected = None;
                    }
                    None => self.selected = ids.first().cloned(),
                }
                self.marked.retain(|m| ids.contains(m));
            }
            Msg::Disconnected(e) => self.stale = Some(e),
            Msg::Notice(n) => self.notice(n),
            Msg::Log { generation, frame } => {
                if generation != self.log_generation {
                    return; // late frame from a previous view
                }
                let line = match frame["type"].as_str() {
                    Some("record") => {
                        let r = &frame["record"];
                        let ts = crate::util::ms_to_rfc3339(r["ts_ms"].as_i64().unwrap_or(0));
                        let st = r["stream"].as_str().unwrap_or("");
                        let color = match st {
                            "stderr" => Color::Red,
                            "event" => Color::Cyan,
                            _ => Color::Reset,
                        };
                        Line::from(vec![
                            Span::styled(format!("{} ", ts.get(11..19).unwrap_or("")), Style::default().fg(Color::DarkGray)),
                            Span::styled(crate::cli::escape_ctrl(r["text"].as_str().unwrap_or("")), Style::default().fg(color)),
                        ])
                    }
                    Some("gap") => Line::styled(
                        format!(
                            "··· gap {}..{} ({}) ···",
                            frame["from_seq"],
                            frame["to_seq"],
                            frame["reason"].as_str().unwrap_or("")
                        ),
                        Style::default().fg(Color::Yellow),
                    ),
                    Some("error") => Line::styled(
                        format!("··· {} ···", frame["message"].as_str().unwrap_or("")),
                        Style::default().fg(Color::Yellow),
                    ),
                    Some("end") => Line::styled("··· source closed ···", Style::default().fg(Color::DarkGray)),
                    _ => return,
                };
                self.log_lines.push_back(line);
                while self.log_lines.len() > 2000 {
                    self.log_lines.pop_front();
                }
                if self.log_paused {
                    self.log_scroll += 1;
                }
            }
            Msg::Term { generation, frame } => {
                if generation != self.term_generation {
                    return;
                }
                match frame {
                    TermFrame::Snapshot { snapshot } => {
                        if snapshot.invalid {
                            self.term_status = "terminal state invalid: rendering may be wrong, use 'r' to resync".into();
                        }
                        self.term = Some(snapshot)
                    }
                    TermFrame::Delta { delta } => {
                        let ok = self.term.as_ref().map(|t| t.revision == delta.base_revision).unwrap_or(false);
                        if let (true, Some(t)) = (ok, self.term.as_mut()) {
                            if delta.cols != t.cols || delta.rows != t.rows {
                                t.cols = delta.cols;
                                t.rows = delta.rows;
                                t.lines.resize(delta.rows as usize, vec![]);
                            }
                            for (r, cells) in delta.changed {
                                if let Some(l) = t.lines.get_mut(r as usize) {
                                    *l = cells;
                                }
                            }
                            t.cursor = delta.cursor;
                            t.cursor_visible = delta.cursor_visible;
                            t.alternate = delta.alternate;
                            t.revision = delta.revision;
                        } else {
                            // base mismatch: request a consistent snapshot
                            self.notice("terminal delta out of sequence; resyncing".into());
                        }
                    }
                    TermFrame::Status { status, code } => self.term_status = format!("{status} {}", code.map(|c| format!("(code {c})")).unwrap_or_default()),
                    TermFrame::Lease { granted, owner, .. } => {
                        self.term_lease = granted;
                        if !granted {
                            self.term_status = format!("observing (input held by {})", owner.unwrap_or_else(|| "nobody".into()));
                        } else {
                            self.term_status = "input lease held".into();
                        }
                    }
                    TermFrame::Error { message } => self.notice(format!("terminal: {message}")),
                }
            }
            Msg::Plan { action, targets, plan } => {
                self.confirm = Some((action, targets, plan));
                self.focus = Focus::Confirm;
            }
            Msg::TermClosed { generation, reason } => {
                if generation == self.term_generation {
                    self.term_status = format!("disconnected: {reason}");
                    self.term_lease = false;
                }
            }
        }
    }
}
