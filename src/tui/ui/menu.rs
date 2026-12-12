//! Declared command menus and maintenance forms. Selection freezes targets before preview.
use super::{Cmd, Focus, Ui};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Sender = tokio::sync::mpsc::Sender<Cmd>;
#[derive(Clone)]
pub(super) enum Choice {
    Service(String),
    Recovery(String),
    Task(String),
    StartTool(String),
    Attach(String),
    StopTool(String),
    EndSession,
}
#[derive(Clone)]
pub(super) struct MenuItem {
    pub label: String,
    pub disabled: Option<String>,
    pub choice: Choice,
}
pub(super) struct Field {
    pub name: String,
    pub value: String,
    pub spec: Value,
}
pub(super) struct TaskForm {
    pub name: String,
    pub fields: Vec<Field>,
    pub index: usize,
    pub targets: Vec<String>,
    pub runtime: bool,
}

impl Ui {
    pub(super) fn context(&self) -> Value {
        json!({"selected":self.selected,"marked":self.marked,"panel":self.panel,"log_source_idx":self.log_source_idx,"filter":self.filter,"zoom":self.zoom,"tool_task":self.term_task,"service_query":self.service_query,"service_sort":self.service_sort})
    }
    pub(super) fn restore_context(&mut self) {
        let c = &self.session["context"];
        self.selected = c["selected"].as_str().map(String::from);
        self.selection_initialized = self.selected.is_some();
        self.marked = c["marked"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        self.panel = serde_json::from_value(c["panel"].clone()).unwrap_or_default();
        self.log_source_idx = c["log_source_idx"].as_u64().unwrap_or(0) as usize;
        self.filter = c["filter"].as_str().map(String::from);
        self.zoom = c["zoom"].as_u64().unwrap_or(0).min(3) as u8;
        self.term_task = c["tool_task"].as_str().map(String::from);
        self.service_query = c["service_query"].as_str().unwrap_or("").into();
        self.service_sort = c["service_sort"].as_u64().unwrap_or(0).min(2) as u8;
    }
    fn control_reason(&self) -> Option<String> {
        if self.read_only {
            Some("read-only connection".into())
        } else if self.stale.is_some() {
            Some("manager disconnected; state is stale".into())
        } else if self.session_ended.is_some() {
            Some("frontend session ended".into())
        } else {
            None
        }
    }
    pub(super) fn action_reason(&self, action: &str) -> Option<String> {
        if let Some(r) = self.control_reason() {
            return Some(r);
        }
        let targets = self.targets();
        if targets.is_empty() {
            return Some("select a target first".into());
        }
        for id in targets {
            let Some(s) = self.all_services().iter().find(|s| s["service_id"] == id) else {
                return Some(format!("{id}: target no longer exists"));
            };
            if s["included"] != true {
                return Some(format!("{id}: not included in management"));
            }
            if s["management"] == "observe" {
                return Some(format!("{id}: observe-only service"));
            }
            if matches!(action, "start" | "stop" | "restart" | "reload") && !s["capabilities"].as_array().is_some_and(|a| a.iter().any(|v| v == action)) {
                return Some(format!("{id}: {action} is not configured"));
            }
        }
        None
    }
    pub(super) fn open_menu(&mut self, kind: &str) {
        let mut items = vec![];
        if kind == "operations" {
            for a in ["start", "stop", "restart", "reload"] {
                items.push(MenuItem {
                    label: a.into(),
                    disabled: self.action_reason(a),
                    choice: Choice::Service(a.into()),
                });
            }
            for a in ["pause", "resume", "reset", "retry-cleanup"] {
                items.push(MenuItem {
                    label: format!("recovery {a}"),
                    disabled: self.action_reason(a),
                    choice: Choice::Recovery(a.into()),
                });
            }
        }
        if kind == "operations" || kind == "tasks" {
            for name in self.config["actions"].as_object().into_iter().flat_map(|m| m.keys()) {
                items.push(MenuItem {
                    label: format!("maintenance: {name}"),
                    disabled: self.control_reason(),
                    choice: Choice::Task(name.clone()),
                });
            }
        }
        if kind == "operations" || kind == "start tools" {
            for name in self.config["tools"].as_object().into_iter().flat_map(|m| m.keys()) {
                items.push(MenuItem {
                    label: format!("start tool: {name}"),
                    disabled: self.control_reason(),
                    choice: Choice::StartTool(name.clone()),
                });
            }
        }
        if matches!(kind, "attach tools" | "end tools") {
            for t in self.snap["running_tools"].as_array().into_iter().flatten() {
                let Some(id) = t["task_id"].as_str() else { continue };
                let end = kind == "end tools";
                items.push(MenuItem {
                    label: format!(
                        "{} {} ({})",
                        t["tool"].as_str().unwrap_or(""),
                        id,
                        t["status"]["state"].as_str().unwrap_or("unknown")
                    ),
                    disabled: if end { self.control_reason() } else { None },
                    choice: if end { Choice::StopTool(id.into()) } else { Choice::Attach(id.into()) },
                });
            }
        }
        if kind == "operations" {
            items.push(MenuItem {
                label: "end this frontend session (tasks continue)".into(),
                disabled: None,
                choice: Choice::EndSession,
            });
        }
        if items.is_empty() {
            self.notice(format!("no {kind} available"));
            return;
        }
        self.menu = items;
        self.menu_title = kind.into();
        self.menu_index = 0;
        self.focus = Focus::Menu;
    }
    pub(super) fn menu_key(&mut self, k: KeyEvent, cmd: &Sender) {
        match k.code {
            KeyCode::Esc => self.focus = Focus::List,
            KeyCode::Down | KeyCode::Char('j') => self.menu_index = (self.menu_index + 1) % self.menu.len().max(1),
            KeyCode::Up | KeyCode::Char('k') => self.menu_index = (self.menu_index + self.menu.len().max(1) - 1) % self.menu.len().max(1),
            KeyCode::Enter => {
                if let Some(item) = self.menu.get(self.menu_index).cloned() {
                    if let Some(r) = item.disabled {
                        self.notice(r);
                        return;
                    }
                    self.focus = Focus::List;
                    match item.choice {
                        Choice::Service(action) => self.preview(action, self.targets(), BTreeMap::new(), cmd),
                        Choice::Recovery(verb) => {
                            self.post(cmd, Cmd::Recovery { verb, targets: self.targets() });
                        }
                        Choice::Task(name) => self.open_task(name, cmd),
                        Choice::StartTool(name) => self.preview(format!("tool:{name}"), vec![], BTreeMap::new(), cmd),
                        Choice::Attach(id) => self.attach(id, cmd),
                        Choice::StopTool(id) => {
                            self.confirm = Some((
                                format!("end-tool:{id}"),
                                vec![],
                                BTreeMap::new(),
                                json!({"description":"End this tool and its necessary cleanup. Already performed business changes are not rolled back."}),
                            ));
                            self.focus = Focus::Confirm;
                        }
                        Choice::EndSession => self.confirm_end_session(),
                    }
                }
            }
            _ => {}
        }
    }
    pub(super) fn preview(&mut self, action: String, targets: Vec<String>, params: BTreeMap<String, String>, cmd: &Sender) {
        self.post(cmd, Cmd::Plan { action, targets, params });
    }
    pub(super) fn confirm_end_session(&mut self) {
        self.confirm = Some((
            "end-session".into(),
            vec![],
            BTreeMap::new(),
            json!({"description":"End only this frontend session. Manager, business operations and tools continue."}),
        ));
        self.focus = Focus::Confirm;
    }
    fn attach(&mut self, id: String, cmd: &Sender) {
        self.next_terminal_generation();
        self.term = None;
        self.input_seq = 0;
        self.term_status = "connecting…".into();
        self.term_finished = false;
        self.term_task = Some(id.clone());
        if self.post(
            cmd,
            Cmd::Attach {
                generation: self.term_generation,
                task_id: id,
                read_only: self.read_only,
            },
        ) {
            self.focus = Focus::Tool;
        }
    }
    fn open_task(&mut self, name: String, cmd: &Sender) {
        let action = &self.config["actions"][&name];
        let runtime = action["targets_from"] == "runtime";
        let targets = if runtime {
            self.targets()
        } else {
            action["targets"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                .unwrap_or_default()
        };
        let mut fields = vec![];
        if runtime {
            fields.push(Field {
                name: "targets (service or @group, comma separated)".into(),
                value: targets.join(","),
                spec: json!({"required":true}),
            });
        }
        for (key, spec) in action["params"].as_object().into_iter().flatten() {
            fields.push(Field {
                name: key.clone(),
                value: String::new(),
                spec: spec.clone(),
            });
        }
        if fields.is_empty() {
            self.preview(format!("task:{name}"), targets, BTreeMap::new(), cmd);
            return;
        }
        self.form = Some(TaskForm {
            name,
            fields,
            index: 0,
            targets,
            runtime,
        });
        self.focus = Focus::TaskForm;
    }
    pub(super) fn form_key(&mut self, k: KeyEvent, cmd: &Sender) {
        if k.code == KeyCode::Esc {
            self.form = None;
            self.focus = Focus::List;
            return;
        }
        let Some(f) = self.form.as_mut() else {
            return;
        };
        match k.code {
            KeyCode::BackTab | KeyCode::Up => f.index = f.index.saturating_sub(1),
            KeyCode::Tab | KeyCode::Down => f.index = (f.index + 1).min(f.fields.len() - 1),
            KeyCode::Backspace => {
                f.fields[f.index].value.pop();
            }
            KeyCode::Char(c) if !c.is_control() => f.fields[f.index].value.push(c),
            KeyCode::Enter => {
                if f.index + 1 < f.fields.len() {
                    f.index += 1;
                    return;
                }
                if let Some(reason) = f.validate() {
                    self.notice(reason);
                    return;
                }
                let f = self.form.take().unwrap();
                let targets = if f.runtime {
                    f.fields[0]
                        .value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect()
                } else {
                    f.targets
                };
                let params = f
                    .fields
                    .into_iter()
                    .skip(usize::from(f.runtime))
                    .filter(|x| !x.value.is_empty())
                    .map(|x| (x.name, x.value))
                    .collect();
                self.focus = Focus::List;
                self.preview(format!("task:{}", f.name), targets, params, cmd);
            }
            _ => {}
        }
    }
}
impl TaskForm {
    fn validate(&self) -> Option<String> {
        for f in &self.fields {
            if f.spec["required"] == true && f.value.trim().is_empty() {
                return Some(format!("{} is required", f.name));
            }
            if f.value.is_empty() {
                continue;
            }
            let valid = match f.spec["ty"].as_str() {
                Some("integer") => f.value.parse::<i64>().is_ok(),
                Some("bool") => matches!(f.value.as_str(), "true" | "false"),
                _ => true,
            };
            if !valid {
                return Some(format!("{}: expected {}", f.name, f.spec["ty"]));
            }
            if let Some(allowed) = f.spec["allowed"].as_array().filter(|a| !a.is_empty())
                && !allowed.iter().any(|v| v.as_str() == Some(&f.value))
            {
                return Some(format!("{}: choose one of {}", f.name, f.spec["allowed"]));
            }
        }
        None
    }
}
