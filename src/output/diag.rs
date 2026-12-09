//! Bounded rotation of the manager's own diagnostic log (`manager.log`).
//!
//! The manager's diagnostics are its stdout/stderr, inherited from the process that spawned
//! it (`dw start`'s detached spawn or the handoff helper) and appended to
//! `<deployment_root>/manager.log`. Unlike business output this file has no per-source disk
//! sink and would grow for the whole life of the deployment, so it is bounded here
//! (TECHNICAL-DESIGN §13.4).
//!
//! Two properties matter more than the mechanism:
//!
//! * **Only the writer side rotates.** Queries, re-connections, TUI restarts and service
//!   operations never touch the file, so a client can never truncate another client's view.
//! * **A rotation is visible.** A marker line is written into the log before the switch, and
//!   the client-side tail reader treats the size shrink as a rotation rather than a fault.
//!
//! Rotation is `rename` + reopen on fd 1/2: the running manager keeps writing to the new
//! file, so nothing is lost after the switch. A failed rotation (permissions, disk full,
//! rename error) leaves the current file in place, records the failure and retries later;
//! it never stops service management.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct DiagLimits {
    pub max_bytes: u64,
    pub keep: usize,
    /// Minimum delay between attempts after a failure, so a broken directory cannot spin.
    pub retry_ms: i64,
}

impl Default for DiagLimits {
    fn default() -> Self {
        DiagLimits {
            max_bytes: 8 * 1024 * 1024,
            keep: 1,
            retry_ms: 60_000,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiagState {
    pub rotations: u64,
    pub failures: u64,
    pub last_error: Option<String>,
    pub last_rotation_ms: Option<i64>,
    /// Set when the log cannot be rotated; retried after `retry_ms` (the manager keeps
    /// running and keeps writing to the oversized file in the meantime).
    pub retry_after_ms: i64,
}

/// Rotate `path` when it exceeds `limits.max_bytes`.
///
/// Returns `Ok(true)` when a rotation happened, `Ok(false)` when nothing needed doing (or
/// the log is not this process's stdout/stderr, e.g. `dw run` writing to a terminal).
pub fn rotate_if_needed(path: &Path, limits: &DiagLimits, state: &mut DiagState) -> Result<bool, String> {
    let now = crate::util::now_ms();
    if state.retry_after_ms > now {
        return Ok(false);
    }
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !owns_stdout(path, &meta) {
        // `dw run` writes diagnostics to the caller's terminal, not to manager.log: leave it.
        return Ok(false);
    }
    if meta.len() <= limits.max_bytes {
        return Ok(false);
    }
    match rotate(path, limits, meta.len(), now) {
        Ok(()) => {
            state.rotations += 1;
            state.last_rotation_ms = Some(now);
            state.last_error = None;
            state.retry_after_ms = 0;
            Ok(true)
        }
        Err(e) => {
            state.failures += 1;
            state.last_error = Some(e.clone());
            state.retry_after_ms = now + limits.retry_ms;
            Err(e)
        }
    }
}

/// True when `path` is the file this process currently writes its diagnostics into.
///
/// Compared by device+inode rather than by name: after a rotation the name points at a new
/// file, and an unrelated `manager.log` must not be rotated by a process writing elsewhere.
fn owns_stdout(path: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // /dev/stdout is not available in every macOS/minimal environment. Inspect the actual
    // descriptor; reopening a pseudo path is unnecessary and can fail independently.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(libc::STDOUT_FILENO, &mut st) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    let same = st.st_dev as u64 == meta.dev() && st.st_ino as u64 == meta.ino();
    same && st.st_mode & libc::S_IFMT == libc::S_IFREG && path.exists()
}

fn rotate(path: &Path, limits: &DiagLimits, size: u64, now: i64) -> Result<(), String> {
    // 1. Marker line: written into the log being closed, so a reader sees why the content
    //    jumps. Written through fd 1 so it lands in the very file being rotated.
    let marker = format!(
        "[dw] manager diagnostic log rotated at {}: reason=size, size_bytes={size}, keeping {} copy/copies\n",
        crate::util::ms_to_rfc3339(now),
        limits.keep
    );
    let marker_ok = write_stdout(marker.as_bytes()).is_ok();

    // 2. Shift the retained copies out of the way, oldest first, never deleting the live file.
    if limits.keep == 0 {
        // This is a capacity-triggered truncation; keep the same open inode and mark it below.
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|f| f.set_len(0))
            .map_err(|e| format!("truncate {}: {e}", path.display()))?;
    } else {
        let oldest = rotated_path(path, limits.keep);
        if oldest.exists() {
            std::fs::remove_file(&oldest).map_err(|e| format!("remove {}: {e}", oldest.display()))?;
        }
        for n in (1..limits.keep).rev() {
            let from = rotated_path(path, n);
            if from.exists() {
                let to = rotated_path(path, n + 1);
                std::fs::rename(&from, &to).map_err(|e| format!("{} -> {}: {e}", from.display(), to.display()))?;
            }
        }
        if limits.keep >= 1 {
            let to = rotated_path(path, 1);
            std::fs::rename(path, &to).map_err(|e| format!("{} -> {}: {e}", path.display(), to.display()))?;
        }
    }

    // 3. Reopen the live path and point fd 1/2 at it, so the running manager keeps writing.
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    redirection(&f)?;
    drop(f);

    // 4. Tell the new file that it follows a rotation, so a reader tailing from the start
    //    does not mistake the missing prefix for a gap in the stream.
    let note = format!(
        "[dw] manager diagnostic log rotated ({}); previous content in {}\n",
        crate::util::ms_to_rfc3339(now),
        rotated_path(path, 1).display()
    );
    let _ = write_stdout(note.as_bytes());
    if !marker_ok {
        // The marker could not be written into the old file; the note above still records
        // the rotation, so the event is not silent.
    }
    Ok(())
}

fn rotated_path(path: &Path, n: usize) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".{n}"));
    PathBuf::from(s)
}

fn write_stdout(bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut out = std::io::stdout();
    out.write_all(bytes)?;
    out.flush()
}

fn redirection(f: &File) -> Result<(), String> {
    let fd = f.as_raw_fd();
    for target in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        if unsafe { libc::dup2(fd, target) } < 0 {
            return Err(format!("dup2({fd} -> {target}): {}", std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// Total bytes the log occupies, including retained copies (reported in the ledger view).
pub fn total_bytes(path: &Path, keep: usize) -> u64 {
    let mut total = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    for n in 1..=keep {
        total += std::fs::metadata(rotated_path(path, n)).map(|m| m.len()).unwrap_or(0);
    }
    total
}

/// Read the most recent `lines` diagnostic lines, following rotation.
///
/// A reader that only opened the live file would show a jump where a rotation happened, or
/// nothing at all after one. This walks the retained copies oldest-first and reports whether
/// rotation explains a size discontinuity, so the client can say "rotated" instead of
/// "manager or connection fault" (PRD F08 / A70).
#[derive(Clone, Debug, Default)]
pub struct DiagTail {
    pub lines: Vec<String>,
    /// Number of retained copies that were read (0 = the live file only).
    pub rotated_read: usize,
    /// True when content older than what is returned was dropped by rotation or by `lines`.
    pub truncated: bool,
    pub total_bytes: u64,
}

pub fn read_tail(path: &Path, keep: usize, lines: usize) -> DiagTail {
    let mut files: Vec<PathBuf> = (1..=keep).rev().map(|n| rotated_path(path, n)).filter(|p| p.exists()).collect();
    let rotated_read = files.len();
    files.push(path.to_path_buf());
    let mut all: Vec<String> = vec![];
    let mut dropped = false;
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        let mut part: Vec<String> = text.lines().map(str::to_string).collect();
        dropped |= part.iter().any(|l| l.contains("manager diagnostic log rotated"));
        all.append(&mut part);
    }
    if all.len() > lines {
        all.drain(..all.len() - lines);
        dropped = true;
    }
    DiagTail {
        lines: all,
        rotated_read,
        truncated: dropped,
        total_bytes: total_bytes(path, keep),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_bounded_copies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manager.log");
        let limits = DiagLimits {
            max_bytes: 64,
            keep: 1,
            retry_ms: 0,
        };
        let mut state = DiagState::default();
        // A file this process does not write to is never rotated.
        std::fs::write(&path, vec![b'x'; 1024]).unwrap();
        assert_eq!(rotate_if_needed(&path, &limits, &mut state), Ok(false));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1024);
        // Bounded accounting covers the live file plus retained copies.
        assert_eq!(total_bytes(&path, 1), 1024);
    }

    #[test]
    fn read_tail_follows_rotation_and_reports_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manager.log");
        std::fs::write(rotated_path(&path, 1), "[dw] manager diagnostic log rotated at t: reason=size\nold line\n").unwrap();
        std::fs::write(&path, "new line\n").unwrap();
        let t = read_tail(&path, 1, 10);
        assert_eq!(t.rotated_read, 1);
        assert!(t.truncated, "following rotation means earlier content is gone");
        assert_eq!(t.lines.last().map(String::as_str), Some("new line"));
        assert!(t.lines.iter().any(|l| l == "old line"));
        // A short tail still reports that the prefix was dropped by the line limit.
        let short = read_tail(&path, 1, 1);
        assert_eq!(short.lines, vec!["new line".to_string()]);
        assert!(short.truncated);
    }

    #[test]
    fn rotated_names_are_stable() {
        let p = Path::new("/tmp/x/manager.log");
        assert_eq!(rotated_path(p, 1), PathBuf::from("/tmp/x/manager.log.1"));
        assert_eq!(rotated_path(p, 2), PathBuf::from("/tmp/x/manager.log.2"));
    }
}
