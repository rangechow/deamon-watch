//! Service-state notification declarations share ordinary command decoding but never steps.

use super::command::{CmdKind, Steps, decode_command};
use super::diagnostics::Ctx;
use super::fields::Obj;
use super::paths::Res;
use crate::config::model::{ResponseKind, ServiceHooks, StateHook};
use crate::config::yaml::{Node, NodeKind};
use crate::util::Millis;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_hooks(cx: &mut Ctx, node: Option<&Node>, path: &str, cwd: &Path, env: &BTreeMap<String, String>, res: &Res) -> ServiceHooks {
    let mut hooks = ServiceHooks::default();
    let Some(node) = node else { return hooks };
    let Some(o) = Obj::new(cx, node, path, &["on_down", "on_up", "on_hang", "on_recovery_exhausted"]) else {
        return hooks;
    };
    for (name, slot, default_timeout, repeatable) in [
        ("on_down", &mut hooks.on_down, 30_000, true),
        ("on_up", &mut hooks.on_up, 10_000, false),
        ("on_hang", &mut hooks.on_hang, 30_000, false),
        ("on_recovery_exhausted", &mut hooks.on_recovery_exhausted, 30_000, true),
    ] {
        let Some(node) = o.get(name) else { continue };
        let field = o.p(name);
        // Feed execution fields to the common strict decoder, and keep the scheduling
        // field separate. Both nodes retain their original source locations.
        let mut command_node = node.clone();
        let mut repeat_node = Node {
            kind: NodeKind::Map(Vec::new()),
            loc: node.loc.clone(),
        };
        if let NodeKind::Map(fields) = &mut command_node.kind {
            if let Some(index) = fields.iter().position(|(key, _, _)| key == "repeat_interval") {
                let repeat = fields.remove(index);
                repeat_node.kind = NodeKind::Map(vec![repeat]);
            }
        }
        let repeat = Obj::new(cx, &repeat_node, &field, &["repeat_interval"]).expect("constructed mapping");
        let repeat_interval = repeat.dur_opt(cx, "repeat_interval", true);
        if !repeatable && let Some(interval) = repeat.get("repeat_interval") {
            cx.err(
                "unsupported_capability",
                Some(&interval.loc),
                &repeat.p("repeat_interval"),
                "repeat_interval is supported only for on_down and on_recovery_exhausted",
            );
        }
        let Some(mut command) = decode_command(cx, &command_node, &field, CmdKind::Plain, Steps::Forbidden, cwd, env, res) else {
            continue;
        };
        if command.response != ResponseKind::ExitCode {
            cx.err(
                "unsupported_capability",
                node.get("response").map(|node| &node.loc),
                &format!("{field}.response"),
                "state notification hooks require response: exit_code",
            );
        }
        command.timeout.get_or_insert(Millis(default_timeout));
        *slot = Some(StateHook { command, repeat_interval });
    }
    hooks
}
