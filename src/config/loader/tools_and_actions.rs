use super::command::{CmdKind, Steps, decode_command};
use super::diagnostics::Ctx;
use super::environment::{env_layer, interpolate};
use super::fields::Obj;
use super::paths::Res;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_tool(cx: &mut Ctx, tid: &str, n: &Node, root: &Path, penv: &BTreeMap<String, String>, res: &Res) -> Option<ToolConfig> {
    let path = format!("tools.{tid}");
    let o = Obj::new(
        cx,
        n,
        &path,
        &[
            "command",
            "cwd",
            "env",
            "targets",
            "concurrency",
            "pause_recovery",
            "idle_timeout",
            "max_runtime",
            "retain_output",
            "cols",
            "rows",
        ],
    )?;
    let env = env_layer(cx, &o, "env", penv);
    let cwd = o
        .str_opt(cx, "cwd")
        .map(|c| res.path(root, &interpolate(&c, &env).unwrap_or(c.clone())))
        .unwrap_or(root.to_path_buf());
    let command = o.command_list(cx);
    if command.as_ref().is_some_and(Vec::is_empty) && !cx.partial {
        cx.err("invalid_value", o.get("command").map(|n| &n.loc), &o.p("command"), "command must not be empty");
    }
    let argv: Vec<String> = command.unwrap_or_default().into_iter().map(|a| interpolate(&a, &env).unwrap_or(a)).collect();
    if argv.first().is_some_and(String::is_empty) && !cx.partial {
        cx.err(
            "invalid_value",
            o.get("command").map(|n| &n.loc),
            &format!("{}[0]", o.p("command")),
            "command[0] (the executable) must not be empty",
        );
    }
    let concurrency = match o.str_opt(cx, "concurrency").as_deref() {
        None | Some("none") => Concurrency::None,
        Some("exclusive") => Concurrency::Exclusive,
        Some(x) => {
            cx.err(
                "invalid_value",
                o.get("concurrency").map(|n| &n.loc),
                &o.p("concurrency"),
                format!("unknown concurrency '{x}'"),
            );
            Concurrency::None
        }
    };
    let cols = o.int_opt(cx, "cols").unwrap_or(120);
    let rows = o.int_opt(cx, "rows").unwrap_or(32);
    if !(10..=1000).contains(&cols) || !(4..=500).contains(&rows) {
        cx.err("invalid_value", Some(&n.loc), &path, "cols must be 10-1000 and rows 4-500");
    }
    Some(ToolConfig {
        id: tid.to_string(),
        argv,
        cwd,
        env,
        targets: o.str_list(cx, "targets").unwrap_or_default(),
        concurrency,
        pause_recovery: o.bool_or(cx, "pause_recovery", false),
        idle_timeout: o.dur_or(cx, "idle_timeout", 15 * 60_000, true),
        max_runtime: o.dur_or(cx, "max_runtime", 2 * 3_600_000, true),
        retain_output: o.bool_or(cx, "retain_output", true),
        cols: cols.clamp(10, 1000) as u16,
        rows: rows.clamp(4, 500) as u16,
    })
}

pub(super) fn decode_action(cx: &mut Ctx, aid: &str, n: &Node, root: &Path, penv: &BTreeMap<String, String>, res: &Res) -> Option<ActionConfig> {
    let path = format!("actions.{aid}");
    let o = Obj::new(
        cx,
        n,
        &path,
        &[
            "steps",
            "cleanup",
            "targets",
            "targets_from",
            "continue_on_failure",
            "concurrency",
            "pause_recovery",
            "params",
            "timeout",
        ],
    )?;
    let cmds = |cx: &mut Ctx, k: &str| -> Vec<CommandSpec> {
        match o.get(k) {
            None => vec![],
            Some(n) => match &n.kind {
                NodeKind::Seq(v) => v
                    .iter()
                    .enumerate()
                    .filter_map(|(i, x)| decode_command(cx, x, &format!("{}[{i}]", o.p(k)), CmdKind::Plain, Steps::Allowed, root, penv, res))
                    .collect(),
                _ => {
                    cx.err("invalid_type", Some(&n.loc), &o.p(k), "expected list of commands");
                    vec![]
                }
            },
        }
    };
    let steps = cmds(cx, "steps");
    if steps.is_empty() && !cx.partial {
        cx.err("invalid_value", Some(&n.loc), &o.p("steps"), "an action needs at least one step");
    }
    let cleanup = cmds(cx, "cleanup");
    let concurrency = match o.str_opt(cx, "concurrency").as_deref() {
        None | Some("exclusive") => Concurrency::Exclusive,
        Some("none") => Concurrency::None,
        Some(x) => {
            cx.err("invalid_value", None, &o.p("concurrency"), format!("unknown concurrency '{x}'"));
            Concurrency::Exclusive
        }
    };
    let mut params = BTreeMap::new();
    for (pk, _, pn) in o.map_entries(cx, "params") {
        let pp = format!("{}.{pk}", o.p("params"));
        if let Some(po) = Obj::new(cx, pn, &pp, &["type", "required", "allowed", "env"]) {
            let ty = match po.str_opt(cx, "type").as_deref() {
                None | Some("string") => ParamType::String,
                Some("integer") => ParamType::Integer,
                Some("bool") => ParamType::Bool,
                Some(x) => {
                    cx.err("invalid_value", None, &po.p("type"), format!("unknown param type '{x}'"));
                    ParamType::String
                }
            };
            let env = po.str_opt(cx, "env").unwrap_or_else(|| format!("DW_PARAM_{}", pk.to_uppercase()));
            params.insert(
                pk,
                ParamSpec {
                    ty,
                    required: po.bool_or(cx, "required", false),
                    allowed: po.str_list(cx, "allowed").unwrap_or_default(),
                    env,
                },
            );
        }
    }
    let targets = o.str_list(cx, "targets").unwrap_or_default();
    let targets_from = match o.str_opt(cx, "targets_from").as_deref() {
        None | Some("config") => TargetsFrom::Config,
        Some("runtime") => TargetsFrom::Runtime,
        Some(x) => {
            cx.err("invalid_value", None, &o.p("targets_from"), format!("unknown targets_from '{x}'"));
            TargetsFrom::Config
        }
    };
    // A74: the two sources are mutually exclusive; declaring both would leave the caller
    // unsure which one wins, so it is rejected instead of merged.
    if targets_from == TargetsFrom::Runtime
        && let Some(n) = o.get("targets")
    {
        cx.err(
            "invalid_value",
            Some(&n.loc),
            &o.p("targets"),
            "targets_from: runtime does not accept a static 'targets' list",
        );
    }
    if targets_from == TargetsFrom::Config && targets.is_empty() && !cx.partial {
        cx.err(
            "invalid_value",
            o.get("targets").map(|n| &n.loc),
            &o.p("targets"),
            "a static maintenance action needs at least one target; use targets_from: runtime for caller-selected targets",
        );
    }
    Some(ActionConfig {
        id: aid.to_string(),
        steps,
        cleanup,
        targets,
        targets_from,
        continue_on_failure: o.bool_or(cx, "continue_on_failure", false),
        concurrency,
        pause_recovery: o.bool_or(cx, "pause_recovery", true),
        params,
        timeout: o.dur_or(cx, "timeout", 10 * 60_000, true),
    })
}
