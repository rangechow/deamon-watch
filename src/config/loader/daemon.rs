//! Daemon command and instance-location configuration shared by services and defaults.

use super::command::{CmdKind, Steps, decode_command};
use super::diagnostics::Ctx;
use super::environment::interpolate;
use super::fields::Obj;
use super::paths::Res;
use crate::config::model::*;
use crate::config::yaml::Node;
use crate::util::Millis;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_daemon(
    cx: &mut Ctx,
    dnode: &Node,
    path: &str,
    cwd: &Path,
    senv: &BTreeMap<String, String>,
    management: Management,
    res: &Res,
) -> Option<DaemonConfig> {
    let d = Obj::new(
        cx,
        dnode,
        path,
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
    )?;

    // `inspect` locates the instance; it is read-only and must not carry side effects.
    let inspect_cmd = d
        .get("inspect")
        .and_then(|r| decode_command(cx, r, &d.p("inspect"), CmdKind::Script, Steps::Forbidden, cwd, senv, res));
    let cmd = |cx: &mut Ctx, k: &str| {
        d.get(k)
            .and_then(|r| decode_command(cx, r, &d.p(k), CmdKind::Script, Steps::Allowed, cwd, senv, res))
    };
    let pid = d.get("pid_file").and_then(|pn| {
        let po = Obj::new(cx, pn, &d.p("pid_file"), &["path", "expect_exe", "missing_means_absent"])?;
        let p = po.str_req(cx, "path")?;
        let p = interpolate(&p, senv).map_err(|e| cx.err("missing_env", None, &po.p("path"), e)).ok()?;
        Some(Inspector::PidFile {
            path: res.path(cwd, &p),
            expect_exe: po.str_opt(cx, "expect_exe"),
            missing_means_absent: po.bool_or(cx, "missing_means_absent", false),
        })
    });
    if let Some(ic) = &inspect_cmd
        && (!cx.partial || d.get("inspect").and_then(|n| n.get("response")).is_some())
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
    let (ci, ct) = decode_confirmation(cx, d.get("confirmation"), &d.p("confirmation"));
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
        return Some(DaemonConfig {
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
    None
}

pub(super) fn decode_confirmation(cx: &mut Ctx, node: Option<&Node>, path: &str) -> (Millis, Millis) {
    match node.and_then(|n| Obj::new(cx, n, path, &["interval", "timeout"])) {
        Some(o) => (o.dur_or(cx, "interval", 250, true), o.dur_or(cx, "timeout", 5000, true)),
        None => (Millis(250), Millis(5000)),
    }
}
