use super::diagnostics::Ctx;
use super::environment::{env_files, env_layer, interpolate};
use super::fields::{Obj, as_str, valid_id};
use super::merge::apply_defaults;
use super::paths::Res;
use super::service::decode_service;
use super::tools_and_actions::{decode_action, decode_tool};
use super::validate::validate_references;
use crate::config::model::*;
use crate::config::yaml::{Node, NodeKind, Scalar};
use crate::util::Millis;
use std::collections::BTreeMap;
use std::path::Path;

/// Drop repeated entries, keeping the first occurrence (declaration order is meaningful).
fn dedup(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    items.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

pub(super) fn decode_project(
    cx: &mut Ctx,
    root: &Node,
    first_dir: &Path,
    base_env: &BTreeMap<String, String>,
    sources: &mut Vec<SourceEntry>,
    partial_layer: bool,
) -> Option<ProjectConfig> {
    let o = Obj::new(
        cx,
        root,
        "",
        &[
            "schema_version",
            "project_id",
            "root_dir",
            "env_files",
            "env",
            "defaults",
            "services",
            "groups",
            "tools",
            "actions",
            "sequences",
            "frontend_sessions",
            "access",
            "limits",
        ],
    )?;
    let schema = o.int_opt(cx, "schema_version");
    match schema {
        Some(v) if v as u32 == SCHEMA_VERSION && v > 0 => {}
        Some(1) => cx.err(
            "unsupported_schema",
            o.get("schema_version").map(|n| &n.loc),
            "schema_version",
            "schema_version 1 is no longer supported; set schema_version: 2 and rename command fields from 'argv' to 'command'",
        ),
        Some(v) => cx.err(
            "unsupported_schema",
            o.get("schema_version").map(|n| &n.loc),
            "schema_version",
            format!("unsupported schema_version {v}"),
        ),
        None if !cx.partial => cx.err("missing_field", Some(&root.loc), "schema_version", "required field 'schema_version' is missing"),
        None => {}
    }
    let project_id = o.str_req(cx, "project_id").unwrap_or_default();
    if !project_id.is_empty() && !valid_id(&project_id) {
        cx.err(
            "invalid_value",
            o.get("project_id").map(|n| &n.loc),
            "project_id",
            "project_id must match [A-Za-z0-9][A-Za-z0-9._-]{0,63}",
        );
    }
    let res0 = Res { root: first_dir.to_path_buf() };
    let root_dir = match o.str_opt(cx, "root_dir") {
        Some(r) => match interpolate(&r, base_env) {
            Ok(r) => res0.path(first_dir, &r),
            Err(e) => {
                cx.err("missing_env", o.get("root_dir").map(|n| &n.loc), "root_dir", e);
                first_dir.to_path_buf()
            }
        },
        None => first_dir.to_path_buf(),
    };
    let res = Res { root: root_dir.clone() };
    let _ = &res.root;
    // project env layers
    let penv = env_files(cx, &o, &root_dir, base_env, &res, sources);
    let penv = env_layer(cx, &o, "env", &penv);

    if let Some(d) = o.get("defaults")
        && let Some(dobj) = Obj::new(cx, d, "defaults", &["recovery", "stop_timeout", "confirmation"])
    {
        if let Some(r) = dobj.get("recovery") {
            let _ = decode_recovery(cx, Some(r), "defaults.recovery");
        }
        dobj.dur_opt(cx, "stop_timeout", true);
    }

    let mut services = BTreeMap::new();
    let mut service_order = Vec::new();
    for (sid, kl, snode) in o.map_entries(cx, "services") {
        if !valid_id(&sid) {
            cx.err(
                "invalid_value",
                Some(kl),
                &format!("services.{sid}"),
                "service id must match [A-Za-z0-9][A-Za-z0-9._-]{0,63}",
            );
            continue;
        }
        let snode = if partial_layer {
            snode.clone()
        } else {
            apply_defaults(o.get("defaults"), snode)
        };
        if let Some(s) = decode_service(cx, &sid, &snode, &root_dir, &penv, &res, sources) {
            service_order.push(sid.clone());
            services.insert(sid, s);
        }
    }
    let mut groups = BTreeMap::new();
    for (g, kl, gn) in o.map_entries(cx, "groups") {
        let path = format!("groups.{g}");
        if !valid_id(&g) {
            cx.err("invalid_value", Some(kl), &path, "invalid group name");
        }
        // A bare list declares members only; the mapping form adds the phase order.
        let (members, after) = match &gn.kind {
            NodeKind::Seq(v) => (
                v.iter()
                    .enumerate()
                    .filter_map(|(i, x)| as_str(cx, x, &format!("{path}[{i}]")))
                    .collect::<Vec<_>>(),
                vec![],
            ),
            NodeKind::Map(_) => match Obj::new(cx, gn, &path, &["members", "after"]) {
                Some(go) => (go.str_list(cx, "members").unwrap_or_default(), go.str_list(cx, "after").unwrap_or_default()),
                None => (vec![], vec![]),
            },
            _ => {
                cx.err(
                    "invalid_type",
                    Some(&gn.loc),
                    &path,
                    "expected a list of service ids or a mapping with members/after",
                );
                (vec![], vec![])
            }
        };
        groups.insert(
            g,
            GroupConfig {
                members: dedup(members),
                after: dedup(after),
            },
        );
    }
    let mut tools = BTreeMap::new();
    for (tid, _, tn) in o.map_entries(cx, "tools") {
        if let Some(t) = decode_tool(cx, &tid, tn, &root_dir, &penv, &res) {
            tools.insert(tid, t);
        }
    }
    let mut actions = BTreeMap::new();
    for (aid, _, an) in o.map_entries(cx, "actions") {
        if let Some(a) = decode_action(cx, &aid, an, &root_dir, &penv, &res) {
            actions.insert(aid, a);
        }
    }
    // Decoded after actions: a stage's `task:` reference is validated against them, and a
    // sequence may not shadow an action name or a built-in lifecycle verb (the CLI routes
    // built-ins first, so such a declaration would be unreachable).
    let mut sequences = BTreeMap::new();
    for (sid, _, sn) in o.map_entries(cx, "sequences") {
        if super::sequences::RESERVED_VERBS.contains(&sid.as_str()) {
            cx.err(
                "invalid_value",
                Some(&sn.loc),
                &format!("sequences.{sid}"),
                format!("'{sid}' is a built-in service verb; a sequence may not shadow it"),
            );
            continue;
        }
        if actions.contains_key(&sid) {
            cx.err(
                "invalid_value",
                Some(&sn.loc),
                &format!("sequences.{sid}"),
                format!("'{sid}' is already declared as an action; 'dw service {sid}' would be ambiguous"),
            );
            continue;
        }
        if let Some(s) = super::sequences::decode_sequence(cx, &sid, sn, &actions) {
            sequences.insert(sid, s);
        }
    }
    let frontend_sessions = match o.get("frontend_sessions") {
        Some(n) => match Obj::new(cx, n, "frontend_sessions", &["idle_timeout", "max_lifetime"]) {
            Some(fo) => SessionLimits {
                idle_timeout: fo.dur_or(cx, "idle_timeout", 30 * 60_000, true),
                max_lifetime: fo.dur_or(cx, "max_lifetime", 8 * 3_600_000, true),
            },
            None => default_sessions(),
        },
        None => default_sessions(),
    };
    let access = match o.get("access") {
        Some(n) => match Obj::new(cx, n, "access", &["read_uids", "control_uids", "read_gids", "control_gids"]) {
            Some(ao) => {
                let mut ids = |k: &str| -> Vec<u32> {
                    ao.get(k)
                        .map(|n| match &n.kind {
                            NodeKind::Seq(v) => v
                                .iter()
                                .filter_map(|x| match &x.kind {
                                    NodeKind::Scalar(Scalar::Int(i)) if *i >= 0 => Some(*i as u32),
                                    _ => {
                                        cx.err("invalid_type", Some(&x.loc), &format!("access.{k}"), "expected uid");
                                        None
                                    }
                                })
                                .collect(),
                            _ => vec![],
                        })
                        .unwrap_or_default()
                };
                AccessConfig {
                    read_uids: ids("read_uids"),
                    control_uids: ids("control_uids"),
                    read_gids: ids("read_gids"),
                    control_gids: ids("control_gids"),
                }
            }
            None => AccessConfig::default(),
        },
        None => AccessConfig::default(),
    };
    let mut limits = Limits::default();
    if let Some(n) = o.get("limits") {
        let keys = [
            "log_history_bytes",
            "log_history_records",
            "max_line_bytes",
            "max_operations_in_flight",
            "stop_reserve",
            "max_tools",
            "max_sessions",
            "check_concurrency",
            "max_state_bytes",
            "operation_state_bytes",
            "request_retention",
            "operation_history",
            "manager_log_bytes",
            "manager_log_keep",
            "max_parallel_starts",
        ];
        if let Some(lo) = Obj::new(cx, n, "limits", &keys) {
            for k in keys {
                if let Some(v) = lo.int_opt(cx, k) {
                    if v < 0 || (v == 0 && k != "manager_log_keep") {
                        cx.err("invalid_value", lo.get(k).map(|n| &n.loc), &format!("limits.{k}"), "must be positive");
                        continue;
                    }
                    let v = v as u64;
                    match k {
                        "log_history_bytes" => limits.log_history_bytes = v,
                        "log_history_records" => limits.log_history_records = v,
                        "max_line_bytes" => limits.max_line_bytes = v,
                        "max_operations_in_flight" => limits.max_operations_in_flight = v,
                        "stop_reserve" => limits.stop_reserve = v,
                        "max_tools" => limits.max_tools = v,
                        "max_sessions" => limits.max_sessions = v,
                        "check_concurrency" => limits.check_concurrency = v,
                        "max_state_bytes" => limits.max_state_bytes = v,
                        "operation_state_bytes" => limits.operation_state_bytes = v,
                        "request_retention" => limits.request_retention = v,
                        "manager_log_bytes" => limits.manager_log_bytes = v,
                        "manager_log_keep" => limits.manager_log_keep = v,
                        "max_parallel_starts" => limits.max_parallel_starts = Some(v),
                        _ => limits.operation_history = v,
                    }
                }
            }
        }
    }
    let cfg = ProjectConfig {
        schema_version: SCHEMA_VERSION,
        project_id,
        root_dir,
        services,
        service_order,
        groups,
        tools,
        actions,
        sequences,
        frontend_sessions,
        access,
        limits,
    };
    if !cx.partial {
        validate_references(cx, &cfg);
    }
    Some(cfg)
}

fn default_sessions() -> SessionLimits {
    SessionLimits {
        idle_timeout: Millis(30 * 60_000),
        max_lifetime: Millis(8 * 3_600_000),
    }
}

pub(super) fn decode_recovery(cx: &mut Ctx, n: Option<&Node>, path: &str) -> RecoveryConfig {
    let mut r = RecoveryConfig {
        enabled: true,
        max_attempts: 3,
        interval: Millis(5000),
        stable_reset: None,
        backoff: None,
        on_hang: OnHang::Observe,
        confirm_timeout: Millis(30_000),
    };
    let Some(n) = n else { return r };
    let Some(o) = Obj::new(
        cx,
        n,
        path,
        &["enabled", "max_attempts", "interval", "stable_reset", "backoff", "on_hang", "confirm_timeout"],
    ) else {
        return r;
    };
    r.enabled = o.bool_or(cx, "enabled", true);
    r.max_attempts = o.pos_int_or(cx, "max_attempts", 3);
    r.interval = o.dur_or(cx, "interval", 5000, true);
    r.stable_reset = o.dur_opt(cx, "stable_reset", true);
    r.backoff = decode_backoff(cx, &o, "backoff");
    r.confirm_timeout = o.dur_or(cx, "confirm_timeout", 30_000, true);
    if let Some(s) = o.str_opt(cx, "on_hang") {
        r.on_hang = match s.as_str() {
            "observe" => OnHang::Observe,
            "restart" => OnHang::Restart,
            other => {
                cx.err(
                    "invalid_value",
                    o.get("on_hang").map(|n| &n.loc),
                    &o.p("on_hang"),
                    format!("unknown on_hang '{other}'"),
                );
                OnHang::Observe
            }
        };
    }
    r
}

/// Optional `backoff: {fast_attempts, fast_interval, slow_interval}` (TECHNICAL-DESIGN §5.2).
/// Every field is required once the block is present: a partial block would silently fall
/// back to the fixed interval and hide the operator's intent.
fn decode_backoff(cx: &mut Ctx, o: &Obj<'_>, key: &str) -> Option<crate::config::BackoffConfig> {
    let n = o.get(key)?;
    let bo = Obj::new(cx, n, &o.p(key), &["fast_attempts", "fast_interval", "slow_interval"])?;
    // All three are required: a partially specified block would silently mix declared values
    // with built-in defaults and hide what the operator intended.
    let _ = bo.req(cx, "fast_attempts")?;
    let _ = bo.req(cx, "fast_interval")?;
    let _ = bo.req(cx, "slow_interval")?;
    let fast_attempts = bo.pos_int_or(cx, "fast_attempts", 1);
    let fast_interval = bo.dur_or(cx, "fast_interval", 1000, true);
    let slow_interval = bo.dur_or(cx, "slow_interval", 30_000, true);
    if slow_interval.0 < fast_interval.0 {
        cx.err(
            "invalid_value",
            bo.get("slow_interval").map(|n| &n.loc),
            &bo.p("slow_interval"),
            "slow_interval must not be shorter than fast_interval",
        );
    }
    Some(crate::config::BackoffConfig {
        fast_attempts,
        fast_interval,
        slow_interval,
    })
}
