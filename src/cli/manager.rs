//! Commands that shut down or reconfigure the manager.

use super::args::Common;
use super::entry::dur;
use super::logs::is_tty;
use super::render::{Out, render_op_env};
use super::request::connect;
use crate::client::Client;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

pub(super) async fn cmd_shutdown(stop_daemons: Vec<String>, all_daemons: bool, wait: bool, wait_timeout: &str, c: &Common) -> i32 {
    let out = Out::new(c);
    let cl = match connect(c, true).await {
        Ok(x) => x,
        Err(e) => return out.fail(&e),
    };
    let old_pid = cl.discovery.pid;
    let old_ident = cl.discovery.process_identity.clone();
    let run = cl.run_id();
    let root = cl.discovery.state_dir.clone();
    let _ = root;
    let rid = cl.new_request_id();
    let v = match cl
        .post(
            "/v1/manager/shutdown",
            &json!({"stop_daemons": stop_daemons, "all_daemons": all_daemons, "request_id": rid}),
        )
        .await
    {
        Ok((_, v)) => v,
        Err(e) => return out.fail(&e),
    };
    let op = v["operation_id"].as_str().unwrap_or("").to_string();
    if !wait {
        out.print(&v, |_| format!("exit accepted as operation {op}"));
        return 0;
    }
    let deadline = std::time::Instant::now() + dur(wait_timeout);
    let receipt_path = cl
        .discovery
        .diagnostics
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("receipts")
        .join(format!("exit-{run}.json"));
    loop {
        // online result
        if let Ok(v) = cl.get(&format!("/v1/operations/{op}?wait_ms=1000")).await {
            let o = &v["items"][0];
            if o["phase"] == "terminal" && o["outcome"] != "success" {
                out.print(&v, render_op_env);
                return 1;
            }
        }
        // offline proof: receipt + old process really gone
        let receipt: Option<Value> = std::fs::read(&receipt_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let gone = match &old_ident {
            Some(id) => matches!(crate::platform::verify(old_pid, id), crate::platform::ProcLookup::Absent),
            None => false,
        };
        if let Some(r) = &receipt
            && r["operation_id"] == op.as_str()
            && r["result"] == "success"
            && gone
        {
            out.print(&json!({"output_version": 1, "outcome": "success", "operation_id": op, "receipt": r}), |_| {
                format!("manager run {run} exited cleanly (operation {op})")
            });
            return 0;
        }
        if std::time::Instant::now() >= deadline {
            eprintln!(
                "dw: exit not confirmed within the wait timeout (receipt: {}, process gone: {gone})",
                receipt.is_some()
            );
            return if receipt.is_some() { 6 } else { 4 };
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

pub(super) async fn cmd_apply(files: Vec<PathBuf>, yes: bool, wait: bool, wait_timeout: &str, c: &Common) -> i32 {
    let out = Out::new(c);
    let cl = match connect(c, true).await {
        Ok(x) => x,
        Err(e) => return out.fail(&e),
    };
    let abs: Vec<String> = files
        .iter()
        .map(|f| {
            if f.is_absolute() {
                f.clone()
            } else {
                std::env::current_dir().unwrap().join(f)
            }
        })
        .map(|p| p.display().to_string())
        .collect();
    let pv = match cl.post("/v1/config/preview", &json!({"files": abs})).await {
        Ok((_, v)) => v["preview"].clone(),
        Err(e) => return out.fail(&e),
    };
    eprintln!("config apply preview:\n{}", serde_json::to_string_pretty(&pv).unwrap());
    if !yes {
        if !is_tty() {
            eprintln!("dw: confirmation required; pass --yes");
            return 2;
        }
        eprint!("restart the manager to apply? foreground services listed above will be interrupted [y/N] ");
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
        if !s.trim().eq_ignore_ascii_case("y") {
            return 5;
        }
    }
    let digest = pv["candidate_digest"].as_str().unwrap_or("").to_string();
    let rid = cl.new_request_id();
    let v = match cl
        .post("/v1/config/apply", &json!({"files": abs, "confirm_digest": digest, "request_id": rid}))
        .await
    {
        Ok((_, v)) => v,
        Err(e) => return out.fail(&e),
    };
    let op = v["operation_id"].as_str().unwrap_or("").to_string();
    if !wait {
        out.print(&v, |_| format!("config apply accepted as operation {op}"));
        return 0;
    }
    let old_run = cl.run_id();
    let deadline = std::time::Instant::now() + dur(wait_timeout);
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if let Ok(nc) = Client::connect(c.project.as_deref(), false).await {
            if nc.run_id() != old_run {
                if let Ok(ov) = nc.get(&format!("/v1/operations/{op}")).await {
                    let o = &ov["items"][0];
                    if o["phase"] == "terminal" && o["result_pending"] != true {
                        let applied = o["outcome"] == "success"
                            && o["action"] == "apply"
                            && o["manager_run_id"] == old_run
                            && o["extra"]["stage"] == "applied"
                            && o["extra"]["new_run_id"] == nc.run_id()
                            && o["extra"]["applied_candidate"] == digest
                            && nc.hello["candidate_digest"] == digest
                            && nc.hello["store_id"] == cl.hello["store_id"]
                            && nc.hello["deployment_id"] == cl.hello["deployment_id"]
                            && nc.hello["project_id"] == cl.hello["project_id"]
                            && nc.hello["launch_mode"] == cl.hello["launch_mode"];
                        out.print(&ov, |_| {
                            format!(
                                "config apply {op}: {} (new run {}, pid {})",
                                if applied { "applied" } else { "failed" },
                                nc.run_id(),
                                nc.discovery.pid
                            )
                        });
                        return if applied { 0 } else { 1 };
                    }
                }
            } else if let Ok(ov) = nc.get(&format!("/v1/operations/{op}")).await
                && ov["items"][0]["phase"] == "terminal"
                && ov["items"][0]["outcome"] == "failed"
            {
                out.print(&ov, render_op_env);
                return 1;
            }
        }
        if std::time::Instant::now() >= deadline {
            eprintln!("dw: config apply not confirmed within the wait timeout; query 'dw operation get {op}'");
            return 4;
        }
    }
}
