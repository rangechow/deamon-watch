use super::diagnostics::Ctx;
use crate::config::model::*;
use std::collections::HashMap;

pub(super) fn validate_references(cx: &mut Ctx, cfg: &ProjectConfig) {
    for (sid, s) in &cfg.services {
        for dep in s.depends_on.keys() {
            if dep == sid {
                cx.err("dependency_cycle", None, &format!("services.{sid}.depends_on"), "service depends on itself");
            } else if !cfg.services.contains_key(dep) {
                cx.err(
                    "unknown_reference",
                    None,
                    &format!("services.{sid}.depends_on.{dep}"),
                    format!("unknown service '{dep}'"),
                );
            }
        }
    }
    // cycle detection (DFS) reporting the path
    let mut state: HashMap<&str, u8> = HashMap::new();
    fn dfs<'a>(n: &'a str, cfg: &'a ProjectConfig, st: &mut HashMap<&'a str, u8>, stack: &mut Vec<&'a str>, cx: &mut Ctx) {
        st.insert(n, 1);
        stack.push(n);
        if let Some(s) = cfg.services.get(n) {
            for d in s.depends_on.keys() {
                if !cfg.services.contains_key(d) || d == n {
                    continue;
                }
                match st.get(d.as_str()).copied() {
                    Some(1) => {
                        let start = stack.iter().position(|x| *x == d).unwrap_or(0);
                        let mut cyc: Vec<&str> = stack[start..].to_vec();
                        cyc.push(d);
                        cx.err(
                            "dependency_cycle",
                            None,
                            &format!("services.{n}.depends_on"),
                            format!("dependency cycle: {}", cyc.join(" -> ")),
                        );
                    }
                    Some(_) => {}
                    None => dfs(d, cfg, st, stack, cx),
                }
            }
        }
        stack.pop();
        st.insert(n, 2);
    }
    for sid in cfg.services.keys() {
        if !state.contains_key(sid.as_str()) {
            let mut stack = vec![];
            dfs(sid, cfg, &mut state, &mut stack, cx);
        }
    }
    for (g, members) in &cfg.groups {
        if cfg.services.contains_key(g) {
            cx.err("invalid_value", None, &format!("groups.{g}"), "group name collides with a service id");
        }
        for m in members {
            if !cfg.services.contains_key(m) {
                cx.err("unknown_reference", None, &format!("groups.{g}"), format!("unknown service '{m}'"));
            }
        }
    }
    for (tid, t) in &cfg.tools {
        for m in &t.targets {
            if !cfg.services.contains_key(m) {
                cx.err("unknown_reference", None, &format!("tools.{tid}.targets"), format!("unknown service '{m}'"));
            }
        }
    }
    for (aid, a) in &cfg.actions {
        for m in &a.targets {
            if !cfg.services.contains_key(m) {
                cx.err("unknown_reference", None, &format!("actions.{aid}.targets"), format!("unknown service '{m}'"));
            }
        }
    }
    let mut keys: HashMap<&str, &str> = HashMap::new();
    for (sid, s) in &cfg.services {
        if let Some(k) = &s.resource_key
            && let Some(other) = keys.insert(k, sid)
        {
            cx.err(
                "resource_conflict",
                None,
                &format!("services.{sid}.resource_key"),
                format!("resource_key '{k}' also claimed by '{other}'"),
            );
        }
        if s.recovery.on_hang == OnHang::Restart && s.hang_check.is_none() {
            cx.err(
                "invalid_value",
                None,
                &format!("services.{sid}.recovery.on_hang"),
                "on_hang: restart requires checks.hang",
            );
        }
    }
}
