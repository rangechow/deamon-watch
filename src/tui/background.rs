use crate::client::Client;
use crate::terminal::{TermClientFrame, TermFrame};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::mpsc;
use std::time::Duration;

pub(super) enum Msg {
    Snapshot(Value),
    Disconnected(String),
    Log { generation: u64, frame: Value },
    Notice(String),
    Term { generation: u64, frame: TermFrame },
    TermClosed { generation: u64, reason: String },
    Plan { action: String, targets: Vec<String>, plan: Value },
}

pub(super) enum Cmd {
    Plan {
        action: String,
        targets: Vec<String>,
    },
    Submit {
        action: String,
        targets: Vec<String>,
        plan_id: Option<String>,
    },
    Recovery {
        verb: String,
        targets: Vec<String>,
    },
    Follow {
        generation: u64,
        source: String,
    },
    StartTool {
        tool: String,
    },
    Attach {
        generation: u64,
        task_id: String,
        read_only: bool,
    },
    TermSend(TermClientFrame),
    Detach,
    Cancel {
        op: String,
    },
}

pub(super) async fn background(client: Client, tx: mpsc::Sender<Msg>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>, session: Option<String>) {
    // state polling with long-poll on view_revision
    let (c2, tx2) = (client.clone(), tx.clone());
    tokio::spawn(async move {
        let mut rev: u64 = 0;
        loop {
            match c2.get(&format!("/v1/services?after_view_revision={rev}&wait_ms=2000")).await {
                Ok(v) => {
                    rev = v["view_revision"].as_str().and_then(|s| s.parse().ok()).unwrap_or(rev);
                    if tx2.send(Msg::Snapshot(v)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx2.send(Msg::Disconnected(e.to_string()));
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    });
    let mut log_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut term_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut term_tx: Option<tokio::sync::mpsc::UnboundedSender<TermClientFrame>> = None;
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Follow { generation, source } => {
                if let Some(t) = log_task.take() {
                    t.abort();
                }
                let (c, tx) = (client.clone(), tx.clone());
                log_task = Some(tokio::spawn(async move {
                    let path = format!("/v1/logs/{}?tail=300&follow=true", crate::cli::urlencode(&source));
                    let r = c.stream(&path, |f| tx.send(Msg::Log { generation, frame: f }).is_ok()).await;
                    if let Err(e) = r {
                        let _ = tx.send(Msg::Log {
                            generation,
                            frame: json!({"type": "error", "message": e.to_string()}),
                        });
                    }
                }));
            }
            Cmd::Plan { action, targets } => match client.post("/v1/plans", &json!({"action": action, "targets": targets})).await {
                Ok((_, p)) => {
                    let _ = tx.send(Msg::Plan {
                        action,
                        targets,
                        plan: p["plan"].clone(),
                    });
                }
                Err(e) => {
                    let _ = tx.send(Msg::Notice(format!("{action}: cannot preview: {e}")));
                }
            },
            Cmd::Submit { action, targets, plan_id } => {
                // plan_id binds the submission to the impact the user just confirmed
                let body = json!({"request_id": client.new_request_id(), "project_id": client.hello["project_id"], "manager_run_id": client.run_id(), "action": action, "targets": targets, "origin_session_id": session, "confirmed_plan_id": plan_id});
                let m = match client.post("/v1/operations", &body).await {
                    Ok((_, v)) => format!("{action}: {} {}", v["outcome"].as_str().unwrap_or(""), v["operation_id"].as_str().unwrap_or("")),
                    Err(e) => format!("{action} rejected: {e}"),
                };
                let _ = tx.send(Msg::Notice(m));
            }
            Cmd::Cancel { op } => {
                let m = match client.post(&format!("/v1/operations/{op}/cancel"), &json!({})).await {
                    Ok(_) => format!("cancel accepted for {op}"),
                    Err(e) => format!("cancel rejected: {e}"),
                };
                let _ = tx.send(Msg::Notice(m));
            }
            Cmd::Recovery { verb, targets } => {
                let m = match client.post(&format!("/v1/recovery/{verb}"), &json!({"targets": targets})).await {
                    Ok((_, v)) => format!("recovery {verb}: {}", v["items"][0]),
                    Err(e) => format!("recovery {verb} rejected: {e}"),
                };
                let _ = tx.send(Msg::Notice(m));
            }
            Cmd::StartTool { tool } => match client.post("/v1/tools", &json!({"tool": tool, "session_id": session})).await {
                Ok((_, v)) => {
                    let id = v["items"][0]["task_id"].as_str().unwrap_or("").to_string();
                    let _ = tx.send(Msg::Notice(format!("tool {tool} started as {id}; press T to attach")));
                }
                Err(e) => {
                    let _ = tx.send(Msg::Notice(format!("tool start rejected: {e}")));
                }
            },
            Cmd::Attach {
                generation,
                task_id,
                read_only,
            } => {
                if let Some(t) = term_task.take() {
                    t.abort();
                }
                let (c, tx, s) = (client.clone(), tx.clone(), session.clone());
                let (ftx, mut frx) = tokio::sync::mpsc::unbounded_channel::<TermClientFrame>();
                term_tx = Some(ftx);
                term_task = Some(tokio::spawn(async move {
                    let path = format!("/v1/tools/{task_id}/attach{}", s.map(|s| format!("?session_id={s}")).unwrap_or_default());
                    let ws = match c.ws(&path).await {
                        Ok(w) => w,
                        Err(e) => {
                            let _ = tx.send(Msg::TermClosed {
                                generation,
                                reason: e.to_string(),
                            });
                            return;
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
                    loop {
                        tokio::select! {
                            m = r.next() => {
                                match m {
                                    Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                                        if let Ok(f) = serde_json::from_str::<TermFrame>(&t)
                                            && tx.send(Msg::Term { generation, frame: f }).is_err() { return; }
                                    }
                                    Some(Ok(_)) => {}
                                    _ => { let _ = tx.send(Msg::TermClosed { generation, reason: "terminal connection closed".into() }); return; }
                                }
                            }
                            f = frx.recv() => {
                                let Some(f) = f else { let _ = w.close().await; return; };
                                if w.send(tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&f).unwrap().into())).await.is_err() { return; }
                            }
                        }
                    }
                }));
            }
            Cmd::TermSend(f) => {
                if let Some(t) = &term_tx {
                    let _ = t.send(f);
                }
            }
            Cmd::Detach => {
                if let Some(t) = term_tx.take() {
                    let _ = t.send(TermClientFrame::ReleaseLease);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                if let Some(t) = term_task.take() {
                    t.abort();
                }
            }
        }
    }
}
