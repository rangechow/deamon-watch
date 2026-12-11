use super::diagnostics::Ctx;
use super::fields::{Obj, as_str};
use super::load::read_bounded;
use super::paths::Res;
use super::service_template::bind_service_id;
use crate::config::model::*;
use crate::util::sha256_hex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

// Environment files & interpolation

/// Parse a KEY=VALUE environment file (no shell semantics). Returns (key, value, quoted_single).
pub fn parse_env_file(text: &str, file: &str) -> Result<Vec<(String, String, bool)>, String> {
    let mut out: Vec<(String, String, bool)> = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.contains('\0') {
            return Err(format!("{file}:{}: NUL byte", i + 1));
        }
        let t = line.trim_start();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(eq) = line.find('=') else {
            return Err(format!("{file}:{}: missing '='", i + 1));
        };
        let key = line[..eq].trim();
        let valid = !key.is_empty()
            && key.chars().next().map(|c| c.is_ascii_alphabetic() || c == '_').unwrap_or(false)
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(format!("{file}:{}: invalid key '{key}'", i + 1));
        }
        if !seen.insert(key.to_string()) {
            return Err(format!("{file}:{}: duplicate key '{key}'", i + 1));
        }
        let v = line[eq + 1..].trim();
        let (val, single) = if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
            (v[1..v.len() - 1].to_string(), true)
        } else if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
            let inner = &v[1..v.len() - 1];
            let mut s = String::new();
            let mut it = inner.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    match it.next() {
                        Some('\\') => s.push('\\'),
                        Some('"') => s.push('"'),
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        other => return Err(format!("{file}:{}: unknown escape '\\{}'", i + 1, other.map(String::from).unwrap_or_default())),
                    }
                } else if c == '"' {
                    return Err(format!("{file}:{}: unbalanced quote", i + 1));
                } else {
                    s.push(c);
                }
            }
            (s, false)
        } else {
            if v.starts_with('"') || v.starts_with('\'') {
                return Err(format!("{file}:{}: unbalanced quote", i + 1));
            }
            (v.to_string(), false)
        };
        out.push((key.to_string(), val, single));
    }
    Ok(out)
}

/// Expand `${VAR}` once using `env`; `$$` → `$`. Missing variables are errors.
pub fn interpolate(s: &str, env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' {
            if i + 1 < b.len() && b[i + 1] == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if i + 1 < b.len() && b[i + 1] == b'{' {
                let Some(end) = s[i + 2..].find('}') else {
                    return Err(format!("unterminated '${{' in '{s}'"));
                };
                let name = &s[i + 2..i + 2 + end];
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(format!("invalid variable reference '${{{name}}}'"));
                }
                match env.get(name) {
                    Some(v) => out.push_str(v),
                    None => return Err(format!("missing environment variable '{name}'")),
                }
                i += 2 + end + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

/// Build one env layer: KEY values may reference only `lower`.
pub(super) fn env_layer(cx: &mut Ctx, o: &Obj, key: &str, lower: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = lower.clone();
    for (k, kl, v) in o.map_entries(cx, key) {
        let field = o.p(&format!("{key}.{k}"));
        if k == "DW_PROTOCOL" || k == "DW_REQUEST_FILE" {
            cx.err("reserved_env", Some(kl), &field, format!("'{k}' is reserved by dw"));
            continue;
        }
        if let Some(s) = as_str(cx, v, &field) {
            match interpolate(&s, lower) {
                Ok(val) => {
                    out.insert(k, val);
                }
                Err(e) => cx.err("missing_env", Some(&v.loc), &field, e),
            }
        }
    }
    out
}

pub(super) fn env_files(
    cx: &mut Ctx,
    o: &Obj,
    base_dir: &Path,
    lower: &BTreeMap<String, String>,
    res: &Res,
    sources: &mut Vec<SourceEntry>,
    service_id: Option<&str>,
) -> BTreeMap<String, String> {
    let mut out = lower.clone();
    let Some(files) = o.str_list(cx, "env_files") else { return out };
    for f in files {
        let p = match interpolate(&f, lower) {
            Ok(p) => res.path(base_dir, &p),
            Err(e) => {
                cx.err("missing_env", None, &o.p("env_files"), e);
                continue;
            }
        };
        match read_bounded(&p) {
            Ok(bytes) => {
                sources.push(SourceEntry {
                    path: p.clone(),
                    sha256: sha256_hex(&bytes),
                    bytes: bytes.len() as u64,
                });
                let text = match String::from_utf8(bytes) {
                    Ok(t) => t,
                    Err(_) => {
                        cx.err("invalid_env_file", None, &o.p("env_files"), format!("{}: not UTF-8", p.display()));
                        continue;
                    }
                };
                match parse_env_file(&text, &p.display().to_string()) {
                    Ok(entries) => {
                        let snapshot = out.clone();
                        for (k, v, single) in entries {
                            let val = if single {
                                Ok(v)
                            } else {
                                let v = match service_id {
                                    Some(sid) => bind_service_id(&v, sid),
                                    None => v,
                                };
                                interpolate(&v, lower).or_else(|_| interpolate(&v, &snapshot))
                            };
                            match val {
                                Ok(v) => {
                                    out.insert(k, v);
                                }
                                Err(e) => cx.err("missing_env", None, &o.p("env_files"), format!("{}: {e}", p.display())),
                            }
                        }
                    }
                    Err(e) => cx.err("invalid_env_file", None, &o.p("env_files"), e),
                }
            }
            Err(e) => cx.err("source_unreadable", None, &o.p("env_files"), format!("{}: {e}", p.display())),
        }
    }
    out
}
