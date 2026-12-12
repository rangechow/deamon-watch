//! Frontend lifecycle: reconnect manager-owned context; exiting a client preserves it.
use super::Ui;
use crate::client::Client;
use crate::tui::background::{Cmd, background};
use crate::tui::inbox;
use ratatui::crossterm::event::{self, Event};
use serde_json::json;
use std::time::{Duration, Instant};

pub fn run(project: Option<String>, read_only: bool) -> i32 {
    run_with_session(project, read_only, None)
}

pub fn run_with_session(project: Option<String>, read_only: bool, session_id: Option<String>) -> i32 {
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
    let result = rt.block_on(async {
        match session_id {
            Some(s) => client.get(&format!("/v1/frontend-sessions/{s}")).await,
            None => client.post("/v1/frontend-sessions", &json!({})).await.map(|(_, v)| v),
        }
    });
    let session = match result {
        Ok(v) => v["items"][0].clone(),
        Err(e) => {
            eprintln!("dw: cannot open frontend session: {e}");
            return e.exit_code();
        }
    };
    let sid = session["session_id"].as_str().unwrap_or_default().to_string();
    let (msg_tx, mut msg_rx) = inbox::channel();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel::<Cmd>(256);
    rt.spawn(background(client.clone(), msg_tx, cmd_rx, sid.clone()));
    let mut ui = Ui::new(project, read_only || session["read_only"] == true, session);
    ui.restore_context();
    let _ = cmd_tx.try_send(Cmd::Activity(ui.context()));
    let mut terminal = ratatui::init();
    ui.size = event_size();
    let mut last_source = String::new();
    let mut dirty = false;
    let mut last_activity = Instant::now() - Duration::from_secs(1);
    let code = loop {
        for m in msg_rx.batch() {
            ui.apply(m, &cmd_tx);
        }
        if ui.session_ended.is_some() {
            break 0;
        }
        ui.flush_terminal_updates(&cmd_tx);
        let src = ui.current_source();
        if src != last_source && !src.is_empty() {
            ui.log_generation += 1;
            ui.log_lines.clear();
            ui.log_scroll = 0;
            if cmd_tx
                .try_send(Cmd::Follow {
                    generation: ui.log_generation,
                    source: src.clone(),
                })
                .is_ok()
            {
                last_source = src;
            }
        }
        let _ = terminal.draw(|f| ui.draw(f));
        // This thread is the only sender. Leave keyboard events in the input
        // stream until we can forward the next key without losing its sequence.
        // Continue draining replies and redrawing while a terminal is stalled.
        if cmd_tx.capacity() == 0 && !cmd_tx.is_closed() {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if event::poll(Duration::from_millis(50)).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(k)) if k.kind == event::KeyEventKind::Press => {
                    dirty = true;
                    if let Some(code) = ui.on_key(k, &cmd_tx) {
                        break code;
                    }
                }
                Ok(Event::Resize(c, r)) => {
                    ui.size = (c, r);
                    ui.request_terminal_resize(&cmd_tx);
                }
                _ => {}
            }
        }
        // Only actual keyboard activity extends idle time. Polling and tool output do not.
        if dirty && last_activity.elapsed() >= Duration::from_millis(250) && cmd_tx.try_send(Cmd::Activity(ui.context())).is_ok() {
            last_activity = Instant::now();
            dirty = false;
        }
    };
    let _ = cmd_tx.try_send(Cmd::Detach);
    ratatui::restore();
    let result = if code == 10 {
        rt.block_on(client.delete(&format!("/v1/frontend-sessions/{sid}"))).map(|_| ())
    } else if ui.session_ended.is_none() {
        rt.block_on(client.post(&format!("/v1/frontend-sessions/{sid}/activity"), &json!({"context":ui.context()})))
            .map(|_| ())
    } else {
        Ok(())
    };
    if let Err(e) = result {
        eprintln!("dw: session update failed: {e}");
    }
    if let Some(reason) = ui.session_ended {
        eprintln!("frontend session ended: {reason}; tasks and tools continue");
    } else if code == 10 {
        eprintln!("frontend session {sid} ended; tasks and tools continue");
    } else {
        eprintln!("frontend session {sid} retained; reconnect with: dw tui --session {sid}");
    }
    rt.shutdown_timeout(Duration::from_secs(1));
    if code == 10 { 0 } else { code }
}
fn event_size() -> (u16, u16) {
    ratatui::crossterm::terminal::size().unwrap_or((80, 24))
}
