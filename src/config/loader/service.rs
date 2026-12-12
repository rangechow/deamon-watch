use super::checks::{decode_checks, hang_disabled};
use super::command::{CmdKind, Steps, decode_command};
use super::configs::decode_configs;
use super::daemon::decode_daemon;
use super::diagnostics::Ctx;
use super::environment::{env_files, env_layer, interpolate};
use super::fields::Obj;
use super::logs::decode_logs;
use super::paths::Res;
use super::project::decode_recovery;
use super::state_hooks::decode_hooks;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind, Scalar};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_service(
    cx: &mut Ctx,
    sid: &str,
    n: &Node,
    root: &Path,
    penv: &BTreeMap<String, String>,
    res: &Res,
    sources: &mut Vec<SourceEntry>,
) -> Option<ServiceConfig> {
    let path = format!("services.{sid}");
    let o = Obj::new(
        cx,
        n,
        &path,
        &[
            "display_name",
            "mode",
            "enabled",
            "sidecar",
            "allow_runtime_args",
            "management",
            "resource_key",
            "cwd",
            "env_files",
            "env",
            "foreground",
            "daemon",
            "depends_on",
            "checks",
            "recovery",
            "logs",
            "configs",
            "hooks",
        ],
    )?;
    let mode = match o.str_req(cx, "mode").as_deref() {
        Some("foreground") => Some(Mode::Foreground),
        Some("daemon") => Some(Mode::Daemon),
        Some(other) => {
            cx.err(
                "invalid_value",
                o.get("mode").map(|n| &n.loc),
                &o.p("mode"),
                format!("unknown mode '{other}' (foreground|daemon)"),
            );
            None
        }
        None => None,
    };
    let enabled = o.bool_or(cx, "enabled", true);
    let allow_runtime_args = o.bool_or(cx, "allow_runtime_args", false);
    let sidecar = o.bool_or(cx, "sidecar", false);
    let management = match o.str_opt(cx, "management").as_deref() {
        None | Some("managed") => Management::Managed,
        Some("observe") => Management::Observe,
        Some(other) => {
            cx.err(
                "invalid_value",
                o.get("management").map(|n| &n.loc),
                &o.p("management"),
                format!("unknown management '{other}'"),
            );
            Management::Managed
        }
    };
    if !cx.partial && sidecar && management == Management::Observe {
        cx.err(
            "invalid_value",
            o.get("sidecar").map(|n| &n.loc),
            &o.p("sidecar"),
            "sidecar requires management: managed",
        );
    }
    let senv = env_files(cx, &o, root, penv, res, sources, Some(sid));
    let senv = env_layer(cx, &o, "env", &senv);
    let cwd = match o.str_opt(cx, "cwd") {
        Some(c) => match interpolate(&c, &senv) {
            Ok(c) => res.path(root, &c),
            Err(e) => {
                cx.err("missing_env", None, &o.p("cwd"), e);
                root.to_path_buf()
            }
        },
        None => root.to_path_buf(),
    };
    let mut foreground = None;
    if let Some(fnode) = o.get("foreground")
        && let Some(fo) = Obj::new(cx, fnode, &o.p("foreground"), &["run", "stop_timeout", "stop_signal", "stop"])
    {
        let run = fo
            .req(cx, "run")
            .and_then(|r| decode_command(cx, r, &fo.p("run"), CmdKind::Plain, Steps::Allowed, &cwd, &senv, res));
        let stop = fo
            .get("stop")
            .and_then(|r| decode_command(cx, r, &fo.p("stop"), CmdKind::Plain, Steps::Allowed, &cwd, &senv, res));
        let sig = match fo.str_opt(cx, "stop_signal").as_deref() {
            None | Some("TERM") | Some("SIGTERM") => libc::SIGTERM,
            Some("INT") | Some("SIGINT") => libc::SIGINT,
            Some("HUP") | Some("SIGHUP") => libc::SIGHUP,
            Some("QUIT") | Some("SIGQUIT") => libc::SIGQUIT,
            Some(other) => {
                cx.err(
                    "invalid_value",
                    fo.get("stop_signal").map(|n| &n.loc),
                    &fo.p("stop_signal"),
                    format!("unsupported signal '{other}'"),
                );
                libc::SIGTERM
            }
        };
        if let Some(run) = run {
            if run.timeout.is_some() {
                cx.err(
                    "invalid_value",
                    None,
                    &fo.p("run.timeout"),
                    "long-running foreground commands do not take a timeout",
                );
            }
            foreground = Some(ForegroundConfig {
                run,
                stop_timeout: fo.dur_or(cx, "stop_timeout", 10_000, true),
                stop_signal: sig,
                stop,
            });
        }
    }
    let daemon = o
        .get("daemon")
        .and_then(|node| decode_daemon(cx, node, &o.p("daemon"), &cwd, &senv, management, res));
    if !cx.partial {
        match mode {
            Some(Mode::Foreground) => {
                if foreground.is_none() && o.get("foreground").is_none() {
                    cx.err(
                        "missing_field",
                        Some(&n.loc),
                        &o.p("foreground"),
                        "mode foreground requires a 'foreground' section",
                    );
                }
                if o.get("daemon").is_some() {
                    cx.err(
                        "invalid_value",
                        o.get("daemon").map(|n| &n.loc),
                        &o.p("daemon"),
                        "'daemon' section is not valid for mode foreground",
                    );
                }
            }
            Some(Mode::Daemon) => {
                if daemon.is_none() && o.get("daemon").is_none() {
                    cx.err("missing_field", Some(&n.loc), &o.p("daemon"), "mode daemon requires a 'daemon' section");
                }
                if o.get("foreground").is_some() {
                    cx.err(
                        "invalid_value",
                        o.get("foreground").map(|n| &n.loc),
                        &o.p("foreground"),
                        "'foreground' section is not valid for mode daemon",
                    );
                }
            }
            None => {}
        }
    }
    let mut depends_on = BTreeMap::new();
    for (dep, kl, dn) in o.map_entries(cx, "depends_on") {
        let dpath = format!("{}.{dep}", o.p("depends_on"));
        let coupling = match &dn.kind {
            NodeKind::Scalar(Scalar::Null) => Coupling::Order,
            _ => match Obj::new(cx, dn, &dpath, &["coupling"]) {
                Some(dobj) => match dobj.str_opt(cx, "coupling").as_deref() {
                    None | Some("order") => Coupling::Order,
                    Some("after") => Coupling::After,
                    Some("strong") => Coupling::Strong,
                    Some(other) => {
                        cx.err(
                            "invalid_value",
                            dobj.get("coupling").map(|n| &n.loc),
                            &dobj.p("coupling"),
                            format!("unknown coupling '{other}'"),
                        );
                        Coupling::Order
                    }
                },
                None => Coupling::Order,
            },
        };
        let _ = kl;
        depends_on.insert(dep, coupling);
    }
    let hang_check = decode_checks(cx, o.get("checks"), &o.p("checks"), &cwd, &senv, res);
    let recovery = decode_recovery(cx, o.get("recovery"), &o.p("recovery"));
    if !cx.partial && recovery.on_hang == OnHang::Restart && hang_check.is_none() && !hang_disabled(o.get("checks")) {
        cx.err("invalid_value", None, &o.p("recovery.on_hang"), "on_hang: restart requires checks.hang");
    }
    let logs = decode_logs(cx, &o, &cwd, &senv, res, sid);
    let configs = decode_configs(cx, &o, &cwd, &senv, res, sid);
    let hooks = decode_hooks(cx, o.get("hooks"), &o.p("hooks"), &cwd, &senv, res);
    let display_name = o.str_opt(cx, "display_name").unwrap_or_else(|| sid.to_string());
    let resource_key = o.str_opt(cx, "resource_key");
    let mode = mode?;
    if cx.partial {
        return None;
    }
    Some(ServiceConfig {
        id: sid.to_string(),
        display_name,
        sidecar,
        allow_runtime_args,
        mode,
        enabled,
        management,
        resource_key,
        foreground,
        daemon,
        depends_on,
        hang_check,
        recovery,
        logs,
        configs,
        hooks,
    })
}
