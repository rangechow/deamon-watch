//! Real PTY frontend contracts. These tests use the real deployment lease and no preference files.
mod common;
use portable_pty::{CommandBuilder, PtySize};
use serde_json::Value;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
const BIN: &str = env!("CARGO_BIN_EXE_dw");
struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
    _serial: common::SerialGuard,
}
impl Env {
    fn new() -> Self {
        let e = Self::with_config(|_| {
            r#"
schema_version: 2
project_id: frontend-contracts
frontend_sessions: {idle_timeout: 3s, max_lifetime: 2m}
services:
  a:
    mode: foreground
    recovery: {enabled: false}
    foreground: {run: {command: [/bin/sleep, '300']}, stop_timeout: 1s}
  b:
    mode: foreground
    recovery: {enabled: false}
    foreground: {run: {command: [/bin/sleep, '300']}, stop_timeout: 1s}
tools:
  alpha: {command: [/bin/cat]}
  beta: {command: [/bin/cat]}
"#
            .into()
        });
        e.until(|| {
            e.json(&["status"])["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["observed_liveness"] == "alive" && s["operation"].is_null())
        });
        e
    }
    fn with_config(config: impl FnOnce(&std::path::Path) -> String) -> Self {
        let serial = common::serial();
        let e = Self {
            root: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
            _serial: serial,
        };
        e.ok(&["deployment", "init"]);
        let file = e.work.path().join("dw.yaml");
        std::fs::write(&file, config(e.work.path())).unwrap();
        e.ok(&["start", "-f", file.to_str().unwrap()]);
        e
    }
    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(BIN)
            .args(args)
            .env("DW_ROOT", self.root.path())
            .current_dir(self.work.path())
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) {
        let o = self.run(args);
        assert!(
            o.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
    fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.extend(["--format", "json"]);
        let o = self.run(&args);
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn reload(&self, overlay: &str) {
        // Keep the exact root used at startup, including the /var prefix on macOS.
        let base = self.work.path().join("dw.yaml");
        let layer = self.work.path().join("overlay.yaml");
        std::fs::write(&layer, overlay).unwrap();
        self.ok(&["config", "reload", "-f", base.to_str().unwrap(), "-f", layer.to_str().unwrap(), "--yes"]);
    }
    fn until(&self, mut f: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < deadline, "manager condition timed out");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}
impl Drop for Env {
    fn drop(&mut self) {
        let paths = dw::app::lifecycle::Paths::new(self.root.path());
        let Some(d) = dw::app::lifecycle::read_discovery(&paths) else {
            return;
        };
        if d.project_id != "frontend-contracts" || !d.state_dir.starts_with(self.root.path()) {
            return;
        }
        let status = self.run(&["status", "--format", "json"]);
        let mut owned = vec![];
        if let Ok(v) = serde_json::from_slice::<Value>(&status.stdout) {
            for s in v["items"].as_array().into_iter().flatten() {
                if let Some(pid) = s["instance"]["pid"].as_i64()
                    && let dw::platform::ProcLookup::Found(p) = dw::platform::proc_lookup(pid as i32)
                {
                    owned.push((pid as i32, p.identity));
                }
            }
        }
        let result = self.run(&["manager", "shutdown", "--wait", "--wait-timeout", "15s"]);
        if !result.status.success() {
            eprintln!(
                "frontend test manager shutdown failed: {} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            if let Some(identity) = &d.process_identity
                && matches!(dw::platform::verify(d.pid, identity), dw::platform::ProcLookup::Found(_))
            {
                unsafe {
                    libc::kill(d.pid, libc::SIGKILL);
                }
            }
            for (pid, identity) in owned {
                if matches!(dw::platform::verify(pid, &identity), dw::platform::ProcLookup::Found(_)) {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while matches!(dw::platform::domain_owner(), Ok(dw::platform::DomainOwner::Busy(_))) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Frontend {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    rx: Receiver<Vec<u8>>,
    parser: vt100::Parser,
}
impl Frontend {
    fn open(e: &Env, session: Option<&str>) -> Self {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 36,
                cols: 132,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("real PTY required for frontend contracts");
        let mut c = CommandBuilder::new(BIN);
        c.arg("tui");
        if let Some(s) = session {
            c.arg("--session");
            c.arg(s);
        }
        c.env("DW_ROOT", e.root.path());
        c.env("TERM", "xterm-256color");
        // /dev/null cannot hold preference files. Connecting must still work.
        c.env("XDG_CONFIG_HOME", "/dev/null");
        c.cwd(e.work.path());
        let child = pair.slave.spawn_command(c).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0; 32768];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            child,
            _master: pair.master,
            writer,
            rx,
            parser: vt100::Parser::new(NonZeroU16::new(36).unwrap(), NonZeroU16::new(132).unwrap(), 1000),
        }
    }
    fn send(&mut self, s: &[u8]) {
        self.writer.write_all(s).unwrap();
        self.writer.flush().unwrap();
    }
    fn text(&mut self) -> String {
        while let Ok(b) = self.rx.try_recv() {
            self.parser.process(&b);
        }
        self.parser.screen().contents()
    }
    fn wait(&mut self, needle: &str) -> i64 {
        self.wait_visibility(needle, true)
    }
    fn wait_absent(&mut self, needle: &str) {
        self.wait_visibility(needle, false);
    }
    fn wait_visibility(&mut self, needle: &str, visible: bool) -> i64 {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let screen = self.text();
            if screen.contains(needle) == visible {
                return dw::util::now_ms();
            }
            assert!(
                Instant::now() < until,
                "TUI did not set visibility of {needle:?} to {visible}; current screen:\n{screen}"
            );
            if let Ok(b) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.parser.process(&b);
            }
        }
    }
    fn finish(&mut self) -> u32 {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.exit_code();
            }
            self.text();
            assert!(Instant::now() < until, "frontend did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Frontend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn real_tui_retains_resumes_ends_sessions_and_routes_tool_input() {
    let e = Env::new();
    let mut tui = Frontend::open(&e, None);
    tui.wait("project frontend-contracts");
    tui.wait("selected: a");
    tui.send(b"j");
    tui.wait("selected: b");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
    let list = e.json(&["session", "list"]);
    let session = list["items"][0].clone();
    let id = session["session_id"].as_str().unwrap();
    assert!(session["ended"].is_null());
    assert_eq!(session["context"]["selected"], "b");
    let mut tui = Frontend::open(&e, Some(id));
    tui.wait("selected: b");
    // Active navigation outlasts the configured idle limit; background state polling alone does not extend it.
    for _ in 0..5 {
        tui.send(b"k");
        std::thread::sleep(Duration::from_millis(400));
        tui.send(b"j");
        std::thread::sleep(Duration::from_millis(400));
    }
    let resumed = e.json(&["session", "resume", id]);
    assert!(resumed["items"][0]["ended"].is_null());
    assert_eq!(
        e.json(&["session", "list"])["items"].as_array().unwrap().len(),
        1,
        "resume must not create another frontend"
    );
    tui.send(b"Q");
    tui.wait("End only this frontend session");
    tui.send(b"y");
    assert_eq!(tui.finish(), 0);
    assert_eq!(e.json(&["session", "list"])["items"][0]["ended"], "ended by user");
    let before = e.json(&["status"])["items"][0]["instance"]["pid"].clone();
    let mut tui = Frontend::open(&e, None);
    tui.wait("selected: a");
    tui.send(b"t");
    tui.wait("start tool: beta");
    tui.send(b"j\r");
    tui.wait("tool:beta");
    tui.send(b"y");
    e.until(|| {
        e.json(&["tool", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["tool"] == "beta" && t["status"]["state"] == "running")
    });
    // Wait for the manager snapshot before opening the picker.
    std::thread::sleep(Duration::from_millis(300));
    tui.send(b"T");
    tui.wait("beta tool-");
    tui.send(b"\r");
    tui.wait("input lease held");
    tui.send(b"r-service-key-in-tool\n");
    tui.wait("r-service-key-in-tool");
    assert_eq!(
        e.json(&["status"])["items"][0]["instance"]["pid"],
        before,
        "tool input must not restart the service"
    );
    tui.send(&[1, 27]);
    tui.wait("selected: a");
    tui.send(b"E");
    tui.wait("end tools");
    tui.send(b"\r");
    tui.wait("End this tool");
    tui.send(b"y");
    e.until(|| {
        e.json(&["tool", "list"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"]["state"] != "running")
    });
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
}

#[test]
fn real_tui_observation_to_display_meets_one_second_target() {
    let e = Env::new();
    let mut tui = Frontend::open(&e, None);
    tui.wait("selected: a");
    tui.wait("alive");
    let pid = e.json(&["status"])["items"][0]["instance"]["pid"].as_i64().unwrap();
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    let displayed_ms = tui.wait("absent");
    let state = e.json(&["status"]);
    let observed_ms = state["items"][0]["observation"]["at_ms"].as_i64().unwrap();
    let elapsed = displayed_ms - observed_ms;
    println!("real PTY observation_to_display_ms={elapsed}; load=2 foreground services, 1 connected TUI, 132x36 terminal");
    assert!((0..=1000).contains(&elapsed), "observation-to-render exceeded 1s: {elapsed} ms");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
}

#[test]
fn real_tui_table_metrics_popups_and_restart_results_keep_logs_visible() {
    let e = Env::new();
    let mut tui = Frontend::open(&e, None);
    tui.wait("selected: a");
    tui.wait("MiB");
    let screen = tui.text();
    let rows: Vec<_> = screen.lines().collect();
    let table = rows.iter().position(|row| row.contains("NAME") && row.contains("UPTIME")).unwrap();
    let log = rows.iter().position(|row| row.contains("log: svc:a")).unwrap();
    assert!(table < log, "{screen}");
    assert!(
        rows[table].contains("PID") && rows[table].contains("CPU%") && rows[table].contains("MEM"),
        "{screen}"
    );
    tui.wait("A About");
    tui.send(b"A");
    tui.wait("About dw");
    tui.wait(concat!("dw ", env!("CARGO_PKG_VERSION")));
    tui.wait("https://github.com/rangechow/deamon-watch");
    tui.wait("selected: a");
    tui.send(b"\x1b");
    tui.wait_absent("About dw");
    tui.wait("log: svc:a");
    // Unlike the popup, the lower detail view leaves the service list interactive.
    tui.send(b"\x1b[C");
    tui.wait("detail: a");
    tui.wait_absent("log: svc:a");
    tui.send(b"j");
    tui.wait("detail: b");
    let screen = tui.text();
    assert!(
        screen.contains("NAME") && screen.contains("liveness alive") && screen.contains("selected: b"),
        "{screen}"
    );
    tui.send(b"v");
    tui.wait("log: svc:b");
    tui.send(b"kv");
    tui.wait("detail: a");
    tui.send(b"\x1b[D");
    tui.wait("log: svc:a");
    tui.send(b"d");
    tui.wait("detail: a");
    tui.wait("liveness alive");
    tui.send(b"\x1b");
    tui.wait_absent("detail: a");
    tui.wait("selected: a");
    tui.send(b"r");
    tui.wait("restart → a");
    tui.send(b"y");
    tui.wait("restart: success");
    let screen = tui.text();
    assert!(screen.contains("NAME") && screen.contains("log: svc:a"), "{screen}");
    assert!(!screen.contains("operations / last result"), "{screen}");
    tui.send(b"o");
    tui.wait("operations / last result");
    tui.wait("terminal success");
    tui.send(b"\x1b");
    tui.wait_absent("operations / last result");
    tui.wait("selected: a");
    tui.send(b"j");
    tui.wait("selected: b");
    tui.wait("log: svc:b");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
}

#[test]
fn read_only_config_api_limits_previews_to_the_declared_source_and_revision() {
    let e = Env::with_config(|work| {
        std::fs::create_dir(work.join("private-conf")).unwrap();
        std::fs::write(work.join("private-conf/app.ini"), "only-in-file=42\n").unwrap();
        std::fs::write(work.join("outside.ini"), "not-declared").unwrap();
        r#"
schema_version: 2
project_id: frontend-contracts
services:
  a:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '300']}}
    configs: [{id: main, path: private-conf}]
"#
        .into()
    });
    let rt = tokio::runtime::Runtime::new().unwrap();
    let reader = rt.block_on(dw::client::Client::connect(Some("frontend-contracts"), false)).unwrap();
    let get = |path: &str| {
        rt.block_on(reader.get(path)).map_err(|error| match error {
            dw::client::ClientError::Api { code, body, .. } => {
                assert_eq!(body["items"], serde_json::json!([]));
                code
            }
            other => panic!("{other}"),
        })
    };
    let snapshot = get("/v1/services").unwrap();
    assert_eq!(snapshot["items"][0]["config_sources"], serde_json::json!(["main"]));
    assert!(!snapshot.to_string().contains("private-conf"));
    let revision = snapshot["config_revision"].as_str().unwrap();
    let request = |service: &str, source: &str, path: &str| get(&format!("/v1/config-files?service={service}&source={source}&revision={revision}&path={path}"));
    let directory = request("a", "main", "").unwrap();
    assert_eq!(directory["items"][0]["entries"][0]["name"], "app.ini");
    assert_eq!(request("a", "main", "app.ini").unwrap()["items"][0]["text"], "only-in-file=42\n");
    for response in [&reader.hello, &snapshot, &directory, &get("/v1/config").unwrap()] {
        assert!(!response.to_string().contains("only-in-file"));
    }
    assert_eq!(request("unknown", "main", "app.ini").unwrap_err(), "not_found");
    assert_eq!(request("a", "unknown", "app.ini").unwrap_err(), "not_found");
    assert_eq!(request("a", "main", "%2E%2E%2Foutside.ini").unwrap_err(), "invalid_request");

    e.reload("services:\n  a: {configs: []}\n");
    assert_eq!(request("a", "main", "app.ini").unwrap_err(), "conflict");
    assert!(get("/v1/services").unwrap()["items"][0].get("config_sources").is_none());
}

#[test]
fn real_tui_browses_service_configs_and_keeps_previews_out_of_logs_and_sessions() {
    let e = Env::with_config(|work| {
        let app = work.join("app");
        std::fs::create_dir_all(app.join("conf/nested")).unwrap();
        std::fs::write(app.join("conf/nested/base.ini"), "base=true\n").unwrap();
        std::fs::write(app.join("conf/nested/port +&%.ini"), "preview-only=first\n").unwrap();
        std::fs::write(app.join("other.ini"), "preview-only=other\n").unwrap();
        r#"
schema_version: 2
project_id: frontend-contracts
services:
  a:
    mode: foreground
    cwd: app
    foreground: {run: {command: [/bin/sh, -c, 'echo retained-service-log; exec /bin/sleep 300']}, stop_timeout: 1s}
    configs: [{id: main, path: conf}, {id: extra, path: other.ini}]
"#
        .into()
    });
    let mut tui = Frontend::open(&e, None);
    tui.wait("retained-service-log");
    tui.send(b"c");
    tui.wait("nested");
    tui.send(b"\r");
    tui.wait("port +&%.ini");
    tui.send(b"j\r");
    tui.wait("preview-only=first");
    std::fs::write(e.work.path().join("app/conf/nested/port +&%.ini"), "preview-only=updated\n").unwrap();
    tui.send(b"R");
    tui.wait("preview-only=updated");
    tui.send(b"\x7f");
    tui.wait("base.ini");
    tui.send(b"\t");
    tui.wait("preview-only=other");
    tui.send(b"\x1b");
    tui.wait("retained-service-log");
    assert!(!tui.text().contains("preview-only"));

    // Wait for the new service declaration in the same frontend before browsing the replaced source.
    std::fs::write(e.work.path().join("app/revised.ini"), "preview-only=reloaded\n").unwrap();
    e.until(|| e.json(&["status"])["items"][0]["operation"].is_null());
    e.reload("services:\n  a: {display_name: revised-app, configs: [{id: main, path: revised.ini}]}\n");
    tui.send(b"v");
    tui.wait("revised-app");
    tui.send(b"vc");
    tui.wait("preview-only=reloaded");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
    assert!(!e.json(&["session", "list"]).to_string().contains("preview-only"));
    let logs = e.run(&["logs", "--service", "a"]);
    let text = String::from_utf8_lossy(&logs.stdout);
    assert!(
        logs.status.success() && text.contains("retained-service-log") && !text.contains("preview-only"),
        "{text}"
    );
}

#[test]
fn tool_websocket_enforces_session_capability_input_sequence_and_expiry() {
    use dw::terminal::{TermClientFrame, TermFrame};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    let e = Env::new();
    let task = e.json(&["tool", "start", "alpha"])["items"][0]["task_id"].as_str().unwrap().to_string();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let control = dw::client::Client::connect(Some("frontend-contracts"), true).await.unwrap();
        let reader = dw::client::Client::connect(Some("frontend-contracts"), false).await.unwrap();
        let ro = reader.post("/v1/frontend-sessions", &json!({})).await.unwrap().1["items"][0]["session_id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut ws = control.ws(&format!("/v1/tools/{task}/attach?session_id={ro}")).await.unwrap();
        let msg = |f: TermClientFrame| tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(&f).unwrap().into());
        ws.send(msg(TermClientFrame::AcquireLease)).await.unwrap();
        let readonly_rejected = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) = ws.next().await {
                match serde_json::from_str::<TermFrame>(&t).unwrap() {
                    TermFrame::Error { .. } => return true,
                    TermFrame::Lease { granted: true, .. } => return false,
                    _ => {}
                }
            }
            false
        })
        .await
        .unwrap();
        assert!(readonly_rejected, "a control socket must not upgrade a read-only session");
        ws.close(None).await.unwrap();
        let session = control.post("/v1/frontend-sessions", &json!({})).await.unwrap().1["items"][0]["session_id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut ws = control.ws(&format!("/v1/tools/{task}/attach?session_id={session}")).await.unwrap();
        ws.send(msg(TermClientFrame::AcquireLease)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) = ws.next().await
                    && matches!(serde_json::from_str::<TermFrame>(&t).unwrap(), TermFrame::Lease { granted: true, .. })
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let input = TermClientFrame::Input {
            seq: 1,
            data_b64: dw::terminal::encode_b64(b"once\n"),
        };
        ws.send(msg(input.clone())).await.unwrap();
        ws.send(msg(input)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) = ws.next().await
                    && let TermFrame::Error { message } = serde_json::from_str::<TermFrame>(&t).unwrap()
                    && message.contains("out of order")
                {
                    break;
                }
            }
        })
        .await
        .expect("duplicate input sequence must be rejected by the WebSocket boundary");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) = ws.next().await
                    && let TermFrame::Lease { granted: false, .. } = serde_json::from_str::<TermFrame>(&t).unwrap()
                {
                    break;
                }
            }
        })
        .await
        .expect("idle frontend expiry must revoke input even while socket stays open");
        let next = control.post("/v1/frontend-sessions", &json!({})).await.unwrap().1["items"][0]["session_id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut new_ws = control.ws(&format!("/v1/tools/{task}/attach?session_id={next}")).await.unwrap();
        new_ws.send(msg(TermClientFrame::AcquireLease)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) = new_ws.next().await
                    && let TermFrame::Lease { granted, .. } = serde_json::from_str::<TermFrame>(&t).unwrap()
                {
                    assert!(granted);
                    break;
                }
            }
        })
        .await
        .unwrap();
        new_ws.close(None).await.unwrap();
        ws.close(None).await.unwrap();
    });
}

#[test]
fn empty_project_and_empty_filter_remain_safe_in_a_real_tui() {
    let empty = Env::with_config(|_| "schema_version: 2\nproject_id: frontend-contracts\nservices: {}\n".into());
    let status = empty.json(&["status"]);
    assert_eq!(status["items"], serde_json::json!([]));
    let mut tui = Frontend::open(&empty, None);
    tui.wait("services (empty project)");
    tui.send(b"s");
    tui.wait("select a target first");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
    assert_eq!(
        empty.json(&["operation", "list"])["items"],
        serde_json::json!([]),
        "empty selection must not operate on all services"
    );
    drop(tui);
    drop(empty);

    let env = Env::new();
    let before: Vec<_> = env.json(&["status"])["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["instance"]["pid"].clone())
        .collect();
    let mut tui = Frontend::open(&env, None);
    tui.wait("selected: a");
    tui.send(b"gdefinitely-no-such-service\r");
    tui.wait("selected: none");
    tui.send(b"s");
    tui.wait("select a target first");
    tui.send(b"q");
    assert_eq!(tui.finish(), 0);
    let after: Vec<_> = env.json(&["status"])["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["instance"]["pid"].clone())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn disabled_manual_controls_keep_recovery_disabled_and_observe_rejects_mutations() {
    let e = Env::with_config(|work| {
        format!(
            r#"
schema_version: 2
project_id: frontend-contracts
services:
  disabled:
    enabled: false
    mode: foreground
    recovery: {{enabled: true, max_attempts: 2, interval: 100ms}}
    foreground: {{run: {{command: [/bin/sleep, '300']}}, stop_timeout: 1s}}
  observed:
    management: observe
    mode: daemon
    daemon:
      pid_file: {{path: '{}', missing_means_absent: true}}
      watch_interval: 100ms
actions:
  mutate:
    targets: [observed]
    steps: [{{command: [/usr/bin/touch, '{}'], response: exit_code}}]
tools:
  mutate:
    command: [/usr/bin/touch, '{}']
    targets: [observed]
    concurrency: exclusive
"#,
            work.join("observed.pid").display(),
            work.join("task-ran").display(),
            work.join("tool-ran").display()
        )
    });
    let service = |name: &str| {
        e.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["service_id"] == name)
            .unwrap()
            .clone()
    };
    e.until(|| service("disabled")["observed_liveness"] == "absent");
    assert_eq!(service("disabled")["enabled"], false);
    e.ok(&["service", "start", "-s", "disabled", "--wait"]);
    let first = service("disabled")["instance"]["pid"].as_i64().unwrap();
    assert_eq!(service("disabled")["recovery"]["state"], "disabled");
    unsafe {
        libc::kill(first as i32, libc::SIGKILL);
    }
    e.until(|| service("disabled")["observed_liveness"] == "absent");
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(service("disabled")["observed_liveness"], "absent");
    assert_eq!(service("disabled")["recovery"]["used"], 0);
    e.ok(&["service", "start", "-s", "disabled", "--wait"]);
    e.ok(&["service", "stop", "-s", "disabled", "--yes", "--wait"]);
    assert_eq!(service("disabled")["enabled"], false);
    assert_eq!(service("disabled")["recovery"]["state"], "disabled");
    for args in [
        vec!["service", "start", "-s", "observed", "--yes", "--wait"],
        vec!["service", "stop", "-s", "observed", "--yes", "--wait"],
        vec!["service", "restart", "-s", "observed", "--yes", "--wait"],
        vec!["task", "run", "mutate", "--yes", "--wait"],
        vec!["tool", "start", "mutate", "--yes"],
    ] {
        let out = e.run(&args);
        assert!(!out.status.success(), "observe-only mutation was accepted: {args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("observe-only"),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(!e.work.path().join("task-ran").exists());
    assert!(!e.work.path().join("tool-ran").exists());
    e.until(|| service("observed")["observed_liveness"] == "absent");
    assert_eq!(service("observed")["management"], "observe");
}

struct ExternalSleep(std::process::Child);
impl Drop for ExternalSleep {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn unknown_dependency_then_alive_starts_once_and_cancel_prevents_late_start() {
    let e = Env::with_config(|work| {
        std::fs::write(work.join("dependency.pid"), "invalid-pid").unwrap();
        let command = format!("printf x >> '{}'; exec /bin/sleep 300", work.join("starts").display());
        format!(
            r#"
schema_version: 2
project_id: frontend-contracts
services:
  dependency:
    management: observe
    mode: daemon
    daemon:
      pid_file: {{path: '{}', missing_means_absent: false}}
      watch_interval: 100ms
  downstream:
    enabled: false
    mode: foreground
    foreground:
      run: {{command: [/bin/sh, -c, {}]}}
      stop_timeout: 1s
    depends_on: {{dependency: {{coupling: order}}}}
"#,
            work.join("dependency.pid").display(),
            serde_json::to_string(&command).unwrap()
        )
    });
    let mut external = ExternalSleep(Command::new("/bin/sleep").arg("300").spawn().unwrap());

    let service = |id: &str| {
        e.json(&["status"])["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["service_id"] == id)
            .unwrap()
            .clone()
    };
    e.until(|| service("dependency")["observed_liveness"] == "unknown");
    let first = e.json(&["service", "start", "-s", "downstream"])["operation_id"].as_str().unwrap().to_string();
    e.until(|| {
        e.json(&["operation", "get", &first])["items"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["phase"] == "waiting_dependencies")
    });
    assert!(!e.work.path().join("starts").exists());
    std::fs::write(e.work.path().join("dependency.pid"), external.0.id().to_string()).unwrap();
    e.ok(&["operation", "get", &first, "--wait", "--wait-timeout", "5s"]);
    assert_eq!(std::fs::read_to_string(e.work.path().join("starts")).unwrap(), "x");
    e.ok(&["service", "stop", "-s", "downstream", "--yes", "--wait"]);
    std::fs::write(e.work.path().join("dependency.pid"), "invalid-pid").unwrap();
    e.until(|| service("dependency")["observed_liveness"] == "unknown");
    let cancelled = e.json(&["service", "start", "-s", "downstream"])["operation_id"].as_str().unwrap().to_string();
    e.until(|| {
        e.json(&["operation", "get", &cancelled])["items"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["phase"] == "waiting_dependencies")
    });
    e.ok(&["operation", "cancel", &cancelled]);
    e.until(|| e.json(&["operation", "get", &cancelled])["items"][0]["phase"] == "terminal");
    assert_eq!(e.json(&["operation", "get", &cancelled])["items"][0]["outcome"], "cancelled");
    std::fs::write(e.work.path().join("dependency.pid"), external.0.id().to_string()).unwrap();
    e.until(|| service("dependency")["observed_liveness"] == "alive");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(service("downstream")["observed_liveness"], "absent");
    assert_eq!(std::fs::read_to_string(e.work.path().join("starts")).unwrap(), "x");
    external.0.kill().unwrap();
    external.0.wait().unwrap();
}

#[test]
fn instant_task_results_are_queryable_after_completion_with_real_exit_codes() {
    let e = Env::with_config(|_| {
        r#"
schema_version: 2
project_id: frontend-contracts
services:
  target:
    enabled: false
    mode: foreground
    foreground: {run: {command: [/bin/sleep, '300']}}
actions:
  success:
    targets: [target]
    steps: [{command: [/usr/bin/true], response: exit_code}]
  failure:
    targets: [target]
    steps: [{command: [/usr/bin/false], response: exit_code}]
"#
        .into()
    });
    for (task, exit_code, outcome) in [("success", 0, "success"), ("failure", 1, "failed")] {
        let first = e.run(&["task", "run", task, "--wait", "--format", "json"]);
        assert_eq!(
            first.status.code(),
            Some(exit_code),
            "{} {}",
            String::from_utf8_lossy(&first.stdout),
            String::from_utf8_lossy(&first.stderr)
        );
        let completed: Value = serde_json::from_slice(&first.stdout).unwrap();
        let id = completed["operation_id"].as_str().unwrap();
        assert_eq!(completed["items"][0]["phase"], "terminal");
        let later = e.run(&["operation", "get", id, "--wait", "--wait-timeout", "1s", "--format", "json"]);
        assert_eq!(later.status.code(), Some(exit_code));
        let result: Value = serde_json::from_slice(&later.stdout).unwrap();
        assert_eq!(result["items"][0]["outcome"], outcome);
        assert_eq!(result["items"][0]["phase"], "terminal");
    }
}
