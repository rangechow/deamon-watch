use super::error::ClientError;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Bytes;
use serde_json::Value;
use std::time::Duration;

pub async fn raw(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
    read_only: bool,
    timeout: Duration,
) -> Result<(u16, Value), ClientError> {
    raw_verified(socket, method, path, body, read_only, timeout, None).await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn raw_verified(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
    read_only: bool,
    timeout: Duration,
    peer: Option<crate::platform::PeerIdentity>,
) -> Result<(u16, Value), ClientError> {
    let stream = tokio::time::timeout(Duration::from_secs(5), tokio::net::UnixStream::connect(socket))
        .await
        .map_err(|_| ClientError::Connect("connect timed out".into()))?
        .map_err(|e| ClientError::Connect(format!("{}: {e}", socket.display())))?;
    verify_peer(&stream, peer)?;
    let io = hyper_util::rt::TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| ClientError::Connect(e.to_string()))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let mut req = Request::builder()
        .method(method)
        .uri(format!("http://dw{path}"))
        .header("host", "dw")
        .header("content-type", "application/json");
    if read_only {
        req = req.header("x-dw-read-only", "1");
    }
    let req = req.body(Full::new(Bytes::from(b))).map_err(|e| ClientError::Connect(e.to_string()))?;
    let resp = tokio::time::timeout(timeout, sender.send_request(req))
        .await
        .map_err(|_| ClientError::Connect("request timed out".into()))?
        .map_err(|e| ClientError::Connect(e.to_string()))?;
    let status = resp.status().as_u16();
    let bytes = tokio::time::timeout(timeout, resp.into_body().collect())
        .await
        .map_err(|_| ClientError::Connect("response timed out".into()))?
        .map_err(|e| ClientError::Connect(e.to_string()))?
        .to_bytes();
    let v: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    if status >= 400 {
        let code = v["error"]["code"].as_str().unwrap_or("error").to_string();
        let message = v["error"]["message"].as_str().unwrap_or("request failed").to_string();
        return Err(ClientError::Api {
            status,
            code,
            message,
            body: v,
        });
    }
    Ok((status, v))
}

pub(super) fn verify_peer(stream: &tokio::net::UnixStream, expected: Option<crate::platform::PeerIdentity>) -> Result<(), ClientError> {
    use std::os::fd::AsRawFd;
    if let Some(expected) = expected {
        let actual = crate::platform::socket_peer(stream.as_raw_fd()).map_err(|e| ClientError::Connect(format!("cannot authenticate manager socket: {e}")))?;
        if actual != expected {
            return Err(ClientError::Connect(
                "manager socket PID/UID does not match authenticated discovery; refusing to send a request".into(),
            ));
        }
    }
    Ok(())
}
