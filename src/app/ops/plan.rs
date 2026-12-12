use super::{runtime_args, verbs::resolve};
use crate::app::{Core, Live, Manager};
use crate::config::{Coupling, Management, ProjectConfig, TargetsFrom};
use crate::store::model::*;
use crate::util::now_ms;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Impact plan preview (read-only).
pub const PLAN_TTL_MS: i64 = 5 * 60_000;

/// Stored preview: the confirmed impact a later submission must still match.
#[derive(Clone, Debug)]
pub struct StoredPlan {
    pub action: String,
    pub targets: Vec<String>,
    pub impact_digest: String,
    pub expires_ms: i64,
    pub principal: Option<u32>,
}

/// Impact of an action on a fixed target set: exact targets (with registration uid),
/// config revision, which targets are currently alive (would be interrupted) and which
/// out-of-scope dependents are alive. Any change makes an earlier confirmation stale.
pub(super) fn impact(c: &Core, act: &Action, sel: &[String], launch: &LaunchArgs) -> (String, bool) {
    let alive = |s: &String| c.rt.get(s).map(|r| r.obs.liveness == Live::Alive).unwrap_or(false);
    let t: Vec<(String, Option<String>, bool)> = sel
        .iter()
        .map(|s| (s.clone(), c.state.services.get(s).filter(|r| r.included).map(|r| r.uid.clone()), alive(s)))
        .collect();
    let mut downstream: Vec<String> = c
        .cfg
        .services
        .iter()
        .filter(|(sid, sc)| !sel.contains(sid) && sc.depends_on.keys().any(|d| sel.contains(d)) && alive(sid))
        .map(|(k, _)| k.clone())
        .collect();
    downstream.sort();
    let disruptive = matches!(
        act,
        Action::Stop | Action::StopUntilRecovery | Action::Restart | Action::Task(_) | Action::Sequence(_) | Action::Tool(_)
    );
    let interrupted = t.iter().filter(|x| x.2).count();
    let requires = disruptive && (interrupted > 1 || (interrupted >= 1 && !downstream.is_empty()));
    let mut identity = serde_json::json!({"a": act.name(), "t": t, "c": c.candidate.config_revision, "d": if disruptive { downstream } else { vec![] }});
    if !launch.is_empty() {
        identity["runtime_args"] = serde_json::json!(launch);
    }
    let d = crate::util::sha256_hex(identity.to_string().as_bytes());
    (d, requires)
}

pub fn plan(m: &Manager, action: &str, targets: &[String]) -> Result<serde_json::Value, String> {
    plan_for(m, action, targets, None)
}

pub fn plan_for(m: &Manager, action: &str, targets: &[String], principal: Option<u32>) -> Result<serde_json::Value, String> {
    plan_for_args(m, action, targets, principal, None)
}

pub(crate) fn plan_for_args(
    m: &Manager,
    action: &str,
    targets: &[String],
    principal: Option<u32>,
    args: Option<&[String]>,
) -> Result<serde_json::Value, String> {
    let c = m.lock();
    let act = resolve(&c.cfg, action).ok_or_else(|| {
        format!(
            "unknown verb '{action}'; available: {}",
            super::verbs::catalog(&c.cfg)
                .iter()
                .filter_map(|v| v["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let sel = match &act {
        Action::Task(t) => {
            let task = c.cfg.actions.get(t).ok_or("unknown task")?;
            match task.targets_from {
                TargetsFrom::Config => task.targets.clone(),
                TargetsFrom::Runtime => {
                    if targets.is_empty() {
                        return Err(format!("task '{t}' takes its targets at call time; pass at least one"));
                    }
                    c.cfg.resolve_selection(targets)?
                }
            }
        }
        Action::Sequence(n) => {
            c.cfg.sequences.get(n).ok_or("unknown sequence")?;
            if targets.is_empty() {
                return Err(format!("sequence '{n}' takes its targets at call time; pass at least one"));
            }
            c.cfg.resolve_selection(targets)?
        }
        Action::Tool(t) => c.cfg.tools.get(t).ok_or("unknown tool")?.targets.clone(),
        _ => c.cfg.resolve_selection(targets)?,
    };
    let launch = runtime_args::snapshot(&c, &act, &sel, args)?;
    let groups = strong_groups(&c.cfg, &sel);
    let mut out_of_scope = vec![];
    let mut downstream = vec![];
    for t in &sel {
        if let Some(s) = c.cfg.services.get(t) {
            for d in s.depends_on.keys() {
                if !sel.contains(d) {
                    out_of_scope.push(serde_json::json!({"service": t, "depends_on": d, "role": "precondition"}));
                }
            }
        }
        for (sid, s) in &c.cfg.services {
            if s.depends_on.contains_key(t) && !sel.contains(sid) {
                downstream.push(serde_json::json!({"service": sid, "depends_on": t, "role": "affected_downstream"}));
            }
        }
    }
    let targets: Vec<_> = sel
        .iter()
        .map(|t| {
            let rec = c.state.services.get(t).filter(|r| r.included);
            let s = &c.cfg.services[t];
            let mut issues = vec![];
            if rec.is_none() && act != Action::Include {
                issues.push("not included in management".to_string());
            }
            if s.management == Management::Observe && act.is_mutation() {
                issues.push("observe-only service".into());
            }
            if act == Action::Reload && !s.can_reload() {
                issues.push("reload not declared".into());
            }
            serde_json::json!({"service_id": t, "service_uid": rec.map(|r| r.uid.clone()), "mode": s.mode, "issues": issues, "runtime_arg_count": launch.for_service(t).len()})
        })
        .collect();
    let (digest, requires) = impact(&c, &act, &sel, &launch);
    let revision = c.candidate.config_revision.clone();
    let plan_id = crate::util::new_id("plan");
    let expires = now_ms() + PLAN_TTL_MS;
    drop(c);
    {
        let mut plans = m.plans.lock().unwrap();
        plans.retain(|_, p| p.expires_ms > now_ms());
        if plans.len() > 256
            && let Some(k) = plans.iter().min_by_key(|(_, p)| p.expires_ms).map(|(k, _)| k.clone())
        {
            plans.remove(&k);
        }
        plans.insert(
            plan_id.clone(),
            StoredPlan {
                action: act.name(),
                targets: sel.clone(),
                impact_digest: digest.clone(),
                expires_ms: expires,
                principal,
            },
        );
    }
    Ok(serde_json::json!({
        "plan_id": plan_id,
        "impact_digest": digest,
        "expires_ms": expires,
        "action": act.name(),
        "requested_action": action,
        "runtime_args_mode": match args { None => "inherit", Some([]) => "reset", Some(_) => "replace" },
        "targets": targets,
        "strong_groups": groups,
        "out_of_scope_dependencies": out_of_scope,
        "affected_downstream": downstream,
        "config_revision": revision,
        "requires_confirmation": requires,
    }))
}

/// Check the same frozen impact for service operations and interactive tools.
pub fn validate_plan(m: &Manager, action: &str, targets: &[String], plan_id: Option<&str>) -> Result<(), (String, String)> {
    let c = m.lock();
    let act = resolve(&c.cfg, action).ok_or_else(|| ("invalid_request".into(), "unknown action".into()))?;
    let launch = runtime_args::snapshot(&c, &act, targets, None).map_err(|e| ("invalid_request".into(), e))?;
    let (digest, requires) = impact(&c, &act, targets, &launch);
    drop(c);
    if let Some(id) = plan_id {
        let plans = m.plans.lock().unwrap();
        let plan = plans.get(id).ok_or_else(|| ("stale_plan".into(), "unknown plan; preview again".into()))?;
        if plan.expires_ms <= now_ms() || plan.action != act.name() || plan.targets != targets || plan.impact_digest != digest {
            return Err(("stale_plan".into(), "operation targets or impact changed; preview again".into()));
        }
    } else if requires {
        return Err((
            "confirmation_required".into(),
            "this operation affects running services; preview and confirm its impact".into(),
        ));
    }
    Ok(())
}

/// Undirected connected components over strong edges inside `sel` (singletons omitted).
pub fn strong_groups(cfg: &ProjectConfig, sel: &[String]) -> Vec<Vec<String>> {
    components(cfg, sel, true).into_iter().filter(|g| g.len() > 1).collect()
}

/// Weakly connected components within `sel` (strong_only: only strong edges).
pub fn components(cfg: &ProjectConfig, sel: &[String], strong_only: bool) -> Vec<Vec<String>> {
    let set: BTreeSet<&String> = sel.iter().collect();
    let mut parent: HashMap<String, String> = sel.iter().map(|s| (s.clone(), s.clone())).collect();
    fn find(p: &mut HashMap<String, String>, x: &str) -> String {
        let px = p[x].clone();
        if px == x {
            return px;
        }
        let r = find(p, &px);
        p.insert(x.to_string(), r.clone());
        r
    }
    let union = |parent: &mut HashMap<String, String>, x: &str, y: &str| {
        let (a, b) = (find(parent, x), find(parent, y));
        if a != b {
            parent.insert(a, b);
        }
    };
    for s in sel {
        if let Some(sc) = cfg.services.get(s) {
            for (d, c) in &sc.depends_on {
                if set.contains(d) && (!strong_only || *c == Coupling::Strong) {
                    union(&mut parent, s, d);
                }
            }
        }
    }
    // A78: services ordered by a group phase belong to the same restart component, otherwise a
    // restart would stop and start the two phases in parallel.
    if !strong_only {
        for gr in cfg.groups.values() {
            for a in &gr.after {
                let Some(ag) = cfg.groups.get(a) else { continue };
                for m in &ag.members {
                    for v in &gr.members {
                        if set.contains(m) && set.contains(v) && m != v {
                            union(&mut parent, m, v);
                        }
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in sel {
        let r = find(&mut parent, s);
        groups.entry(r).or_default().push(s.clone());
    }
    groups.into_values().collect()
}
