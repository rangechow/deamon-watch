use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

// Locks

/// An exclusive advisory lock on a stable file (never deleted or replaced).
#[derive(Debug)]
pub struct FileLock {
    fd: OwnedFd,
    pub path: PathBuf,
}

impl FileLock {
    pub(super) fn from_locked(file: std::fs::File, path: PathBuf) -> Self {
        Self { fd: file.into(), path }
    }
    /// Try to take an exclusive non-blocking flock. Returns Ok(None) when held elsewhere.
    pub fn try_acquire(path: &Path) -> std::io::Result<Option<FileLock>> {
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o644)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        let fd: OwnedFd = f.into();
        let r = unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if r != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Ok(None);
            }
            return Err(e);
        }
        Ok(Some(FileLock { fd, path: path.to_path_buf() }))
    }

    /// Adopt an inherited lock fd (controlled exec handoff). Verifies inode identity
    /// and that we still hold the lock, then restores CLOEXEC.
    pub fn adopt(raw: RawFd, path: &Path) -> std::io::Result<FileLock> {
        use std::os::fd::FromRawFd;
        use std::os::unix::fs::MetadataExt;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(raw, &mut st) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let md = std::fs::metadata(path)?;
        // libc's inode/device integer types vary across target ABIs. MetadataExt
        // exposes both as u64, so normalize the libc values before comparing.
        #[allow(clippy::unnecessary_cast)]
        if md.ino() != st.st_ino as u64 || md.dev() != st.st_dev as u64 {
            return Err(std::io::Error::other("inherited lock fd does not match lock file"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // flock is held by the open file description; re-asserting is a no-op if we own it.
        if unsafe { libc::flock(raw, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::other("inherited lock is not held"));
        }
        set_cloexec(raw, true)?;
        Ok(FileLock { fd, path: path.to_path_buf() })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

pub fn set_cloexec(fd: RawFd, on: bool) -> std::io::Result<()> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let nf = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
        if libc::fcntl(fd, libc::F_SETFD, nf) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Is the lock currently held by someone (probe without keeping it)?
pub fn lock_held(path: &Path) -> std::io::Result<bool> {
    match FileLock::try_acquire(path)? {
        Some(_l) => Ok(false),
        None => Ok(true),
    }
}
