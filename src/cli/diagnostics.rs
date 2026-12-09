use super::args::Common;
use super::request::connect;
use crate::app::lifecycle::{self, Paths};
use serde_json::{Value, json};
use std::path::PathBuf;

/// Redacted diagnostics bundle. Includes: version, deployment/discovery records, hello,
/// health, redacted effective config summary, service/operation/suppression state, tool and
/// session lists, recent manager events and a read-only state check. It never copies
/// state.json, config candidates (they hold private environment values) or script request
/// files, and business output only for sources the user names explicitly with
/// `--include-output` (the consent is recorded in notes.json).
pub(super) async fn cmd_diag(output: Option<PathBuf>, events: usize, include_output: &[String], output_lines: usize, c: &Common) -> i32 {
    let dir = output.unwrap_or_else(|| PathBuf::from(format!("dw-diag-{}", crate::util::now_rfc3339().replace([':', '.'], "-"))));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("dw: {}: {e}", dir.display());
        return 2;
    }
    let write = |name: &str, v: &Value| {
        let _ = std::fs::write(dir.join(name), serde_json::to_vec_pretty(v).unwrap_or_default());
    };
    let root = crate::platform::deployment_root();
    let paths = Paths::new(&root.path);
    write(
        "version.json",
        &json!({"dw": crate::app::BUILD_VERSION, "protocol": crate::app::PROTOCOL_VERSION, "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "generated_at": crate::util::now_rfc3339(), "deployment_root": root.path, "root_source": root.source}),
    );
    write(
        "deployment.json",
        &json!({"deployment": std::fs::read(paths.deployment()).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()), "discovery": lifecycle::read_discovery(&paths), "manager_lock_held": crate::platform::lock_held(&paths.manager_lock()).ok()}),
    );
    let mut notes = vec![];
    match connect(c, false).await {
        Ok(cl) => {
            write("hello.json", &cl.hello);
            for (name, path) in [
                ("health.json", "/v1/health"),
                ("services.json", "/v1/services"),
                ("operations.json", "/v1/operations?limit=200"),
                ("suppressions.json", "/v1/suppressions"),
                ("dependencies.json", "/v1/dependencies"),
                ("tools.json", "/v1/tools"),
                ("log-sources.json", "/v1/logs"),
            ] {
                match cl.get(path).await {
                    Ok(v) => write(name, &v),
                    Err(e) => notes.push(format!("{path}: {e}")),
                }
            }
            match cl.get("/v1/config").await {
                Ok(v) => write(
                    "config-redacted.json",
                    &json!({"config_revision": v["config_revision"], "candidate_digest": v["candidate_digest"], "sources": v["sources"], "config": v["config"]}),
                ),
                Err(e) => notes.push(format!("config: {e}")),
            }
            let mut ev = String::new();
            let _ = cl
                .stream(&format!("/v1/events?tail={events}"), |f| {
                    ev.push_str(&f.to_string());
                    ev.push('\n');
                    true
                })
                .await;
            let _ = std::fs::write(dir.join("events.ndjson"), ev);
            // Business output is opt-in, per source, and the consent is recorded in the bundle.
            for src in include_output {
                let name = format!("output-{}.ndjson", crate::output::disk::sanitize(src));
                let mut body = String::new();
                let r = cl
                    .stream(&format!("/v1/logs/{}?tail={output_lines}", crate::cli::urlencode(src)), |f| {
                        body.push_str(&f.to_string());
                        body.push('\n');
                        true
                    })
                    .await;
                match r {
                    Ok(()) => {
                        let _ = std::fs::write(dir.join(&name), body);
                        notes.push(format!("business output of '{src}' included on request ({output_lines} records)"));
                    }
                    Err(e) => notes.push(format!("output {src}: {e}")),
                }
            }
        }
        Err(e) => {
            notes.push(format!("manager not reachable: {e}"));
            // offline: tail of the manager diagnostic log (manager-internal, no business output)
            // Follow rotation: the live file alone would stop at the last rotation and
            // look like a gap. A rotation is reported as such rather than as a fault.
            let keep = 1usize;
            let t = crate::output::diag::read_tail(&paths.diag_log(), keep, events);
            if t.truncated {
                notes.push(format!(
                    "manager diagnostic log is bounded; older lines were rotated out ({} copy/copies retained)",
                    t.rotated_read
                ));
            }
            if !t.lines.is_empty() {
                let _ = std::fs::write(dir.join("manager-log-tail.txt"), t.lines.join("\n"));
            }
            if let Ok(rd) = std::fs::read_dir(paths.root.join("projects")) {
                for p in rd.flatten() {
                    let pid = p.file_name().to_string_lossy().into_owned();
                    let rep = crate::store::Store::check(&p.path(), &pid);
                    write(&format!("state-check-{pid}.json"), &serde_json::to_value(&rep).unwrap_or_default());
                }
            }
        }
    }
    write(
        "notes.json",
        &json!({
            "notes": notes,
            "excluded": ["business logs (unless --include-output names the source)", "state.json", "config candidates with environment values", "script request files", "tool terminal content"],
            "included_output": include_output,
        }),
    );
    println!("diagnostics written to {}", dir.display());
    0
}
