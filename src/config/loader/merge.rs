use super::diagnostics::ConfigError;
use crate::config::yaml::{Loc, Node, NodeKind, Scalar};

// Merge

pub fn merge(base: Node, over: Node, path: &str, errs: &mut Vec<ConfigError>) -> Node {
    match (base.kind, over.kind) {
        (NodeKind::Map(mut b), NodeKind::Map(o)) => {
            for (k, kl, v) in o {
                if let Some(pos) = b.iter().position(|(bk, _, _)| bk == &k) {
                    let (_, _, bv) = b.remove(pos);
                    let merged = merge(bv, v, &format!("{path}.{k}"), errs);
                    b.insert(pos, (k, kl, merged));
                } else {
                    b.push((k, kl, v));
                }
            }
            Node {
                kind: NodeKind::Map(b),
                loc: base.loc,
            }
        }
        (bk, ok) => {
            let bn = Node { kind: bk, loc: base.loc };
            let on = Node { kind: ok, loc: over.loc };
            let cls = |n: &Node| match n.kind {
                NodeKind::Map(_) => 1,
                NodeKind::Seq(_) => 2,
                NodeKind::Scalar(Scalar::Null) => 0,
                NodeKind::Scalar(_) => 3,
            };
            let (cb, co) = (cls(&bn), cls(&on));
            if cb != 0 && co != 0 && cb != co {
                errs.push(ConfigError {
                    code: "invalid_type",
                    location: Some(on.loc.to_string()),
                    field: path.trim_start_matches('.').to_string(),
                    message: format!(
                        "override type {} does not match base type {} (defined at {})",
                        on.type_name(),
                        bn.type_name(),
                        bn.loc
                    ),
                });
            }
            on
        }
    }
}

pub(super) fn apply_defaults(defaults: Option<&Node>, svc: &Node) -> Node {
    // defaults.{recovery, stop_timeout, confirmation} → service-level template
    let Some(d) = defaults else { return svc.clone() };
    let mut tmpl: Vec<(String, Loc, Node)> = vec![];
    if let Some(r) = d.get("recovery") {
        tmpl.push(("recovery".into(), r.loc.clone(), r.clone()));
    }
    let base = Node {
        kind: NodeKind::Map(tmpl),
        loc: d.loc.clone(),
    };
    let mut errs = vec![];
    let mut out = merge(base, svc.clone(), "", &mut errs);
    // foreground.stop_timeout / daemon.confirmation defaults
    if let NodeKind::Map(m) = &mut out.kind {
        for (k, _, v) in m.iter_mut() {
            let (dk, field) = match k.as_str() {
                "foreground" => ("stop_timeout", "stop_timeout"),
                "daemon" => ("confirmation", "confirmation"),
                _ => continue,
            };
            if let Some(dv) = d.get(dk) {
                let b = Node {
                    kind: NodeKind::Map(vec![(field.into(), dv.loc.clone(), dv.clone())]),
                    loc: dv.loc.clone(),
                };
                *v = merge(b, v.clone(), "", &mut errs);
            }
        }
    }
    out
}
