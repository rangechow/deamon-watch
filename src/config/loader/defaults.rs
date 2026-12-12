//! Validate partial default templates and apply them before service resolution.

use super::checks::decode_checks;
use super::configs::decode_configs;
use super::daemon::{decode_confirmation, decode_daemon};
use super::diagnostics::{ConfigError, Ctx};
use super::fields::Obj;
use super::logs::decode_logs;
use super::merge::merge;
use super::paths::Res;
use super::project::decode_recovery;
use super::state_hooks::decode_hooks;
use crate::config::Management;
use crate::config::yaml::{Node, NodeKind, Scalar};
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn validate_defaults(cx: &mut Ctx, node: Option<&Node>, root: &Path, env: &BTreeMap<String, String>, res: &Res) {
    let Some(node) = node else { return };
    let Some(o) = Obj::new(
        cx,
        node,
        "defaults",
        &[
            "allow_runtime_args",
            "mode",
            "daemon",
            "checks",
            "logs",
            "configs",
            "hooks",
            "recovery",
            "stop_timeout",
            "confirmation",
        ],
    ) else {
        return;
    };
    o.bool_or(cx, "allow_runtime_args", false);
    if let Some(mode) = o.str_opt(cx, "mode")
        && !matches!(mode.as_str(), "foreground" | "daemon")
    {
        cx.err(
            "invalid_value",
            o.get("mode").map(|n| &n.loc),
            "defaults.mode",
            format!("unknown mode '{mode}' (foreground|daemon)"),
        );
    }
    if let Some(r) = o.get("recovery") {
        let _ = decode_recovery(cx, Some(r), "defaults.recovery");
    }
    o.dur_opt(cx, "stop_timeout", true);
    decode_confirmation(cx, o.get("confirmation"), "defaults.confirmation");

    // Templates may supply just a timeout/response; required fields are checked on each
    // effective service. Resolve their environment only after service env/cwd is known.
    let mut partial = Ctx { errors: vec![], partial: true };
    if let Some(d) = o.get("daemon") {
        decode_daemon(&mut partial, d, "defaults.daemon", root, env, Management::Managed, res);
    }
    decode_checks(&mut partial, o.get("checks"), "defaults.checks", root, env, res);
    decode_configs(&mut partial, &o, root, env, res, "service");
    decode_hooks(&mut partial, o.get("hooks"), "defaults.hooks", root, env, res);
    cx.errors.extend(partial.errors.into_iter().filter(|e| e.code != "missing_env"));
    // Log lists replace as a whole, so each entry must be complete even in a template.
    // Environment-dependent values are resolved later in the inheriting service context.
    let mut logs = Ctx {
        errors: vec![],
        partial: false,
    };
    // A valid representative ID validates literal patterns. Other variables may be
    // overridden by service env, so defer their resolution to the effective service.
    decode_logs(&mut logs, &o, root, &BTreeMap::new(), res, "service");
    cx.errors.extend(logs.errors.into_iter().filter(|e| e.code != "missing_env"));
}

pub(super) fn apply_defaults(defaults: Option<&Node>, svc: &Node, path: &str, errs: &mut Vec<ConfigError>) -> Node {
    let Some(d) = defaults else { return svc.clone() };
    let mode = svc.get("mode").or_else(|| d.get("mode"));
    let daemon_mode = mode.is_some_and(|n| matches!(&n.kind, NodeKind::Scalar(Scalar::Str(s)) if s == "daemon"));
    let mut template = vec![];
    for key in ["allow_runtime_args", "mode", "recovery", "checks", "logs", "configs", "hooks", "daemon"] {
        if (key != "daemon" || daemon_mode)
            && let Some(n) = d.get(key)
        {
            template.push((key.into(), n.loc.clone(), n.clone()));
        }
    }
    let base = Node {
        kind: NodeKind::Map(template),
        loc: d.loc.clone(),
    };
    let mut out = merge(base, svc.clone(), path, errs);
    // Legacy aliases remain lower priority than defaults.daemon and explicit service fields.
    if let NodeKind::Map(m) = &mut out.kind {
        for (key, _, value) in m {
            let field = match key.as_str() {
                "foreground" => "stop_timeout",
                "daemon" => "confirmation",
                _ => continue,
            };
            if let Some(n) = d.get(field) {
                let base = Node {
                    kind: NodeKind::Map(vec![(field.into(), n.loc.clone(), n.clone())]),
                    loc: n.loc.clone(),
                };
                *value = merge(base, value.clone(), &format!("{path}.{key}"), errs);
            }
        }
    }
    out
}
