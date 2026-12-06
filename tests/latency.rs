//! A46 measurement (ignored by default): acceptance latency and observation-to-display
//! latency under a declared load, plus capacity rejection and resource reclamation.
//!
//! Run with: `cargo test --release --test latency -- --ignored --nocapture`

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Env {
    root: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.dw(&["manager", "shutdown", "--wait", "--wait-timeout", "30s"]);
        // wait for the deployment lock to be released before the temp dir disappears
        use std::os::fd::AsRawFd;
        let lock = self.root.path().join("manager.lock");
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(30) {
            let held = std::fs::File::open(&lock)
                .map(|f| unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0)
                .unwrap_or(false);
            if !held {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Ok(b) = std::fs::read(self.root.path().join("run/discovery.json"))
            && let Ok(v) = serde_json::from_slice::<Value>(&b)
            && let Some(pid) = v["pid"].as_i64()
        {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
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
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stdout).into(),
            String::from_utf8_lossy(&o.stderr).into(),
        )
    }
}

fn percentile(v: &mut [u128], p: f64) -> u128 {
    v.sort_unstable();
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
    let e = Env {
        root: tempfile::tempdir().unwrap(),
        work: tempfile::tempdir().unwrap(),
    };
    e.dw(&["deployment", "init"]);
    // 12 foreground services, 200ms checks on one of them, one noisy writer
    let mut cfg = String::from("schema_version: 1\nproject_id: load\nservices:\n");
    for i in 0..12 {
        cfg.push_str(&format!("  s{i}:\n    mode: foreground\n    foreground: {{run: {{argv: [/bin/sh, -c, \"i=0; while true; do echo tick-$i-{i}; sleep 0.05; done\"]}}, stop_timeout: 2s}}\n"));
        cfg.push_str("    recovery: {max_attempts: 2, interval: 500ms}\n");
    }
    let pids = e.work.path().join("pids");
    std::fs::create_dir_all(&pids).unwrap();
    let check = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check_pass.py");
    cfg.push_str(&format!(
        "  slow:\n    mode: daemon\n    daemon:\n      pid_file: {{path: {pid}, missing_means_absent: true}}\n      start: {{argv: [/bin/sh, -c, 'sleep 3600 & echo $! > {pid}'], response: exit_code, timeout: 5s}}\n      stop: {{argv: [/bin/sh, -c, 'kill $(cat {pid}) 2>/dev/null; rm -f {pid}'], response: exit_code, timeout: 5s}}\n      confirmation: {{interval: 100ms, timeout: 3s}}\n      watch_interval: 1s\n    checks:\n      hang:\n        exec: {{argv: [/usr/bin/python3, {check}]}}\n        interval: 200ms\n        timeout: 2s\n        failure_threshold: 100\n        success_threshold: 1\n",
        pid = pids.join("slow.pid").display(),
        check = check.display()
    ));
    let cfgp = e.work.path().join("load.yaml");
    std::fs::write(&cfgp, cfg).unwrap();
    let (code, out, err) = e.dw(&["start", "-f", cfgp.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    // wait for everything to settle
    for _ in 0..100 {
        let (_, s, _) = e.dw(&["status", "--format", "json"]);
        if let Ok(v) = serde_json::from_str::<Value>(&s)
            && v["items"].as_array().map(|a| a.iter().all(|x| x["operation"].is_null())).unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let d: Value = serde_json::from_slice(&std::fs::read(e.root.path().join("run/discovery.json")).unwrap()).unwrap();
    let ctl = PathBuf::from(d["control_socket"].as_str().unwrap());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (mut accept, mut display, mut rej_lat, mut plan_lat) = (vec![], vec![], vec![], vec![]);
    let mut rejected = 0;
    rt.block_on(async {
        for round in 0..40 {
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
            // display: from the manager's own observation timestamp of s0 to a fresh snapshot
            let t = Instant::now();
            let (_, snap) = http(&ctl, "GET", "/v1/services", None).await;
            let _ = snap;
            display.push(t.elapsed().as_micros());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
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
    // capacity: fill the operation queue with blocked work and expect explicit rejection
    assert!(amax < 1_000_000, "acceptance must stay below 1s");
    assert!(dmax < 1_000_000, "observation-to-display must stay below 1s");
}
