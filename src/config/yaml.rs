//! Presence-preserving YAML node parser built on yaml-rust2 events.
//!
//! Unlike direct deserialization, the node tree keeps every key's source location,
//! rejects duplicate keys, custom tags and `<<` merge keys, and expands anchors/aliases
//! within a bounded node budget.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loc {
    pub file: Arc<str>,
    pub layer: usize,
    pub line: usize,
    pub col: usize,
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeKind {
    Scalar(Scalar),
    Seq(Vec<Node>),
    /// Ordered mapping; keys unique.
    Map(Vec<(String, Loc, Node)>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub loc: Loc,
}

impl Node {
    pub fn type_name(&self) -> &'static str {
        match &self.kind {
            NodeKind::Scalar(Scalar::Null) => "null",
            NodeKind::Scalar(Scalar::Bool(_)) => "bool",
            NodeKind::Scalar(Scalar::Int(_)) => "integer",
            NodeKind::Scalar(Scalar::Float(_)) => "float",
            NodeKind::Scalar(Scalar::Str(_)) => "string",
            NodeKind::Seq(_) => "sequence",
            NodeKind::Map(_) => "mapping",
        }
    }
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.kind {
            NodeKind::Map(m) => m.iter().find(|(k, _, _)| k == key).map(|(_, _, v)| v),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self.kind, NodeKind::Scalar(Scalar::Null))
    }
}

#[derive(Debug, Clone)]
pub struct YamlError {
    pub code: &'static str,
    pub loc: Option<Loc>,
    pub message: String,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.loc {
            Some(l) => write!(f, "{}: {} ({})", l, self.message, self.code),
            None => write!(f, "{} ({})", self.message, self.code),
        }
    }
}

pub const MAX_NODES: usize = 200_000;
pub const MAX_DEPTH: usize = 64;

enum Frame {
    Seq(Vec<Node>, Loc, usize),
    Map(Vec<(String, Loc, Node)>, Option<(String, Loc)>, Loc, usize),
}

struct Builder {
    file: Arc<str>,
    layer: usize,
    stack: Vec<Frame>,
    docs: Vec<Node>,
    anchors: HashMap<usize, Node>,
    err: Option<YamlError>,
    nodes: usize,
}

impl Builder {
    fn loc(&self, m: &Marker) -> Loc {
        Loc {
            file: self.file.clone(),
            layer: self.layer,
            line: m.line(),
            col: m.col() + 1,
        }
    }
    fn fail(&mut self, code: &'static str, loc: Loc, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some(YamlError {
                code,
                loc: Some(loc),
                message: msg.into(),
            });
        }
    }
    fn count(&self, n: &Node) -> usize {
        match &n.kind {
            NodeKind::Scalar(_) => 1,
            NodeKind::Seq(v) => 1 + v.iter().map(|x| self.count(x)).sum::<usize>(),
            NodeKind::Map(v) => 1 + v.iter().map(|(_, _, x)| self.count(x)).sum::<usize>(),
        }
    }
    fn push_value(&mut self, node: Node, anchor: usize) {
        if self.err.is_some() {
            return;
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            let l = node.loc.clone();
            self.fail("limit_exceeded", l, "configuration has too many nodes");
            return;
        }
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        match self.stack.last_mut() {
            None => self.docs.push(node),
            Some(Frame::Seq(v, _, _)) => v.push(node),
            Some(Frame::Map(entries, pending, _, _)) => match pending.take() {
                None => {
                    // this is a key
                    match node.kind {
                        NodeKind::Scalar(s) => {
                            let k = match s {
                                Scalar::Str(s) => s,
                                Scalar::Int(i) => i.to_string(),
                                Scalar::Bool(b) => b.to_string(),
                                Scalar::Float(f) => f.to_string(),
                                Scalar::Null => {
                                    let l = node.loc.clone();
                                    self.fail("invalid_key", l, "null mapping key");
                                    return;
                                }
                            };
                            if k == "<<" {
                                let l = node.loc.clone();
                                self.fail("unsupported_merge_key", l, "YAML '<<' merge keys are not supported");
                                return;
                            }
                            if entries.iter().any(|(e, _, _)| e == &k) {
                                let l = node.loc.clone();
                                self.fail("duplicate_key", l, format!("duplicate key '{k}'"));
                                return;
                            }
                            *pending = Some((k, node.loc));
                        }
                        _ => {
                            let l = node.loc.clone();
                            self.fail("invalid_key", l, "mapping keys must be scalars");
                        }
                    }
                }
                Some((k, kl)) => entries.push((k, kl, node)),
            },
        }
    }
}

fn check_tag(b: &mut Builder, tag: &Option<Tag>, loc: &Loc) -> bool {
    if let Some(t) = tag {
        // Only allow the standard core-schema tags (e.g. !!str).
        if t.handle != "tag:yaml.org,2002:" && t.handle != "!!" {
            b.fail(
                "unsupported_tag",
                loc.clone(),
                format!("custom YAML tag '{}{}' is not supported", t.handle, t.suffix),
            );
            return false;
        }
    }
    true
}

fn resolve_plain(v: &str) -> Scalar {
    match v {
        "" | "~" | "null" | "Null" | "NULL" => return Scalar::Null,
        "true" | "True" | "TRUE" => return Scalar::Bool(true),
        "false" | "False" | "FALSE" => return Scalar::Bool(false),
        _ => {}
    }
    if let Ok(i) = v.parse::<i64>() {
        return Scalar::Int(i);
    }
    if let Some(h) = v.strip_prefix("0x")
        && let Ok(i) = i64::from_str_radix(h, 16)
    {
        return Scalar::Int(i);
    }
    let looks_float = v.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')) && v.chars().any(|c| c.is_ascii_digit());
    if looks_float && let Ok(f) = v.parse::<f64>() {
        return Scalar::Float(f);
    }
    Scalar::Str(v.to_string())
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.err.is_some() {
            return;
        }
        let loc = self.loc(&mark);
        match ev {
            Event::Scalar(v, style, anchor, tag) => {
                if !check_tag(self, &tag, &loc) {
                    return;
                }
                let s = match (&style, &tag) {
                    (_, Some(t)) if t.suffix == "str" => Scalar::Str(v),
                    (TScalarStyle::Plain, _) => resolve_plain(&v),
                    _ => Scalar::Str(v),
                };
                self.push_value(
                    Node {
                        kind: NodeKind::Scalar(s),
                        loc,
                    },
                    anchor,
                );
            }
            Event::SequenceStart(anchor, tag) => {
                if !check_tag(self, &tag, &loc) {
                    return;
                }
                if self.stack.len() >= MAX_DEPTH {
                    self.fail("limit_exceeded", loc, "configuration nesting too deep");
                    return;
                }
                self.stack.push(Frame::Seq(Vec::new(), loc, anchor));
            }
            Event::SequenceEnd => {
                if let Some(Frame::Seq(v, l, a)) = self.stack.pop() {
                    self.push_value(
                        Node {
                            kind: NodeKind::Seq(v),
                            loc: l,
                        },
                        a,
                    );
                }
            }
            Event::MappingStart(anchor, tag) => {
                if !check_tag(self, &tag, &loc) {
                    return;
                }
                if self.stack.len() >= MAX_DEPTH {
                    self.fail("limit_exceeded", loc, "configuration nesting too deep");
                    return;
                }
                self.stack.push(Frame::Map(Vec::new(), None, loc, anchor));
            }
            Event::MappingEnd => {
                if let Some(Frame::Map(v, _, l, a)) = self.stack.pop() {
                    self.push_value(
                        Node {
                            kind: NodeKind::Map(v),
                            loc: l,
                        },
                        a,
                    );
                }
            }
            Event::Alias(id) => match self.anchors.get(&id).cloned() {
                Some(n) => {
                    let c = self.count(&n);
                    self.nodes += c;
                    if self.nodes > MAX_NODES {
                        self.fail("limit_exceeded", loc, "alias expansion exceeds node budget");
                        return;
                    }
                    // keep the alias reference location on the root of the expansion
                    let mut n = n;
                    n.loc = loc;
                    self.nodes -= 1; // push_value counts one again
                    self.push_value(n, 0);
                }
                None => self.fail("unknown_alias", loc, "alias refers to an unknown or recursive anchor"),
            },
            _ => {}
        }
    }
}

/// Parse one YAML document. Empty input yields an empty mapping.
pub fn parse(src: &str, file: &str, layer: usize) -> Result<Node, YamlError> {
    let mut b = Builder {
        file: Arc::from(file),
        layer,
        stack: Vec::new(),
        docs: Vec::new(),
        anchors: HashMap::new(),
        err: None,
        nodes: 0,
    };
    let mut p = Parser::new_from_str(src);
    if let Err(e) = p.load(&mut b, true) {
        let m = e.marker();
        return Err(YamlError {
            code: "yaml_syntax",
            loc: Some(Loc {
                file: Arc::from(file),
                layer,
                line: m.line(),
                col: m.col() + 1,
            }),
            message: e.info().to_string(),
        });
    }
    if let Some(e) = b.err {
        return Err(e);
    }
    if b.docs.len() > 1 {
        return Err(YamlError {
            code: "multiple_documents",
            loc: None,
            message: format!("{file}: only one YAML document is allowed"),
        });
    }
    Ok(b.docs.pop().unwrap_or(Node {
        kind: NodeKind::Map(Vec::new()),
        loc: Loc {
            file: Arc::from(file),
            layer,
            line: 1,
            col: 1,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_rejected() {
        let e = parse("a: 1\na: 2\n", "t.yaml", 0).unwrap_err();
        assert_eq!(e.code, "duplicate_key");
        assert_eq!(e.loc.unwrap().line, 2);
    }

    #[test]
    fn scalars_and_quotes() {
        let n = parse("a: false\nb: 0\nc: ''\nd: 'true'\ne: ~\nf: [x, 'y z']\n", "t", 0).unwrap();
        assert_eq!(n.get("a").unwrap().kind, NodeKind::Scalar(Scalar::Bool(false)));
        assert_eq!(n.get("b").unwrap().kind, NodeKind::Scalar(Scalar::Int(0)));
        assert_eq!(n.get("c").unwrap().kind, NodeKind::Scalar(Scalar::Str(String::new())));
        assert_eq!(n.get("d").unwrap().kind, NodeKind::Scalar(Scalar::Str("true".into())));
        assert!(n.get("e").unwrap().is_null());
    }

    #[test]
    fn aliases_and_merge_key() {
        let n = parse("a: &x {k: 1}\nb: *x\n", "t", 0).unwrap();
        assert_eq!(n.get("b").unwrap().get("k").unwrap().kind, NodeKind::Scalar(Scalar::Int(1)));
        assert_eq!(parse("a: &x {k: 1}\nb:\n  <<: *x\n", "t", 0).unwrap_err().code, "unsupported_merge_key");
        assert_eq!(parse("a: !custom 1\n", "t", 0).unwrap_err().code, "unsupported_tag");
    }
}
