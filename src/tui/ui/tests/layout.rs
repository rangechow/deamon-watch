//! Layout and interaction regressions at real terminal sizes.
use super::*;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

fn frame(u: &mut Ui, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| u.draw(f)).unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buffer: &Buffer) -> Vec<String> {
    (0..buffer.area.height)
        .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn populated(u: &mut Ui) {
    for (i, s) in u.snap["items"].as_array_mut().unwrap().iter_mut().enumerate() {
        s["instance"] = json!({"pid":4242 + i});
        s["process"] = json!({"cpu_percent":12.5, "rss_bytes":134217728, "uptime_ms":90061000});
        s["hang"] = json!({"status":"pass", "confirmed_hung":false});
        s["desired_state"] = json!("running");
        s["recovery"] = json!({"state":"allowed"});
    }
    u.log_lines.push_back("business-log-message".into());
}

#[test]
fn full_width_table_sits_above_logs_and_shows_process_metrics() {
    for (width, height) in [(80, 24), (132, 36)] {
        let (mut u, _, _) = ui();
        populated(&mut u);
        let rows = lines(&frame(&mut u, width, height));
        println!("TUI preview ({width}x{height}):\n{}", rows.join("\n"));
        let header = rows.iter().position(|row| row.contains("NAME")).unwrap();
        let log = rows.iter().position(|row| row.contains("log: svc:b:actions")).unwrap();
        assert!(header < log);
        for label in ["NAME", "STATE", "PID", "CPU%", "MEM", "UPTIME", "CHECK"] {
            assert!(rows[header].contains(label), "missing {label}: {}", rows[header]);
        }
        let service = rows.iter().find(|row| row.contains("4242")).unwrap();
        for value in ["alive", "12.5%", "128.0 MiB", "1d 01:01", "ok"] {
            assert!(service.contains(value), "missing {value}: {service}");
        }
        assert!(rows[log + 1].contains("business-log-message"));
        assert_eq!(rows[header].chars().next(), Some('│'));
        assert_eq!(rows[header].chars().last(), Some('│'));
        assert_eq!(rows[log].chars().next(), Some('┌'));
        assert_eq!(rows[log].chars().last(), Some('┐'));
        assert!(!rows.iter().any(|row| row.contains("detail:")));
        if width == 132 {
            for label in ["INTENT", "RECOVERY", "OPERATION"] {
                assert!(rows[header].contains(label), "missing {label}: {}", rows[header]);
            }
        }
    }
}

#[test]
fn absent_metrics_use_placeholders_and_stale_observations_are_visible() {
    let (mut u, _, _) = ui();
    populated(&mut u);
    u.snap["items"][0]["process"] = Value::Null;
    u.snap["items"][0]["observation_fresh"] = json!(false);
    let buffer = frame(&mut u, 80, 24);
    let rows = lines(&buffer);
    let header = rows.iter().find(|row| row.contains("CPU%")).unwrap();
    let row = rows.iter().find(|row| row.contains("4242")).unwrap();
    for column in ["CPU%", "MEM", "UPTIME"] {
        let start = header[..header.find(column).unwrap()].chars().count();
        assert_eq!(row.chars().nth(start), Some('-'), "{column} must be unknown: {row}");
    }
    assert!(row.contains("alive*"), "{row}");
    assert!(rows.iter().any(|row| row.contains("* stale observation")));
    u.snap["items"][0]["process"] = json!({"cpu_percent":0.0, "rss_bytes":0, "uptime_ms":0});
    let rows = lines(&frame(&mut u, 80, 24));
    let row = rows.iter().find(|row| row.contains("4242")).unwrap();
    assert!(row.contains("0.0%") && row.contains("0.0 MiB") && row.contains("00:00:00"), "{row}");
}

#[test]
fn table_scrolls_selected_service_into_view_and_keeps_identity_on_resize_and_reorder() {
    let (mut u, tx, _) = ui();
    let ids: Vec<_> = (0..26).map(|i| format!("service-{i:02}")).collect();
    u.selected = None;
    u.selection_initialized = false;
    u.apply(Msg::Snapshot(state(&ids.iter().map(String::as_str).collect::<Vec<_>>())), &tx);
    for _ in 0..25 {
        u.on_key(key(KeyCode::Down), &tx);
    }
    for (width, height) in [(132, 36), (80, 24), (48, 12)] {
        let rows = lines(&frame(&mut u, width, height));
        let log_row = rows.iter().position(|row| row.contains("log:")).unwrap();
        assert!(rows[..log_row].iter().any(|row| row.contains("▶") && row.contains("service-25")), "{rows:#?}");
        assert!(u.table_state.offset() > 0);
        assert_eq!(u.selected.as_deref(), Some("service-25"));
        assert_eq!(u.current_source(), "svc:service-25:actions");
    }
    let reversed: Vec<_> = ids.iter().rev().map(String::as_str).collect();
    u.apply(Msg::Snapshot(state(&reversed)), &tx);
    let rows = lines(&frame(&mut u, 80, 24));
    assert!(rows.iter().any(|row| row.contains("▶") && row.contains("service-25")));
    assert_eq!(u.table_state.selected(), Some(0));
}

#[test]
fn detail_popup_scrolls_all_information_and_never_sends_service_control_keys() {
    let (mut u, tx, mut rx) = ui();
    u.snap["items"][0]["blockers"] = json!((0..60).map(|i| format!("reason-{i:02}")).collect::<Vec<_>>());
    u.marked.insert("a".into());
    u.log_source_idx = 1;
    let source = u.current_source();
    u.on_key(key(KeyCode::Enter), &tx);
    assert_eq!(u.focus, Focus::Detail);
    assert!(render(&mut u).contains("detail: b"));
    for control in ['r', 's', 'x', 'p', 'X'] {
        u.on_key(key(KeyCode::Char(control)), &tx);
    }
    assert!(rx.try_recv().is_err(), "popup input must not control a service");
    u.on_key(key(KeyCode::End), &tx);
    let rows = lines(&frame(&mut u, 48, 12));
    assert!(rows.iter().any(|row| row.contains("reason-59")), "{rows:#?}");
    u.on_key(key(KeyCode::Home), &tx);
    assert!(render(&mut u).contains("b ()  mode"));
    u.on_key(key(KeyCode::Esc), &tx);
    assert_eq!(u.focus, Focus::List);
    assert_eq!(u.selected.as_deref(), Some("b"));
    assert_eq!(u.targets(), ["a"]);
    assert_eq!(u.current_source(), source);
    assert!(!render(&mut u).contains("detail: b"));
    u.on_key(key(KeyCode::Char('?')), &tx);
    u.on_key(key(KeyCode::End), &tx);
    let rows = lines(&frame(&mut u, 80, 24));
    assert!(rows.iter().any(|row| row.contains("Tool view:")), "{rows:#?}");
}

#[test]
fn operation_updates_refresh_an_open_popup_without_stealing_other_views() {
    let (mut u, tx, _) = ui();
    u.on_key(key(KeyCode::Char('d')), &tx);
    for phase in ["running", "terminal"] {
        let operation = json!({"operation_id":"op-42", "action":"restart", "phase":phase, "outcome":"success"});
        u.apply(Msg::Operation(operation), &tx);
        assert_eq!(u.focus, Focus::Detail);
    }
    u.on_key(key(KeyCode::Char('o')), &tx);
    assert!(render(&mut u).contains("op-42 restart"));
    u.on_key(key(KeyCode::Char('o')), &tx);
    assert_eq!(u.focus, Focus::List);
    assert!(!render(&mut u).contains("operations / last result"));
}

#[test]
fn zoom_gives_height_to_logs_and_esc_restores_the_two_panes() {
    let (mut u, tx, _) = ui();
    populated(&mut u);
    for _ in 0..3 {
        u.on_key(key(KeyCode::Char('+')), &tx);
    }
    let rows = lines(&frame(&mut u, 80, 24));
    assert!(rows[2].contains("log:"));
    assert!(!rows.iter().any(|row| row.contains("NAME")));
    u.on_key(key(KeyCode::Esc), &tx);
    let rows = lines(&frame(&mut u, 80, 24));
    assert!(rows[2].contains("services"));
    assert_eq!(u.selected.as_deref(), Some("b"));
    assert_eq!(u.current_source(), "svc:b:actions");
}

#[test]
fn narrow_and_tiny_terminals_can_render_both_empty_and_populated_views() {
    let (mut u, tx, _) = ui();
    populated(&mut u);
    for (width, height) in [(1, 1), (8, 4), (32, 10), (50, 16)] {
        for focus in [Focus::List, Focus::Detail, Focus::Help, Focus::Operations] {
            u.focus = focus;
            frame(&mut u, width, height);
        }
    }
    u.apply(Msg::Snapshot(state(&[])), &tx);
    u.focus = Focus::List;
    assert!(render(&mut u).contains("services (empty project)"));
    u.on_key(key(KeyCode::Enter), &tx);
    assert!(render(&mut u).contains("no service selected"));
}
