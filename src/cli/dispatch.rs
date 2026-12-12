use super::args::{Cmd, ConfigCmd, DiagCmd, InstancesCmd, ManagerCmd, OpCmd, RecoveryCmd, ServiceCmd, SupCmd, TaskCmd};
use super::diagnostics::cmd_diag;
use super::entry::dur;
use super::logs::cmd_logs;
use super::manager::{cmd_apply, cmd_shutdown};
use super::reload::cmd_reload;
use super::render::{Out, render_op_env, render_services};
use super::request::{SubmitOptions, connect, plan_body, simple_get, submit_op, submit_op_options, wait_op};
use super::sessions::cmd_session;
use super::tools::cmd_tool;
use crate::client::Client;
use serde_json::json;

pub(super) async fn dispatch(cmd: Cmd) -> i32 {
    match cmd {
        Cmd::Service(ServiceCmd::List { verbs: true, c }) => simple_get(&c, "/v1/service-verbs", |v| serde_json::to_string_pretty(&v["items"]).unwrap()).await,
        Cmd::Service(ServiceCmd::List { verbs: false, c }) => dispatch_status(c).await,
        Cmd::Status(c) => dispatch_status(c.c).await,
        Cmd::Service(ServiceCmd::Deps(c)) => {
            simple_get(&c.c, "/v1/dependencies", |v| {
                v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|d| {
                                format!(
                                    "{} -> {} [{}] dependency {}",
                                    d["service_id"].as_str().unwrap_or(""),
                                    d["depends_on"].as_str().unwrap_or(""),
                                    d["coupling"].as_str().unwrap_or(""),
                                    d["dependency_liveness"].as_str().unwrap_or("")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
            .await
        }
        Cmd::Service(ServiceCmd::Plan {
            action,
            services,
            c,
            until_recovery,
            args,
        }) => {
            if args.values().is_some() && !matches!(action.as_str(), "start" | "restart") {
                eprintln!("dw: --reset-args and trailing arguments require start or restart");
                return 2;
            }
            let action = if until_recovery {
                if action != "stop" {
                    eprintln!("dw: --until-recovery requires stop");
                    return 2;
                }
                "stop_until_recovery".to_string()
            } else {
                action
            };
            let out = Out::new(&c);
            match connect(&c, false).await {
                Ok(cl) => match cl.post("/v1/plans", &plan_body(&action, &services, args.values())).await {
                    Ok((_, v)) => {
                        out.print(&v["plan"], |p| serde_json::to_string_pretty(p).unwrap());
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Service(sc) => {
            let (action, t, args) = match sc {
                ServiceCmd::Start(t) => ("start", t.target, Some(t.args)),
                ServiceCmd::Stop { target, until_recovery } => (if until_recovery { "stop_until_recovery" } else { "stop" }, target, None),
                ServiceCmd::Restart(t) => ("restart", t.target, Some(t.args)),
                ServiceCmd::Reload(t) => ("reload", t, None),
                ServiceCmd::Include(t) => ("include", t, None),
                ServiceCmd::Exclude(t) => ("exclude", t, None),
                _ => unreachable!(),
            };
            let options = SubmitOptions {
                runtime_args: args.as_ref().and_then(|a| a.values()),
                ..Default::default()
            };
            submit_op_options(action, &t.services, Default::default(), &t.c, t.wait, &t.wait_timeout, t.yes, options).await
        }
        Cmd::Task(TaskCmd::Run {
            name,
            yes,
            services,
            params,
            params_file,
            wait,
            wait_timeout,
            c,
        }) => {
            let p = match super::task_params::load(params, params_file.as_deref()) {
                Ok(params) => params,
                Err(error) => {
                    eprintln!("dw: {error}");
                    return 2;
                }
            };
            // A74: `runtime` tasks take their targets here; the manager rejects the call when
            // the task needs targets and none were given, instead of silently doing nothing.
            submit_op(&format!("task:{name}"), &services, p, &c, wait, &wait_timeout, yes).await
        }
        Cmd::Operation(OpCmd::Get { id, wait, wait_timeout, c }) => {
            let out = Out::new(&c);
            let cl = match connect(&c, false).await {
                Ok(x) => x,
                Err(e) => return out.fail(&e),
            };
            if wait {
                return wait_op(&cl, &id, dur(&wait_timeout), &out).await;
            }
            match cl.get(&format!("/v1/operations/{id}")).await {
                Ok(v) => {
                    out.print(&v, render_op_env);
                    0
                }
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Operation(OpCmd::List { active, c }) => {
            simple_get(&c, &format!("/v1/operations?active={active}"), |v| {
                v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|o| {
                                format!(
                                    "{}  {:<10} {:<12} {:<10} {:<10} {}",
                                    o["operation_id"].as_str().unwrap_or(""),
                                    o["action"].as_str().unwrap_or(""),
                                    o["source"].as_str().unwrap_or(""),
                                    o["phase"].as_str().unwrap_or(""),
                                    o["outcome"].as_str().unwrap_or("-"),
                                    o["targets"]
                                        .as_array()
                                        .map(|t| t.iter().filter_map(|x| x["service_id"].as_str()).collect::<Vec<_>>().join(","))
                                        .unwrap_or_default()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
            .await
        }
        Cmd::Operation(OpCmd::Cancel { id, c }) => {
            let out = Out::new(&c);
            match connect(&c, true).await {
                Ok(cl) => match cl.post(&format!("/v1/operations/{id}/cancel"), &json!({})).await {
                    Ok((_, v)) => {
                        out.print(&v, |_| {
                            format!("cancel accepted for {id} (cancellation completes asynchronously; query the operation)")
                        });
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Operation(OpCmd::Request { id, c }) => {
            simple_get(&c, &format!("/v1/requests/{id}"), |v| {
                format!("request accepted as operation {}", v["operation_id"].as_str().unwrap_or(""))
            })
            .await
        }
        Cmd::Wait(w) => {
            let out = Out::new(&w.c);
            let cl = match connect(&w.c, false).await {
                Ok(x) => x,
                Err(e) => return out.fail(&e),
            };
            let deadline = std::time::Instant::now() + dur(&w.timeout);
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u64;
                match cl
                    .get(&format!(
                        "/v1/conditions?services={}&condition={}&wait_ms={}",
                        w.services.join(","),
                        w.condition,
                        left.min(60_000)
                    ))
                    .await
                {
                    Ok(v) => {
                        let sat = v["outcome"] == "satisfied";
                        if sat || left == 0 || std::time::Instant::now() >= deadline {
                            out.print(&v, |v| {
                                v["items"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .map(|i| {
                                                format!(
                                                    "{}: {} ({})",
                                                    i["service_id"].as_str().unwrap_or(""),
                                                    if i["satisfied"] == true { "satisfied" } else { "not satisfied" },
                                                    i["reason"].as_str().unwrap_or("")
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    })
                                    .unwrap_or_default()
                            });
                            return if sat { 0 } else { 4 };
                        }
                    }
                    Err(e) => return out.fail(&e),
                }
            }
        }
        Cmd::Recovery(RecoveryCmd::Reset {
            target: t,
            drain: true,
            timeout,
        }) => {
            submit_op_options(
                "recovery_reset",
                &t.services,
                Default::default(),
                &t.c,
                t.wait,
                &t.wait_timeout,
                t.yes,
                SubmitOptions {
                    timeout_ms: Some(dur(&timeout).as_millis() as u64),
                    ..Default::default()
                },
            )
            .await
        }
        Cmd::Recovery(r) => {
            let (verb, t) = match r {
                RecoveryCmd::Pause(t) => ("pause", t),
                RecoveryCmd::Resume(t) => ("resume", t),
                RecoveryCmd::Reset { target, .. } => ("reset", target),
                RecoveryCmd::Reverify(t) => ("reverify", t),
                RecoveryCmd::RetryCleanup(t) => ("retry-cleanup", t),
            };
            let out = Out::new(&t.c);
            match connect(&t.c, true).await {
                Ok(cl) => match cl.post(&format!("/v1/recovery/{verb}"), &json!({"targets": t.services})).await {
                    Ok((_, v)) => {
                        out.print(&v, |v| format!("{verb}: {}", v["items"][0]));
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Suppression(SupCmd::List(c)) => {
            simple_get(&c.c, "/v1/suppressions", |v| {
                v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|s| {
                                format!(
                                    "{:<13} {:<10} {:<15} {}",
                                    s["kind"].as_str().unwrap_or(""),
                                    s["detail"]["id"].as_str().unwrap_or(""),
                                    s["detail"]["kind"].as_str().unwrap_or(""),
                                    s["detail"]["reason"].as_str().unwrap_or("")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            })
            .await
        }
        Cmd::Suppression(SupCmd::Release { id, services, c }) => {
            let out = Out::new(&c);
            match connect(&c, true).await {
                Ok(cl) => match cl.post(&format!("/v1/suppressions/{id}/release"), &json!({"targets": services})).await {
                    Ok((_, v)) => {
                        out.print(&v, |v| format!("released {id}; still active: {}", v["items"][0]["still_active"]));
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Logs(l) => cmd_logs(l, false).await,
        Cmd::Events(l) => cmd_logs(l, true).await,
        Cmd::Tool(t) => cmd_tool(t).await,
        Cmd::Session(s) => cmd_session(s).await,
        Cmd::Manager(ManagerCmd::StorageRetry(c)) => {
            let out = Out::new(&c.c);
            match connect(&c.c, true).await {
                Ok(cl) => match cl.post("/v1/manager/storage/retry", &json!({})).await {
                    Ok((_, v)) => {
                        out.print(&v, |v| {
                            format!(
                                "state committed at revision {}; dispatch resumed",
                                v["items"][0]["state_revision"].as_str().unwrap_or("")
                            )
                        });
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Manager(ManagerCmd::Recover { force, c }) => {
            let out = Out::new(&c);
            match connect(&c, true).await {
                Ok(cl) => match cl.post("/v1/manager/recover", &json!({"force": force})).await {
                    Ok((_, v)) => {
                        let r = &v["items"][0];
                        out.print(&v, |_| {
                            let blocks = r["safety_blocks"].as_array().map(|a| a.len()).unwrap_or(0);
                            format!(
                                "management resumed after failed exit {} ({} exit-rooted suppressions released){}",
                                r["exit_operation"].as_str().unwrap_or(""),
                                r["released_suppressions"],
                                if blocks > 0 {
                                    format!("; {blocks} safety block(s) still restrict their targets")
                                } else {
                                    String::new()
                                }
                            )
                        });
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Manager(ManagerCmd::Health(c)) => simple_get(&c.c, "/v1/health", |v| serde_json::to_string_pretty(v).unwrap()).await,
        Cmd::Manager(ManagerCmd::Shutdown {
            stop_daemons,
            all_daemons,
            wait,
            wait_timeout,
            c,
        }) => cmd_shutdown(stop_daemons, all_daemons, wait, &wait_timeout, &c).await,
        Cmd::Instances(InstancesCmd::List(c)) => {
            let out = Out::new(&c.c);
            let d = crate::client::discover().ok();
            let root = d
                .as_ref()
                .and_then(|d| d.diagnostics.parent())
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| crate::platform::deployment_root().path);
            let held = crate::platform::domain_owner()
                .ok()
                .map(|owner| matches!(owner, crate::platform::DomainOwner::Busy(_)));
            let reach = match &d {
                Some(_) => match Client::connect(None, false).await {
                    Ok(cl) => json!({"reachable": true, "hello": cl.hello}),
                    Err(e) => json!({"reachable": false, "error": e.to_string()}),
                },
                None => json!({"reachable": false}),
            };
            let v = json!({"output_version": 1, "deployment_root": root, "manager_lock_held": held, "managers": d.iter().collect::<Vec<_>>(), "status": reach});
            out.print(&v, |v| match &d {
                Some(d) => format!(
                    "deployment {} ({})\n  project {}  run {}  pid {}  mode {:?}  reachable={}",
                    d.deployment_id, d.deployment_scope, d.project_id, d.manager_run_id, d.pid, d.launch_mode, v["status"]["reachable"]
                ),
                None => format!("no manager in deployment {} (lock held: {:?})", root.display(), held),
            });
            0
        }
        Cmd::Config(ConfigCmd::ShowEffective { files, c }) => {
            let out = Out::new(&c);
            if !files.is_empty() {
                return match crate::config::load(&crate::config::LoadOptions::from_process_env(files)) {
                    Ok(cand) => {
                        let v = json!({"source": "files (not applied)", "config_revision": cand.config_revision, "config": crate::config::redacted(&cand.config), "sources": cand.sources});
                        out.print(&v, |v| serde_json::to_string_pretty(v).unwrap());
                        0
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        2
                    }
                };
            }
            simple_get(&c, "/v1/config", |v| serde_json::to_string_pretty(v).unwrap()).await
        }
        Cmd::Diag(DiagCmd::Bundle {
            output,
            events,
            include_output,
            output_lines,
            c,
        }) => cmd_diag(output, events, &include_output, output_lines, &c).await,
        Cmd::Config(ConfigCmd::Apply {
            files,
            yes,
            wait,
            wait_timeout,
            c,
        }) => cmd_apply(files, yes, wait, &wait_timeout, &c).await,
        Cmd::Config(ConfigCmd::Reload {
            files,
            yes,
            wait: _,
            wait_timeout,
            c,
        }) => cmd_reload(files, yes, &wait_timeout, &c).await,
        _ => 2,
    }
}

async fn dispatch_status(c: super::args::Common) -> i32 {
    let out = Out::new(&c);
    match connect(&c, false).await {
        Ok(cl) => match cl.get("/v1/services").await {
            Ok(v) => {
                out.print(&v, render_services);
                0
            }
            Err(e) => out.fail(&e),
        },
        Err(e) => out.fail(&e),
    }
}
