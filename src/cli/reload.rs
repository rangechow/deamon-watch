//! Preview and durably reload configuration in the current manager run.

use super::args::Common;
use super::entry::dur;
use super::logs::is_tty;
use super::render::Out;
use super::request::connect;
use serde_json::json;
use std::path::PathBuf;

pub(super) async fn cmd_reload(files: Vec<PathBuf>, yes: bool, wait_timeout: &str, c: &Common) -> i32 {
    let out = Out::new(c);
    let cl = match connect(c, true).await {
        Ok(cl) => cl,
        Err(e) => return out.fail(&e),
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            eprintln!("dw: cannot resolve configuration paths: {e}");
            return 2;
        }
    };
    let files: Vec<_> = files.into_iter().map(|file| if file.is_absolute() { file } else { cwd.join(file) }).collect();
    let preview = match cl.post("/v1/config/reload-preview", &json!({"files": files})).await {
        Ok((_, v)) => v["preview"].clone(),
        Err(e) => return out.fail(&e),
    };
    eprintln!("config reload preview:\n{}", serde_json::to_string_pretty(&preview).unwrap());
    if !yes {
        if !is_tty() {
            eprintln!("dw: confirmation required; pass --yes");
            return 2;
        }
        eprint!("reload configuration without restarting the manager or services? startup changes take effect on the next service start [y/N] ");
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        if !answer.trim().eq_ignore_ascii_case("y") {
            return 5;
        }
    }
    let body = json!({
        "files": files,
        "confirm_digest": preview["candidate_digest"],
        "expected_config_revision": preview["current_config_revision"],
    });
    let timeout = dur(wait_timeout);
    let deadline = tokio::time::Instant::now() + timeout;
    match tokio::time::timeout_at(deadline, cl.post_with_timeout("/v1/config/reload", &body, timeout)).await {
        Ok(Ok((_, result))) => {
            out.print(&result, |v| {
                let sidecar = match &v["reload"]["sidecar_startup"] {
                    value if value["operation_id"].is_string() => format!("; sidecar startup operation {}", value["operation_id"].as_str().unwrap()),
                    value if value["result"] == "rejected" => {
                        format!("; sidecar startup not admitted: {}", value["message"].as_str().unwrap_or("unknown reason"))
                    }
                    _ => String::new(),
                };
                format!(
                    "config reloaded: {} (run {}, pid {}; manager and services were not restarted){}",
                    v["reload"]["config_revision"].as_str().unwrap_or(""),
                    v["manager_run_id"].as_str().unwrap_or(""),
                    cl.discovery.pid,
                    sidecar,
                )
            });
            0
        }
        // Tokio polls the request before the enclosing timer. An inner HTTP timeout
        // can therefore win on the same tick; the command's deadline still means
        // the durable result is unconfirmed, rather than a connection failure.
        Ok(Err(e)) if tokio::time::Instant::now() < deadline => out.fail(&e),
        _ => {
            eprintln!("dw: config reload not confirmed within the wait timeout; query 'dw config show-effective' to check the active configuration");
            4
        }
    }
}
