use super::{Focus, Panel, Ui};
use crate::terminal::TermClientFrame;
use crate::tui::background::Cmd;
use crate::tui::screen::key_bytes;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

impl Ui {
    pub(super) fn on_key(&mut self, k: KeyEvent, cmd: &tokio::sync::mpsc::Sender<Cmd>) -> Option<i32> {
        match self.focus {
            Focus::Help | Focus::About | Focus::Detail | Focus::Operations => {
                self.popup_key(k);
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
            Focus::ServiceFilter => {
                match k.code {
                    KeyCode::Esc => {
                        self.service_query.clear();
                        self.focus = Focus::List;
                    }
                    KeyCode::Enter => self.focus = Focus::List,
                    KeyCode::Backspace => {
                        self.service_query.pop();
                    }
                    KeyCode::Char(c) if !c.is_control() => self.service_query.push(c),
                    _ => {}
                }
                self.filter_selection();
                None
            }
            Focus::Menu => {
                self.menu_key(k, cmd);
                None
            }
            Focus::TaskForm => {
                self.form_key(k, cmd);
                None
            }
            Focus::Confirm => {
                if let (KeyCode::Char('y'), Some((a, t, params, p))) = (k.code, self.confirm.take()) {
                    if a == "end-session" {
                        return Some(10);
                    }
                    self.post(
                        cmd,
                        Cmd::Submit {
                            action: a,
                            targets: t,
                            params,
                            plan_id: p["plan_id"].as_str().map(String::from),
                        },
                    );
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
                        if !self.post(cmd, Cmd::Detach) {
                            return None;
                        }
                        self.next_terminal_generation();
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
                if let Some(bytes) = key_bytes(&k)
                    && self.post(
                        cmd,
                        Cmd::TermSend(TermClientFrame::Input {
                            seq: self.input_seq + 1,
                            data_b64: crate::terminal::encode_b64(&bytes),
                        }),
                    )
                {
                    self.input_seq += 1;
                }
                None
            }
            Focus::List => {
                let ids: Vec<String> = self.services().iter().filter_map(|s| s["service_id"].as_str().map(String::from)).collect();
                let pos = self.selected.as_ref().and_then(|s| ids.iter().position(|x| x == s));
                match k.code {
                    KeyCode::Char('q') => return Some(0),
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Some(0),
                    KeyCode::Char('?') | KeyCode::F(1) => self.open_popup(Focus::Help),
                    KeyCode::Char('A') => self.open_popup(Focus::About),
                    KeyCode::Char('+') | KeyCode::Char('=') => self.zoom = (self.zoom + 1).min(3),
                    KeyCode::Char('-') => {
                        self.zoom = self.zoom.saturating_sub(1);
                        if self.zoom == 0 && self.browser.is_none() {
                            self.filter_input.clear();
                        }
                    }
                    code if self.browser.is_some() => self.browser_key(code, cmd),
                    KeyCode::Char('c') => self.open_browser(cmd),
                    KeyCode::Enter | KeyCode::Char('d') => self.open_popup(Focus::Detail),
                    KeyCode::Left => self.panel = Panel::Logs,
                    KeyCode::Right => self.panel = Panel::Detail,
                    KeyCode::Char('v') => {
                        self.panel = match self.panel {
                            Panel::Logs => Panel::Detail,
                            Panel::Detail => Panel::Logs,
                        }
                    }
                    KeyCode::Down | KeyCode::Char('j') | KeyCode::Up | KeyCode::Char('k') => {
                        let next = match k.code {
                            KeyCode::Down | KeyCode::Char('j') => pos.map(|p| (p + 1).min(ids.len().saturating_sub(1))),
                            _ => pos.map(|p| p.saturating_sub(1)),
                        }
                        .unwrap_or(0);
                        let selected = ids.get(next).cloned();
                        if selected != self.selected {
                            self.selected = selected;
                            self.log_source_idx = 0;
                            self.detail_scroll = 0;
                        }
                    }
                    KeyCode::Char(' ') => {
                        if let Some(s) = &self.selected
                            && !self.marked.remove(s)
                        {
                            self.marked.insert(s.clone());
                        }
                    }
                    KeyCode::PageUp if self.panel == Panel::Detail => self.detail_scroll = self.detail_scroll.saturating_sub(self.detail_page),
                    KeyCode::PageDown if self.panel == Panel::Detail => self.detail_scroll = self.detail_scroll.saturating_add(self.detail_page),
                    KeyCode::Home if self.panel == Panel::Detail => self.detail_scroll = 0,
                    KeyCode::End if self.panel == Panel::Detail => self.detail_scroll = u16::MAX,
                    KeyCode::Tab if self.panel == Panel::Detail => self.panel = Panel::Logs,
                    KeyCode::Tab => self.log_source_idx += 1,
                    KeyCode::Char('f' | 'w' | 'C') if self.panel == Panel::Detail => {}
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
                    KeyCode::Char('o') => self.open_popup(Focus::Operations),
                    KeyCode::Char('/') => {
                        self.panel = Panel::Logs;
                        self.filter_input = self.filter.clone().unwrap_or_default();
                        self.focus = Focus::Filter;
                    }
                    KeyCode::Esc if self.panel == Panel::Detail => {
                        if self.zoom > 0 {
                            self.zoom = 0;
                        } else {
                            self.panel = Panel::Logs;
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
                        let action = match c {
                            's' => "start",
                            'x' => "stop",
                            'r' => "restart",
                            _ => "reload",
                        };
                        if let Some(reason) = self.action_reason(action) {
                            self.notice(reason);
                        } else {
                            self.preview(action.into(), self.targets(), Default::default(), cmd);
                        }
                    }
                    KeyCode::Char(c @ ('p' | 'P' | 'B')) => {
                        if let Some(reason) = self.action_reason("recovery") {
                            self.notice(reason);
                        } else {
                            let verb = match c {
                                'p' => "pause",
                                'P' => "resume",
                                _ => "reset",
                            };
                            self.post(
                                cmd,
                                Cmd::Recovery {
                                    verb: verb.into(),
                                    targets: self.targets(),
                                },
                            );
                        }
                    }
                    KeyCode::Char('X') => {
                        if self.read_only {
                            self.notice("read-only connection".into());
                            return None;
                        }
                        if let Some(tool) = self.selected_svc().filter(|s| s["operation"]["kind"] == "tool") {
                            let id = tool["operation"]["task_id"].as_str().unwrap_or_default();
                            self.confirm = Some((
                                format!("end-tool:{id}"),
                                vec![],
                                Default::default(),
                                serde_json::json!({"description":"End the tool owning this target and complete its cleanup. Business changes already made are not rolled back."}),
                            ));
                            self.focus = Focus::Confirm;
                            return None;
                        }
                        if let Some(op) = self.selected_svc().and_then(|s| s["operation"]["operation_id"].as_str().map(String::from)) {
                            self.post(cmd, Cmd::Cancel { op });
                        }
                    }
                    KeyCode::Char('g') => self.focus = Focus::ServiceFilter,
                    KeyCode::Char('S') => self.service_sort = (self.service_sort + 1) % 3,
                    KeyCode::Char('m') => self.open_menu("operations"),
                    KeyCode::Char('a') => self.open_menu("tasks"),
                    KeyCode::Char('t') => self.open_menu("start tools"),
                    KeyCode::Char('T') => self.open_menu("attach tools"),
                    KeyCode::Char('E') => self.open_menu("end tools"),
                    KeyCode::Char('Q') => self.confirm_end_session(),
                    _ => {}
                }
                None
            }
        }
    }
}
