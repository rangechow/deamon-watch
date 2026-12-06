use super::args::SessionCmd;
use super::render::Out;
use super::request::{connect, simple_get};

pub(super) async fn cmd_session(s: SessionCmd) -> i32 {
    match s {
        SessionCmd::List(c) => {
            simple_get(&c.c, "/v1/frontend-sessions", |v| {
                v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|s| {
                                format!(
                                    "{:<26} read_only={} ended={}",
                                    s["session_id"].as_str().unwrap_or(""),
                                    s["read_only"],
                                    s["ended"].as_str().unwrap_or("-")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
            .await
        }
        SessionCmd::Resume { id, c } => {
            simple_get(&c, &format!("/v1/frontend-sessions/{id}"), |v| {
                serde_json::to_string_pretty(&v["items"][0]).unwrap()
            })
            .await
        }
        SessionCmd::End { id, c } => {
            let out = Out::new(&c);
            match connect(&c, false).await {
                Ok(cl) => match cl.delete(&format!("/v1/frontend-sessions/{id}")).await {
                    Ok(v) => {
                        out.print(&v, |_| format!("session {id} ended (tasks and tools continue)"));
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
    }
}
