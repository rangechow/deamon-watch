use super::screen::{key_bytes, render_screen};
use crate::client::{Client, ClientError};
use crate::terminal::{ScreenSnapshot, TermClientFrame, TermFrame};
use futures_util::{SinkExt, StreamExt};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Style};
use ratatui::widgets::Paragraph;
use serde_json::json;
use std::time::Duration;

/// `dw tool attach`: full-screen view of one tool terminal using the same protocol.
pub async fn attach_cli(client: &Client, task_id: &str, read_only: bool) -> i32 {
    if unsafe { libc::isatty(0) } != 1 {
        eprintln!("dw: tool attach requires an interactive terminal");
        return 2;
    }
    let session = if read_only {
        None
    } else {
        match client.post("/v1/frontend-sessions", &json!({})).await {
            Ok((_, v)) => v["items"][0]["session_id"].as_str().map(String::from),
            Err(e) => {
                eprintln!("dw: cannot establish frontend session: {e}");
                return e.exit_code();
            }
        }
    };
    let path = format!(
        "/v1/tools/{task_id}/attach{}",
        session.as_ref().map(|s| format!("?session_id={s}")).unwrap_or_default()
    );
    let ws = match client.ws(&path).await {
        Ok(w) => w,
        Err(e) => {
            eprintln!("dw: {e}");
            return e.exit_code();
        }
    };
    let (mut w, mut r) = ws.split();
    if !read_only {
        let _ = w
            .send(tokio_tungstenite::tungstenite::Message::Text(
                serde_json::to_string(&TermClientFrame::AcquireLease).unwrap().into(),
            ))
            .await;
    }
    let (ktx, mut krx) = tokio::sync::mpsc::channel::<Event>(128);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let st2 = stop.clone();
    let mut terminal = ratatui::init();
    let reader = std::thread::spawn(move || {
        while !st2.load(std::sync::atomic::Ordering::Relaxed) {
            if event::poll(Duration::from_millis(100)).unwrap_or(false)
                && let Ok(e) = event::read()
                && ktx.blocking_send(e).is_err()
            {
                break;
            }
        }
    });
    let mut snap: Option<ScreenSnapshot> = None;
    let mut status = String::from("attached");
    let mut lease = false;
    let mut ctrl_a = false;
    let mut seq = 0u64;
    let mut code = 0;
    let mut completed = false;
    loop {
        let _ = terminal.draw(|f| {
            let a = f.area();
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(a);
            if let Some(t) = &snap {
                render_screen(f, rows[0], t);
            }
            f.render_widget(
                Paragraph::new(format!(
                    " {task_id} │ {status} │ {} │ Ctrl-A Esc: detach (tool keeps running)",
                    if lease { "input" } else { "view only" }
                ))
                .style(Style::default().bg(Color::DarkGray)),
                rows[1],
            );
        });
        tokio::select! {
            m = r.next() => match m {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                    match serde_json::from_str::<TermFrame>(&t) {
                        Ok(TermFrame::Snapshot { snapshot }) => snap = Some(snapshot),
                        Ok(TermFrame::Delta { delta }) => {
                            let ok = snap.as_ref().map(|s| s.revision == delta.base_revision).unwrap_or(false);
                            if ok {
                                let s = snap.as_mut().unwrap();
                                if delta.rows != s.rows || delta.cols != s.cols { s.lines.resize(delta.rows as usize, vec![]); s.rows = delta.rows; s.cols = delta.cols; }
                                for (row, cells) in delta.changed { if let Some(l) = s.lines.get_mut(row as usize) { *l = cells; } }
                                s.cursor = delta.cursor; s.cursor_visible = delta.cursor_visible; s.alternate = delta.alternate; s.revision = delta.revision;
                            } else {
                                let _ = w.send(tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&TermClientFrame::Resync).unwrap().into())).await;
                            }
                        }
                        Ok(TermFrame::Status { status: s, code: c }) => {
                            completed = s != "running";
                            code = if c == Some(0) { 0 } else { 1 };
                            status = format!("{s} {}", c.map(|c| format!("code {c}")).unwrap_or_default());
                        }
                        Ok(TermFrame::Lease { granted, owner, .. }) => {
                            lease = granted;
                            if granted {
                                seq = 0;
                                let (cols, rows) = ratatui::crossterm::terminal::size().unwrap_or((80, 24));
                                let _ = w.send(tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&TermClientFrame::Resize { cols, rows:rows.saturating_sub(1) }).unwrap().into())).await;
                            } else { status = format!("input held by {}", owner.unwrap_or_default()); }
                        }
                        Ok(TermFrame::Error { message }) => status = message,
                        Err(_) => {}
                    }
                }
                Some(Ok(_)) => {}
                _ => { if !completed { status = "connection lost; tool result unknown".into(); code = 6; } break; }
            },
            e = krx.recv() => {
                let Some(e) = e else { break };
                match e {
                    Event::Key(k) if k.kind == event::KeyEventKind::Press => {
                        let is_ca = k.code == KeyCode::Char('a') && k.modifiers.contains(KeyModifiers::CONTROL);
                        if ctrl_a {
                            ctrl_a = false;
                            if k.code == KeyCode::Esc { break; }
                            if !is_ca { continue; }
                        } else if is_ca { ctrl_a = true; continue; }
                        if lease
                            && let Some(b) = key_bytes(&k) {
                                seq += 1;
                                let _ = w.send(tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&TermClientFrame::Input { seq, data_b64: crate::terminal::encode_b64(&b) }).unwrap().into())).await;
                            }
                    }
                    Event::Resize(c, rws) if lease => {
                        let _ = w.send(tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&TermClientFrame::Resize { cols: c, rows: rws.saturating_sub(1) }).unwrap().into())).await;
                    }
                    _ => {}
                }
            }
        }
    }
    let _ = w
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(&TermClientFrame::ReleaseLease).unwrap().into(),
        ))
        .await;
    let _ = w.close().await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    krx.close(); // wake a key reader applying backpressure on a full queue
    let _ = reader.join();
    ratatui::restore();
    if let Some(s) = session {
        eprintln!("frontend session {s} retained; reconnect with: dw tui --session {s}");
    }
    eprintln!("detached from {task_id} ({status}); detaching does not stop the tool");
    let _ = ClientError::Connect(String::new());
    code
}
