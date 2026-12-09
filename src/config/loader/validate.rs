use super::diagnostics::Ctx;
use crate::config::model::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    // `depends_on` and group phases constrain the same start order, so a contradiction between
    // them is one cycle rather than two independent complaints (A78: "phase order must not
    // bypass dependencies").
    let pre = start_order_predecessors(cfg);
    let mut state: HashMap<String, u8> = HashMap::new();
    for sid in cfg.services.keys() {
        if !state.contains_key(sid) {
            let mut stack = vec![];
            walk_cycles(sid, &pre, &mut state, &mut stack, cx);
        }
    }
    for (g, gr) in &cfg.groups {
        if cfg.services.contains_key(g) {
            cx.err("invalid_value", None, &format!("groups.{g}"), "group name collides with a service id");
        }
        for m in &gr.members {
            if !cfg.services.contains_key(m) {
                cx.err("unknown_reference", None, &format!("groups.{g}"), format!("unknown service '{m}'"));
            }
        }
        for a in &gr.after {
            if !cfg.groups.contains_key(a) {
                cx.err("unknown_reference", None, &format!("groups.{g}.after"), format!("unknown group '{a}'"));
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

/// Predecessors in *start* order with the config path that declares each constraint.
///
/// A predecessor must finish its attempt before the successor may start. Group phases add the
/// cartesian ordering between two groups; `depends_on` adds the per-service edges. Both feed the
/// same cycle analysis so a phase that contradicts a dependency is refused instead of silently
/// resolved one way.
fn start_order_predecessors(cfg: &ProjectConfig) -> BTreeMap<String, Vec<(String, String)>> {
    let mut pre: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (sid, s) in &cfg.services {
        for d in s.depends_on.keys() {
            if cfg.services.contains_key(d) {
                pre.entry(sid.clone()).or_default().push((d.clone(), format!("services.{sid}.depends_on")));
            }
        }
    }
    for (g, gr) in &cfg.groups {
        for a in &gr.after {
            let Some(ag) = cfg.groups.get(a) else { continue };
            for m in &ag.members {
                if !cfg.services.contains_key(m) {
                    continue;
                }
                for v in &gr.members {
                    if !cfg.services.contains_key(v) {
                        continue;
                    }
                    pre.entry(v.clone()).or_default().push((m.clone(), format!("groups.{g}.after")));
                }
            }
        }
    }
    for edges in pre.values_mut() {
        let mut seen = BTreeSet::new();
        edges.retain(|e| seen.insert(e.clone()));
    }
    pre
}

/// Depth-first cycle report over the combined start order. `1` marks nodes on the current path.
fn walk_cycles(n: &str, pre: &BTreeMap<String, Vec<(String, String)>>, st: &mut HashMap<String, u8>, stack: &mut Vec<String>, cx: &mut Ctx) {
    st.insert(n.to_string(), 1);
    stack.push(n.to_string());
    if let Some(edges) = pre.get(n) {
        for (d, path) in edges {
            match st.get(d).copied() {
                Some(1) => {
                    let start = stack.iter().position(|x| x == d).unwrap_or(0);
                    let mut cyc: Vec<String> = stack[start..].to_vec();
                    cyc.push(d.clone());
                    let detail = if cyc.len() == 2 && cyc[0] == cyc[1] {
                        format!("service depends on itself: {}", cyc[0])
                    } else {
                        format!("dependency cycle: {}", cyc.join(" -> "))
                    };
                    cx.err("dependency_cycle", None, path, detail);
                }
                Some(_) => {}
                None => walk_cycles(d, pre, st, stack, cx),
            }
        }
    }
    stack.pop();
    st.insert(n.to_string(), 2);
}
