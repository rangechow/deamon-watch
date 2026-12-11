//! PID-file locators retain literal paths unless the expanded path declares a glob.

use super::diagnostics::Ctx;
use super::environment::interpolate;
use super::fields::Obj;
use super::paths::{Res, has_glob, resolve_glob};
use crate::config::Inspector;
use crate::config::yaml::Node;
use std::collections::BTreeMap;
use std::path::Path;

pub(super) fn decode_pid_file(cx: &mut Ctx, node: &Node, path: &str, cwd: &Path, env: &BTreeMap<String, String>, res: &Res) -> Option<Inspector> {
    let o = Obj::new(cx, node, path, &["path", "expect_exe", "missing_means_absent"])?;
    let expect_exe = o.str_opt(cx, "expect_exe");
    let missing_means_absent = o.bool_or(cx, "missing_means_absent", false);
    let value = o.str_req(cx, "path")?;
    // A missing/overridden variable must not hide invalid literal glob syntax in a layer.
    // Variable references themselves are ordinary characters to the glob parser.
    if cx.partial
        && has_glob(&value)
        && let Err(error) = resolve_glob(cwd, &value)
    {
        cx.err("invalid_value", o.get("path").map(|node| &node.loc), &o.p("path"), error);
        return None;
    }
    // Partial templates/layers may have their environment overridden by a service or a
    // later file. Expansion-dependent syntax is validated with the final service
    // environment after all layers and defaults have merged.
    let unresolved = BTreeMap::new();
    let env = if cx.partial { &unresolved } else { env };
    let value = interpolate(&value, env)
        .map_err(|error| cx.err("missing_env", o.get("path").map(|node| &node.loc), &o.p("path"), error))
        .ok()?;
    if value.is_empty() {
        cx.err(
            "invalid_value",
            o.get("path").map(|node| &node.loc),
            &o.p("path"),
            "PID-file path must not be empty",
        );
        return None;
    }
    if has_glob(&value) {
        let path = resolve_glob(cwd, &value)
            .map_err(|error| cx.err("invalid_value", o.get("path").map(|node| &node.loc), &o.p("path"), error))
            .ok()?;
        Some(Inspector::PidGlob {
            path,
            expect_exe,
            missing_means_absent,
        })
    } else {
        Some(Inspector::PidFile {
            path: res.path(cwd, &value),
            expect_exe,
            missing_means_absent,
        })
    }
}
