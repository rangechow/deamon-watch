//! Small shared helpers: ids, durations, time, hashing.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::Duration;

/// Generate a new random identifier with a readable prefix.
pub fn new_id(prefix: &str) -> String {
    let u = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &u[..20])
}

/// 128-bit random hex token (for request ids, nonces).
pub fn random_hex128() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn ms_to_rfc3339(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Parse durations like `250ms`, `5s`, `2m`, `1h`, `1h30m`. Bare integers are rejected
/// so that units are always explicit.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("empty duration".into());
    }
    let mut total: u128 = 0;
    let mut num = String::new();
    let mut chars = s.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let mut unit = String::from(c);
        while let Some(&n) = chars.peek() {
            if n.is_ascii_alphabetic() {
                unit.push(n);
                chars.next();
            } else {
                break;
            }
        }
        if num.is_empty() {
            return Err(format!("invalid duration '{s}'"));
        }
        let v: u128 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
        let mul: u128 = match unit.as_str() {
            "ms" => 1,
            "s" => 1000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return Err(format!("invalid duration unit '{unit}' in '{s}'")),
        };
        total = total.checked_add(v.checked_mul(mul).ok_or("duration overflow")?).ok_or("duration overflow")?;
        num.clear();
        any = true;
    }
    if !num.is_empty() || !any {
        return Err(format!("duration '{s}' needs a unit (ms, s, m, h, d)"));
    }
    if total > u64::MAX as u128 {
        return Err("duration overflow".into());
    }
    Ok(Duration::from_millis(total as u64))
}

pub fn fmt_duration_ms(ms: u64) -> String {
    if ms == 0 {
        return "0s".into();
    }
    if ms.is_multiple_of(3_600_000) {
        format!("{}h", ms / 3_600_000)
    } else if ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms}ms")
    }
}

/// Milliseconds wrapper serialized as integer milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct Millis(pub u64);

impl Millis {
    pub fn dur(self) -> Duration {
        Duration::from_millis(self.0)
    }
}

impl fmt::Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&fmt_duration_ms(self.0))
    }
}

/// Write `bytes` to `path` atomically: temp file in the same directory, fsync,
/// rename, fsync parent directory. Used for small auxiliary files.
pub fn atomic_write(path: &std::path::Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let tmp = dir.join(format!(".{}.tmp-{}", path.file_name().and_then(|s| s.to_str()).unwrap_or("f"), random_hex128()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        full_sync(&f)?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(dir)
}

/// fsync, using F_FULLFSYNC on macOS where plain fsync does not flush the drive cache.
pub fn full_sync(f: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_FULLFSYNC) };
        if r == 0 {
            return Ok(());
        }
        // Some filesystems do not support F_FULLFSYNC; fall back to fsync and report its result.
    }
    f.sync_all()
}

pub fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    let d = std::fs::File::open(dir)?;
    match d.sync_all() {
        Ok(()) => Ok(()),
        // macOS may return EINVAL/ENOTSUP for directory fsync on some filesystems; that is
        // not a silent success: report it unless it's the documented unsupported case.
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) && cfg!(target_os = "macos") => Ok(()),
        Err(e) => Err(e),
    }
}

/// Truncate a string to at most `max` bytes on a char boundary.
pub fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("250ms").unwrap().as_millis(), 250);
        assert_eq!(parse_duration("5s").unwrap().as_millis(), 5000);
        assert_eq!(parse_duration("1h30m").unwrap().as_millis(), 5_400_000);
        assert!(parse_duration("5").is_err());
        assert!(parse_duration("5x").is_err());
        assert!(parse_duration("").is_err());
        assert_eq!(fmt_duration_ms(1500), "1500ms");
        assert_eq!(fmt_duration_ms(120_000), "2m");
    }
}
