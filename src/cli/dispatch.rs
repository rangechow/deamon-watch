use super::args::{Cmd, ConfigCmd, DiagCmd, InstancesCmd, ManagerCmd, OpCmd, RecoveryCmd, ServiceCmd, SupCmd, TargetArgs, TaskCmd};
use super::diagnostics::cmd_diag;
use super::entry::dur;
use super::logs::cmd_logs;
use super::manager::{cmd_apply, cmd_shutdown};
use super::reload::cmd_reload;
use super::render::{Out, render_op_env, render_services};
use super::request::{connect, simple_get, submit_op, wait_op};
use super::sessions::cmd_session;
use super::tools::cmd_tool;
use crate::client::Client;
use serde_json::{Value, json};

pub(super) async fn dispatch(cmd: Cmd) -> i32 {
    match cmd {
        Cmd::Status(c) | Cmd::Service(ServiceCmd::List(c)) => {
            let out = Out::new(&c.c);
            match connect(&c.c, false).await {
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
        Cmd::Service(ServiceCmd::Plan { action, services, c }) => {
            let out = Out::new(&c);
            match connect(&c, false).await {
                Ok(cl) => match cl.post("/v1/plans", &json!({"action": action, "targets": services})).await {
                    Ok((_, v)) => {
                        out.print(&v["plan"], |p| serde_json::to_string_pretty(p).unwrap());
                        0
                    }
                    Err(e) => out.fail(&e),
                },
                Err(e) => out.fail(&e),
            }
        }
        Cmd::Service(ServiceCmd::Verb(argv)) => cmd_service_verb(argv).await,
        Cmd::Service(sc) => {
            let (action, t) = match sc {
                ServiceCmd::Start(t) => ("start", t),
                ServiceCmd::Stop(t) => ("stop", t),
                ServiceCmd::Restart(t) => ("restart", t),
                ServiceCmd::Reload(t) => ("reload", t),
                ServiceCmd::Include(t) => ("include", t),
                ServiceCmd::Exclude(t) => ("exclude", t),
                _ => unreachable!(),
            };
            submit_op(action, &t.services, Default::default(), &t.c, t.wait, &t.wait_timeout, t.yes).await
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
            let mut p: std::collections::BTreeMap<String, String> = params.into_iter().collect();
            if let Some(f) = params_file {
                match std::fs::read(&f)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<std::collections::BTreeMap<String, Value>>(&b).ok())
                {
                    Some(m) => {
                        for (k, v) in m {
                            p.insert(k, v.as_str().map(String::from).unwrap_or(v.to_string()));
                        }
                    }
                    None => {
                        eprintln!("dw: cannot read params file {}", f.display());
                        return 2;
                    }
                }
            }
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
        Cmd::Recovery(r) => {
            let (verb, t) = match r {
                RecoveryCmd::Pause(t) => ("pause", t),
                RecoveryCmd::Resume(t) => ("resume", t),
                RecoveryCmd::Reset(t) => ("reset", t),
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

/// `dw service <verb> -s <targets>` for a verb that is not a built-in lifecycle action.
///
/// Built-in verbs never reach here: clap binds them to their own variants first, which is also
/// why a sequence may not be named after one. The verb is resolved against the running manager's
/// effective configuration so a bare word always means exactly one thing — the server never has
/// to guess whether `cleartsm` names an action or a sequence.
async fn cmd_service_verb(argv: Vec<String>) -> i32 {
    use clap::Parser;
    let Some((verb, rest)) = argv.split_first() else {
        eprintln!("dw: 'service' needs a verb (drain: dw service start -s <targets>)");
        return 2;
    };
    // `TargetArgs` implements `Args` (a subcommand's payload), so it is parsed through a
    // throwaway command that carries it: this keeps `-s/--wait/--yes/--wait-timeout` and the
    // global flags exactly as the built-in verbs accept them.
    let t = match ServiceVerbCli::try_parse_from(std::iter::once("service".to_string()).chain(rest.iter().cloned())) {
        Ok(cli) => cli.target,
        Err(e) => {
            eprint!("{e}");
            return 2;
        }
    };
    // Resolving the verb needs the manager; refusing here beats guessing a namespace and having
    // the server reject an action the caller never named.
    let cl = match connect(&t.c, true).await {
        Ok(cl) => cl,
        Err(e) => {
            eprintln!("dw: cannot resolve verb '{verb}': {e}");
            return 2;
        }
    };
    let cfg = match cl.get("/v1/config").await {
        Ok(v) => v["config"].clone(),
        Err(e) => {
            eprintln!("dw: cannot read the effective configuration: {e}");
            return 2;
        }
    };
    let names_of = |key: &str| -> Vec<String> {
        cfg.get(key)
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let sequences = names_of("sequences");
    let actions = names_of("actions");
    let action = if sequences.iter().any(|n| n == verb) {
        format!("sequence:{verb}")
    } else if actions.iter().any(|n| n == verb) {
        format!("task:{verb}")
    } else {
        let mut available = actions;
        available.extend(sequences);
        available.sort();
        if available.is_empty() {
            eprintln!("dw: unknown verb '{verb}'; this project declares no actions or sequences");
        } else {
            eprintln!("dw: unknown verb '{verb}'; available: {}", available.join(", "));
        }
        return 2;
    };
    submit_op(&action, &t.services, Default::default(), &t.c, t.wait, &t.wait_timeout, t.yes).await
}

/// Wrapper so `TargetArgs` (an `Args` payload) can be parsed on its own.
#[derive(clap::Parser, Debug)]
#[command(name = "service", disable_help_flag = false)]
struct ServiceVerbCli {
    #[command(flatten)]
    target: TargetArgs,
}
