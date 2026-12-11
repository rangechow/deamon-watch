use super::diagnostics::Ctx;
use super::environment::{env_layer, interpolate};
use super::fields::Obj;
use super::paths::Res;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind, Scalar};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CmdKind {
    /// daemon management action: response required
    Script,
    /// exec check: response must be structured
    Check,
    /// hook / maintenance / foreground run: exit code semantics
    Plain,
}

/// Whether a command may declare the four command-level step lists (A75).
///
/// Not every command may: read-only commands (`inspect`, `check`) must not gain side effects,
/// and steps themselves never nest, so their own commands forbid steps too.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Steps {
    /// `before`/`after_success`/`after_failure`/`cleanup` accepted.
    Allowed,
    /// Declaring a step list is a configuration error.
    Forbidden,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_command(
    cx: &mut Ctx,
    node: &Node,
    path: &str,
    kind: CmdKind,
    steps: Steps,
    default_cwd: &Path,
    env: &BTreeMap<String, String>,
    res: &Res,
) -> Option<CommandSpec> {
    let o = Obj::new(
        cx,
        node,
        path,
        &[
            "command",
            "cwd",
            "env",
            "response",
            "success_exit_codes",
            "timeout",
            "literal_args",
            "before",
            "after_success",
            "after_failure",
            "cleanup",
        ],
    )?;
    let env = env_layer(cx, &o, "env", env);
    let cwd = match o.str_opt(cx, "cwd") {
        Some(c) => match interpolate(&c, &env) {
            Ok(c) => res.path(default_cwd, &c),
            Err(e) => {
                cx.err("missing_env", None, &o.p("cwd"), e);
                default_cwd.to_path_buf()
            }
        },
        None => default_cwd.to_path_buf(),
    };
    let literal: BTreeSet<usize> = {
        let mut s = BTreeSet::new();
        if let Some(n) = o.get("literal_args") {
            if let NodeKind::Seq(v) = &n.kind {
                for x in v {
                    match &x.kind {
                        NodeKind::Scalar(Scalar::Int(i)) if *i >= 0 => {
                            if !s.insert(*i as usize) {
                                cx.err("invalid_value", Some(&x.loc), &o.p("literal_args"), "duplicate index");
                            }
                        }
                        _ => cx.err("invalid_type", Some(&x.loc), &o.p("literal_args"), "expected non-negative integer"),
                    }
                }
            } else {
                cx.err("invalid_type", Some(&n.loc), &o.p("literal_args"), "expected list");
            }
        }
        s
    };
    let argv_raw = o.command_list(cx);
    let mut argv = Vec::new();
    if let Some(raw) = argv_raw {
        if raw.is_empty() {
            cx.err("invalid_value", o.get("command").map(|n| &n.loc), &o.p("command"), "command must not be empty");
        }
        let empty_executable = raw.first().is_some_and(String::is_empty);
        for i in &literal {
            if *i >= raw.len() {
                cx.err("invalid_value", None, &o.p("literal_args"), format!("index {i} out of range"));
            }
        }
        for (i, a) in raw.into_iter().enumerate() {
            if literal.contains(&i) {
                argv.push(a);
            } else {
                match interpolate(&a, &env) {
                    Ok(v) => argv.push(v),
                    Err(e) => cx.err("missing_env", None, &format!("{}[{i}]", o.p("command")), e),
                }
            }
        }
        if let Some(first) = argv.first_mut() {
            if first.is_empty() && (!cx.partial || empty_executable) {
                cx.err(
                    "invalid_value",
                    o.get("command").map(|n| &n.loc),
                    &format!("{}[0]", o.p("command")),
                    "command[0] (the executable) must not be empty",
                );
            }
            if first.contains('/') && !first.starts_with('/') {
                *first = res.path(&cwd, first).display().to_string();
            }
        }
    }
    let response = match (o.str_opt(cx, "response"), kind) {
        (Some(r), _) => match r.as_str() {
            "dw-script-v2" => ResponseKind::DwScriptV2,
            "dw-script-v1" => ResponseKind::DwScriptV1,
            "exit_code" => ResponseKind::ExitCode,
            other => {
                cx.err(
                    "invalid_value",
                    o.get("response").map(|n| &n.loc),
                    &o.p("response"),
                    format!("unknown response '{other}'"),
                );
                ResponseKind::ExitCode
            }
        },
        (None, CmdKind::Script) => {
            if !cx.partial {
                cx.err(
                    "missing_field",
                    Some(&node.loc),
                    &o.p("response"),
                    "daemon actions must declare 'response' (dw-script-v2, dw-script-v1 or exit_code)",
                );
            }
            ResponseKind::ExitCode
        }
        (None, CmdKind::Check) => ResponseKind::DwScriptV1,
        (None, CmdKind::Plain) => ResponseKind::ExitCode,
    };
    if kind == CmdKind::Check && !response.is_structured() {
        cx.err(
            "unsupported_capability",
            Some(&node.loc),
            &o.p("response"),
            "exec checks require response: dw-script-v2 or dw-script-v1",
        );
    }
    let codes = match o.get("success_exit_codes") {
        None => vec![0],
        Some(n) => match &n.kind {
            NodeKind::Seq(v) => {
                let mut out = Vec::new();
                for x in v {
                    match &x.kind {
                        NodeKind::Scalar(Scalar::Int(i)) if (0..=255).contains(i) && !out.contains(&(*i as i32)) => out.push(*i as i32),
                        _ => cx.err(
                            "invalid_value",
                            Some(&x.loc),
                            &o.p("success_exit_codes"),
                            "exit codes must be distinct integers 0-255",
                        ),
                    }
                }
                if out.is_empty() {
                    cx.err("invalid_value", Some(&n.loc), &o.p("success_exit_codes"), "must not be empty");
                    out.push(0);
                }
                out
            }
            _ => {
                cx.err("invalid_type", Some(&n.loc), &o.p("success_exit_codes"), "expected list");
                vec![0]
            }
        },
    };
    let timeout = o.dur_opt(cx, "timeout", true);
    let nested = decode_steps(cx, &o, steps, default_cwd, &env, res);
    Some(CommandSpec {
        runtime_template: None,
        argv,
        cwd,
        env,
        response,
        success_exit_codes: codes,
        timeout,
        before: nested.0,
        after_success: nested.1,
        after_failure: nested.2,
        cleanup: nested.3,
    })
}

/// A75: decode the four command-level step lists.
///
/// Read-only commands (`inspect`, `check`) never accept them: an observation path must not
/// gain side effects, so declaring one there is a configuration error rather than a field
/// that is silently dropped.
///
/// Steps are decoded with `CmdKind::Plain`, which does not accept the four step keys again;
/// that is what makes expansion exactly one level deep.
#[allow(clippy::type_complexity)]
fn decode_steps(
    cx: &mut Ctx,
    o: &Obj<'_>,
    steps: Steps,
    default_cwd: &Path,
    env: &BTreeMap<String, String>,
    res: &Res,
) -> (Vec<CommandSpec>, Vec<CommandSpec>, Vec<CommandSpec>, Vec<CommandSpec>) {
    let names = ["before", "after_success", "after_failure", "cleanup"];
    let forbidden = matches!(steps, Steps::Forbidden);
    let mut out: [Vec<CommandSpec>; 4] = Default::default();
    for (i, name) in names.iter().enumerate() {
        let Some(n) = o.get(name) else { continue };
        if forbidden {
            cx.err("unsupported_capability", Some(&n.loc), &o.p(name), "this command does not accept steps");
            continue;
        }
        match &n.kind {
            NodeKind::Seq(v) => {
                for (j, item) in v.iter().enumerate() {
                    if let Some(spec) = decode_command(
                        cx,
                        item,
                        &format!("{}[{}]", o.p(name), j),
                        CmdKind::Plain,
                        Steps::Forbidden,
                        default_cwd,
                        env,
                        res,
                    ) {
                        out[i].push(spec);
                    }
                }
            }
            _ => cx.err("invalid_type", Some(&n.loc), &o.p(name), "expected list of commands"),
        }
    }
    let [before, ok, fail, cleanup] = out;
    (before, ok, fail, cleanup)
}
