//! Resolve service context in declared command arguments and supported path fields.

use crate::config::yaml::{Node, NodeKind, Scalar};

pub(super) fn expand_service_context(service: &mut Node, sid: &str) {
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
    if let Some(command) = field_mut(service, "checks")
        .and_then(|n| field_mut(n, "hang"))
        .and_then(|n| field_mut(n, "exec"))
    {
        expand_command(command, sid);
    }
    if let Some(path) = field_mut(service, "daemon")
        .and_then(|node| field_mut(node, "pid_file"))
        .and_then(|node| field_mut(node, "path"))
    {
        expand_string(path, sid);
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

fn expand_command(command: &mut Node, sid: &str) {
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
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        // Preserve $$ for the existing environment interpolator; escaped context references
        // must never bind to the service. Literal command arguments never reach this pass.
        if let Some(tail) = rest.strip_prefix("$$") {
            out.push_str("$$");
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
