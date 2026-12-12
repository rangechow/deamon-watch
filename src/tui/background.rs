//! Asynchronous manager requests. No network or child-process waits run on the UI thread.
use super::inbox::Sender;
use crate::client::Client;
use crate::terminal::{TermClientFrame, TermFrame};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

pub(super) enum Msg {
    Snapshot(Value),
    Config(Value),
    ConfigFile {
        generation: u64,
        result: Result<Value, String>,
    },
    Session(Value),
    SessionEnded(String),
    Operation(Value),
    Disconnected(String),
    Log {
        generation: u64,
        frame: Value,
    },
    Notice(String),
    Term {
        generation: u64,
        frame: TermFrame,
    },
    TermClosed {
        generation: u64,
        reason: String,
    },
    Plan {
        action: String,
        targets: Vec<String>,
        params: BTreeMap<String, String>,
        plan: Value,
    },
}

#[derive(Debug)]
pub(super) enum Cmd {
    Plan {
        action: String,
        targets: Vec<String>,
        params: BTreeMap<String, String>,
    },
    Submit {
        action: String,
        targets: Vec<String>,
        params: BTreeMap<String, String>,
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
    Browse {
        generation: u64,
        service: String,
        source: String,
        revision: String,
        path: String,
    },
    Attach {
        generation: u64,
        task_id: String,
        read_only: bool,
    },
    Activity(Value),
    TermSend(TermClientFrame),
    Detach,
    Cancel {
        op: String,
    },
}

pub(super) async fn background(client: Client, tx: Sender, mut rx: tokio::sync::mpsc::Receiver<Cmd>, session: String) {
    let (c, out, sid) = (client.clone(), tx.clone(), session.clone());
    tokio::spawn(async move {
        let mut config_revision = None;
        match c.get("/v1/config").await {
            Ok(v) => {
                config_revision = v["config_revision"].as_str().map(str::to_owned);
                let _ = out.send(Msg::Config(v["config"].clone())).await;
            }
            Err(e) => {
                let _ = out.send(Msg::Notice(format!("cannot load declared commands: {e}"))).await;
            }
        }
        let mut rev = 0;
        loop {
            match c.get(&format!("/v1/services?after_view_revision={rev}&wait_ms=1000")).await {
                Ok(v) => {
                    rev = v["view_revision"].as_str().and_then(|s| s.parse().ok()).unwrap_or(rev);
                    // A hot reload retains the run and frontend session. Refresh declarations
                    // only when the published configuration changes (or the first read failed).
                    if config_revision.is_none()
                        || v["config_revision"]
                            .as_str()
                            .is_some_and(|revision| Some(revision) != config_revision.as_deref())
                    {
                        match c.get("/v1/config").await {
                            Ok(config) => {
                                config_revision = config["config_revision"].as_str().map(str::to_owned);
                                if out.send(Msg::Config(config["config"].clone())).await.is_err() {
                                    return;
                                }
                            }
                            Err(e) => {
                                let _ = out.send(Msg::Notice(format!("cannot refresh declared commands: {e}"))).await;
                            }
                        }
                    }
                    if out.send(Msg::Snapshot(v)).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    if out.send(Msg::Disconnected(e.to_string())).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
            match c.get(&format!("/v1/frontend-sessions/{sid}")).await {
                Ok(v) => {
                    let _ = out.send(Msg::Session(v["items"][0].clone())).await;
                }
                Err(crate::client::ClientError::Api { message, .. }) => {
                    let _ = out.send(Msg::SessionEnded(message)).await;
                    return;
                }
                Err(_) => {} // Connection loss is reported separately; do not end a valid session.
            }
        }
    });
    let mut log_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut browse_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut term_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut term_tx: Option<tokio::sync::mpsc::Sender<TermClientFrame>> = None;
    let (activity_tx, mut activity_rx) = tokio::sync::watch::channel(None::<Value>);
    let (activity_client, activity_out, activity_session) = (client.clone(), tx.clone(), session.clone());
    tokio::spawn(async move {
        while activity_rx.changed().await.is_ok() {
            let context = activity_rx.borrow_and_update().clone();
            if let Some(context) = context {
                request(activity_client.clone(), activity_out.clone(), activity_session.clone(), Cmd::Activity(context)).await;
            }
        }
    });
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Activity(context) => {
                activity_tx.send_replace(Some(context));
            }
            Cmd::Browse {
                generation,
                service,
                source,
                revision,
                path,
            } => {
                if let Some(task) = browse_task.take() {
                    task.abort();
                }
                let (c, out) = (client.clone(), tx.clone());
                browse_task = Some(tokio::spawn(async move {
                    use crate::cli::urlencode;
                    let url = format!(
                        "/v1/config-files?service={}&source={}&revision={}&path={}",
                        urlencode(&service),
                        urlencode(&source),
                        urlencode(&revision),
                        urlencode(&path)
                    );
                    let result = match tokio::time::timeout(Duration::from_secs(10), c.get(&url)).await {
                        Ok(Ok(mut response)) => Ok(response["items"][0].take()),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("config read timed out".into()),
                    };
                    let _ = out.send(Msg::ConfigFile { generation, result }).await;
                }));
            }
            Cmd::Follow { generation, source } => {
                if let Some(t) = log_task.take() {
                    t.abort();
                }
                let (c, out) = (client.clone(), tx.clone());
                log_task = Some(tokio::spawn(async move {
                    let path = format!("/v1/logs/{}?tail=300&follow=true", crate::cli::urlencode(&source));
                    if let Err(e) = c.stream(&path, |frame| out.log(generation, frame)).await {
                        out.log(generation, json!({"type":"error","message":e.to_string()}));
                    }
                }));
            }
            Cmd::Attach {
                generation,
                task_id,
                read_only,
            } => {
                if let Some(t) = term_task.take() {
                    t.abort();
                }
                let (c, out, sid) = (client.clone(), tx.clone(), session.clone());
                let (ftx, frx) = tokio::sync::mpsc::channel(128);
                term_tx = Some(ftx);
                term_task = Some(tokio::spawn(terminal(c, out, sid, generation, task_id, read_only, frx)));
            }
            Cmd::TermSend(frame) => {
                if let Some(t) = &term_tx {
                    let _ = t.send(frame).await;
                }
            }
            Cmd::Detach => {
                // Dropping the sender lets the socket task release its lease and close normally.
                term_tx.take();
                term_task.take();
            }
            cmd => {
                let (c, out, sid) = (client.clone(), tx.clone(), session.clone());
                tokio::spawn(async move {
                    request(c, out, sid, cmd).await;
                });
            }
        }
    }
}

async fn request(c: Client, out: Sender, session: String, cmd: Cmd) {
    match cmd {
        Cmd::Plan { action, targets, params } => match c.post("/v1/plans", &json!({"action":action,"targets":targets})).await {
            Ok((_, p)) => {
                let _ = out
                    .send(Msg::Plan {
                        action,
                        targets,
                        params,
                        plan: p["plan"].clone(),
                    })
                    .await;
            }
            Err(e) => {
                let _ = out.send(Msg::Notice(format!("cannot preview {action}: {e}"))).await;
            }
        },
        Cmd::Submit {
            action,
            targets,
            params,
            plan_id,
        } => {
            let (path, body) = if let Some(tool) = action.strip_prefix("tool:") {
                ("/v1/tools".to_string(), json!({"tool":tool,"session_id":session,"confirmed_plan_id":plan_id}))
            } else if let Some(id) = action.strip_prefix("end-tool:") {
                (format!("/v1/tools/{id}/stop"), json!({}))
            } else {
                (
                    "/v1/operations".into(),
                    json!({"request_id":c.new_request_id(),"project_id":c.hello["project_id"],"manager_run_id":c.run_id(),"action":action,"targets":targets,"params":params,"origin_session_id":session,"confirmed_plan_id":plan_id}),
                )
            };
            match c.post(&path, &body).await {
                Ok((_, v)) => {
                    let _ = out
                        .send(Msg::Notice(format!(
                            "{action}: {} {}",
                            v["outcome"].as_str().unwrap_or(""),
                            v["operation_id"].as_str().or(v["items"][0]["task_id"].as_str()).unwrap_or("")
                        )))
                        .await;
                    if let Some(id) = v["operation_id"].as_str() {
                        loop {
                            match c.get(&format!("/v1/operations/{id}?wait_ms=500")).await {
                                Ok(v) => {
                                    let done = v["items"][0]["phase"] == "terminal";
                                    if out.send(Msg::Operation(v["items"][0].clone())).await.is_err() || done {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = out.send(Msg::Notice(format!("operation {id}: {e}; query its result after reconnecting"))).await;
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = out.send(Msg::Notice(format!("{action}: {e}; request was not retried"))).await;
                }
            }
        }
        Cmd::Recovery { verb, targets } => {
            let result = c.post(&format!("/v1/recovery/{verb}"), &json!({"targets":targets})).await;
            let _ = out
                .send(Msg::Notice(match result {
                    Ok((_, v)) => format!("recovery {verb}: {}", v["items"][0]),
                    Err(e) => format!("recovery {verb}: {e}"),
                }))
                .await;
        }
        Cmd::Cancel { op } => {
            let result = c.post(&format!("/v1/operations/{op}/cancel"), &json!({})).await;
            let _ = out
                .send(Msg::Notice(match result {
                    Ok(_) => format!("cancel accepted for {op}"),
                    Err(e) => format!("cancel: {e}"),
                }))
                .await;
        }
        Cmd::Activity(context) => match c.post(&format!("/v1/frontend-sessions/{session}/activity"), &json!({"context":context})).await {
            Ok((_, v)) => {
                let _ = out.send(Msg::Session(v["items"][0].clone())).await;
            }
            Err(crate::client::ClientError::Api { message, .. }) => {
                let _ = out.send(Msg::SessionEnded(message)).await;
            }
            Err(_) => {}
        },
        _ => {}
    }
}

async fn terminal(
    c: Client,
    out: Sender,
    session: String,
    generation: u64,
    task_id: String,
    read_only: bool,
    mut rx: tokio::sync::mpsc::Receiver<TermClientFrame>,
) {
    let ws = match c.ws(&format!("/v1/tools/{task_id}/attach?session_id={session}")).await {
        Ok(w) => w,
        Err(e) => {
            let _ = out
                .send(Msg::TermClosed {
                    generation,
                    reason: e.to_string(),
                })
                .await;
            return;
        }
    };
    let (mut w, mut r) = ws.split();
    let msg = |f: &TermClientFrame| tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(f).unwrap().into());
    if !read_only {
        let _ = w.send(msg(&TermClientFrame::AcquireLease)).await;
    }
    loop {
        tokio::select! {
            m = r.next() => match m {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                    if let Ok(frame) = serde_json::from_str::<TermFrame>(&t)
                        && out.send(Msg::Term { generation, frame }).await.is_err() { break; }
                }
                Some(Ok(_)) => {}
                _ => { let _ = out.send(Msg::TermClosed { generation, reason:"terminal connection closed".into() }).await; break; }
            },
            f = rx.recv() => match f {
                Some(f) => {
                    if !matches!(tokio::time::timeout(Duration::from_secs(5), w.send(msg(&f))).await, Ok(Ok(()))) {
                        let _ = out.send(Msg::TermClosed { generation, reason: "terminal write failed or stalled; input not confirmed".into() }).await;
                        return;
                    }
                }
                None => break,
            }
        }
    }
    let _ = w.send(msg(&TermClientFrame::ReleaseLease)).await;
    let _ = w.close().await;
}
