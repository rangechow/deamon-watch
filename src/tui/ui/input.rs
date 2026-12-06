use super::{Focus, Ui};
use crate::terminal::TermClientFrame;
use crate::tui::background::Cmd;
use crate::tui::screen::key_bytes;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

impl Ui {
    pub(super) fn on_key(&mut self, k: KeyEvent, cmd: &tokio::sync::mpsc::UnboundedSender<Cmd>) -> Option<i32> {
        match self.focus {
            Focus::Help => {
                self.focus = Focus::List;
                None
            }
            Focus::Filter => {
                match k.code {
                    KeyCode::Esc => {
                        self.filter = None;
                        self.filter_input.clear();
                        self.zoom = 0;
                    }
                    KeyCode::Enter => {
                        let v = self.filter_input.trim().to_string();
                        self.filter = if v.is_empty() { None } else { Some(v) };
                    }
                    KeyCode::Backspace => {
                        self.filter_input.pop();
                        // live preview while typing
                        let v = self.filter_input.trim().to_string();
                        self.filter = if v.is_empty() { None } else { Some(v) };
                    }
                    KeyCode::Char(c) if !c.is_control() => {
                        self.filter_input.push(c);
                        let v = self.filter_input.trim().to_string();
                        self.filter = if v.is_empty() { None } else { Some(v) };
                    }
                    _ => {}
                }
                if k.code == KeyCode::Enter || k.code == KeyCode::Esc {
                    self.focus = Focus::List;
                }
                None
            }
            Focus::ToolPicker => {
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.focus = Focus::List,
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !self.tool_candidates.is_empty() {
                            self.tool_picker_idx = (self.tool_picker_idx + 1) % self.tool_candidates.len();
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        if !self.tool_candidates.is_empty() {
                            self.tool_picker_idx = (self.tool_picker_idx + self.tool_candidates.len() - 1) % self.tool_candidates.len();
                        }
                    }
                    KeyCode::Enter => {
                        if let Some((id, _, _)) = self.tool_candidates.get(self.tool_picker_idx).cloned() {
                            self.term_generation += 1;
                            self.term = None;
                            self.term_status = "connecting…".into();
                            self.term_task = Some(id.clone());
                            let _ = cmd.send(Cmd::Attach {
                                generation: self.term_generation,
                                task_id: id,
                                read_only: self.read_only,
                            });
                            self.focus = Focus::Tool;
                        } else {
                            self.focus = Focus::List;
                        }
                    }
                    _ => {}
                }
                None
            }
            Focus::Confirm => {
                if let (KeyCode::Char('y'), Some((a, t, p))) = (k.code, self.confirm.take()) {
                    let _ = cmd.send(Cmd::Submit {
                        action: a,
                        targets: t,
                        plan_id: p["plan_id"].as_str().map(String::from),
                    });
                } else {
                    self.confirm = None;
                    self.notice("cancelled".into());
                }
                self.focus = Focus::List;
                None
            }
            Focus::Tool => {
                // Ctrl-A then Esc returns; Ctrl-A Ctrl-A sends a literal Ctrl-A
                let ctrl_a = k.code == KeyCode::Char('a') && k.modifiers.contains(KeyModifiers::CONTROL);
                if self.ctrl_a {
                    self.ctrl_a = false;
                    if k.code == KeyCode::Esc {
                        let _ = cmd.send(Cmd::Detach);
                        self.focus = Focus::List;
                        self.term = None;
                        return None;
                    }
                    if !ctrl_a {
                        return None;
                    }
                } else if ctrl_a {
                    self.ctrl_a = true;
                    return None;
                }
                if !self.term_lease {
                    self.notice("read-only view: no input lease".into());
                    return None;
                }
                if let Some(bytes) = key_bytes(&k) {
                    self.input_seq += 1;
                    let _ = cmd.send(Cmd::TermSend(TermClientFrame::Input {
                        seq: self.input_seq,
                        data_b64: crate::terminal::encode_b64(&bytes),
                    }));
                }
                None
            }
            Focus::List => {
                let ids: Vec<String> = self.services().iter().filter_map(|s| s["service_id"].as_str().map(String::from)).collect();
                let pos = self.selected.as_ref().and_then(|s| ids.iter().position(|x| x == s));
                match k.code {
                    KeyCode::Char('q') => return Some(0),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Some(0),
                    KeyCode::Char('?') | KeyCode::F(1) => self.focus = Focus::Help,
                    KeyCode::Down | KeyCode::Char('j') => {
                        let p = pos.map(|p| (p + 1).min(ids.len().saturating_sub(1))).unwrap_or(0);
                        self.selected = ids.get(p).cloned();
                        self.log_source_idx = 0;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        let p = pos.map(|p| p.saturating_sub(1)).unwrap_or(0);
                        self.selected = ids.get(p).cloned();
                        self.log_source_idx = 0;
                    }
                    KeyCode::Char(' ') => {
                        if let Some(s) = &self.selected
                            && !self.marked.remove(s)
                        {
                            self.marked.insert(s.clone());
                        }
                    }
                    KeyCode::Tab => self.log_source_idx += 1,
                    KeyCode::Char('f') => {
                        self.log_paused = !self.log_paused;
                        if !self.log_paused {
                            self.log_scroll = 0;
                        }
                    }
                    KeyCode::Char('w') => self.log_wrap = !self.log_wrap,
                    KeyCode::Char('C') => self.log_lines.clear(),
                    KeyCode::PageUp => {
                        self.log_paused = true;
                        self.log_scroll += 10;
                    }
                    KeyCode::PageDown => self.log_scroll = self.log_scroll.saturating_sub(10),
                    KeyCode::Char('o') => self.show_ops = !self.show_ops,
                    KeyCode::Char('/') => {
                        self.filter_input = self.filter.clone().unwrap_or_default();
                        self.focus = Focus::Filter;
                    }
                    KeyCode::Char('+') | KeyCode::Char('=') => self.zoom = (self.zoom + 1).min(3),
                    KeyCode::Char('-') => {
                        self.zoom = self.zoom.saturating_sub(1);
                        if self.zoom == 0 {
                            self.filter_input.clear();
                        }
                    }
                    KeyCode::Esc => {
                        // one Esc clears the filter/zoom before anything else
                        if self.filter.is_some() || self.zoom > 0 {
                            self.filter = None;
                            self.filter_input.clear();
                            self.zoom = 0;
                        }
                    }
                    KeyCode::Char(c @ ('s' | 'x' | 'r' | 'L')) => {
                        if self.read_only {
                            self.notice("read-only connection: control actions are disabled".into());
                        } else {
                            let action = match c {
                                's' => "start",
                                'x' => "stop",
                                'r' => "restart",
                                _ => "reload",
                            };
                            let t = self.targets();
                            if t.is_empty() {
                                self.notice("no target selected".into());
                            } else {
                                // ask the manager for the authoritative impact first
                                let _ = cmd.send(Cmd::Plan {
                                    action: action.into(),
                                    targets: t,
                                });
                            }
                        }
                    }
                    KeyCode::Char(c @ ('p' | 'P' | 'B')) => {
                        if !self.read_only {
                            let verb = match c {
                                'p' => "pause",
                                'P' => "resume",
                                _ => "reset",
                            };
                            let _ = cmd.send(Cmd::Recovery {
                                verb: verb.into(),
                                targets: self.targets(),
                            });
                        }
                    }
                    KeyCode::Char('X') => {
                        if let Some(op) = self.selected_svc().and_then(|s| s["operation"]["operation_id"].as_str().map(String::from)) {
                            let _ = cmd.send(Cmd::Cancel { op });
                        }
                    }
                    KeyCode::Char('t') => {
                        if self.read_only {
                            self.notice("read-only connection cannot start tools".into());
                        } else if let Some(t) = self.snap["tools_declared"].as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) {
                            let _ = cmd.send(Cmd::StartTool { tool: t.to_string() });
                        } else {
                            self.notice("no tools declared".into());
                        }
                    }
                    KeyCode::Char('T') => {
                        // attach the most recent running tool task (listed by the manager)
                        let notice_tx = cmd.clone();
                        let _ = notice_tx;
                        self.term_generation += 1;
                        self.term = None;
                        self.term_status = "connecting…".into();
                        self.term_task = None;
                        let tasks = std::process::Command::new(std::env::current_exe().unwrap_or_default())
                            .args(["tool", "list", "--format", "json"])
                            .output()
                            .ok()
                            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
                        let running = tasks.and_then(|v| {
                            v["items"].as_array().and_then(|a| {
                                a.iter()
                                    .find(|t| t["status"]["state"] == "running")
                                    .and_then(|t| t["task_id"].as_str().map(String::from))
                            })
                        });
                        match running {
                            Some(id) => {
                                self.term_task = Some(id.clone());
                                let _ = cmd.send(Cmd::Attach {
                                    generation: self.term_generation,
                                    task_id: id,
                                    read_only: self.read_only,
                                });
                                self.focus = Focus::Tool;
                            }
                            None => self.notice("no running tool task (press t to start one)".into()),
                        }
                    }
                    _ => {}
                }
                None
            }
        }
    }
}
