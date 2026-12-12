use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn snapshot(revision: &str) -> Value {
    let mut s = state(&["b", "a"]);
    s["config_revision"] = json!(revision);
    s["items"][0]["config_sources"] = json!(["main", "extra"]);
    s
}

fn request(rx: &mut tokio::sync::mpsc::Receiver<Cmd>, expected_source: &str, expected_path: &str) -> u64 {
    let Cmd::Browse {
        service,
        source,
        path,
        generation,
        revision,
    } = rx.try_recv().unwrap()
    else {
        panic!("expected a config read")
    };
    assert_eq!(service, "b");
    assert_eq!(source, expected_source);
    assert_eq!(path, expected_path);
    assert_eq!(revision, "rev");
    generation
}

fn file(generation: u64, text: &str) -> Msg {
    Msg::ConfigFile {
        generation,
        result: Ok(json!({"kind":"file","root":"/conf/very-long-configuration-directory","text":text,"truncated":true})),
    }
}

#[test]
fn config_browser_preserves_service_targets_and_background_logs() {
    let (mut u, tx, mut rx) = ui();
    u.on_key(key(KeyCode::Char('c')), &tx);
    assert!(render(&mut u).contains("no config sources"));
    assert!(rx.try_recv().is_err());
    u.notices.clear();
    u.apply(Msg::Snapshot(snapshot("rev")), &tx);
    u.marked.insert("a".into());
    u.filter = Some("while browsing".into());
    u.log_wrap = true;
    u.on_key(key(KeyCode::Right), &tx);
    assert!(render(&mut u).contains("c Config"));
    let context = u.context();
    u.on_key(key(KeyCode::Char('c')), &tx);
    let generation = request(&mut rx, "main", "");
    let listing = json!({"kind":"directory", "root":"/conf", "entries":[
        {"directory":true, "name":"app"},
        {"directory":false, "name":"secret name.ini"}
    ]});
    u.apply(
        Msg::ConfigFile {
            generation,
            result: Ok(listing.clone()),
        },
        &tx,
    );
    assert!(render(&mut u).contains("▶ app/"));
    u.on_key(key(KeyCode::Down), &tx);
    assert!(render(&mut u).contains("▶ secret name.ini"));
    u.on_key(key(KeyCode::Enter), &tx);
    let generation = request(&mut rx, "main", "secret name.ini");
    u.apply(file(generation, "key=private"), &tx);
    assert!(render(&mut u).contains("key=private"));
    u.apply(
        Msg::Log {
            generation: u.log_generation,
            frame: json!({"type":"record","record":{"text":"while browsing"}}),
        },
        &tx,
    );
    for c in ['f', 'w', 'C', 's', 'r', 'x', 'L', 'p', 'X', ' ', 'm', '/'] {
        u.on_key(key(KeyCode::Char(c)), &tx);
    }
    assert_eq!(u.context(), context);
    assert!(rx.try_recv().is_err());
    u.on_key(key(KeyCode::Backspace), &tx);
    let generation = request(&mut rx, "main", "");
    u.apply(
        Msg::ConfigFile {
            generation,
            result: Ok(listing),
        },
        &tx,
    );
    assert!(render(&mut u).contains("▶ secret name.ini"));
    u.on_key(key(KeyCode::Esc), &tx);
    assert!(u.browser.is_none());
    assert!(render(&mut u).contains("detail: b"));
    u.on_key(key(KeyCode::Left), &tx);
    assert!(render(&mut u).contains("while browsing"));
    assert!(u.log_wrap);
    assert_eq!(u.targets(), ["a"]);
}

#[test]
fn config_browser_discards_stale_replies_and_clears_content_on_reload_or_disconnect() {
    let (mut u, tx, mut rx) = ui();
    u.apply(Msg::Snapshot(snapshot("rev")), &tx);
    u.on_key(key(KeyCode::Char('c')), &tx);
    let old = request(&mut rx, "main", "");
    u.on_key(key(KeyCode::Tab), &tx);
    let current = request(&mut rx, "extra", "");
    u.apply(file(current, "new-preview"), &tx);
    u.apply(file(old, "stale-preview"), &tx);
    let frame = render(&mut u);
    assert!(frame.contains("/conf/very-long-configuration-directory ") && !frame.contains("very-long-configuration-directory/"));
    assert!(frame.contains("config: b:extra 2/2") && frame.contains("new-preview") && !frame.contains("stale-preview"));
    u.on_key(key(KeyCode::Char('R')), &tx);
    let retry = request(&mut rx, "extra", "");
    u.apply(
        Msg::ConfigFile {
            generation: retry,
            result: Err("permission denied".into()),
        },
        &tx,
    );
    let frame = render(&mut u);
    assert!(frame.contains("permission denied") && !frame.contains("new-preview"));
    u.on_key(key(KeyCode::Esc), &tx);
    u.on_key(key(KeyCode::Char('c')), &tx);
    let reopened = request(&mut rx, "main", "");
    u.apply(file(retry, "old-preview"), &tx);
    assert!(!render(&mut u).contains("old-preview"));
    u.apply(file(reopened, "temporary"), &tx);
    u.apply(Msg::Snapshot(snapshot("rev")), &tx);
    assert!(render(&mut u).contains("temporary"));
    u.apply(Msg::Disconnected("lost".into()), &tx);
    assert!(!render(&mut u).contains("temporary"));
    u.apply(Msg::Snapshot(snapshot("rev")), &tx);
    u.on_key(key(KeyCode::Char('c')), &tx);
    let generation = request(&mut rx, "main", "");
    u.apply(Msg::Snapshot(snapshot("next")), &tx);
    u.apply(file(generation, "late-preview"), &tx);
    assert!(u.browser.is_none());
    assert!(!render(&mut u).contains("late-preview"));
}

#[test]
fn preview_handles_control_characters_wrapping_and_scrolling_beyond_u16() {
    let (mut u, tx, mut rx) = ui();
    u.apply(Msg::Snapshot(snapshot("rev")), &tx);
    u.on_key(key(KeyCode::Char('c')), &tx);
    let generation = request(&mut rx, "main", "");
    let text = format!("header\t= \\t\r\n\x1b[2J\n{}line-end\n{}last-line", "中文".repeat(64), "\n".repeat(70000));
    u.apply(file(generation, &text), &tx);
    let frame = render(&mut u);
    assert!(frame.contains("[truncated]") && frame.contains("header    = \\t") && frame.contains("line-end"));
    assert!(frame.contains("\\u{1b}[2J") && !frame.contains('\x1b'));
    assert!(!frame.contains("last-line"));
    u.on_key(key(KeyCode::End), &tx);
    assert!(render(&mut u).contains("last-line"));
    u.on_key(key(KeyCode::Home), &tx);
    for (w, h) in [(1, 1), (8, 4), (32, 10), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| u.draw(f)).unwrap();
    }
    assert!(render(&mut u).contains("header"));
}
