//! Decode the literal roots of the service configuration browser, without reading them.

use super::diagnostics::Ctx;
use super::environment::interpolate;
use super::fields::{Obj, valid_id};
use super::paths::Res;
use super::service_template::bind_service_id;
use crate::config::ConfigSourceConfig;
use crate::config::yaml::{Node, NodeKind, Scalar};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

// Lists are replaced wholesale, so even a partial layer must supply complete entries.
fn required_string<'a>(cx: &mut Ctx, entry: &'a Node, source: &Obj<'a>, key: &str) -> Option<&'a str> {
    let Some(node) = source.get(key) else {
        cx.err("missing_field", Some(&entry.loc), &source.p(key), format!("required field '{key}' is missing"));
        return None;
    };
    let NodeKind::Scalar(Scalar::Str(value)) = &node.kind else {
        cx.err("invalid_type", Some(&node.loc), &source.p(key), "expected string");
        return None;
    };
    Some(value)
}

pub(super) fn decode_configs(cx: &mut Ctx, service: &Obj<'_>, cwd: &Path, env: &BTreeMap<String, String>, res: &Res, sid: &str) -> Vec<ConfigSourceConfig> {
    let Some(node) = service.get("configs") else { return Vec::new() };
    let NodeKind::Seq(entries) = &node.kind else {
        cx.err("invalid_type", Some(&node.loc), &service.p("configs"), "expected list");
        return Vec::new();
    };
    let mut configs = Vec::new();
    let mut ids = BTreeSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let field = format!("{}[{index}]", service.p("configs"));
        let Some(source) = Obj::new(cx, entry, &field, &["id", "path"]) else {
            continue;
        };
        let id = required_string(cx, entry, &source, "id");
        let path = required_string(cx, entry, &source, "path");
        let Some(id) = id else { continue };
        if !valid_id(id) {
            cx.err(
                "invalid_value",
                Some(&entry.loc),
                &source.p("id"),
                "config source id must match [A-Za-z0-9][A-Za-z0-9._-]{0,63}",
            );
        } else if !ids.insert(id) {
            cx.err("invalid_value", Some(&entry.loc), &source.p("id"), format!("duplicate config source id '{id}'"));
        }
        let Some(path) = path else { continue };
        // The full service environment and working directory are only known after merging.
        let path = if cx.partial {
            path.to_owned()
        } else {
            match interpolate(&bind_service_id(path, sid), env) {
                Ok(path) => path,
                Err(error) => {
                    cx.err("missing_env", Some(&entry.loc), &source.p("path"), error);
                    continue;
                }
            }
        };
        if path.trim().is_empty() || path.contains('\0') {
            cx.err(
                "invalid_value",
                Some(&entry.loc),
                &source.p("path"),
                "path must not be blank or contain a NUL byte",
            );
        } else if !cx.partial {
            configs.push(ConfigSourceConfig {
                id: id.to_owned(),
                path: res.path(cwd, &path),
            });
        }
    }
    configs
}
