use super::auth::{Cap, Peer, authorize};
use super::response::{ApiError, envelope, err};
use super::server::Ctx;
use crate::app::M;
use crate::output::LogFrame;
use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn log_sources(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    let items = ctx.m.logs.list().into_iter().map(|s| serde_json::to_value(s).unwrap()).collect();
    let mut j = envelope(&ctx.m, None, "success", items);
    if let Some(d) = ctx.m.logs.disk() {
        j.0["persistence"] = d.status();
        j.0["persisted_files"] = json!(crate::output::disk::list_persisted(&d.dir));
    }
    Ok(j)
}

#[derive(Deserialize)]
pub(super) struct LogQ {
    tail: Option<usize>,
    after: Option<u64>,
    follow: Option<bool>,
    /// Read the durable on-disk history (includes previous manager runs).
    persisted: Option<bool>,
    run: Option<String>,
    /// Cap the number of records returned by one page (cursor pagination).
    limit: Option<usize>,
}

pub(super) async fn logs(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    h: HeaderMap,
    Path(source): Path<String>,
    Query(q): Query<LogQ>,
) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    stream_logs(&ctx.m, &source, q).await
}

pub(super) async fn events(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<Peer>, h: HeaderMap, Query(q): Query<LogQ>) -> Result<Response, ApiError> {
    authorize(&ctx, &peer, &h, Cap::Read)?;
    stream_logs(&ctx.m, "events", q).await
}

async fn stream_logs(m: &M, source: &str, q: LogQ) -> Result<Response, ApiError> {
    if q.persisted.unwrap_or(false) {
        let Some(d) = m.logs.disk() else {
            return Err(err("not_found", "output persistence is not available"));
        };
        let out = persisted_body(d.dir.clone(), source.to_string(), q).await?;
        return Ok(([("content-type", "application/x-ndjson")], out).into_response());
    }
    let Some(src) = m.logs.get(source) else {
        // a declared-but-empty source is still valid
        let known = source == "events" || m.cfg().services.keys().any(|s| source.starts_with(&format!("svc:{s}"))) || source.starts_with("op:");
        if !known {
            return Err(err("not_found", format!("unknown log source '{source}'")));
        }
        let s = m.logs.source(source);
        return stream_logs_src(m, s, q);
    };
    stream_logs_src(m, src, q)
}

async fn persisted_body(dir: std::path::PathBuf, source: String, q: LogQ) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || persisted_body_blocking(&dir, &source, q))
        .await
        .map_err(|e| err("internal_error", e.to_string()))?
        .map_err(|e| err("internal_error", e.to_string()))
}

fn persisted_body_blocking(dir: &std::path::Path, source: &str, q: LogQ) -> std::io::Result<String> {
    // With a cursor the page starts after it; `limit` caps the page, `tail` caps the
    // amount read when no cursor is given.
    let limit = q.limit.unwrap_or(usize::MAX).min(100_000);
    let want = match (q.after, q.limit) {
        (Some(_), _) => limit,
        (None, Some(n)) => n.min(100_000),
        (None, None) => q.tail.unwrap_or(200).min(100_000),
    };
    // A cursor means "continue from here": return the next records in reading order.
    // Without one, `tail` means "the newest N lines" (what a human asked for).

    let mut lines = crate::output::disk::read_persisted_page(dir, source, want, q.run.as_deref(), q.after, q.after.is_none() && q.limit.is_none())?;
    if q.limit.is_some() {
        lines.truncate(limit);
    }
    let mut out = String::new();
    let last = lines.last().map(|l| l.seq).unwrap_or(0);
    for l in lines {
        let f = if let Some(n) = l.lost {
            json!({"type": "gap", "source_id": l.source_id, "from_seq": 0, "to_seq": 0, "reason": format!("{n} record(s) not persisted"), "run": l.run})
        } else {
            json!({"type": "record", "run": l.run, "record": {"source_id": l.source_id, "seq": l.seq, "ts_ms": l.ts_ms, "stream": l.stream, "generation": l.generation, "text": l.text, "truncated": l.truncated}})
        };
        out.push_str(&f.to_string());
        out.push('\n');
    }
    out.push_str(&json!({"type": "end", "source_id": source, "last_seq": last}).to_string());
    out.push('\n');
    Ok(out)
}

fn stream_logs_src(m: &M, src: std::sync::Arc<crate::output::LogSource>, q: LogQ) -> Result<Response, ApiError> {
    let follow = q.follow.unwrap_or(false);
    let tail = if q.after.is_none() { Some(q.tail.unwrap_or(200)) } else { q.tail };
    if !follow {
        let page = src.history(q.after, tail, 5000);
        let mut out = String::new();
        if let Some((a, b)) = page.gap {
            out.push_str(
                &serde_json::to_string(&LogFrame::Gap {
                    source_id: src.id().to_string(),
                    from_seq: a,
                    to_seq: b,
                    reason: "evicted".into(),
                })
                .unwrap(),
            );
            out.push('\n');
        }
        for r in page.records {
            out.push_str(&serde_json::to_string(&LogFrame::Record { record: r }).unwrap());
            out.push('\n');
        }
        out.push_str(
            &serde_json::to_string(&LogFrame::End {
                source_id: src.id().to_string(),
                last_seq: page.high_water,
            })
            .unwrap(),
        );
        out.push('\n');
        return Ok(([("content-type", "application/x-ndjson")], out).into_response());
    }
    let mut sub = src.subscribe(q.after, tail);
    let shutdown = m.shutdown.clone();
    let stream = async_stream(move |tx: tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>| async move {
        loop {
            let f = tokio::select! {
                f = sub.next() => f,
                _ = shutdown.cancelled() => Some(LogFrame::Error { message: "manager shutting down".into() }),
                _ = tokio::time::sleep(Duration::from_secs(15)) => None.or(Some(LogFrame::Error { message: "keepalive".into() })),
            };
            let Some(f) = f else { break };
            let keep = matches!(&f, LogFrame::Error { message } if message == "keepalive");
            let end = matches!(f, LogFrame::End { .. }) || matches!(&f, LogFrame::Error { message } if message != "keepalive");
            if !keep {
                let mut s = serde_json::to_string(&f).unwrap();
                s.push('\n');
                if tx.send(Ok(bytes::Bytes::from(s))).await.is_err() {
                    break;
                }
            } else if tx.is_closed() {
                break;
            }
            if end {
                break;
            }
        }
    });
    Ok(([("content-type", "application/x-ndjson")], Body::from_stream(stream)).into_response())
}

/// Tiny helper: build a Stream from an async producer writing into a bounded channel.
fn async_stream<F, Fut>(f: F) -> tokio_stream::wrappers::ReceiverStream<Result<bytes::Bytes, std::io::Error>>
where
    F: FnOnce(tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    tokio::spawn(f(tx));
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[tokio::test(flavor = "current_thread")]
    async fn slow_persisted_read_leaves_the_runtime_available() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.ndjson");
        let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let progressed = Arc::new(AtomicBool::new(false));
        let observed = progressed.clone();
        // A bounded slow writer lets this regression fail rather than deadlock if a future
        // change accidentally moves the blocking read back onto this single runtime thread.
        let writer = std::thread::spawn(move || {
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let runtime_available = observed.load(Ordering::SeqCst);
            file.write_all(b"{\"source_id\":\"x\",\"run\":\"r\",\"seq\":1,\"ts_ms\":0,\"stream\":\"stdout\",\"text\":\"ok\"}\n")
                .unwrap();
            runtime_available
        });
        let ticker = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            progressed.store(true, Ordering::SeqCst);
        });
        let query = LogQ {
            tail: None,
            after: None,
            follow: None,
            persisted: Some(true),
            run: None,
            limit: Some(1),
        };
        let body = persisted_body(dir.path().to_path_buf(), "x".into(), query)
            .await
            .unwrap_or_else(|_| panic!("history read failed"));
        assert!(writer.join().unwrap(), "persisted history blocked the runtime thread");
        ticker.await.unwrap();
        let frames: Vec<Value> = body.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(frames[0]["record"]["text"], "ok");
        assert_eq!(frames[1]["type"], "end");
    }
}
