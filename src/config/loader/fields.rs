use super::diagnostics::Ctx;
use crate::config::yaml::{Loc, Node, NodeKind, Scalar};
use crate::util::{Millis, parse_duration};

// Typed decoding helpers

pub(super) struct Obj<'a> {
    node: &'a Node,
    path: String,
}

impl<'a> Obj<'a> {
    pub(super) fn new(cx: &mut Ctx, node: &'a Node, path: &str, allowed: &[&str]) -> Option<Obj<'a>> {
        match &node.kind {
            NodeKind::Map(m) => {
                for (k, kl, _) in m {
                    if !allowed.contains(&k.as_str()) {
                        let message = if k == "argv" && allowed.contains(&"command") {
                            "'argv' is no longer supported; rename it to 'command' (an argument list)".to_string()
                        } else {
                            format!("unknown field '{k}'")
                        };
                        cx.err("unknown_field", Some(kl), format!("{path}.{k}").trim_start_matches('.'), message);
                    }
                }
                Some(Obj { node, path: path.to_string() })
            }
            _ => {
                cx.err(
                    "invalid_type",
                    Some(&node.loc),
                    path.trim_start_matches('.'),
                    format!("expected mapping, found {}", node.type_name()),
                );
                None
            }
        }
    }
    pub(super) fn p(&self, k: &str) -> String {
        format!("{}.{}", self.path, k).trim_start_matches('.').to_string()
    }
    pub(super) fn get(&self, k: &str) -> Option<&'a Node> {
        self.node.get(k)
    }
    pub(super) fn req(&self, cx: &mut Ctx, k: &str) -> Option<&'a Node> {
        let r = self.get(k);
        if r.is_none() && !cx.partial {
            cx.err("missing_field", Some(&self.node.loc), &self.p(k), format!("required field '{k}' is missing"));
        }
        r
    }
    pub(super) fn str_opt(&self, cx: &mut Ctx, k: &str) -> Option<String> {
        self.get(k).and_then(|n| as_str(cx, n, &self.p(k)))
    }
    pub(super) fn str_req(&self, cx: &mut Ctx, k: &str) -> Option<String> {
        self.req(cx, k).and_then(|n| as_str(cx, n, &self.p(k)))
    }
    pub(super) fn bool_or(&self, cx: &mut Ctx, k: &str, d: bool) -> bool {
        match self.get(k) {
            None => d,
            Some(n) => match &n.kind {
                NodeKind::Scalar(Scalar::Bool(b)) => *b,
                _ => {
                    cx.err("invalid_type", Some(&n.loc), &self.p(k), format!("expected bool, found {}", n.type_name()));
                    d
                }
            },
        }
    }
    pub(super) fn int_opt(&self, cx: &mut Ctx, k: &str) -> Option<i64> {
        self.get(k).and_then(|n| match &n.kind {
            NodeKind::Scalar(Scalar::Int(i)) => Some(*i),
            _ => {
                cx.err("invalid_type", Some(&n.loc), &self.p(k), format!("expected integer, found {}", n.type_name()));
                None
            }
        })
    }
    pub(super) fn pos_int_or(&self, cx: &mut Ctx, k: &str, d: u32) -> u32 {
        match self.int_opt(cx, k) {
            None => d,
            Some(i) if i >= 1 && i <= u32::MAX as i64 => i as u32,
            Some(i) => {
                let n = self.get(k).unwrap();
                cx.err("invalid_value", Some(&n.loc), &self.p(k), format!("must be a positive integer, got {i}"));
                d
            }
        }
    }
    pub(super) fn dur_opt(&self, cx: &mut Ctx, k: &str, positive: bool) -> Option<Millis> {
        let n = self.get(k)?;
        let s = match &n.kind {
            NodeKind::Scalar(Scalar::Str(s)) => s.clone(),
            _ => {
                cx.err(
                    "invalid_type",
                    Some(&n.loc),
                    &self.p(k),
                    format!("expected duration string like '5s', found {}", n.type_name()),
                );
                return None;
            }
        };
        match parse_duration(&s) {
            Ok(d) if positive && d.is_zero() => {
                cx.err("invalid_value", Some(&n.loc), &self.p(k), "duration must be positive");
                None
            }
            Ok(d) => Some(Millis(d.as_millis() as u64)),
            Err(e) => {
                cx.err("invalid_value", Some(&n.loc), &self.p(k), e);
                None
            }
        }
    }
    pub(super) fn dur_or(&self, cx: &mut Ctx, k: &str, d: u64, positive: bool) -> Millis {
        self.dur_opt(cx, k, positive).unwrap_or(Millis(d))
    }
    pub(super) fn str_list(&self, cx: &mut Ctx, k: &str) -> Option<Vec<String>> {
        let n = self.get(k)?;
        match &n.kind {
            NodeKind::Seq(v) => Some(
                v.iter()
                    .enumerate()
                    .filter_map(|(i, x)| as_str(cx, x, &format!("{}[{i}]", self.p(k))))
                    .collect(),
            ),
            _ => {
                cx.err("invalid_type", Some(&n.loc), &self.p(k), format!("expected list, found {}", n.type_name()));
                None
            }
        }
    }
    /// Read the schema-2 command field without adding a second error for its removed name.
    /// `new` already reports `argv` as an unsupported field, including when both are present.
    pub(super) fn command_list(&self, cx: &mut Ctx) -> Option<Vec<String>> {
        if self.get("command").is_none() && self.get("argv").is_some() {
            return None;
        }
        self.req(cx, "command").and_then(|_| self.str_list(cx, "command"))
    }
    pub(super) fn map_entries(&self, cx: &mut Ctx, k: &str) -> Vec<(String, &'a Loc, &'a Node)> {
        match self.get(k) {
            None => vec![],
            Some(n) => match &n.kind {
                NodeKind::Map(m) => m.iter().map(|(k, l, v)| (k.clone(), l, v)).collect(),
                _ => {
                    cx.err("invalid_type", Some(&n.loc), &self.p(k), format!("expected mapping, found {}", n.type_name()));
                    vec![]
                }
            },
        }
    }
}

pub(super) fn as_str(cx: &mut Ctx, n: &Node, path: &str) -> Option<String> {
    match &n.kind {
        NodeKind::Scalar(Scalar::Str(s)) => Some(s.clone()),
        // Integer command arguments are accepted as their textual form.
        NodeKind::Scalar(Scalar::Int(i)) => Some(i.to_string()),
        _ => {
            cx.err("invalid_type", Some(&n.loc), path, format!("expected string, found {}", n.type_name()));
            None
        }
    }
}

pub(super) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}
