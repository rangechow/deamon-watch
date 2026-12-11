use super::diagnostics::{ConfigError, ConfigErrors, Ctx};
use super::merge::merge;
use super::paths::normalize;
use super::project::decode_project;
use crate::config::model::*;
use crate::config::yaml;
use crate::util::sha256_hex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MAX_FILES: usize = 32;

pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn read_bounded(p: &Path) -> std::io::Result<Vec<u8>> {
    let md = std::fs::metadata(p)?;
    if md.len() > MAX_FILE_BYTES {
        return Err(std::io::Error::other("file too large"));
    }
    std::fs::read(p)
}

// Top level

pub struct LoadOptions {
    pub files: Vec<PathBuf>,
    pub base_env: BTreeMap<String, String>,
}

impl LoadOptions {
    pub fn from_process_env(files: Vec<PathBuf>) -> Self {
        LoadOptions {
            files,
            base_env: inherited_environment(std::env::vars()),
        }
    }
}

/// DW_ROOT routes the client/manager; it is not an implicit business configuration value.
/// A service that intentionally needs a value with this name can declare it in YAML/env_files.
pub(crate) fn inherited_environment(vars: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    vars.into_iter().filter(|(key, _)| key != "DW_ROOT").collect()
}

pub fn load(opts: &LoadOptions) -> Result<FrozenCandidate, ConfigErrors> {
    let mut cx = Ctx {
        errors: vec![],
        partial: false,
    };
    if opts.files.is_empty() {
        return Err(ConfigErrors(vec![ConfigError {
            code: "invalid_request",
            location: None,
            field: String::new(),
            message: "at least one configuration file (-f) is required".into(),
        }]));
    }
    if opts.files.len() > MAX_FILES {
        return Err(ConfigErrors(vec![ConfigError {
            code: "limit_exceeded",
            location: None,
            field: String::new(),
            message: "too many configuration files".into(),
        }]));
    }
    let mut sources = Vec::new();
    let mut layers = Vec::new();
    for (i, f) in opts.files.iter().enumerate() {
        let abs = if f.is_absolute() {
            f.clone()
        } else {
            std::env::current_dir().map(|d| d.join(f)).unwrap_or(f.clone())
        };
        let abs = normalize(&abs);
        let bytes = match read_bounded(&abs) {
            Ok(b) => b,
            Err(e) => {
                cx.err("source_unreadable", None, "", format!("{}: {e}", abs.display()));
                continue;
            }
        };
        sources.push(SourceEntry {
            path: abs.clone(),
            sha256: sha256_hex(&bytes),
            bytes: bytes.len() as u64,
        });
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                cx.err("source_unreadable", None, "", format!("{}: not valid UTF-8", abs.display()));
                continue;
            }
        };
        match yaml::parse(&text, &abs.display().to_string(), i) {
            Ok(n) => layers.push((abs, n)),
            Err(e) => cx.err(e.code, e.loc.as_ref(), "", e.message),
        }
    }
    if !cx.errors.is_empty() {
        return Err(ConfigErrors(cx.errors));
    }
    // Per-layer structural validation, so that an invalid base value is not hidden by a
    // valid override.
    let root_guess = layers[0].0.parent().map(Path::to_path_buf).unwrap_or_default();
    for (_, layer) in &layers {
        let mut pcx = Ctx { errors: vec![], partial: true };
        let mut throwaway = vec![];
        let _ = decode_project(&mut pcx, layer, &root_guess, &opts.base_env, &mut throwaway, true);
        // missing env vars are only judged on the merged result
        cx.errors.extend(
            pcx.errors
                .into_iter()
                .filter(|e| e.code != "missing_env" && e.code != "source_unreadable" && e.code != "invalid_env_file"),
        );
    }
    if !cx.errors.is_empty() {
        return Err(ConfigErrors(cx.errors));
    }
    let mut it = layers.into_iter();
    let (_, mut merged) = it.next().unwrap();
    let mut merge_errs = vec![];
    for (_, n) in it {
        merged = merge(merged, n, "", &mut merge_errs);
    }
    if !merge_errs.is_empty() {
        return Err(ConfigErrors(merge_errs));
    }
    let cfg = decode_project(&mut cx, &merged, &root_guess, &opts.base_env, &mut sources, false);
    if !cx.errors.is_empty() {
        return Err(ConfigErrors(cx.errors));
    }
    let cfg = cfg.expect("no errors implies config");
    Ok(FrozenCandidate::new(cfg, sources))
}

#[cfg(test)]
mod environment_tests {
    #[test]
    fn deployment_routing_does_not_change_business_environment() {
        let env = |root: &str| {
            super::inherited_environment([
                ("DW_ROOT".into(), root.into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("BUSINESS".into(), "literal".into()),
            ])
        };
        assert_eq!(env("/one"), env("/two"));
        assert!(!env("/one").contains_key("DW_ROOT"));
        assert_eq!(env("/one")["BUSINESS"], "literal");
    }
}
