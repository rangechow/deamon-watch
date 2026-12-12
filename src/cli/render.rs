use super::args::Common;
use crate::client::ClientError;
use serde_json::{Value, json};

pub struct Out {
    pub json: bool,
}

impl Out {
    pub(super) fn new(c: &Common) -> Out {
        Out { json: c.format == "json" }
    }
    pub(super) fn print(&self, v: &Value, text: impl FnOnce(&Value) -> String) {
        if self.json {
            println!("{}", serde_json::to_string_pretty(v).unwrap());
        } else {
            println!("{}", text(v));
        }
    }
    pub(super) fn fail(&self, e: &ClientError) -> i32 {
        if self.json {
            let (code, msg) = match e {
                ClientError::Api { code, message, .. } => (code.clone(), message.clone()),
                other => ("connection_error".into(), other.to_string()),
            };
            println!(
                "{}",
                json!({"output_version": 1, "outcome": "error", "items": [], "operation_id": null, "error": {"code": code, "message": msg}})
            );
        }
        eprintln!("dw: {e}");
        e.exit_code()
    }
}

pub(super) fn render_op_env(v: &Value) -> String {
    let o = &v["items"][0];
    let mut s = format!(
        "operation {}  action={} source={} phase={} outcome={}",
        o["operation_id"].as_str().unwrap_or(""),
        o["action"].as_str().unwrap_or(""),
        o["source"].as_str().unwrap_or(""),
        o["phase"].as_str().unwrap_or(""),
        o["outcome"].as_str().unwrap_or("-")
    );
    if let Some(e) = o["error"].as_str() {
        s.push_str(&format!("\n  error: {e}"));
    }
    if let Some(counts) = o["runtime_arg_counts"].as_object() {
        for (sid, count) in counts.iter().filter(|(_, count)| count.as_u64().unwrap_or_default() > 0) {
            s.push_str(&format!("\n  {sid}: {count} runtime argument(s)"));
        }
    }
    if o["extra"]["stop_mode"] == "until_recovery" {
        s.push_str("\n  stop mode=until_recovery; preserved intent, recovery may restart the service immediately");
    }
    if let Some(applied) = o["extra"]["reset_applied"].as_bool() {
        s.push_str(&format!(
            "\n  budget reset: applied={applied} drained={}",
            o["extra"]["drained"].as_bool().unwrap_or(false)
        ));
        for account in o["extra"]["accounts"].as_array().into_iter().flatten() {
            s.push_str(&format!(
                "\n    {}: epoch={} used={} reserved={} next_allowed_ms={}",
                account["service_id"].as_str().unwrap_or(""),
                account["epoch"],
                account["used"],
                account["reserved"].as_array().map(Vec::len).unwrap_or(0),
                account["next_allowed_ms"]
            ));
        }
        if let Some(blocked) = o["extra"]["blocked_by"].as_array().filter(|items| !items.is_empty()) {
            s.push_str(&format!("\n  blocked by: {}", serde_json::to_string(blocked).unwrap()));
        }
    }
    // A sequence operation reports one row per stage; older records have no "stages" key.
    if let Some(stages) = o["extra"]["stages"].as_array() {
        s.push_str("\n  stages:");
        for st in stages {
            s.push_str(&format!(
                "\n    [{}] {:<9} {:<12} {}",
                st["index"].as_i64().unwrap_or(-1),
                st["kind"].as_str().unwrap_or(""),
                st["name"].as_str().unwrap_or(""),
                st["outcome"].as_str().unwrap_or("-")
            ));
            if let Some(message) = st["message"].as_str().filter(|message| !message.is_empty()) {
                s.push_str(&format!(" ({message})"));
            }
        }
    }
    if let Some(run) = o["extra"]["stage_running"].as_object() {
        s.push_str(&format!(
            "\n  stage: [{}] {} {} (in flight)",
            run.get("index").and_then(|v| v.as_i64()).unwrap_or(-1),
            run.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
            run.get("name").and_then(|v| v.as_str()).unwrap_or("")
        ));
    }
    for it in o["items"].as_array().cloned().unwrap_or_default() {
        s.push_str(&format!(
            "\n  {:<14} outcome={:<9} action={} observed={} cleanup={}{}{}",
            it["service_id"].as_str().unwrap_or(""),
            it["outcome"].as_str().unwrap_or("-"),
            it["action_result"].as_str().unwrap_or("-"),
            it["observed"].as_str().unwrap_or("-"),
            it["cleanup"].as_str().unwrap_or("-"),
            if it["via_force"] == true { " (via force)" } else { "" },
            it["message"].as_str().map(|m| format!("\n      {m}")).unwrap_or_default()
        ));
    }
    s
}

pub fn render_services(v: &Value) -> String {
    let mut s = format!(
        "project {}  run {}  [{}]  view {}\n",
        v["project_id"].as_str().unwrap_or(""),
        v["manager_run_id"].as_str().unwrap_or(""),
        v["manager_status"].as_str().unwrap_or(""),
        v["view_revision"].as_str().unwrap_or("")
    );
    s.push_str(&format!(
        "{:<16} {:<10} {:<9} {:<9} {:<12} {:<10} {:>7} {:>9} {:>9} {:<16} {}\n",
        "SERVICE", "MODE", "INTENT", "LIVE", "HANG", "PID", "CPU%", "RSS MiB", "UPTIME s", "RECOVERY", "OPERATION/BLOCKERS"
    ));
    for it in v["items"].as_array().cloned().unwrap_or_default() {
        let op = it["operation"]["action"]
            .as_str()
            .map(|a| format!("{a}:{}", it["operation"]["phase"].as_str().unwrap_or("")))
            .unwrap_or_default();
        let blockers = it["blockers"]
            .as_array()
            .map(|b| b.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("; "))
            .unwrap_or_default();
        let intent = if it["included"] == true {
            it["desired_state"].as_str().unwrap_or("-").to_string()
        } else {
            "excluded".into()
        };
        let intent = if it["management"] == "observe" {
            "observe".into()
        } else if it["enabled"] == false {
            format!("{intent}(off)")
        } else {
            intent
        };
        s.push_str(&format!(
            "{:<16} {:<10} {:<9} {:<9} {:<12} {:<10} {:>7} {:>9} {:>9} {:<16} {}\n",
            it["service_id"].as_str().unwrap_or(""),
            it["mode"].as_str().unwrap_or(""),
            intent,
            format!(
                "{}{}",
                it["observed_liveness"].as_str().unwrap_or(""),
                if it["observation_fresh"] == false && it["observed_liveness"] != "not_observed" {
                    "*"
                } else {
                    ""
                }
            ),
            it["hang"]["status"].as_str().unwrap_or("-"),
            it["instance"]["pid"].as_i64().map(|p| p.to_string()).unwrap_or("-".into()),
            it["process"]["cpu_percent"].as_f64().map(|n| format!("{n:.1}")).unwrap_or("-".into()),
            it["process"]["rss_bytes"]
                .as_u64()
                .map(|n| format!("{:.1}", n as f64 / 1_048_576.0))
                .unwrap_or("-".into()),
            it["process"]["uptime_ms"].as_u64().map(|n| (n / 1000).to_string()).unwrap_or("-".into()),
            format!(
                "{} {}/{}",
                it["recovery"]["state"].as_str().unwrap_or(""),
                it["recovery"]["used"].as_u64().unwrap_or(0),
                it["recovery"]["limit"].as_u64().unwrap_or(0)
            ),
            if op.is_empty() { blockers } else { op }
        ));
    }
    s.trim_end().to_string()
}
