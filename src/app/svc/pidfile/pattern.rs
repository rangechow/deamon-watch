//! Conservative, bounded glob discovery. `glob::Paths` reads complete directories into
//! memory and follows directory symlinks; PID selection instead controls every traversal.

use super::super::inspection::Inspected;
use super::inspection::{inspect_selected_pidfile, unknown};
use crate::app::Live;
use glob::{MatchOptions, Pattern};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const MAX_SCAN_ENTRIES: usize = 16_384;
const MAX_PENDING: usize = 4_096;
const MAX_COMPONENTS: usize = 128;
const SCAN_BUDGET: Duration = Duration::from_secs(2);

pub(in crate::app::svc) fn inspect_pid_glob(
    path: &Path,
    expect_exe: Option<&str>,
    missing_absent: bool,
    comparable: bool,
    cancel: &CancellationToken,
) -> Inspected {
    match discover(path, cancel, MAX_SCAN_ENTRIES) {
        Ok(paths) if paths.len() > 1 => Inspected {
            live: Live::Unknown,
            instance: None,
            reason: format!(
                "ambiguous pid file glob {}: multiple paths match ({}, {})",
                path.display(),
                paths[0].display(),
                paths[1].display()
            ),
            zombie_known: false,
            conflict: true,
        },
        Ok(paths) if paths.is_empty() => Inspected {
            live: if missing_absent { Live::Absent } else { Live::Unknown },
            instance: None,
            reason: format!(
                "pid file glob {} has no matches{}",
                path.display(),
                if missing_absent { " (declared reliable)" } else { "" }
            ),
            zombie_known: false,
            conflict: false,
        },
        Ok(paths) => inspect_selected_pidfile(&paths[0], expect_exe, missing_absent, comparable),
        Err(error) => unknown(format!("pid file glob {}: {error}", path.display())),
    }
}

struct Segment {
    pattern: Pattern,
    literal: Option<String>,
    recursive: bool,
}

struct Search {
    base: PathBuf,
    segments: Vec<Segment>,
}

impl Search {
    fn compile(path: &Path) -> Result<Self, String> {
        let text = path.to_str().ok_or("pattern is not UTF-8")?;
        Pattern::new(text).map_err(|e| format!("invalid pattern: {e}"))?;
        let mut base = PathBuf::new();
        let mut segments = Vec::new();
        let mut dynamic = false;
        for (index, component) in path.components().enumerate() {
            if index >= MAX_COMPONENTS {
                return Err("pattern component limit exceeded".into());
            }
            match component {
                Component::RootDir | Component::Prefix(_) => base.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => return Err("unresolved parent component in pattern".into()),
                Component::Normal(value) => {
                    let value = value.to_str().ok_or("pattern component is not UTF-8")?;
                    let literal = literal_component(value);
                    dynamic |= literal.is_none();
                    if dynamic {
                        segments.push(Segment {
                            pattern: Pattern::new(value).map_err(|e| e.to_string())?,
                            literal,
                            recursive: value == "**",
                        });
                    } else {
                        base.push(literal.unwrap());
                    }
                }
            }
        }
        if base.as_os_str().is_empty() {
            base.push(".");
        }
        Ok(Self { base, segments })
    }
}

/// Decode `Pattern::escape`'s literal metacharacter classes in the fixed prefix.
fn literal_component(value: &str) -> Option<String> {
    let mut rest = value;
    let mut out = String::new();
    while !rest.is_empty() {
        let escaped = [("[[]", '['), ("[]]", ']'), ("[*]", '*'), ("[?]", '?')]
            .into_iter()
            .find_map(|(token, character)| rest.strip_prefix(token).map(|tail| (tail, character)));
        if let Some((tail, character)) = escaped {
            out.push(character);
            rest = tail;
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

struct Budget<'a> {
    cancel: &'a CancellationToken,
    deadline: Instant,
    entries: usize,
    limit: usize,
}

impl Budget<'_> {
    fn charge(&mut self) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return Err("scan cancelled".into());
        }
        if Instant::now() >= self.deadline {
            return Err("scan time limit exceeded".into());
        }
        self.entries += 1;
        if self.entries > self.limit {
            return Err("scan entry limit exceeded".into());
        }
        Ok(())
    }
}

/// Return at most two distinct matching paths. Two paths already establish ambiguity,
/// even if their contents or inodes coincide; do not read either PID in that case.
fn discover(pattern: &Path, cancel: &CancellationToken, limit: usize) -> Result<Vec<PathBuf>, String> {
    let search = Search::compile(pattern)?;
    let mut budget = Budget {
        cancel,
        deadline: Instant::now() + SCAN_BUDGET,
        entries: 0,
        limit,
    };
    budget.charge()?;
    // Explicit fixed-prefix symlink directories are supported. Dynamically discovered
    // symlink directories below this point are never traversed or silently ignored.
    let base_metadata = match std::fs::metadata(&search.base) {
        Ok(metadata) => metadata,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(&search.base).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(vec![]);
        }
        Err(error) => return Err(format!("{}: {error}", search.base.display())),
    };
    if search.segments.is_empty() {
        if !base_metadata.is_file() {
            return Err(format!("{} is not a regular file", search.base.display()));
        }
        return Ok(vec![search.base]);
    }
    if !base_metadata.is_dir() {
        return Err(format!("{} is not a directory", search.base.display()));
    }
    let mut pending = vec![(search.base.clone(), 0usize, true)];
    let mut visited = BTreeSet::new();
    let mut matches = BTreeSet::new();
    while let Some((path, index, discovered)) = pending.pop() {
        budget.charge()?;
        if !visited.insert((path.clone(), index)) {
            continue;
        }
        let metadata = match if path == search.base {
            std::fs::metadata(&path)
        } else {
            std::fs::symlink_metadata(&path)
        } {
            Ok(metadata) => metadata,
            Err(error) if !discovered && error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if index == search.segments.len() {
            if !metadata.is_file() {
                return Err(format!("matched path {} is not a regular file", path.display()));
            }
            matches.insert(path);
            if matches.len() >= 2 {
                break;
            }
            continue;
        }
        if metadata.file_type().is_symlink() {
            return Err(format!("matching directory symlink {} cannot be traversed safely", path.display()));
        }
        if !metadata.is_dir() {
            continue;
        }
        let segment = &search.segments[index];
        if segment.recursive {
            push(&mut pending, (path.clone(), index + 1, discovered))?;
        } else if let Some(literal) = &segment.literal {
            push(&mut pending, (path.join(literal), index + 1, false))?;
            continue;
        }
        let entries = std::fs::read_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for entry in entries {
            budget.charge()?;
            let entry = entry.map_err(|e| format!("{}: {e}", path.display()))?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| format!("{} contains a non-UTF-8 directory entry", path.display()))?;
            if !segment.recursive && !segment.pattern.matches_with(name, options()) {
                continue;
            }
            let kind = entry.file_type().map_err(|e| format!("{}: {e}", entry.path().display()))?;
            if segment.recursive {
                if kind.is_symlink() {
                    let resolved = std::fs::metadata(entry.path()).map_err(|e| format!("{}: {e}", entry.path().display()))?;
                    if resolved.is_dir() {
                        return Err(format!("matching directory symlink {} cannot be traversed safely", entry.path().display()));
                    }
                } else if kind.is_dir() {
                    push(&mut pending, (entry.path(), index, true))?;
                }
            } else if index + 1 == search.segments.len() {
                if !kind.is_file() {
                    return Err(format!("matched path {} is not a regular file", entry.path().display()));
                }
                matches.insert(entry.path());
                if matches.len() >= 2 {
                    return Ok(matches.into_iter().collect());
                }
            } else if kind.is_dir() || kind.is_symlink() {
                push(&mut pending, (entry.path(), index + 1, true))?;
            }
        }
    }
    Ok(matches.into_iter().collect())
}

fn push(pending: &mut Vec<(PathBuf, usize, bool)>, item: (PathBuf, usize, bool)) -> Result<(), String> {
    if pending.len() >= MAX_PENDING {
        return Err("scan pending-path limit exceeded".into());
    }
    pending.push(item);
    Ok(())
}

fn options() -> MatchOptions {
    MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}

#[cfg(test)]
#[path = "pattern_tests.rs"]
mod tests;
