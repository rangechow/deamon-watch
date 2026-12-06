//! Manager requests, operation submission, and waiting.

use super::args::Common;
use super::entry::dur;
use super::logs::is_tty;
use super::render::{Out, render_op_env};
use crate::client::{Client, ClientError};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn connect(c: &Common, control: bool) -> Result<Client, ClientError> {
    Client::connect(c.project.as_deref(), control).await
}

pub(super) async fn simple_get(c: &Common, path: &str, text: impl FnOnce(&Value) -> String) -> i32 {
    let out = Out::new(c);
    match connect(c, false).await {
        Ok(cl) => match cl.get(path).await {
            Ok(v) => {
                out.print(&v, text);
                0
            }
            Err(e) => out.fail(&e),
        },
        Err(e) => out.fail(&e),
    }
}

pub(super) async fn submit_op(
    action: &str,
    services: &[String],
    params: std::collections::BTreeMap<String, String>,
    c: &Common,
    wait: bool,
    wait_timeout: &str,
    yes: bool,
) -> i32 {
    let out = Out::new(c);
    let cl = match connect(c, true).await {
        Ok(x) => x,
        Err(e) => return out.fail(&e),
    };
    // Impact preview: the server decides whether confirmation is required and enforces it
    // via confirmed_plan_id; --yes only skips the interactive prompt, never the check.
    let mut plan_id: Option<String> = None;
    if !action.starts_with("task:") {
        match cl.post("/v1/plans", &json!({"action": action, "targets": services})).await {
            Ok((_, p)) => {
                let plan = &p["plan"];
                if plan["requires_confirmation"] == true {
                    let names: Vec<String> = plan["targets"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|t| t["service_id"].as_str().map(String::from)).collect())
                        .unwrap_or_default();
                    eprintln!("{action} will interrupt: {}", names.join(", "));
                    if let Some(d) = plan["affected_downstream"].as_array().filter(|a| !a.is_empty()) {
                        eprintln!(
                            "running dependents outside the selection (not changed, may be affected): {}",
                            d.iter().filter_map(|x| x["service"].as_str()).collect::<Vec<_>>().join(", ")
                        );
                    }
                    if !yes {
                        if !is_tty() {
                            eprintln!("dw: confirmation required; pass --yes");
                            return 2;
                        }
                        eprint!("proceed? [y/N] ");
                        let mut s = String::new();
                        let _ = std::io::stdin().read_line(&mut s);
                        if !s.trim().eq_ignore_ascii_case("y") {
                            eprintln!("aborted");
                            return 5;
                        }
                    }
                }
                plan_id = plan["plan_id"].as_str().map(String::from);
            }
            Err(e) => return out.fail(&e),
        }
    }
    let rid = cl.new_request_id();
    let body = json!({"request_id": rid, "project_id": cl.hello["project_id"], "manager_run_id": cl.run_id(), "expected_config_revision": cl.hello["config_revision"], "action": action, "targets": services, "params": params, "confirmed_plan_id": plan_id});
    let v = match cl.post("/v1/operations", &body).await {
        Ok((_, v)) => v,
        Err(ClientError::Connect(e)) => {
            // acceptance unknown: query the original request, never resubmit
            eprintln!("dw: submission result unknown ({e}); checking request {rid}");
            match cl.get(&format!("/v1/requests/{rid}")).await {
                Ok(v) => v,
                Err(e2) => {
                    eprintln!("dw: cannot confirm whether request {rid} was accepted: {e2}");
                    return 6;
                }
            }
        }
        Err(e) => return out.fail(&e),
    };
    let op = v["operation_id"].as_str().unwrap_or_default().to_string();
    if !wait {
        out.print(&v, |v| {
            format!(
                "{}: operation {op} (use 'dw operation get {op} --wait')",
                v["outcome"].as_str().unwrap_or("accepted")
            )
        });
        return 0;
    }
    if !out.json {
        eprintln!("operation {op} accepted; waiting…");
    }
    wait_op(&cl, &op, dur(wait_timeout), &out).await
}

pub(super) async fn wait_op(cl: &Client, op: &str, timeout: Duration, out: &Out) -> i32 {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
        let r = cl.get(&format!("/v1/operations/{op}?wait_ms={}", left.min(60_000))).await;
        match r {
            Ok(v) => {
                let phase = v["items"][0]["phase"].as_str().unwrap_or("");
                if phase == "terminal" || std::time::Instant::now() >= deadline {
                    out.print(&v, render_op_env);
                    if phase != "terminal" {
                        return 4;
                    }
                    return match v["items"][0]["outcome"].as_str().unwrap_or("") {
                        "success" => 0,
                        "partial" => 3,
                        "timed_out" => 4,
                        "cancelled" => 5,
                        "unknown" | "abandoned" => 6,
                        _ => 1,
                    };
                }
            }
            Err(ClientError::Connect(_)) => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if std::time::Instant::now() >= deadline {
                    eprintln!("dw: lost connection while waiting; query 'dw operation get {op}'");
                    return 6;
                }
            }
            Err(e) => return out.fail(&e),
        }
    }
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~:".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
