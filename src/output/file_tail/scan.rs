use std::io;
use std::path::{Path, PathBuf};

use glob::{MatchOptions, Pattern};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::state::{Candidate, Identity};
use crate::output::fd_budget;

const MAX_SCAN_ENTRIES: usize = 16_384;
pub(super) const MAX_CANDIDATES: usize = 4_096;

// Each scan visits at most one open directory at a time. Acquire before
// spawn_blocking so a reload cannot fill the blocking pool with waiters.
static SCAN_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Clone)]
pub(super) enum Selection {
    Exact(PathBuf),
    Patterns { include: Vec<(PathBuf, Pattern)>, exclude: Vec<Pattern> },
}

impl Selection {
    pub(super) fn patterns(paths: Vec<PathBuf>, exclude: Vec<PathBuf>) -> Result<Self, String> {
        let compile = |p: &Path| Pattern::new(p.to_str().ok_or("log pattern must be UTF-8")?).map_err(|e| e.to_string());
        let include = paths.into_iter().map(|p| compile(&p).map(|g| (p, g))).collect::<Result<_, _>>()?;
        let exclude = exclude.iter().map(|p| compile(p)).collect::<Result<_, _>>()?;
        Ok(Self::Patterns { include, exclude })
    }

    pub(super) fn exact(&self) -> bool {
        matches!(self, Self::Exact(_))
    }

    pub(super) async fn discover(&self, cancel: &CancellationToken) -> Result<Scan, tokio::task::JoinError> {
        let slot = tokio::select! {
            _ = cancel.cancelled() => return Ok(Scan::default()),
            slot = SCAN_SLOTS.acquire() => slot.expect("scan semaphore is never closed"),
        };
        let selection = self.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            selection.scan(&cancel)
        })
        .await
    }

    pub(super) fn scan(&self, cancel: &CancellationToken) -> Scan {
        let mut out = Scan::default();
        match self {
            Self::Exact(path) => out.inspect(path, cancel),
            Self::Patterns { include, exclude } => {
                for (path, pattern) in include {
                    if cancel.is_cancelled() || out.limited || out.exhausted {
                        break;
                    }
                    let (base, depth) = search_root(path);
                    let mut pending = vec![(base, 0usize)];
                    while let Some((path, level)) = pending.pop() {
                        if cancel.is_cancelled() || !out.charge() {
                            break;
                        }
                        let md = match std::fs::metadata(&path) {
                            Ok(md) => md,
                            Err(e) => {
                                out.error(&path, e);
                                continue;
                            }
                        };
                        if md.is_file() {
                            if pattern.matches_path_with(&path, options()) && !exclude.iter().any(|p| p.matches_path_with(&path, options())) {
                                out.add(path, md);
                            }
                            continue;
                        }
                        if !md.is_dir() {
                            if pattern.matches_path_with(&path, options()) && !exclude.iter().any(|p| p.matches_path_with(&path, options())) {
                                out.error(&path, io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
                            }
                            continue;
                        }
                        if depth.is_some_and(|d| level >= d) {
                            continue;
                        }
                        // A configured base may itself be a symlink, but do not recurse
                        // into symlink directories found by a wildcard (cycles/escape).
                        if level > 0 && std::fs::symlink_metadata(&path).is_ok_and(|md| md.file_type().is_symlink()) {
                            continue;
                        }
                        match std::fs::read_dir(&path) {
                            Ok(entries) => {
                                for entry in entries {
                                    if cancel.is_cancelled() || !out.charge() {
                                        break;
                                    }
                                    match entry {
                                        Ok(entry) => pending.push((entry.path(), level + 1)),
                                        Err(e) => out.error(&path, e),
                                    }
                                }
                            }
                            Err(e) => out.error(&path, e),
                        }
                    }
                }
            }
        }
        out.candidates.sort_by(|a, b| a.path.cmp(&b.path));
        out.candidates.dedup_by(|a, b| a.path == b.path);
        out
    }
}

fn options() -> MatchOptions {
    MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}

/// Start at the literal prefix, visiting only as deep as a nonrecursive glob
/// can match. All work is charged, including entries that do not match.
fn search_root(path: &Path) -> (PathBuf, Option<usize>) {
    let mut base = PathBuf::new();
    let mut wildcard = false;
    let mut depth = Some(0usize);
    for component in path.components() {
        let value = component.as_os_str().to_string_lossy();
        let literal = literal_component(&value);
        wildcard |= literal.is_none();
        if wildcard {
            if value == "**" {
                depth = None;
            } else if let Some(d) = &mut depth {
                *d += 1;
            }
        } else {
            base.push(literal.unwrap());
        }
    }
    if base.as_os_str().is_empty() {
        base.push(".");
    }
    (base, depth)
}

/// `Pattern::escape` encodes literal metacharacters as character classes.
/// Recover them in the directory prefix so a cwd such as `/tmp/a[b]` never
/// makes the scanner start at `/tmp` and walk unrelated directories.
fn literal_component(value: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = value;
    while !rest.is_empty() {
        let mut escaped = false;
        for (token, character) in [("[[]", '['), ("[]]", ']'), ("[*]", '*'), ("[?]", '?')] {
            if let Some(tail) = rest.strip_prefix(token) {
                out.push(character);
                rest = tail;
                escaped = true;
                break;
            }
        }
        if escaped {
            continue;
        }
        let character = rest.chars().next()?;
        if matches!(character, '*' | '?' | '[') {
            return None;
        }
        out.push(character);
        rest = &rest[character.len_utf8()..];
    }
    Some(out)
}

#[derive(Default)]
pub(super) struct Scan {
    pub(super) candidates: Vec<Candidate>,
    pub(super) error: Option<(String, String)>,
    pub(super) limited: bool,
    pub(super) exhausted: bool,
    work: usize,
}

impl Scan {
    fn charge(&mut self) -> bool {
        if self.exhausted {
            return false;
        }
        self.work += 1;
        if self.work > MAX_SCAN_ENTRIES {
            self.limited = true;
        }
        !self.limited
    }

    fn inspect(&mut self, path: &Path, cancel: &CancellationToken) {
        if cancel.is_cancelled() {
            return;
        }
        match std::fs::metadata(path) {
            Ok(md) if md.is_file() => self.add(path.to_path_buf(), md),
            Ok(_) => self.error(path, io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")),
            Err(e) => self.error(path, e),
        }
    }

    fn add(&mut self, path: PathBuf, metadata: std::fs::Metadata) {
        if self.candidates.len() >= MAX_CANDIDATES {
            self.limited = true;
            return;
        }
        self.candidates.push(Candidate {
            identity: Identity::of(&path, &metadata),
            path,
            metadata,
        });
    }

    fn error(&mut self, path: &Path, e: io::Error) {
        if fd_budget::exhausted(&e) {
            self.exhausted = true;
            self.error = Some(("resource_limit".into(), format!("{}: {e}", path.display())));
            return;
        }
        if e.kind() == io::ErrorKind::NotFound {
            return;
        }
        if self.error.is_none() {
            let status = if e.kind() == io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "read_failed"
            };
            self.error = Some((status.into(), format!("{}: {e}", path.display())));
        }
    }
}
