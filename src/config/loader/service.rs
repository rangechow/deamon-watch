use super::command::{CmdKind, Steps, decode_command};
use super::diagnostics::Ctx;
use super::environment::{env_files, env_layer, interpolate};
use super::fields::Obj;
use super::paths::Res;
use super::project::decode_recovery;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind, Scalar};
use crate::util::Millis;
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
    let senv = env_files(cx, &o, root, penv, res, sources);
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
    let mut daemon = None;
    if let Some(dnode) = o.get("daemon")
        && let Some(d) = Obj::new(
            cx,
            dnode,
            &o.p("daemon"),
            &[
                "inspect",
                "pid_file",
                "start",
                "stop",
                "force_stop",
                "restart",
                "reload",
                "confirmation",
                "watch_interval",
                "alive_overrides_command",
            ],
        )
    {
        // `inspect` locates the instance; it is read-only and must not carry side effects.
        let inspect_cmd = d
            .get("inspect")
            .and_then(|r| decode_command(cx, r, &d.p("inspect"), CmdKind::Script, Steps::Forbidden, &cwd, &senv, res));
        let cmd = |cx: &mut Ctx, k: &str| {
            d.get(k)
                .and_then(|r| decode_command(cx, r, &d.p(k), CmdKind::Script, Steps::Allowed, &cwd, &senv, res))
        };
        let pid = d.get("pid_file").and_then(|pn| {
            let po = Obj::new(cx, pn, &d.p("pid_file"), &["path", "expect_exe", "missing_means_absent"])?;
            let p = po.str_req(cx, "path")?;
            let p = interpolate(&p, &senv).map_err(|e| cx.err("missing_env", None, &po.p("path"), e)).ok()?;
            Some(Inspector::PidFile {
                path: res.path(&cwd, &p),
                expect_exe: po.str_opt(cx, "expect_exe"),
                missing_means_absent: po.bool_or(cx, "missing_means_absent", false),
            })
        });
        if let Some(ic) = &inspect_cmd
            && !ic.response.is_structured()
        {
            cx.err(
                "unsupported_capability",
                None,
                &d.p("inspect.response"),
                "inspect requires response: dw-script-v2 or dw-script-v1 (exit codes cannot describe instances)",
            );
        }
        let inspect = match (inspect_cmd, pid) {
            (Some(_), Some(_)) => {
                cx.err(
                    "invalid_value",
                    Some(&dnode.loc),
                    &d.p("inspect"),
                    "declare either inspect or pid_file, not both",
                );
                None
            }
            (Some(c), None) => Some(Inspector::Script { command: c }),
            (None, Some(p)) => Some(p),
            (None, None) => {
                if !cx.partial {
                    cx.err(
                        "missing_field",
                        Some(&dnode.loc),
                        &d.p("inspect"),
                        "daemon services need 'inspect' or 'pid_file' to locate the instance",
                    );
                }
                None
            }
        };
        let start = if management == Management::Managed {
            d.req(cx, "start").and_then(|_| cmd(cx, "start"))
        } else {
            cmd(cx, "start")
        };
        let stop = if management == Management::Managed {
            d.req(cx, "stop").and_then(|_| cmd(cx, "stop"))
        } else {
            cmd(cx, "stop")
        };
        let force_stop = cmd(cx, "force_stop");
        let restart = cmd(cx, "restart");
        let reload = cmd(cx, "reload");
        {
            let (k, c) = ("check", &None::<CommandSpec>);
            let _ = (k, c);
        }
        let (ci, ct) = match d.get("confirmation") {
            Some(cn) => match Obj::new(cx, cn, &d.p("confirmation"), &["interval", "timeout"]) {
                Some(co) => (co.dur_or(cx, "interval", 250, true), co.dur_or(cx, "timeout", 5000, true)),
                None => (Millis(250), Millis(5000)),
            },
            None => (Millis(250), Millis(5000)),
        };
        let watch = d.dur_or(cx, "watch_interval", 2000, true);
        // A71: per-service reconciliation of "command failed" vs "instance alive".
        let alive_overrides_command = match d.str_opt(cx, "alive_overrides_command").as_deref() {
            None | Some("strict") => crate::config::AliveOverride::Strict,
            Some("lax") => crate::config::AliveOverride::Lax,
            Some("error") => crate::config::AliveOverride::Error,
            Some(x) => {
                cx.err(
                    "invalid_value",
                    d.get("alive_overrides_command").map(|n| &n.loc),
                    &d.p("alive_overrides_command"),
                    format!("unknown alive_overrides_command '{x}'"),
                );
                crate::config::AliveOverride::Strict
            }
        };
        if let Some(inspect) = inspect {
            daemon = Some(DaemonConfig {
                inspect,
                alive_overrides_command,
                start,
                stop,
                force_stop,
                restart,
                reload,
                confirm_interval: ci,
                confirm_timeout: ct,
                watch_interval: watch,
            });
        }
    }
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
    let mut hang_check = None;
    if let Some(cn) = o.get("checks")
        && let Some(co) = Obj::new(cx, cn, &o.p("checks"), &["hang"])
        && let Some(hn) = co.get("hang")
        && let Some(h) = Obj::new(
            cx,
            hn,
            &co.p("hang"),
            &["exec", "http", "interval", "timeout", "failure_threshold", "success_threshold", "startup_grace"],
        )
    {
        let kind = match (h.get("exec"), h.get("http")) {
            (Some(e), None) => decode_command(cx, e, &h.p("exec"), CmdKind::Check, Steps::Forbidden, &cwd, &senv, res).map(|c| CheckKind::Exec { command: c }),
            (None, Some(hn)) => Obj::new(cx, hn, &h.p("http"), &["url", "expect_status", "body_contains"]).and_then(|ho| {
                let url = ho.str_req(cx, "url")?;
                let url = interpolate(&url, &senv).map_err(|e| cx.err("missing_env", None, &ho.p("url"), e)).ok()?;
                if !url.starts_with("http://") {
                    cx.err(
                        "invalid_value",
                        ho.get("url").map(|n| &n.loc),
                        &ho.p("url"),
                        "only plain http:// URLs are supported",
                    );
                }
                let expect = match ho.get("expect_status") {
                    None => vec![200],
                    Some(n) => match &n.kind {
                        NodeKind::Seq(v) => v
                            .iter()
                            .filter_map(|x| {
                                if let NodeKind::Scalar(Scalar::Int(i)) = x.kind {
                                    Some(i as u16)
                                } else {
                                    None
                                }
                            })
                            .collect(),
                        _ => vec![200],
                    },
                };
                Some(CheckKind::Http {
                    url,
                    expect_status: expect,
                    body_contains: ho.str_opt(cx, "body_contains"),
                })
            }),
            (Some(_), Some(_)) => {
                cx.err("invalid_value", Some(&hn.loc), &h.p("exec"), "declare either exec or http");
                None
            }
            (None, None) => {
                if !cx.partial {
                    cx.err("missing_field", Some(&hn.loc), &h.p("exec"), "hang check needs exec or http");
                }
                None
            }
        };
        let interval = h.dur_or(cx, "interval", 10_000, true);
        let timeout = h.dur_or(cx, "timeout", 5000, true);
        let ft = h.pos_int_or(cx, "failure_threshold", 3);
        let st = h.pos_int_or(cx, "success_threshold", 1);
        let grace = h.dur_or(cx, "startup_grace", 0, false);
        if let Some(kind) = kind {
            hang_check = Some(HangCheck {
                kind,
                interval,
                timeout,
                failure_threshold: ft,
                success_threshold: st,
                startup_grace: grace,
            });
        }
    }
    let recovery = decode_recovery(cx, o.get("recovery"), &o.p("recovery"));
    let mut logs = Vec::new();
    if let Some(ln) = o.get("logs") {
        match &ln.kind {
            NodeKind::Seq(v) => {
                for (i, x) in v.iter().enumerate() {
                    let lp = format!("{}[{i}]", o.p("logs"));
                    if let Some(lo) = Obj::new(cx, x, &lp, &["id", "type", "path"]) {
                        let id = lo.str_req(cx, "id").unwrap_or_default();
                        match lo.str_opt(cx, "type").as_deref() {
                            None | Some("file") => {}
                            Some(t) => cx.err(
                                "invalid_value",
                                lo.get("type").map(|n| &n.loc),
                                &lo.p("type"),
                                format!("unknown log type '{t}'"),
                            ),
                        }
                        if let Some(p) = lo.str_req(cx, "path") {
                            match interpolate(&p, &senv) {
                                Ok(p) => logs.push(LogSourceConfig { id, path: res.path(&cwd, &p) }),
                                Err(e) => cx.err("missing_env", None, &lo.p("path"), e),
                            }
                        }
                    }
                }
            }
            _ => cx.err("invalid_type", Some(&ln.loc), &o.p("logs"), "expected list"),
        }
    }
    let display_name = o.str_opt(cx, "display_name").unwrap_or_else(|| sid.to_string());
    let resource_key = o.str_opt(cx, "resource_key");
    let mode = mode?;
    if cx.partial {
        return None;
    }
    Some(ServiceConfig {
        id: sid.to_string(),
        display_name,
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
    })
}
