use super::error::ClientError;
use super::http::{raw_verified, verify_peer};
use crate::app::lifecycle::{Discovery, Paths, read_discovery};
use crate::platform;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper::body::Bytes;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone)]
pub struct Client {
    pub socket: PathBuf,
    pub read_only: bool,
    pub discovery: Discovery,
    pub hello: Value,
    manager_peer: Option<platform::PeerIdentity>,
}

pub fn discover() -> Result<Discovery, ClientError> {
    discover_verified().map(|(discovery, _)| discovery)
}

fn discover_verified() -> Result<(Discovery, Option<platform::PeerIdentity>), ClientError> {
    let (root, peer) = match platform::domain_owner().map_err(|e| ClientError::Connect(format!("cannot inspect machine/container manager lease: {e}")))? {
        platform::DomainOwner::Busy(Some(record)) => (
            record.root,
            Some(platform::PeerIdentity {
                pid: record.pid,
                uid: record.uid,
            }),
        ),
        platform::DomainOwner::Busy(None) => {
            return Err(ClientError::Connect(
                "machine/container manager lease is held but its deployment is not published (starting or unavailable)".into(),
            ));
        }
        // Retain local discovery for diagnosing stale records and upgrades from older versions.
        platform::DomainOwner::Idle => (platform::deployment_root().path, None),
    };
    let paths = Paths::new(&root);
    match read_discovery(&paths) {
        Some(d) => {
            if peer.is_some_and(|p| p.pid != d.pid) {
                return Err(ClientError::Connect(
                    "deployment discovery PID does not match the authenticated domain manager".into(),
                ));
            }
            // Older managers may lack the new domain endpoint; retain local upgrade
            // diagnostics, but still authenticate the process reached over their socket.
            let peer = match peer {
                Some(peer) => peer,
                None => match platform::proc_lookup(d.pid) {
                    platform::ProcLookup::Found(p) if d.process_identity.as_ref().is_none_or(|identity| identity == &p.identity) => {
                        platform::PeerIdentity { pid: d.pid, uid: p.uid }
                    }
                    platform::ProcLookup::Found(_) | platform::ProcLookup::Absent => {
                        return Err(ClientError::NotRunning(format!("stale discovery record (pid {} gone or replaced)", d.pid)));
                    }
                    platform::ProcLookup::Unknown(reason) => {
                        return Err(ClientError::Connect(format!("cannot authenticate legacy manager pid {}: {reason}", d.pid)));
                    }
                },
            };
            Ok((d, Some(peer)))
        }
        None => {
            let lock = paths.manager_lock();
            let held = platform::lock_held(&lock).unwrap_or(false);
            if held {
                Err(ClientError::Connect(format!(
                    "the deployment lock {} is held but no manager entry is published (starting, exiting or unreachable)",
                    lock.display()
                )))
            } else {
                Err(ClientError::NotRunning(format!("no manager in deployment {}", root.display())))
            }
        }
    }
}

impl Client {
    /// Discover and handshake. `expected_project` is verified, never used to pick a manager.
    pub async fn connect(expected_project: Option<&str>, control: bool) -> Result<Client, ClientError> {
        let (d, manager_peer) = discover_verified()?;
        let socket = if control { d.control_socket.clone() } else { d.read_socket.clone() };
        let (_, hello) = raw_verified(&socket, "GET", "/v1/hello", None, !control, Duration::from_secs(10), manager_peer)
            .await
            .map_err(|e| match e {
                ClientError::Connect(m) => {
                    // stale discovery?
                    let alive = match &d.process_identity {
                        Some(id) => !matches!(platform::verify(d.pid, id), platform::ProcLookup::Absent),
                        None => true,
                    };
                    if alive {
                        ClientError::Connect(format!("manager pid {} is alive but its entry is unreachable: {m}", d.pid))
                    } else {
                        ClientError::NotRunning(format!("stale discovery record (pid {} gone)", d.pid))
                    }
                }
                other => other,
            })?;
        if hello["deployment_id"] != d.deployment_id.as_str() || hello["manager_run_id"] != d.manager_run_id.as_str() {
            return Err(ClientError::Connect(
                "manager identity does not match the discovery record (manager restarting?)".into(),
            ));
        }
        if hello["selected_protocol"] != crate::app::PROTOCOL_VERSION {
            return Err(ClientError::Connect(format!("incompatible protocol {}", hello["selected_protocol"])));
        }
        if let Some(p) = expected_project
            && hello["project_id"] != p
        {
            return Err(ClientError::Api {
                status: 409,
                code: "conflict".into(),
                message: format!(
                    "this deployment's manager runs project '{}', not '{p}'",
                    hello["project_id"].as_str().unwrap_or("")
                ),
                body: Value::Null,
            });
        }
        if control && !hello["capabilities"].as_array().map(|a| a.iter().any(|x| x == "control")).unwrap_or(false) {
            return Err(ClientError::Api {
                status: 403,
                code: "forbidden".into(),
                message: "no control permission on this manager".into(),
                body: Value::Null,
            });
        }
        Ok(Client {
            socket,
            read_only: !control,
            discovery: d,
            hello,
            manager_peer,
        })
    }

    pub async fn get(&self, path: &str) -> Result<Value, ClientError> {
        raw_verified(&self.socket, "GET", path, None, self.read_only, Duration::from_secs(330), self.manager_peer)
            .await
            .map(|x| x.1)
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<(u16, Value), ClientError> {
        self.post_with_timeout(path, body, Duration::from_secs(60)).await
    }

    pub async fn post_with_timeout(&self, path: &str, body: &Value, timeout: Duration) -> Result<(u16, Value), ClientError> {
        raw_verified(&self.socket, "POST", path, Some(body), self.read_only, timeout, self.manager_peer).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value, ClientError> {
        raw_verified(&self.socket, "DELETE", path, None, self.read_only, Duration::from_secs(30), self.manager_peer)
            .await
            .map(|x| x.1)
    }

    pub fn new_request_id(&self) -> String {
        format!("{}:{}", self.hello["request_generation"].as_str().unwrap_or("1"), crate::util::random_hex128())
    }

    pub fn run_id(&self) -> String {
        self.hello["manager_run_id"].as_str().unwrap_or_default().to_string()
    }

    /// Stream NDJSON lines from a GET endpoint; calls `f` per parsed frame until it returns false.
    pub async fn stream(&self, path: &str, mut f: impl FnMut(Value) -> bool) -> Result<(), ClientError> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        verify_peer(&stream, self.manager_peer)?;
        let io = hyper_util::rt::TokioIo::new(stream);
        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut req = Request::builder().method("GET").uri(format!("http://dw{path}")).header("host", "dw");
        if self.read_only {
            req = req.header("x-dw-read-only", "1");
        }
        let resp = sender
            .send_request(req.body(Full::new(Bytes::new())).unwrap())
            .await
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        let status = resp.status().as_u16();
        let mut body = resp.into_body();
        let mut buf: Vec<u8> = Vec::new();
        if status >= 400 {
            let b = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            return Err(ClientError::Api {
                status,
                code: v["error"]["code"].as_str().unwrap_or("error").into(),
                message: v["error"]["message"].as_str().unwrap_or("").into(),
                body: v,
            });
        }
        while let Some(fr) = body.frame().await {
            let fr = fr.map_err(|e| ClientError::Connect(e.to_string()))?;
            if let Some(d) = fr.data_ref() {
                buf.extend_from_slice(d);
                while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    if let Ok(v) = serde_json::from_slice::<Value>(&line)
                        && !f(v)
                    {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Open a WebSocket to a tool terminal.
    pub async fn ws(&self, path: &str) -> Result<tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>, ClientError> {
        let stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        verify_peer(&stream, self.manager_peer)?;
        let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://dw{path}"))
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        if self.read_only {
            req.headers_mut().insert("x-dw-read-only", "1".parse().unwrap());
        }
        let (ws, _) = tokio_tungstenite::client_async(req, stream)
            .await
            .map_err(|e| ClientError::Connect(e.to_string()))?;
        Ok(ws)
    }
}
