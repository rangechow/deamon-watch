use super::auth::{Cap, Peer, authorize};
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::{M, lifecycle};
use axum::Json;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

// Tools

pub(super) async fn list_tools(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let c = ctx.m.lock();
    let live = ctx.m.tools.lock().unwrap();
    let items = c
        .state
        .tasks
        .iter()
        .rev()
        .take(100)
        .map(|t| {
            let lt = live.get(&t.task_id);
            json!({"kind": "tool_task", "task_id": t.task_id, "tool": t.name, "pid": t.pid, "status": lt.map(|x| serde_json::to_value(x.status()).unwrap()).unwrap_or(json!(t.status)), "created_ms": t.created_ms, "ended_ms": t.ended_ms, "run_id": t.run_id, "lease_holder": lt.and_then(|x| x.lease_holder()).map(|l| l.session_id), "targets": t.targets})
        })
        .collect();
    Ok(envelope(&ctx.m, None, "success", items))
}

pub(super) async fn get_tool(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let t = ctx
        .m
        .tools
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| err("not_found", "unknown or no longer live tool task"))?;
    Ok(envelope(
        &ctx.m,
        None,
        "success",
        vec![
            json!({"kind": "tool_task", "task_id": id, "status": t.status(), "pid": t.pid(), "retain_output": t.retain_output(), "terminal_state_invalid": t.is_invalid()}),
        ],
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ToolReq {
    tool: String,
    session_id: Option<String>,
    confirmed_plan_id: Option<String>,
}

pub(super) async fn start_tool(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Json(r): Json<ToolReq>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    if let Some(s) = &r.session_id
        && !ctx.m.sessions.lock().unwrap().can_control(s, peer.uid.unwrap_or(u32::MAX))
    {
        return Err(err("forbidden", "frontend session is expired, read-only or belongs to another principal"));
    }
    let v = lifecycle::start_tool(&ctx.m, &r.tool, r.session_id, r.confirmed_plan_id)
        .await
        .map_err(|(c, m)| err(&c, m))?;
    Ok((StatusCode::ACCEPTED, envelope(&ctx.m, None, "accepted", vec![v])).into_response())
}

pub(super) async fn stop_tool(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Control)?;
    let t = ctx
        .m
        .tools
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| err("not_found", "unknown tool task"))?;
    let st = t.terminate(Duration::from_secs(3)).await;
    lifecycle::finish_tool_record(&ctx.m, &id, &format!("{st:?}")).await;
    Ok(envelope(
        &ctx.m,
        None,
        "success",
        vec![json!({"kind": "tool_task", "task_id": id, "status": st})],
    ))
}

#[derive(Deserialize)]
pub(super) struct AttachQ {
    session_id: Option<String>,
}

pub(super) async fn attach_tool(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<AttachQ>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let cap = authorize(&ctx, &peer, &h, Cap::Read)?;
    let t = ctx
        .m
        .tools
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| err("not_found", "unknown tool task"))?;
    let session = q.session_id.clone();
    let uid = peer.uid.unwrap_or(u32::MAX);
    let can_input = cap == Cap::Control && session.as_ref().is_some_and(|s| ctx.m.sessions.lock().unwrap().can_control(s, uid));
    let m = ctx.m.clone();
    Ok(ws
        .max_frame_size(1 << 20)
        .on_upgrade(move |sock| tool_ws(m, t, sock, can_input, session.unwrap_or_default(), uid)))
}

async fn tool_ws(m: M, t: std::sync::Arc<crate::terminal::TerminalTask>, mut sock: WebSocket, can_input: bool, session: String, uid: u32) {
    use crate::terminal::{TermClientFrame, TermFrame};
    let conn_id = crate::util::new_id("conn");
    let attach = t.attach();
    let mut rev = t.revision();
    let mut ex = t.exited();
    let mut snap = t.snapshot(&attach);
    let send = |f: &TermFrame| Message::Text(serde_json::to_string(f).unwrap().into());
    if sock.send(send(&TermFrame::Snapshot { snapshot: snap.clone() })).await.is_err() {
        return;
    }
    let mut lease: Option<crate::terminal::InputLease> = None;
    let mut session_tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        let ended = *ex.borrow();
        if ended {
            let mut drained = t.output_drained();
            let _ = tokio::time::timeout(Duration::from_secs(2), drained.wait_for(|v| *v)).await;
            if let Some(d) = t.advance(&attach, &mut snap) {
                let _ = sock.send(send(&TermFrame::Delta { delta: d })).await;
            }
            let st = t.status();
            let code = match &st {
                crate::terminal::TaskStatus::Exited { code, .. } => *code,
                _ => None,
            };
            let _ = sock
                .send(send(&TermFrame::Status {
                    status: serde_json::to_value(&st).unwrap()["state"].as_str().unwrap_or("").to_string(),
                    code,
                }))
                .await;
            break;
        }
        tokio::select! {
            _ = session_tick.tick() => {
                if lease.is_some() && !m.sessions.lock().unwrap().can_control(&session, uid) {
                    if let Some(l) = lease.take() { t.release_lease(&l); }
                    if sock.send(send(&TermFrame::Error { message: "frontend session expired; input revoked".into() })).await.is_err() { break; }
                    if sock.send(send(&TermFrame::Lease { granted: false, owner: None, generation: 0 })).await.is_err() { break; }
                }
            }
            _ = rev.changed() => {
                if let Some(d) = t.advance(&attach, &mut snap)
                    && sock.send(send(&TermFrame::Delta { delta: d })).await.is_err() { break; }
            }
            _ = ex.changed() => continue,
            _ = m.shutdown.cancelled() => break,
            msg = sock.recv() => {
                let Some(Ok(msg)) = msg else { break };
                let Message::Text(txt) = msg else { if matches!(msg, Message::Close(_)) { break } else { continue } };
                let Ok(f) = serde_json::from_str::<TermClientFrame>(&txt) else {
                    let _ = sock.send(send(&TermFrame::Error { message: "invalid frame".into() })).await;
                    continue;
                };
                let reply = match f {
                    TermClientFrame::Resync => { snap = t.snapshot(&attach); Some(TermFrame::Snapshot { snapshot: snap.clone() }) }
                    TermClientFrame::AcquireLease => {
                        if !can_input || !m.sessions.lock().unwrap().can_control(&session, uid) { Some(TermFrame::Error { message: "input requires a control connection and a valid frontend session".into() }) }
                        else { match t.acquire_lease(&session, &conn_id) {
                            Ok(l) => { let g = l.generation; lease = Some(l); Some(TermFrame::Lease { granted: true, owner: Some(session.clone()), generation: g }) }
                            Err(crate::terminal::LeaseError::Busy { owner_session }) => Some(TermFrame::Lease { granted: false, owner: Some(owner_session), generation: 0 }),
                            Err(e) => Some(TermFrame::Error { message: e.to_string() }),
                        }}
                    }
                    TermClientFrame::ReleaseLease => { if let Some(l) = lease.take() { t.release_lease(&l); } Some(TermFrame::Lease { granted: false, owner: None, generation: 0 }) }
                    TermClientFrame::Input { seq: s, data_b64 } => match (&lease, crate::terminal::decode_b64(&data_b64)) {
                        (Some(l), Ok(bytes)) if bytes.len() <= 64 * 1024 => {
                            if m.sessions.lock().unwrap().can_control(&session, uid) {
                                match t.write_input(l, s, &bytes) {
                                    Ok(()) => { let _ = m.sessions.lock().unwrap().activity(&session, uid, None); None },
                                    Err(e) => Some(TermFrame::Error { message: e.to_string() }),
                                }
                            } else { t.release_lease(l); lease = None; Some(TermFrame::Error { message: "frontend session expired; input revoked".into() }) }
                        }
                        (None, _) => Some(TermFrame::Error { message: "no input lease".into() }),
                        _ => Some(TermFrame::Error { message: "invalid input".into() }),
                    },
                    TermClientFrame::Resize { cols, rows } => match &lease {
                        Some(l) if m.sessions.lock().unwrap().can_control(&session, uid) => match t.resize(l, cols.min(1000), rows.min(500)) { Ok(()) => None, Err(e) => Some(TermFrame::Error { message: e.to_string() }) },
                        Some(l) => { t.release_lease(l); lease = None; Some(TermFrame::Error { message: "frontend session expired; input revoked".into() }) },
                        None => Some(TermFrame::Error { message: "resize requires the input lease".into() }),
                    },
                };
                if let Some(r) = reply && sock.send(send(&r)).await.is_err() { break; }
            }
        }
    }
    if let Some(l) = lease {
        t.release_lease(&l);
    }
}
