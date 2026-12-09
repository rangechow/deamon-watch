//! Machine/container-wide manager lease, independent of configuration and deployment root.

use super::FileLock;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Fixed OS location. Linux PID namespaces distinguish independent containers even when
/// they share /tmp; neither DW_ROOT nor the caller's TMPDIR can change this anchor.
pub fn domain_lock_path() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let name = {
        let ns = std::fs::metadata("/proc/self/ns/pid")?;
        format!("deamon-watch-manager-{}-{}.lock", ns.dev(), ns.ino())
    };
    #[cfg(not(target_os = "linux"))]
    let name = "deamon-watch-manager.lock".to_string();
    Ok(Path::new("/tmp").join(name))
}

fn verify_anchor(file: &std::fs::File, path: &Path) -> std::io::Result<()> {
    let fd = file.metadata()?;
    let named = std::fs::symlink_metadata(path)?;
    if !fd.is_file() || fd.nlink() != 1 || !named.is_file() || fd.ino() != named.ino() || fd.dev() != named.dev() {
        return Err(std::io::Error::other("manager domain lock is not a stable regular file"));
    }
    Ok(())
}

fn open_anchor(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    match opts.create_new(true).mode(0o666).open(path) {
        Ok(f) => {
            // Every local user participates in the same advisory lock. Actual control is
            // still authorized by the manager's socket credentials, never by this record.
            f.set_permissions(std::fs::Permissions::from_mode(0o666))?;
            Ok(f)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(path)?;
            verify_anchor(&f, path)?;
            Ok(f)
        }
        Err(e) => Err(e),
    }
}

/// A held lease. The file is never renamed or removed, including on clean shutdown.
pub struct DomainLease {
    // Field drop order is significant: stop and unlink discovery while the flock is held.
    _discovery: super::domain_discovery::DiscoveryServer,
    lock: FileLock,
}

impl DomainLease {
    pub fn acquire(root: &Path, inherited: Option<i32>) -> std::io::Result<Option<Self>> {
        let path = domain_lock_path()?;
        let lock = if let Some(fd) = inherited {
            FileLock::adopt(fd, &path)?
        } else {
            let file = open_anchor(&path)?;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                    return Ok(None);
                }
                return Err(e);
            }
            verify_anchor(&file, &path)?;
            FileLock::from_locked(file, path)
        };
        // Write through a duplicate of the locked descriptor, never reopen/replace its inode.
        let fd = unsafe { libc::dup(lock.raw_fd()) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        use std::os::fd::FromRawFd;
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        super::set_cloexec(fd, true)?;
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&serde_json::to_vec(root)?)?;
        file.sync_all()?;
        let discovery = super::domain_discovery::DiscoveryServer::start(root)?;
        Ok(Some(Self { _discovery: discovery, lock }))
    }

    pub fn raw_fd(&self) -> i32 {
        self.lock.raw_fd()
    }
}

#[derive(Debug)]
pub enum DomainOwner {
    Idle,
    Busy(Option<super::DomainDiscovery>),
}

/// Discovery only. A busy lease without a readable record is still occupied.
pub fn domain_owner() -> std::io::Result<DomainOwner> {
    let path = domain_lock_path()?;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(DomainOwner::Idle),
        Err(e) => return Err(e),
    };
    verify_anchor(&file, &path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(DomainOwner::Idle);
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() != Some(libc::EWOULDBLOCK) {
        return Err(e);
    }
    // The 0666 anchor contents are diagnostics only: another local uid can edit them.
    match super::domain_discovery::read(&super::domain_discovery_path()?) {
        Ok(record) => Ok(DomainOwner::Busy(Some(record))),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => Ok(DomainOwner::Busy(None)),
        Err(e) => Err(std::io::Error::other(format!("cannot authenticate the occupied domain's discovery entry: {e}"))),
    }
}
