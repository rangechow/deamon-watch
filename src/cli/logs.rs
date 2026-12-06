use super::args::LogsArgs;
use super::render::Out;
use super::request::{connect, urlencode};

pub(super) fn is_tty() -> bool {
    unsafe { libc::isatty(0) == 1 }
}

pub(super) async fn cmd_logs(l: LogsArgs, events: bool) -> i32 {
    let out = Out::new(&l.c);
    let cl = match connect(&l.c, false).await {
        Ok(x) => x,
        Err(e) => return out.fail(&e),
    };
    if l.list {
        return match cl.get("/v1/logs").await {
            Ok(v) => {
                out.print(&v, |v| {
                    v["items"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|s| {
                                    format!(
                                        "{:<28} seq {}..{}  {} records  {}",
                                        s["source_id"].as_str().unwrap_or(""),
                                        s["first_seq"],
                                        s["last_seq"],
                                        s["records"],
                                        s["status"].as_str().unwrap_or("")
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default()
                });
                0
            }
            Err(e) => out.fail(&e),
        };
    }
    let source = if events {
        "events".to_string()
    } else {
        match (&l.service, &l.source) {
            (_, Some(s)) if s.contains(':') || s == "events" => s.clone(),
            (Some(svc), Some(s)) => format!("svc:{svc}:{s}"),
            (Some(svc), None) => format!("svc:{svc}"),
            (None, None) => {
                eprintln!("dw: --service or --source is required");
                return 2;
            }
            (None, Some(s)) => s.clone(),
        }
    };
    let mut path = format!("/v1/logs/{}?tail={}&follow={}&persisted={}", urlencode(&source), l.tail, l.follow, l.persisted);
    if let Some(a) = l.after {
        path.push_str(&format!("&after={a}"));
    }
    if let Some(n) = l.limit {
        path.push_str(&format!("&limit={n}"));
    }
    let json = out.json;
    let r = cl
        .stream(&path, |f| {
            if json {
                println!("{f}");
            } else {
                match f["type"].as_str() {
                    Some("record") => {
                        let r = &f["record"];
                        let ts = crate::util::ms_to_rfc3339(r["ts_ms"].as_i64().unwrap_or(0));
                        println!(
                            "{} {:<6} {}",
                            &ts[11..23.min(ts.len())],
                            r["stream"].as_str().unwrap_or(""),
                            escape_ctrl(r["text"].as_str().unwrap_or(""))
                        );
                    }
                    Some("gap") => eprintln!(
                        "--- gap: records {}..{} not available ({}) ---",
                        f["from_seq"],
                        f["to_seq"],
                        f["reason"].as_str().unwrap_or("")
                    ),
                    Some("error") => eprintln!("--- {} ---", f["message"].as_str().unwrap_or("")),
                    _ => {}
                }
            }
            true
        })
        .await;
    match r {
        Ok(()) => 0,
        Err(e) => out.fail(&e),
    }
}

/// Show control bytes visibly instead of letting them act on the user's terminal.
pub fn escape_ctrl(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && c != '\t' {
                format!("^{}", ((c as u8) ^ 0x40) as char)
            } else {
                c.to_string()
            }
        })
        .collect()
}
