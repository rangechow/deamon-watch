use super::args::ToolCmd;
use super::render::Out;
use super::request::{confirm_plan, connect, simple_get};
use serde_json::json;

pub(super) async fn cmd_tool(t: ToolCmd) -> i32 {
    match t {
        ToolCmd::List(c) => {
            simple_get(&c.c, "/v1/tools", |v| {
                v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|t| {
                                format!(
                                    "{:<26} {:<12} pid {:<7} {}  input: {}",
                                    t["task_id"].as_str().unwrap_or(""),
                                    t["tool"].as_str().unwrap_or(""),
                                    t["pid"],
                                    t["status"],
                                    t["lease_holder"].as_str().unwrap_or("-")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
            .await
        }
        ToolCmd::Start { tool, attach, yes, c } => {
            let out = Out::new(&c);
            let cl = match connect(&c, true).await {
                Ok(x) => x,
                Err(e) => return out.fail(&e),
            };
            let action = format!("tool:{tool}");
            let plan = match cl.post("/v1/plans", &json!({"action": action, "targets": []})).await {
                Ok((_, p)) => p["plan"].clone(),
                Err(e) => return out.fail(&e),
            };
            let plan_id = match confirm_plan(&action, &plan, yes) {
                Ok(id) => id,
                Err(code) => return code,
            };
            match cl.post("/v1/tools", &json!({"tool": tool, "confirmed_plan_id": plan_id})).await {
                Ok((_, v)) => {
                    let id = v["items"][0]["task_id"].as_str().unwrap_or("").to_string();
                    if attach {
                        crate::tui::attach_cli(&cl, &id, false).await
                    } else {
                        out.print(&v, |_| format!("tool started: {id} (attach with 'dw tool attach {id}')"));
                        0
                    }
                }
                Err(e) => out.fail(&e),
            }
        }
        ToolCmd::Attach { task_id, read_only, c } => {
            let out = Out::new(&c);
            match connect(&c, !read_only).await {
                Ok(cl) => crate::tui::attach_cli(&cl, &task_id, read_only).await,
                Err(e) => out.fail(&e),
            }
        }
        ToolCmd::Stop { task_id, c } => {
            let out = Out::new(&c);
            match connect(&c, true).await {
                Ok(cl) => match cl.post(&format!("/v1/tools/{task_id}/stop"), &json!({})).await {
                    Ok((_, v)) => {
                        out.print(&v, |v| format!("tool {task_id}: {}", v["items"][0]["status"]));
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
    }
}
