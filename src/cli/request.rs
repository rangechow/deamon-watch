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

#[derive(Default)]
pub(super) struct SubmitOptions<'a> {
    pub timeout_ms: Option<u64>,
    pub runtime_args: Option<&'a [String]>,
}

pub(super) fn plan_body(action: &str, services: &[String], args: Option<&[String]>) -> Value {
    let mut body = json!({"action": action, "targets": services});
    if let Some(args) = args {
        body["runtime_args"] = json!(args);
    }
    body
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
    submit_op_options(action, services, params, c, wait, wait_timeout, yes, SubmitOptions::default()).await
}
#[allow(clippy::too_many_arguments)]
pub(super) async fn submit_op_options(
    action: &str,
    services: &[String],
    params: std::collections::BTreeMap<String, String>,
    c: &Common,
    wait: bool,
    wait_timeout: &str,
    yes: bool,
    options: SubmitOptions<'_>,
) -> i32 {
    let out = Out::new(c);
    let cl = match connect(c, true).await {
        Ok(x) => x,
        Err(e) => return out.fail(&e),
    };
    // Impact preview: the server decides whether confirmation is required and enforces it
    // via confirmed_plan_id; --yes only skips the interactive prompt, never the check.
    let mut body = plan_body(action, services, options.runtime_args);
    let plan = match cl.post("/v1/plans", &body).await {
        Ok((_, p)) => p["plan"].clone(),
        Err(e) => return out.fail(&e),
    };
    let plan_id = match confirm_plan(action, &plan, yes) {
        Ok(id) => id,
        Err(code) => return code,
    };
    let rid = cl.new_request_id();
    body["request_id"] = json!(rid);
    body["project_id"] = cl.hello["project_id"].clone();
    body["manager_run_id"] = json!(cl.run_id());
    body["expected_config_revision"] = cl.hello["config_revision"].clone();
    body["params"] = json!(params);
    body["timeout_ms"] = json!(options.timeout_ms);
    body["confirmed_plan_id"] = json!(plan_id);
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

/// Shared impact confirmation for service, maintenance and tool commands.
pub(super) fn confirm_plan(action: &str, plan: &Value, yes: bool) -> Result<Option<String>, i32> {
    if plan["requires_confirmation"] == true {
        let names: Vec<&str> = plan["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["service_id"].as_str())
            .collect();
        eprintln!("{action} affects: {}", names.join(", "));
        eprintln!("impact: {}", plan);
        if !yes {
            if !is_tty() {
                eprintln!("dw: confirmation required; pass --yes");
                return Err(2);
            }
            eprint!("proceed? [y/N] ");
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            if !answer.trim().eq_ignore_ascii_case("y") {
                eprintln!("aborted");
                return Err(5);
            }
        }
    }
    Ok(plan["plan_id"].as_str().map(String::from))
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
