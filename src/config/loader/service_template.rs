//! Bind service context only at schema-defined text values after layers/defaults merge.

use crate::config::yaml::{Node, NodeKind, Scalar};

pub(super) fn expand_service_context(service: &mut Node, sid: &str) {
    expand_execution_context(service, sid);
    for name in ["display_name", "resource_key"] {
        expand_literal_field(service, name, sid);
    }
    for (section, commands) in [
        ("foreground", &["run", "stop"][..]),
        ("daemon", &["inspect", "start", "stop", "force_stop", "restart", "reload"][..]),
        ("hooks", &["on_down", "on_up", "on_hang", "on_recovery_exhausted"][..]),
    ] {
        if let Some(section) = field_mut(service, section) {
            for name in commands {
                if let Some(command) = field_mut(section, name) {
                    expand_command(command, sid);
                }
            }
        }
    }
    if let Some(hang) = field_mut(service, "checks").and_then(|node| field_mut(node, "hang")) {
        if let Some(command) = field_mut(hang, "exec") {
            expand_command(command, sid);
        }
        if let Some(http) = field_mut(hang, "http") {
            expand_field(http, "url", sid);
            expand_literal_field(http, "body_contains", sid);
        }
    }
    if let Some(pid_file) = field_mut(service, "daemon").and_then(|node| field_mut(node, "pid_file")) {
        expand_field(pid_file, "path", sid);
        expand_literal_field(pid_file, "expect_exe", sid);
    }
}

fn expand_field(object: &mut Node, name: &str, sid: &str) {
    if let Some(value) = field_mut(object, name) {
        expand_string(value, sid);
    }
}

/// These values have no general environment interpolation. Only service-context
/// references and their escapes are interpreted; unrelated text stays literal.
fn expand_literal_field(object: &mut Node, name: &str, sid: &str) {
    if let Some(Node {
        kind: NodeKind::Scalar(Scalar::Str(value)),
        ..
    }) = field_mut(object, name)
        && value.contains("${DW_SERVICE_ID}")
    {
        *value = bind(value, sid, true);
    }
}

fn expand_execution_context(object: &mut Node, sid: &str) {
    expand_field(object, "cwd", sid);
    if let Some(Node {
        kind: NodeKind::Seq(files), ..
    }) = field_mut(object, "env_files")
    {
        for file in files {
            expand_string(file, sid);
        }
    }
    if let Some(Node {
        kind: NodeKind::Map(entries), ..
    }) = field_mut(object, "env")
    {
        for (_, _, value) in entries {
            expand_string(value, sid);
        }
    }
}

fn expand_string(node: &mut Node, sid: &str) {
    if let NodeKind::Scalar(Scalar::Str(text)) = &mut node.kind {
        *text = bind_service_id(text, sid);
    }
}

fn field_mut<'a>(node: &'a mut Node, key: &str) -> Option<&'a mut Node> {
    let NodeKind::Map(entries) = &mut node.kind else { return None };
    entries.iter_mut().find(|(name, _, _)| name == key).map(|(_, _, value)| value)
}

pub(super) fn expand_command(command: &mut Node, sid: &str) {
    expand_execution_context(command, sid);
    let literal: Vec<usize> = match command.get("literal_args").map(|n| &n.kind) {
        Some(NodeKind::Seq(indices)) => indices
            .iter()
            .filter_map(|n| match n.kind {
                NodeKind::Scalar(Scalar::Int(i)) => usize::try_from(i).ok(),
                _ => None,
            })
            .collect(),
        _ => vec![],
    };
    if let Some(Node { kind: NodeKind::Seq(args), .. }) = field_mut(command, "command") {
        for (index, arg) in args.iter_mut().enumerate() {
            if !literal.contains(&index) {
                expand_string(arg, sid);
            }
        }
    }
    for key in ["before", "after_success", "after_failure", "cleanup"] {
        if let Some(Node {
            kind: NodeKind::Seq(steps), ..
        }) = field_mut(command, key)
        {
            for step in steps {
                expand_command(step, sid);
            }
        }
    }
}

pub(super) fn bind_service_id(text: &str, sid: &str) -> String {
    bind(text, sid, false)
}

fn bind(text: &str, sid: &str, unescape: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        // Interpolated fields preserve $$ for the environment interpolator. Literal
        // fields only unescape $${DW_SERVICE_ID}; other dollar text stays untouched.
        // Literal command arguments never reach this pass.
        if let Some(tail) = rest.strip_prefix("$$") {
            out.push_str(if unescape && tail.starts_with("{DW_SERVICE_ID}") { "$" } else { "$$" });
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("${DW_SERVICE_ID}") {
            out.push_str(sid);
            rest = tail;
        } else if rest.starts_with("${")
            && let Some(end) = rest.find('}')
        {
            out.push_str(&rest[..=end]);
            rest = &rest[end + 1..];
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}
