use super::*;
use crate::terminal::{TermClientFrame, TermFrame};
use crate::tui::background::Msg;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeMap;
mod config_browser;
mod layout;
fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}
fn session() -> Value {
    json!({"session_id":"fs-test","context":null,"last_activity_ms":10,"idle_deadline_ms":9999999999999i64,"max_deadline_ms":9999999999999i64})
}
fn state(ids: &[&str]) -> Value {
    json!({"items":ids.iter().map(|id|json!({"service_id":id,"included":true,"management":"managed","capabilities":["start","stop","restart"],"observed_liveness":"alive"})).collect::<Vec<_>>()})
}
fn ui() -> (Ui, tokio::sync::mpsc::Sender<Cmd>, tokio::sync::mpsc::Receiver<Cmd>) {
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let mut ui = Ui::new(Some("p".into()), false, session());
    ui.apply(Msg::Snapshot(state(&["b", "a"])), &tx);
    (ui, tx, rx)
}
fn confirm_action(u: &mut Ui, tx: &tokio::sync::mpsc::Sender<Cmd>, rx: &mut tokio::sync::mpsc::Receiver<Cmd>, action: &str) {
    let targets = u.targets();
    u.apply(
        Msg::Plan {
            action: action.into(),
            targets: targets.clone(),
            params: BTreeMap::new(),
            plan: json!({"plan_id":"p1"}),
        },
        tx,
    );
    u.on_key(key(KeyCode::Char('y')), tx);
    assert!(
        matches!(rx.try_recv().unwrap(), Cmd::Submit { action: submitted, targets: submitted_targets, .. } if submitted == action && submitted_targets == targets)
    );
}
fn render(u: &mut Ui) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
    terminal.draw(|frame| u.draw(frame)).unwrap();
    terminal.backend().buffer().content.iter().map(|c| c.symbol()).collect()
}
#[test]
fn detach_and_explicit_session_end_are_distinct() {
    let (mut u, tx, mut rx) = ui();
    assert_eq!(u.on_key(key(KeyCode::Char('q')), &tx), Some(0));
    assert!(rx.try_recv().is_err());
    assert_eq!(u.on_key(key(KeyCode::Char('Q')), &tx), None);
    assert_eq!(u.focus, Focus::Confirm);
    assert_eq!(u.on_key(key(KeyCode::Char('y')), &tx), Some(10));
    assert!(rx.try_recv().is_err());
}
#[test]
fn server_context_restores_selection_and_keeps_identity_through_reordering() {
    let (mut u, tx, _) = ui();
    u.selected = Some("a".into());
    u.marked.insert("b".into());
    u.log_source_idx = 2;
    u.panel = Panel::Detail;
    let mut s = session();
    s["context"] = u.context();
    let mut resumed = Ui::new(None, false, s);
    resumed.restore_context();
    resumed.apply(Msg::Snapshot(state(&["b", "a"])), &tx);
    assert_eq!(resumed.selected.as_deref(), Some("a"));
    assert_eq!(resumed.log_source_idx, 2);
    assert_eq!(resumed.panel, Panel::Detail);
    resumed.apply(Msg::Snapshot(state(&["a", "b"])), &tx);
    assert_eq!(resumed.selected.as_deref(), Some("a"));
    resumed.apply(Msg::Snapshot(state(&["b"])), &tx);
    assert!(resumed.selected.is_none());
    resumed.apply(Msg::Snapshot(state(&["b"])), &tx);
    assert!(resumed.selected.is_none(), "refresh must not silently select a neighbour");
}
#[test]
fn tool_menus_select_the_chosen_tool_and_task() {
    let (mut u, tx, mut rx) = ui();
    u.config = json!({"tools":{"alpha":{},"beta":{}}});
    u.on_key(key(KeyCode::Char('t')), &tx);
    u.on_key(key(KeyCode::Down), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(),Cmd::Plan { action,.. } if action=="tool:beta"));
    u.snap["running_tools"] =
        json!([{"task_id":"one","tool":"alpha","status":{"state":"running"}},{"task_id":"two","tool":"beta","status":{"state":"running"}}]);
    u.on_key(key(KeyCode::Char('T')), &tx);
    u.on_key(key(KeyCode::Down), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    assert!(matches!(rx.try_recv().unwrap(),Cmd::Attach { task_id,.. } if task_id=="two"));
    u.focus = Focus::List;
    u.on_key(key(KeyCode::Char('E')), &tx);
    u.on_key(key(KeyCode::Down), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    u.on_key(key(KeyCode::Char('y')), &tx);
    assert!(matches!(rx.try_recv().unwrap(),Cmd::Submit { action,.. } if action=="end-tool:two"));
}
#[test]
fn maintenance_form_freezes_targets_and_passes_declared_parameters() {
    let (mut u, tx, mut rx) = ui();
    u.config = json!({"actions":{"maintain":{"targets_from":"runtime","params":{"count":{"ty":"integer","required":true}}}}});
    u.marked.extend(["a".into(), "b".into()]);
    u.on_key(key(KeyCode::Char('a')), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    assert_eq!(u.form.as_ref().unwrap().fields[0].value, "b,a");
    u.apply(Msg::Snapshot(state(&["a", "b"])), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    u.on_key(key(KeyCode::Char('x')), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err(), "invalid integer must not submit");
    u.on_key(key(KeyCode::Backspace), &tx);
    u.on_key(key(KeyCode::Char('2')), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    match rx.try_recv().unwrap() {
        Cmd::Plan { action, targets, params } => {
            assert_eq!(action, "task:maintain");
            assert_eq!(targets, ["b", "a"]);
            assert_eq!(params["count"], "2");
        }
        other => panic!("unexpected {other:?}"),
    }
}
#[test]
fn confirmation_uses_expanded_preview_targets_even_after_selection_changes() {
    let (mut u, tx, mut rx) = ui();
    u.apply(
        Msg::Plan {
            action: "task:maintain".into(),
            targets: vec!["@all".into()],
            params: BTreeMap::new(),
            plan: json!({"plan_id":"p1","targets":[{"service_id":"b"},{"service_id":"a"}]}),
        },
        &tx,
    );
    u.selected = Some("new".into());
    u.marked.clear();
    u.on_key(key(KeyCode::Char('y')), &tx);
    assert!(matches!(rx.try_recv().unwrap(),Cmd::Submit { targets,plan_id,.. } if targets==["b","a"] && plan_id.as_deref()==Some("p1")));
}

#[test]
fn all_filter_uses_every_service_unless_an_explicit_all_group_exists() {
    let (mut u, _, _) = ui();
    u.service_query = "@all".into();
    assert!(u.services().into_iter().eq(u.all_services()));
    u.snap["groups"]["all"] = json!({"members": ["a"]});
    assert_eq!(u.services().iter().map(|s| s["service_id"].as_str().unwrap()).collect::<Vec<_>>(), ["a"]);
    u.snap["groups"]["all"] = json!({"members": []});
    assert!(u.services().is_empty());
}
#[test]
fn unavailable_actions_and_read_only_tools_do_not_send_commands() {
    let (mut u, tx, mut rx) = ui();
    u.on_key(key(KeyCode::Char('L')), &tx);
    assert!(rx.try_recv().is_err());
    assert!(u.notices.back().unwrap().1.contains("not configured"));
    u.read_only = true;
    u.config = json!({"tools":{"shell":{}}});
    u.on_key(key(KeyCode::Char('t')), &tx);
    u.on_key(key(KeyCode::Enter), &tx);
    assert!(rx.try_recv().is_err());
    assert!(u.notices.back().unwrap().1.contains("read-only"));
}
fn mismatched_delta(generation: u64) -> Msg {
    let delta = crate::terminal::ScreenDelta {
        task_id: "tool".into(),
        base_revision: 4,
        revision: 5,
        cols: 80,
        rows: 24,
        cursor: (0, 0),
        cursor_visible: true,
        alternate: false,
        changed: vec![],
    };
    Msg::Term {
        generation,
        frame: TermFrame::Delta { delta },
    }
}

fn lease(generation: u64, granted: bool) -> Msg {
    Msg::Term {
        generation,
        frame: TermFrame::Lease {
            granted,
            owner: Some("fs-test".into()),
            generation: 1,
        },
    }
}

#[test]
fn terminal_mismatch_requests_resync_and_lease_sets_actual_initial_size() {
    let (mut u, tx, mut rx) = ui();
    u.size = (132, 45);
    u.term_generation = 7;
    u.apply(mismatched_delta(7), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Resync)));
    u.apply(lease(7, true), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Resize { cols: 130, rows: 40 })));
}

#[test]
fn saturated_terminal_updates_retry_without_new_frames_and_coalesce_resizes() {
    let (mut u, _, _) = ui();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(Cmd::Activity(Value::Null)).unwrap();
    u.apply(mismatched_delta(0), &tx);
    u.apply(mismatched_delta(0), &tx);
    u.apply(lease(0, true), &tx);
    u.size = (154, 57);
    u.request_terminal_resize(&tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::Activity(_)));

    u.flush_terminal_updates(&tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Resync)));
    u.flush_terminal_updates(&tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Resize { cols: 152, rows: 52 })));
    u.apply(mismatched_delta(0), &tx);
    u.flush_terminal_updates(&tx);
    assert!(rx.try_recv().is_err(), "another delta cannot flood a pending resync");
}

#[test]
fn revoked_lease_and_old_attachment_never_replay_deferred_controls() {
    let (mut u, _, _) = ui();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    tx.try_send(Cmd::Activity(Value::Null)).unwrap();
    u.apply(lease(0, true), &tx);
    u.apply(lease(0, false), &tx);
    rx.try_recv().unwrap();
    u.flush_terminal_updates(&tx);
    assert!(rx.try_recv().is_err());

    tx.try_send(Cmd::Activity(Value::Null)).unwrap();
    u.apply(lease(0, true), &tx);
    u.apply(mismatched_delta(0), &tx);
    u.apply(
        Msg::TermClosed {
            generation: 0,
            reason: "gone".into(),
        },
        &tx,
    );
    rx.try_recv().unwrap();
    u.next_terminal_generation();
    u.apply(lease(0, true), &tx);
    u.apply(mismatched_delta(0), &tx);
    u.flush_terminal_updates(&tx);
    assert!(!u.term_lease);
    assert!(rx.try_recv().is_err());
    u.apply(mismatched_delta(u.term_generation), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Resync)));
}
#[test]
fn tool_focus_keeps_control_keys_out_of_service_actions() {
    let (mut u, tx, mut rx) = ui();
    u.focus = Focus::Tool;
    u.term_lease = true;
    u.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), &tx);
    assert!(matches!(rx.try_recv().unwrap(),Cmd::TermSend(TermClientFrame::Input { data_b64,.. }) if crate::terminal::decode_b64(&data_b64).unwrap()==[3]));
    u.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL), &tx);
    u.on_key(key(KeyCode::Esc), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::Detach));
    assert_eq!(u.focus, Focus::List);
}

#[test]
fn saturated_command_queue_never_advances_input_sequence_or_detaches_silently() {
    let (mut u, _, _) = ui();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    u.focus = Focus::Tool;
    u.term_lease = true;
    u.on_key(key(KeyCode::Char('a')), &tx);
    u.on_key(key(KeyCode::Char('b')), &tx);
    assert_eq!(u.input_seq, 1);
    assert!(u.notices.back().unwrap().1.contains("not sent"));
    u.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL), &tx);
    u.on_key(key(KeyCode::Esc), &tx);
    assert_eq!(u.focus, Focus::Tool);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Input { seq: 1, .. })));
    u.on_key(key(KeyCode::Char('b')), &tx);
    assert!(matches!(rx.try_recv().unwrap(), Cmd::TermSend(TermClientFrame::Input { seq: 2, .. })));
}

#[test]
fn filtering_and_sorting_do_not_silently_replace_selected_or_marked_targets() {
    let (mut u, tx, _) = ui();
    u.selected = Some("b".into());
    u.marked.extend(["b".into(), "a".into()]);
    u.on_key(key(KeyCode::Char('S')), &tx);
    assert_eq!(u.selected.as_deref(), Some("b"));
    assert_eq!(u.targets(), ["b", "a"], "display sorting must not reorder the configured target list");
    u.snap["groups"] = json!({"one":{"members":["a"]}});
    u.service_query = "@one".into();
    u.filter_selection();
    assert!(u.selected.is_none());
    assert_eq!(u.services().len(), 1);
    assert_eq!(u.services()[0]["service_id"], "a");
    assert_eq!(u.targets(), ["b", "a"], "filtering preserves only already explicit marks");
}

#[test]
fn terminal_result_arriving_before_first_draw_is_visible_on_the_first_frame() {
    for outcome in ["success", "failed"] {
        let (mut u, tx, mut rx) = ui();
        confirm_action(&mut u, &tx, &mut rx, "task:instant");
        u.apply(
            Msg::Operation(json!({
                "operation_id":"instant-task", "action":"task:instant", "source":"manual", "phase":"terminal", "outcome":outcome,
                "targets":[{"service_id":"b"}], "items":[{"service_id":"b", "phase":"terminal", "outcome":outcome}]
            })),
            &tx,
        );
        let text = render(&mut u);
        assert!(text.contains("instant-task"), "{text}");
        assert!(text.contains(outcome), "{text}");
        assert!(!text.contains("no active operations"), "{text}");
    }
}

#[test]
fn selecting_another_service_after_restart_keeps_live_table_and_logs() {
    for navigation in [KeyCode::Down, KeyCode::Char('j'), KeyCode::Up, KeyCode::Char('k')] {
        for phase in ["running", "terminal"] {
            let (mut u, tx, mut rx) = ui();
            let (original, selected) = if matches!(navigation, KeyCode::Up | KeyCode::Char('k')) {
                ("a", "b")
            } else {
                ("b", "a")
            };
            u.selected = Some(original.into());
            u.marked.insert(original.into());
            confirm_action(&mut u, &tx, &mut rx, "restart");
            u.apply(
                Msg::Operation(json!({
                    "operation_id":"op-restart", "action":"restart", "source":"manual", "phase":phase,
                    "targets":[{"service_id":original}]
                })),
                &tx,
            );
            assert_eq!(u.focus, Focus::List);
            u.on_key(key(navigation), &tx);
            assert_eq!(u.selected.as_deref(), Some(selected));
            assert_eq!(u.targets(), [original], "navigation must preserve explicit batch marks");
            assert_eq!(u.current_source(), format!("svc:{selected}:actions"));
            let mut snapshot = state(&["b", "a"]);
            let service = snapshot["items"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|s| s["service_id"] == selected)
                .unwrap();
            service["observed_liveness"] = json!("absent");
            service["instance"] = json!({"pid":4242});
            u.apply(Msg::Snapshot(snapshot), &tx);
            let text = render(&mut u);
            assert!(text.contains("NAME") && text.contains("STATE"), "{text}");
            assert!(text.contains("absent") && text.contains("4242"), "{text}");
            assert!(!text.contains("operations / last result"), "{text}");
            assert!(rx.try_recv().is_err(), "navigation must not submit another operation");
            u.on_key(key(KeyCode::Char('o')), &tx);
            assert!(render(&mut u).contains("op-restart"), "the previous operation must remain accessible");
            u.on_key(key(KeyCode::Esc), &tx);
            u.on_key(key(KeyCode::Enter), &tx);
            let text = render(&mut u);
            assert!(text.contains(&format!("{selected} ()  mode")), "{text}");
            assert!(text.contains("liveness absent  pid 4242"), "{text}");
        }
    }
}

#[test]
fn delayed_operation_updates_respect_navigation_and_manual_view_changes() {
    for choice in [KeyCode::Down, KeyCode::Char('o')] {
        let (mut u, tx, mut rx) = ui();
        confirm_action(&mut u, &tx, &mut rx, "restart");
        assert_eq!(u.focus, Focus::List, "submission keeps the table and logs visible");
        u.on_key(key(choice), &tx);
        if choice == KeyCode::Char('o') {
            u.on_key(key(KeyCode::Esc), &tx);
        }
        for (phase, outcome) in [("running", "pending"), ("terminal", "success")] {
            u.apply(
                Msg::Operation(json!({
                    "operation_id":"op-delayed", "action":"restart", "source":"manual", "phase":phase, "outcome":outcome,
                    "targets":[{"service_id":"b"}]
                })),
                &tx,
            );
            assert_eq!(u.focus, Focus::List, "a late {phase} response must not reopen the operation view");
            assert!(!render(&mut u).contains("operations / last result"));
        }
        u.on_key(key(KeyCode::Char('o')), &tx);
        let text = render(&mut u);
        assert!(text.contains("op-delayed restart manual success b"), "{text}");
    }
}
