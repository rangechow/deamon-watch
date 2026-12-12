//! A46 load measurement (ignored by default): operation feedback and API snapshot latency.
//! Real observation-to-TUI display, capacity boundaries and retention have separate tests.
//!
//! Run with: `cargo test --release --test latency -- --ignored --nocapture`
//! Set DW_LATENCY_ROUNDS to extend the run and collect periodic resource samples.

use serde_json::{Value, json};
mod common;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
    seen: std::cell::RefCell<Vec<(i32, dw::platform::OsIdentity)>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        // Remember only instances reported by our own run before attempting cleanup. A
        // failing storage/exit test must not leave its detached fixture behind on the host.
        let _ = self.dw(&["status", "--project", "load", "--format", "json"]);
        let _ = self.dw(&["manager", "shutdown", "--all-daemons", "--wait", "--wait-timeout", "10s"]);
        use std::os::fd::AsRawFd;
        let lock = self.root.path().join("manager.lock");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let held = std::fs::File::open(&lock)
                .map(|f| unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0)
                .unwrap_or(false);
            if !held {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(d) = dw::app::lifecycle::read_discovery(&dw::app::lifecycle::Paths::new(self.root.path()))
            && let Some(identity) = d.process_identity
        {
            let _ = dw::platform::signal_verified(d.pid, &identity, libc::SIGKILL);
        }
        let instances = self.seen.borrow().clone();
        for (pid, identity) in &instances {
            let _ = dw::platform::signal_verified(*pid, identity, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline
            && instances
                .iter()
                .any(|(pid, id)| !matches!(dw::platform::verify(*pid, id), dw::platform::ProcLookup::Absent))
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        for (pid, identity) in &instances {
            let _ = dw::platform::signal_verified(*pid, identity, libc::SIGKILL);
        }
    }
}

impl Env {
    fn dw(&self, args: &[&str]) -> (i32, String, String) {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_dw"))
            .args(args)
            .env("DW_ROOT", self.root.path())
            .current_dir(self.work.path())
            .output()
            .unwrap();
        if let Ok(value) = serde_json::from_slice::<Value>(&o.stdout)
            && let Some(d) = dw::app::lifecycle::read_discovery(&dw::app::lifecycle::Paths::new(self.root.path()))
            && value["manager_run_id"] == d.manager_run_id
            && let Some(items) = value["items"].as_array()
        {
            for item in items {
                if let Some(pid) = item["instance"]["pid"].as_i64()
                    && let Ok(identity) = serde_json::from_value::<dw::platform::OsIdentity>(item["instance"]["os_identity"].clone())
                {
                    let instance = (pid as i32, identity);
                    if !self.seen.borrow().contains(&instance) {
                        self.seen.borrow_mut().push(instance);
                    }
                }
            }
        }
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }
}

fn percentile(v: &mut [u128], p: f64) -> u128 {
    v.sort_unstable();
    assert!(!v.is_empty(), "percentiles require at least one measured sample");
    let i = ((v.len() as f64 - 1.0) * p).round() as usize;
    v[i]
}

async fn http(sock: &std::path::Path, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::UnixStream::connect(sock).await.unwrap();
    let b = body.map(|v| v.to_string()).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: dw\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
        b.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out);
    let status: u16 = text.split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
    let (a, b) = (body.find('{').unwrap_or(0), body.rfind('}').map(|i| i + 1).unwrap_or(body.len()));
    (status, serde_json::from_str(&body[a..b]).unwrap_or(Value::Null))
}

#[test]
#[ignore = "capacity/latency measurement; run explicitly with --ignored"]
fn a46_acceptance_and_display_latency() {
    let _serial = common::serial();
    let e = Env {
        root: tempfile::tempdir().unwrap(),
        work: tempfile::tempdir().unwrap(),
        seen: Default::default(),
    };
    e.dw(&["deployment", "init"]);
    // 12 foreground services, 200ms checks on one of them, one noisy writer
    let mut cfg = String::from("schema_version: 2\nproject_id: load\nservices:\n");
    for i in 0..12 {
        cfg.push_str(&format!("  s{i}:\n    mode: foreground\n    foreground: {{run: {{command: [/bin/sh, -c, \"i=0; while true; do echo tick-$i-{i}; sleep 0.05; done\"]}}, stop_timeout: 2s}}\n"));
        cfg.push_str("    recovery: {max_attempts: 2, interval: 500ms}\n");
    }
    let pids = e.work.path().join("pids");
    std::fs::create_dir_all(&pids).unwrap();
    let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daemon_pidfile.py");
    cfg.push_str(&format!(
        "  slow:\n    mode: daemon\n    env: {{DEMO_STATE: '{}'}}\n    daemon:\n      inspect: {{command: [/usr/bin/python3, '{}', inspect], response: dw-script-v1, timeout: 5s}}\n      start: {{command: [/usr/bin/python3, '{}', start], response: dw-script-v1, timeout: 5s}}\n      stop: {{command: [/usr/bin/python3, '{}', stop], response: dw-script-v1, timeout: 5s}}\n      force_stop: {{command: [/usr/bin/python3, '{}', force_stop], response: dw-script-v1, timeout: 5s}}\n      confirmation: {{interval: 100ms, timeout: 3s}}\n      watch_interval: 1s\n    checks:\n      hang:\n        exec: {{command: [/usr/bin/python3, '{}', check], response: dw-script-v1}}\n        interval: 200ms\n        timeout: 2s\n        failure_threshold: 100\n        success_threshold: 1\n",
        pids.display(), adapter.display(), adapter.display(), adapter.display(), adapter.display(), adapter.display()
    ));
    let cfgp = e.work.path().join("load.yaml");
    std::fs::write(&cfgp, cfg).unwrap();
    let (code, out, err) = e.dw(&["start", "-f", cfgp.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    // Manager startup confirms its API, not completion of Initial. Measure only once every
    // declared service is alive and every initial operation is durably terminal.
    let deadline = Instant::now() + Duration::from_secs(30);
    let (mut last_status, mut last_ops) = (String::new(), String::new());
    let mut settled = false;
    while Instant::now() < deadline {
        last_status = e.dw(&["status", "--format", "json"]).1;
        last_ops = e.dw(&["operation", "list", "--format", "json"]).1;
        let status = serde_json::from_str::<Value>(&last_status).unwrap_or(Value::Null);
        let ops = serde_json::from_str::<Value>(&last_ops).unwrap_or(Value::Null);
        let alive = status["items"]
            .as_array()
            .is_some_and(|items| items.len() == 13 && items.iter().all(|item| item["observed_liveness"] == "alive" && item["operation"].is_null()));
        let terminal = ops["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(|op| op["phase"] == "terminal" && op["result_pending"] != true));
        if alive && terminal {
            settled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        settled,
        "initial load did not settle; health={:?}; status={last_status}; operations={last_ops}",
        e.dw(&["manager", "health", "--format", "json"])
    );
    let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
    let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (mut accept, mut display, mut rej_lat, mut plan_lat) = (vec![], vec![], vec![], vec![]);
    let mut rejected = 0;
    let rounds = std::env::var("DW_LATENCY_ROUNDS")
        .map(|v| v.parse::<usize>().expect("integer DW_LATENCY_ROUNDS"))
        .unwrap_or(40);
    assert!(rounds > 0);
    let pid = d["pid"].as_i64().unwrap() as i32;
    let birth = serde_json::from_value(d["process_identity"].clone()).unwrap();
    let resources = |iteration: usize| {
        let rss = dw::platform::sample_process(pid, &birth).unwrap().rss_bytes;
        let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).ok().map(|r| r.count());
        let files = std::fs::read_dir(e.root.path().join("projects/load/output"))
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .collect::<Vec<_>>();
        println!(
            "round={iteration} manager_rss_bytes={rss} fd_count={fds:?} log_files={} log_bytes={}",
            files.len(),
            files.iter().sum::<u64>()
        );
    };
    resources(0);
    rt.block_on(async {
        for round in 0..rounds {
            // acceptance: an unrelated (idle) target's restart, sent while the noisy services run
            let t = Instant::now();
            let target = format!("s{}", round % 12);
            // binding a plan is part of the accepted path for multi-target/disruptive actions;
            // a single-target restart of a running service needs a plan, so preview first
            let tp = Instant::now();
            let (_, p) = http(&ctl, "POST", "/v1/plans", Some(&json!({"action": "restart", "targets": [target]}))).await;
            plan_lat.push(tp.elapsed().as_micros());
            let pid = p["plan"]["plan_id"].as_str().map(|x| x.to_string());
            let (s, v) = http(
                &ctl,
                "POST",
                "/v1/operations",
                Some(&json!({"action": "restart", "targets": [target], "confirmed_plan_id": pid, "origin_session_id": null})),
            )
            .await;
            if s == 202 {
                accept.push(t.elapsed().as_micros());
            } else {
                rej_lat.push(t.elapsed().as_micros());
            }
            assert!(s == 202 || s == 409 || s == 429, "unexpected {s} {v}");
            if s == 409 && round == 0 {
                println!(
                    "note: first attempt rejected with 409 ({}) — a previous operation still owned the target",
                    v["error"]["message"]
                );
            }
            if s != 202 {
                rejected += 1;
            }
            // API snapshot response; this does not measure the terminal's render delay.
            let t = Instant::now();
            let (status, snap) = http(&ctl, "GET", "/v1/services", None).await;
            display.push(t.elapsed().as_micros());
            assert_eq!(status, 200);
            assert_eq!(snap["manager_status"], "serving");
            if (round + 1) % 100 == 0 {
                resources(round + 1);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Account for all completed work, even a detached submitter, before teardown.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let (_, snap) = http(&ctl, "GET", "/v1/services", None).await;
                let ledger = &snap["message_budget"]["completion"];
                let (_, health) = http(&ctl, "GET", "/v1/health", None).await;
                assert_eq!(health["ok"], true, "{health}");
                let commits = &health["commits"];
                assert!(commits["peak"].as_u64().unwrap() <= commits["capacity"].as_u64().unwrap());
                if snap["active_operations"] == json!([]) && ledger["used"] == 0 && ledger["reserved"] == 0 && commits["in_flight"] == 0 {
                    println!("after drain completion={ledger} commits={commits}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("completion credits or outstanding work did not drain");
        resources(rounds);
    });
    assert!(
        !accept.is_empty(),
        "no requests were accepted; rejected={rejected}; health={:?}; operations={:?}",
        e.dw(&["manager", "health", "--format", "json"]),
        e.dw(&["operation", "list", "--format", "json"])
    );
    let (mut a, mut dsp) = (accept.clone(), display.clone());
    let (amax, dmax) = (*a.iter().max().unwrap_or(&0), (*dsp.iter().max().unwrap_or(&0)));
    println!(
        "acceptance  p50={}us p95={}us max={}us (n={}, rejected={})",
        percentile(&mut a, 0.5),
        percentile(&mut a, 0.95),
        amax,
        a.len(),
        rejected
    );
    println!(
        "preview     p50={}us p95={}us max={}us (the separate plan call made before each submission)",
        percentile(&mut plan_lat, 0.5),
        percentile(&mut plan_lat, 0.95),
        plan_lat.iter().max().unwrap_or(&0)
    );
    println!(
        "snapshot    p50={}us p95={}us max={}us",
        percentile(&mut dsp, 0.5),
        percentile(&mut dsp, 0.95),
        dmax
    );
    if !rej_lat.is_empty() {
        let rmax = *rej_lat.iter().max().unwrap();
        println!(
            "rejections  n={} p50={}us max={}us (explicit feedback also counts)",
            rej_lat.len(),
            percentile(&mut rej_lat, 0.5),
            rmax
        );
        assert!(rmax < 1_000_000, "explicit rejection must also be reported within 1s");
    }
    assert!(amax < 1_000_000, "acceptance must stay below 1s");
    assert!(dmax < 1_000_000, "API snapshot response must stay below 1s");
}
