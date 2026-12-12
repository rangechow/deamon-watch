//! Optional business hang checks. A disabled check is absent from effective configuration.

use super::command::{CmdKind, Steps, decode_command};
use super::diagnostics::Ctx;
use super::environment::interpolate;
use super::fields::Obj;
use super::paths::Res;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind, Scalar};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_checks(cx: &mut Ctx, node: Option<&Node>, path: &str, cwd: &Path, senv: &BTreeMap<String, String>, res: &Res) -> Option<HangCheck> {
    if hang_disabled(node) {
        // Disabled checks keep structural validation, but need neither a complete command
        // nor an execution environment. Defaults may supply only timing/response fields.
        let mut partial = Ctx { errors: vec![], partial: true };
        decode_checks_inner(&mut partial, node, path, cwd, senv, res);
        cx.errors.extend(partial.errors.into_iter().filter(|e| e.code != "missing_env"));
        return None;
    }
    decode_checks_inner(cx, node, path, cwd, senv, res)
}

pub(super) fn hang_disabled(node: Option<&Node>) -> bool {
    node.and_then(|n| n.get("hang"))
        .and_then(|n| n.get("enabled"))
        .is_some_and(|n| matches!(n.kind, NodeKind::Scalar(Scalar::Bool(false))))
}

fn decode_checks_inner(cx: &mut Ctx, node: Option<&Node>, path: &str, cwd: &Path, senv: &BTreeMap<String, String>, res: &Res) -> Option<HangCheck> {
    let co = Obj::new(cx, node?, path, &["hang"])?;
    let hn = co.get("hang")?;
    let h = Obj::new(
        cx,
        hn,
        &co.p("hang"),
        &[
            "enabled",
            "exec",
            "http",
            "interval",
            "timeout",
            "failure_threshold",
            "success_threshold",
            "startup_grace",
        ],
    )?;
    let enabled = h.bool_or(cx, "enabled", true);

    let kind = match (h.get("exec"), h.get("http")) {
        (Some(e), None) => {
            decode_command(cx, e, &h.p("exec"), CmdKind::Check, Steps::Forbidden, cwd, senv, res).map(|c| CheckKind::Exec { command: Box::new(c) })
        }
        (None, Some(hn)) => Obj::new(cx, hn, &h.p("http"), &["url", "expect_status", "body_contains"]).and_then(|ho| {
            let url = ho.str_req(cx, "url")?;
            let url = interpolate(&url, senv).map_err(|e| cx.err("missing_env", None, &ho.p("url"), e)).ok()?;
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
            if enabled && !cx.partial {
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
    if enabled && let Some(kind) = kind {
        return Some(HangCheck {
            kind,
            interval,
            timeout,
            failure_threshold: ft,
            success_threshold: st,
            startup_grace: grace,
        });
    }
    None
}
