use crate::terminal::{ScreenSnapshot, TermClientFrame, TermFrame};
use crate::tui::background::{Cmd, Msg};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::TableState;
use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::time::Instant;

use super::browser::Browser;
use super::menu::{MenuItem, TaskForm};

type Confirmation = (String, Vec<String>, BTreeMap<String, String>, Value);

/// The lower pane stays independent of modal focus and service selection.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Panel {
    #[default]
    Logs,
    Detail,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Focus {
    List,
    Tool,
    Confirm,
    Help,
    About,
    Detail,
    Operations,
    /// Typing a log filter (`/`); the pattern applies to incoming and stored lines.
    Filter,
    ServiceFilter,
    /// Choosing a running tool task to attach (`T`).
    Menu,
    TaskForm,
}

pub(super) struct Ui {
    pub(super) project: Option<String>,
    pub(super) read_only: bool,
    pub(super) snap: Value,
    pub(super) stale: Option<String>,
    pub(super) selected: Option<String>,
    pub(super) marked: std::collections::BTreeSet<String>,
    pub(super) panel: Panel,
    pub(super) browser: Option<Browser>,
    pub(super) browse_generation: u64,
    pub(super) detail_scroll: u16,
    pub(super) detail_page: u16,
    pub(super) log_source_idx: usize,
    pub(super) log_generation: u64,
    pub(super) log_lines: VecDeque<Line<'static>>,
    pub(super) log_paused: bool,
    pub(super) log_wrap: bool,
    pub(super) log_scroll: usize,
    pub(super) notices: VecDeque<(Instant, String)>,
    pub(super) focus: Focus,
    /// (action, targets, plan returned by the manager)
    pub(super) confirm: Option<Confirmation>,
    pub(super) term: Option<ScreenSnapshot>,
    pub(super) term_task: Option<String>,
    pub(super) term_generation: u64,
    pub(super) term_status: String,
    pub(super) term_finished: bool,
    pub(super) term_lease: bool,
    // Automatic terminal controls are idempotent and scoped to one attachment.
    // User input remains ordered and never goes through this retry path.
    pending_resync: Option<u64>,
    awaiting_snapshot: Option<u64>,
    pending_resize: Option<u64>,
    pub(super) ctrl_a: bool,
    pub(super) input_seq: u64,
    pub(super) table_state: TableState,
    pub(super) popup_scroll: u16,
    /// Case-insensitive substring filter applied to log lines (`None` = show everything).
    pub(super) filter: Option<String>,
    pub(super) filter_input: String,
    /// Reduce the service table height; 3 shows only the active lower pane.
    pub(super) zoom: u8,
    pub(super) menu: Vec<MenuItem>,
    pub(super) menu_index: usize,
    pub(super) menu_title: String,
    pub(super) form: Option<TaskForm>,
    pub(super) config: Value,
    pub(super) session: Value,
    pub(super) session_ended: Option<String>,
    pub(super) last_operation: Option<Value>,
    pub(super) size: (u16, u16),
    pub(super) selection_initialized: bool,
    pub(super) service_query: String,
    pub(super) service_sort: u8,
}

/// Use observed process state, not the desired state or a potentially stale PID.
fn priority(service: &Value) -> u8 {
    match (service["observed_liveness"].as_str(), service["sidecar"].as_bool()) {
        (Some("alive"), Some(true)) => 1,
        (Some("alive"), _) => 0,
        _ => 2,
    }
}

impl Ui {
    pub(super) fn new(project: Option<String>, read_only: bool, session: Value) -> Self {
        Self {
            project,
            read_only,
            snap: Value::Null,
            stale: None,
            selected: None,
            marked: Default::default(),
            panel: Panel::default(),
            browser: None,
            browse_generation: 0,
            detail_scroll: 0,
            detail_page: 10,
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
            term_finished: false,
            term_lease: false,
            pending_resync: None,
            awaiting_snapshot: None,
            pending_resize: None,
            ctrl_a: false,
            input_seq: 0,
            table_state: TableState::default(),
            popup_scroll: 0,
            filter: None,
            filter_input: String::new(),
            zoom: 0,
            menu: vec![],
            menu_index: 0,
            menu_title: String::new(),
            form: None,
            config: Value::Null,
            session: session.clone(),
            session_ended: None,
            last_operation: None,
            size: (80, 24),
            selection_initialized: false,
            service_query: String::new(),
            service_sort: 0,
        }
    }

    pub(super) fn all_services(&self) -> &[Value] {
        self.snap["items"].as_array().map(Vec::as_slice).unwrap_or_default()
    }

    fn visible(&self, s: &Value) -> bool {
        self.service_query.split_whitespace().all(|word| {
            if let Some(group) = word.strip_prefix('@') {
                (group == "all" && self.snap["groups"].get("all").is_none())
                    || self.snap["groups"][group]["members"]
                        .as_array()
                        .is_some_and(|members| members.iter().any(|m| m == &s["service_id"]))
            } else {
                let id = s["service_id"].as_str().unwrap_or("");
                format!(
                    "{} {} {} {} {} {} {}",
                    id,
                    s["display_name"],
                    s["mode"],
                    s["observed_liveness"],
                    s["recovery"]["state"],
                    self.config["services"][id]["tags"],
                    if s["sidecar"] == true { "sidecar" } else { "" }
                )
                .to_lowercase()
                .contains(&word.to_lowercase())
            }
        })
    }

    pub(super) fn visible_count(&self) -> usize {
        self.all_services().iter().filter(|s| self.visible(s)).count()
    }

    pub(super) fn services(&self) -> Vec<&Value> {
        let mut items: Vec<_> = self.all_services().iter().filter(|s| self.visible(s)).collect();
        // Stable sorting keeps configuration order within a tier by default. Explicit
        // batch operations still consume all_services() in declaration order.
        items.sort_by(|a, b| {
            priority(a).cmp(&priority(b)).then_with(|| {
                let by_name = || a["service_id"].as_str().cmp(&b["service_id"].as_str());
                match self.service_sort {
                    1 => by_name(),
                    2 => a["observed_liveness"].as_str().cmp(&b["observed_liveness"].as_str()).then_with(by_name),
                    _ => std::cmp::Ordering::Equal,
                }
            })
        });
        items
    }

    pub(super) fn filter_selection(&mut self) {
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !self.services().iter().any(|s| s["service_id"].as_str() == Some(id)))
        {
            self.selected = None;
            self.detail_scroll = 0;
            self.selection_initialized = true;
            self.notice("selected service is hidden by the filter; selection cleared (explicit marks retained)".into());
        }
    }

    pub(super) fn selected_svc(&self) -> Option<&Value> {
        let sel = self.selected.as_ref()?;
        self.all_services().iter().find(|s| s["service_id"].as_str() == Some(sel) && self.visible(s))
    }

    pub(super) fn sources(&self) -> Vec<String> {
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

    pub(super) fn current_source(&self) -> String {
        let s = self.sources();
        s.get(self.log_source_idx % s.len().max(1)).cloned().unwrap_or_default()
    }

    pub(super) fn targets(&self) -> Vec<String> {
        if !self.marked.is_empty() {
            return self
                .all_services()
                .iter()
                .filter_map(|s| s["service_id"].as_str())
                .filter(|id| self.marked.contains(*id))
                .map(String::from)
                .collect();
        }
        self.selected.clone().into_iter().collect()
    }

    pub(super) fn notice(&mut self, s: String) {
        self.notices.push_back((Instant::now(), s));
        while self.notices.len() > 3 {
            self.notices.pop_front();
        }
    }

    pub(super) fn post(&mut self, sender: &tokio::sync::mpsc::Sender<Cmd>, cmd: Cmd) -> bool {
        if sender.try_send(cmd).is_err() {
            self.notice("command queue unavailable; request not sent".into());
            return false;
        }
        true
    }

    pub(super) fn next_terminal_generation(&mut self) {
        self.term_generation += 1;
        self.term_lease = false;
        self.pending_resync = None;
        self.awaiting_snapshot = None;
        self.pending_resize = None;
    }

    pub(super) fn request_terminal_resize(&mut self, cmd: &tokio::sync::mpsc::Sender<Cmd>) {
        if self.term_lease {
            self.pending_resize = Some(self.term_generation);
            self.flush_terminal_updates(cmd);
        }
    }

    /// Retry even when a stalled tool sends no more frames. A resize uses the
    /// latest dimensions, and one resync suffices until its snapshot arrives.
    pub(super) fn flush_terminal_updates(&mut self, cmd: &tokio::sync::mpsc::Sender<Cmd>) {
        if self.pending_resync == Some(self.term_generation) && cmd.try_send(Cmd::TermSend(TermClientFrame::Resync)).is_ok() {
            self.pending_resync = None;
            self.awaiting_snapshot = Some(self.term_generation);
        }
        if self.pending_resize == Some(self.term_generation)
            && self.term_lease
            && cmd
                .try_send(Cmd::TermSend(TermClientFrame::Resize {
                    cols: self.size.0.saturating_sub(2),
                    rows: self.size.1.saturating_sub(5),
                }))
                .is_ok()
        {
            self.pending_resize = None;
        }
    }

    pub(super) fn apply(&mut self, m: Msg, cmd: &tokio::sync::mpsc::Sender<Cmd>) {
        match m {
            Msg::Snapshot(v) => {
                if self.browser.is_some() && self.snap["config_revision"] != v["config_revision"] {
                    self.browser = None;
                    self.notice("configuration changed; press c to reopen".into());
                }
                self.snap = v;
                self.stale = None;
                let ids: Vec<String> = self.services().iter().filter_map(|s| s["service_id"].as_str().map(String::from)).collect();
                // stable selection by service id; never silently move to a neighbour
                match &self.selected {
                    Some(s) if ids.contains(s) => {}
                    Some(s) => {
                        let s = s.clone();
                        self.notice(format!("selected service '{s}' no longer exists; selection cleared"));
                        self.browser = None;
                        self.selected = None;
                        self.detail_scroll = 0;
                    }
                    None if !self.selection_initialized => self.selected = ids.first().cloned(),
                    None => {}
                }
                self.selection_initialized = true;
                self.marked.retain(|m| {
                    self.snap["items"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|s| s["service_id"].as_str() == Some(m)))
                });
            }
            Msg::Config(v) => self.config = v,
            Msg::ConfigFile { generation, result } => {
                if generation == self.browse_generation
                    && let Some(browser) = &mut self.browser
                {
                    browser.apply(result);
                }
            }
            Msg::Session(v) => {
                // A concurrent poll may arrive before an acknowledged activity response.
                if v["last_activity_ms"].as_i64().unwrap_or(0) >= self.session["last_activity_ms"].as_i64().unwrap_or(0) {
                    self.session = v;
                }
            }
            Msg::SessionEnded(e) => self.session_ended = Some(e),
            Msg::Operation(v) => {
                // Completion remains visible without replacing the service table or logs.
                if v["phase"] == "terminal"
                    && self
                        .last_operation
                        .as_ref()
                        .is_none_or(|last| last["operation_id"] != v["operation_id"] || last["phase"] != "terminal")
                {
                    self.notice(format!(
                        "{} {}: {} (o: result)",
                        v["operation_id"].as_str().unwrap_or("operation"),
                        v["action"].as_str().unwrap_or(""),
                        v["outcome"].as_str().unwrap_or("unknown")
                    ));
                }
                self.last_operation = Some(v);
            }
            Msg::Disconnected(e) => {
                self.browser = None;
                self.stale = Some(e);
            }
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
                        self.pending_resync = None;
                        self.awaiting_snapshot = None;
                        if snapshot.invalid {
                            self.term_status = "terminal state invalid; detach and inspect the task".into();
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
                        } else if self.pending_resync != Some(generation) && self.awaiting_snapshot != Some(generation) {
                            self.pending_resync = Some(generation);
                            self.flush_terminal_updates(cmd);
                            self.notice("terminal delta out of sequence; resyncing".into());
                        }
                    }
                    TermFrame::Status { status, code } => {
                        self.term_finished = status != "running";
                        self.term_status = format!("{status} {}", code.map(|c| format!("(code {c})")).unwrap_or_default());
                    }
                    TermFrame::Lease { granted, owner, .. } => {
                        self.term_lease = granted;
                        if !granted {
                            self.pending_resize = None;
                            self.term_status = format!("observing (input held by {})", owner.unwrap_or_else(|| "nobody".into()));
                        } else {
                            self.term_status = "input lease held".into();
                            self.input_seq = 0;
                            self.request_terminal_resize(cmd);
                        }
                    }
                    TermFrame::Error { message } => self.notice(format!("terminal: {message}")),
                }
            }
            Msg::Plan { action, targets, params, plan } => {
                let expanded = plan["targets"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|x| x["service_id"].as_str().map(String::from)).collect())
                    .unwrap_or(targets);
                self.confirm = Some((action, expanded, params, plan));
                self.focus = Focus::Confirm;
            }
            Msg::TermClosed { generation, reason } => {
                if generation == self.term_generation {
                    if !self.term_finished {
                        self.term_status = format!("disconnected: {reason}");
                    }
                    self.next_terminal_generation();
                }
            }
        }
    }
}
