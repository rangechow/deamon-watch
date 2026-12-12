//! Process-wide limits for long-lived log descriptors. Persistence has its own
//! share so a burst of tail reads cannot evict every output writer.

use std::io;
use std::os::fd::AsRawFd;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PRESSURE_WINDOW: Duration = Duration::from_secs(2);
pub(crate) const MAX_OPEN_PER_SOURCE: usize = 128;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Limits {
    pub soft_limit: usize,
    pub reader_limit: usize,
    pub writer_limit: usize,
}

impl Limits {
    fn new(soft_limit: usize) -> Self {
        // Leave at least half for pipes, sockets, checks, storage and short-lived scans.
        let writer_limit = (soft_limit / 8).min(64);
        let reader_limit = (soft_limit / 2 - writer_limit).min(1024);
        Self {
            soft_limit,
            reader_limit,
            writer_limit,
        }
    }
}

pub(crate) fn limits() -> Limits {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit initializes the supplied writable structure on success.
    let soft = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
        usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX)
    } else {
        64
    };
    Limits::new(soft)
}

#[derive(Default)]
struct Usage {
    readers: usize,
    writers: usize,
    pressure: Option<Instant>,
}

impl Usage {
    fn pressured(&self) -> bool {
        self.pressure.is_some_and(|since| since.elapsed() < PRESSURE_WINDOW)
    }
}

static USAGE: std::sync::LazyLock<Mutex<Usage>> = std::sync::LazyLock::new(Mutex::default);

#[derive(Debug)]
pub(crate) struct Permit(Kind);

#[derive(Debug)]
enum Kind {
    Reader,
    Writer,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut usage = USAGE.lock().unwrap();
        match self.0 {
            Kind::Reader => usage.readers -= 1,
            Kind::Writer => usage.writers -= 1,
        }
    }
}

pub(crate) fn try_acquire() -> Option<Permit> {
    let limit = limits().reader_limit;
    let mut usage = USAGE.lock().unwrap();
    if usage.readers >= limit {
        usage.pressure = Some(Instant::now());
        return None;
    }
    usage.readers += 1;
    Some(Permit(Kind::Reader))
}

pub(super) fn try_writer() -> Option<Permit> {
    let limit = limits().writer_limit;
    let mut usage = USAGE.lock().unwrap();
    if usage.writers >= limit {
        return None;
    }
    usage.writers += 1;
    Some(Permit(Kind::Writer))
}

/// Unix open returns the lowest unused descriptor. If unrelated work already
/// occupies most slots, relinquish the new file before reaching EMFILE.
pub(crate) fn check_headroom(file: &impl AsRawFd) -> io::Result<()> {
    let soft = limits().soft_limit;
    if file.as_raw_fd() as usize >= soft - (soft / 8).min(32) {
        USAGE.lock().unwrap().pressure = Some(Instant::now());
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "reserving descriptors for manager control"));
    }
    Ok(())
}

pub(crate) fn exhausted(error: &io::Error) -> bool {
    let exhausted = matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) || error.kind() == io::ErrorKind::WouldBlock;
    if exhausted {
        USAGE.lock().unwrap().pressure = Some(Instant::now());
    }
    exhausted
}

pub(crate) fn under_pressure() -> bool {
    USAGE.lock().unwrap().pressured()
}

pub(crate) fn status() -> serde_json::Value {
    let limits = limits();
    let usage = USAGE.lock().unwrap();
    serde_json::json!({
        "soft_limit": limits.soft_limit,
        "reader_limit": limits.reader_limit,
        "writer_limit": limits.writer_limit,
        "readers": usage.readers,
        "writers": usage.writers,
        "pressure": usage.pressured(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_limits_reserve_non_log_capacity_and_bound_the_cache() {
        for soft in [0, 1, 32, 64, 256, 4096, usize::MAX] {
            let l = Limits::new(soft);
            assert!(l.reader_limit + l.writer_limit <= soft / 2);
            assert!(l.reader_limit <= 1024 && l.writer_limit <= 64);
        }
        let l = Limits::new(256);
        assert_eq!((l.reader_limit, l.writer_limit), (96, 32));
    }
}
