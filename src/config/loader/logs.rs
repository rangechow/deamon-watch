//! Decode literal file sources and sets of glob-matched log files.

use super::diagnostics::Ctx;
use super::environment::interpolate;
use super::fields::Obj;
use super::paths::{Res, normalize};
use super::service_template::bind_service_id;
use crate::config::model::LogSourceConfig;
use crate::config::yaml::{NodeKind, Scalar};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

pub(super) fn decode_logs(cx: &mut Ctx, service: &Obj<'_>, cwd: &Path, env: &BTreeMap<String, String>, res: &Res, sid: &str) -> Vec<LogSourceConfig> {
    let Some(node) = service.get("logs") else { return Vec::new() };
    let NodeKind::Seq(entries) = &node.kind else {
        cx.err("invalid_type", Some(&node.loc), &service.p("logs"), "expected list");
        return Vec::new();
    };
    let mut logs = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let field = format!("{}[{index}]", service.p("logs"));
        let Some(log) = Obj::new(cx, entry, &field, &["id", "type", "path", "paths", "exclude"]) else {
            continue;
        };
        let id = log.str_req(cx, "id").unwrap_or_default();
        match log.str_opt(cx, "type").as_deref() {
            None | Some("file") => {}
            Some(kind) => cx.err(
                "invalid_value",
                log.get("type").map(|n| &n.loc),
                &log.p("type"),
                format!("unknown log type '{kind}'"),
            ),
        }
        let has_path = log.get("path").is_some();
        let has_paths = log.get("paths").is_some();
        if has_path && has_paths {
            cx.err("invalid_value", Some(&entry.loc), &field, "path and paths are mutually exclusive");
        } else if !has_path && !has_paths && !cx.partial {
            cx.err("missing_field", Some(&entry.loc), &field, "one of path or paths is required");
        }
        if log.get("exclude").is_some() && !has_paths {
            cx.err(
                "invalid_value",
                log.get("exclude").map(|n| &n.loc),
                &log.p("exclude"),
                "exclude requires paths; path remains a literal file source",
            );
        }
        let path = log.str_opt(cx, "path").and_then(|value| {
            let value = expanded(cx, &value, &log.p("path"), env, sid)?;
            Some(res.path(cwd, &value))
        });
        let paths = patterns(cx, &log, "paths", cwd, env, sid);
        let exclude = patterns(cx, &log, "exclude", cwd, env, sid);
        if matches!(log.get("paths").map(|node| &node.kind), Some(NodeKind::Seq(entries)) if entries.is_empty()) {
            cx.err(
                "invalid_value",
                log.get("paths").map(|n| &n.loc),
                &log.p("paths"),
                "paths must contain at least one pattern",
            );
        }
        logs.push(LogSourceConfig { id, path, paths, exclude });
    }
    logs
}

fn expanded(cx: &mut Ctx, value: &str, field: &str, env: &BTreeMap<String, String>, sid: &str) -> Option<String> {
    match interpolate(&bind_service_id(value, sid), env) {
        Ok(value) if !value.is_empty() => Some(value),
        Ok(_) => {
            cx.err("invalid_value", None, field, "path or pattern must not be empty");
            None
        }
        Err(error) => {
            cx.err("missing_env", None, field, error);
            None
        }
    }
}

fn patterns(cx: &mut Ctx, log: &Obj<'_>, key: &str, cwd: &Path, env: &BTreeMap<String, String>, sid: &str) -> Vec<PathBuf> {
    let Some(node) = log.get(key) else { return Vec::new() };
    let NodeKind::Seq(entries) = &node.kind else {
        cx.err("invalid_type", Some(&node.loc), &log.p(key), "expected list of glob patterns");
        return Vec::new();
    };
    let mut result = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let field = format!("{}[{index}]", log.p(key));
        let NodeKind::Scalar(Scalar::Str(value)) = &entry.kind else {
            cx.err("invalid_type", Some(&entry.loc), &field, "expected string glob pattern");
            continue;
        };
        let Some(value) = expanded(cx, value, &field, env, sid) else { continue };
        if let Err(error) = glob::Pattern::new(&value) {
            cx.err("invalid_value", Some(&entry.loc), &field, format!("invalid glob pattern: {error}"));
            continue;
        }
        if parent_after_glob(Path::new(&value)) {
            cx.err(
                "invalid_value",
                Some(&entry.loc),
                &field,
                "'..' is only allowed before the first glob component",
            );
            continue;
        }
        let pattern = if Path::new(&value).is_absolute() {
            normalize(Path::new(&value))
        } else {
            let Some(cwd) = cwd.to_str() else {
                cx.err(
                    "invalid_value",
                    Some(&entry.loc),
                    &field,
                    "glob patterns require a UTF-8 service working directory",
                );
                continue;
            };
            // The service directory is literal even if it contains '[', '*' or '?'.
            // Parent components can only occur in the literal prefix, so
            // normalization cannot erase any wildcard directory constraints.
            normalize(&PathBuf::from(glob::Pattern::escape(cwd)).join(value))
        };
        result.push(pattern);
    }
    result
}

fn parent_after_glob(path: &Path) -> bool {
    let mut glob_seen = false;
    for component in path.components() {
        match component {
            Component::ParentDir if glob_seen => return true,
            Component::Normal(name) if name.to_string_lossy().contains(['*', '?', '[', ']']) => glob_seen = true,
            _ => {}
        }
    }
    false
}
