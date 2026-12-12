//! Read-only machine/container discovery authenticated by Unix socket peer credentials.
//! The writable flock anchor is deliberately not a routing source.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const MAX_RECORD: usize = 16 * 1024;
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const ACCEPT_POLL: Duration = Duration::from_millis(5);
const ACCEPT_RETRY_MAX: Duration = Duration::from_millis(100);
const ACK: u8 = 0x06;

fn context(operation: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{operation}: {error}"))
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainDiscovery {
    pub root: PathBuf,
    pub pid: i32,
    pub uid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub pid: i32,
    pub uid: u32,
}

/// Credentials are captured by the kernel for this connection, never read from a file.
pub fn socket_peer(fd: RawFd) -> io::Result<PeerIdentity> {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut size = std::mem::size_of_val(&cred) as libc::socklen_t;
        if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut size) != 0 {
            return Err(context("getsockopt(SO_PEERCRED)", io::Error::last_os_error()));
        }
        if size as usize != std::mem::size_of_val(&cred) || cred.pid <= 0 || cred.uid == u32::MAX {
            return Err(io::Error::other("Unix socket peer credentials are unavailable"));
        }
        Ok(PeerIdentity { pid: cred.pid, uid: cred.uid })
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut pid: libc::pid_t = 0;
        let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
        let (mut uid, mut gid) = (u32::MAX, u32::MAX);
        if libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEEREPID, (&mut pid as *mut libc::pid_t).cast(), &mut size) != 0 {
            return Err(context("getsockopt(LOCAL_PEEREPID)", io::Error::last_os_error()));
        }
        if libc::getpeereid(fd, &mut uid, &mut gid) != 0 {
            return Err(context("getpeereid", io::Error::last_os_error()));
        }
        if size as usize != std::mem::size_of_val(&pid) || pid <= 0 || uid == u32::MAX {
            return Err(io::Error::other("Unix socket peer credentials are unavailable"));
        }
        Ok(PeerIdentity { pid, uid })
    }
}

pub fn domain_discovery_path() -> io::Result<PathBuf> {
    Ok(super::domain::domain_lock_path()?.with_extension("discover.sock"))
}

fn socket_metadata(path: &Path) -> io::Result<std::fs::Metadata> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() || metadata.nlink() != 1 {
        return Err(io::Error::other(format!("{} is not a stable discovery socket", path.display())));
    }
    Ok(metadata)
}

fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Nonblocking connect plus a bounded poll avoids waiting forever on a full local backlog.
fn connect(path: &Path) -> io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.contains(&0) || bytes.len() >= address.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "discovery socket path is too long or contains NUL"));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    let length = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as u8;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(context("socket(AF_UNIX)", io::Error::last_os_error()));
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    super::set_cloexec(fd, true).map_err(|e| context("discovery set_cloexec", e))?;
    stream.set_nonblocking(true).map_err(|e| context("discovery set_nonblocking(true)", e))?;
    let connected = unsafe { libc::connect(fd, (&address as *const libc::sockaddr_un).cast(), length) };
    if connected != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(context("connect(discovery)", error));
        }
        let until = Instant::now() + IO_TIMEOUT;
        loop {
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let left = until.saturating_duration_since(Instant::now()).as_millis();
            if left == 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "discovery connect timed out"));
            }
            let ready = unsafe { libc::poll(&mut poll, 1, left as i32) };
            if ready == 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "discovery connect timed out"));
            }
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(context("poll(discovery connect)", error));
            }
            let mut error = 0i32;
            let mut size = std::mem::size_of_val(&error) as libc::socklen_t;
            if unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_ERROR, (&mut error as *mut i32).cast(), &mut size) } != 0 {
                return Err(context("getsockopt(SO_ERROR)", io::Error::last_os_error()));
            }
            if error != 0 {
                return Err(context("discovery connect completion", io::Error::from_raw_os_error(error)));
            }
            break;
        }
    }
    stream.set_nonblocking(false).map_err(|e| context("discovery set_nonblocking(false)", e))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|e| context("discovery set_read_timeout", e))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|e| context("discovery set_write_timeout", e))?;
    Ok(stream)
}

pub(super) fn read(path: &Path) -> io::Result<DomainDiscovery> {
    let before = socket_metadata(path)?;
    let mut stream = connect(path)?;
    let mut bytes = vec![];
    let until = Instant::now() + IO_TIMEOUT;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "discovery response timed out"));
        }
        stream.set_read_timeout(Some(left)).map_err(|e| context("discovery frame read timeout", e))?;
        let mut chunk = [0u8; 4096];
        let count = stream.read(&mut chunk).map_err(|e| context("read(discovery frame)", e))?;
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "discovery peer closed before completing its frame",
            ));
        }
        if bytes.len() + count > MAX_RECORD {
            return Err(io::Error::other("discovery response exceeds its limit"));
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(newline) = bytes.iter().position(|b| *b == b'\n') {
            if newline + 1 != bytes.len() {
                return Err(io::Error::other("trailing bytes after discovery frame"));
            }
            bytes.pop();
            break;
        }
    }
    // Darwin can discard LOCAL_PEEREPID when the peer closes. Receiving a complete frame
    // establishes that accept() ran, and the server stays open until this verification ACK.
    let peer = socket_peer(stream.as_raw_fd())?;
    let after = socket_metadata(path)?;
    if !same_inode(&before, &after) || before.uid() != peer.uid {
        return Err(io::Error::other("discovery socket changed or its owner does not match its kernel peer"));
    }
    let record: DomainDiscovery = serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if record.pid != peer.pid || record.uid != peer.uid || !record.root.is_absolute() {
        return Err(io::Error::other("discovery response does not match the kernel-authenticated manager PID/UID"));
    }
    stream.write_all(&[ACK]).map_err(|e| context("write(discovery verification ACK)", e))?;
    Ok(record)
}

fn serve_record(mut stream: UnixStream, payload: &[u8]) -> io::Result<()> {
    // Darwin accept() inherits the listener's nonblocking flag. Timeouts do not make a
    // nonblocking read wait, so clear it before waiting for the authentication ACK.
    stream
        .set_nonblocking(false)
        .map_err(|e| context("discovery server set_nonblocking(false)", e))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|e| context("discovery server write timeout", e))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|e| context("discovery server ACK timeout", e))?;
    stream.write_all(payload).map_err(|e| context("write(discovery record)", e))?;
    stream.write_all(b"\n").map_err(|e| context("write(discovery frame delimiter)", e))?;
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack).map_err(|e| context("read(discovery verification ACK)", e))?;
    if ack[0] != ACK {
        return Err(io::Error::other("invalid discovery verification ACK"));
    }
    Ok(())
}

fn serve_connections(stop: &AtomicBool, payload: &[u8], mut accept: impl FnMut() -> io::Result<UnixStream>) {
    let mut retry = ACCEPT_POLL;
    while !stop.load(Ordering::Acquire) {
        match accept() {
            Ok(stream) => {
                let _ = serve_record(stream, payload);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::park_timeout(ACCEPT_POLL),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if !matches!(
                    e.raw_os_error(),
                    Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM | libc::ECONNABORTED)
                ) {
                    break;
                }
                // Keep the authenticated listener alive across resource pressure.
                // DiscoveryServer::drop can unpark either wait immediately.
                std::thread::park_timeout(retry);
                retry = (retry * 2).min(ACCEPT_RETRY_MAX);
                continue;
            }
        }
        retry = ACCEPT_POLL;
    }
}

pub(super) struct DiscoveryServer {
    _entry: SocketEntry,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

struct SocketEntry {
    path: PathBuf,
    inode: std::fs::Metadata,
}

impl Drop for SocketEntry {
    fn drop(&mut self) {
        if let Ok(current) = socket_metadata(&self.path)
            && same_inode(&self.inode, &current)
            && let Err(error) = std::fs::remove_file(&self.path)
        {
            eprintln!(
                "[discovery] cannot remove {}: {error}; future managers must not bypass this stale entry",
                self.path.display()
            );
        }
    }
}

impl DiscoveryServer {
    /// Called only while holding the fixed domain flock. A live entry is never replaced.
    pub(super) fn start(root: &Path) -> io::Result<Self> {
        let path = domain_discovery_path()?;
        let parent = std::fs::metadata(path.parent().expect("fixed absolute socket path"))?;
        if !parent.is_dir() || parent.uid() != 0 || (parent.mode() & 0o022 != 0 && parent.mode() & 0o1000 == 0) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "fixed discovery directory must be root-owned and protect entries with the sticky bit",
            ));
        }
        let record = DomainDiscovery {
            root: root.canonicalize()?,
            pid: std::process::id() as i32,
            uid: super::current_uid(),
        };
        let payload = serde_json::to_vec(&record)?;
        if payload.len() + 1 > MAX_RECORD {
            return Err(io::Error::other("deployment root is too large for discovery"));
        }
        match socket_metadata(&path) {
            Ok(existing) => {
                if existing.uid() != record.uid {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "discovery socket {} belongs to uid {}; its owner must remove the stale entry before this uid can start",
                            path.display(),
                            existing.uid()
                        ),
                    ));
                }
                match connect(&path) {
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::AddrInUse,
                            "the fixed discovery socket is still active; refusing to replace it",
                        ));
                    }
                    Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => {}
                    Err(e) => return Err(io::Error::other(format!("cannot establish that the discovery socket is stale: {e}"))),
                }
                match socket_metadata(&path) {
                    Ok(current) => {
                        if !same_inode(&existing, &current) {
                            return Err(io::Error::other("discovery socket changed during stale-entry verification"));
                        }
                        std::fs::remove_file(&path)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&path)?;
        let inode = socket_metadata(&path)?;
        let entry = SocketEntry { path: path.clone(), inode };
        // Any local user may discover the manager; service control keeps its existing auth.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
        super::set_cloexec(listener.as_raw_fd(), true)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let worker = std::thread::Builder::new().name("dw-domain-discovery".into()).spawn(move || {
            serve_connections(&stop2, &payload, || listener.accept().map(|(stream, _)| stream));
        })?;
        Ok(Self {
            _entry: entry,
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for DiscoveryServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
        // SocketEntry unlinks our inode next; DomainLease drops its flock only afterwards.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_recovers_after_accept_exhausts_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("pressure.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let record = DomainDiscovery {
            root: dir.path().to_path_buf(),
            pid: std::process::id() as i32,
            uid: super::super::current_uid(),
        };
        let payload = serde_json::to_vec(&record).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let token = stop.clone();
        let worker = std::thread::spawn(move || {
            // Inject transient failures without lowering this test process's FD limit.
            let mut faults = [libc::EMFILE, libc::ENFILE].into_iter();
            serve_connections(&token, &payload, || match faults.next() {
                Some(errno) => Err(io::Error::from_raw_os_error(errno)),
                None => listener.accept().map(|(stream, _)| stream),
            });
        });
        let result = read(&socket);
        stop.store(true, Ordering::Release);
        worker.thread().unpark();
        worker.join().unwrap();
        let found = result.unwrap();
        assert_eq!(found.root, record.root);
        assert_eq!(found.pid, record.pid);
        assert_eq!(found.uid, record.uid);
    }

    #[test]
    fn authenticated_discovery_round_trips_keep_peer_open_until_verification() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("roundtrip.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let record = DomainDiscovery {
            root: dir.path().to_path_buf(),
            pid: std::process::id() as i32,
            uid: super::super::current_uid(),
        };
        let expected_root = record.root.clone();
        let worker = std::thread::spawn(move || {
            let payload = serde_json::to_vec(&record).unwrap();
            for _ in 0..100 {
                let (stream, _) = listener.accept().unwrap();
                stream.set_nonblocking(true).unwrap();
                serve_record(stream, &payload).unwrap();
            }
        });
        for _ in 0..100 {
            let found = read(&socket).unwrap();
            assert_eq!(found.root, expected_root);
            assert_eq!(found.pid, std::process::id() as i32);
            assert_eq!(found.uid, super::super::current_uid());
        }
        worker.join().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_peer_credentials_are_available_before_accept_without_sending_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("accept.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let stream = connect(&socket).unwrap();
        let before_accept = socket_peer(stream.as_raw_fd());
        let (_accepted, _) = listener.accept().unwrap();
        let after_accept = socket_peer(stream.as_raw_fd()).unwrap();
        eprintln!("Darwin peer credentials: before accept={before_accept:?}; after accept={after_accept:?}");
        assert_eq!(before_accept.unwrap(), after_accept);
        assert_eq!(after_accept.pid, std::process::id() as i32);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_peer_credentials_before_and_after_peer_close() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("closed.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (close_tx, close_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            close_rx.recv().unwrap();
            drop(stream);
        });
        let stream = connect(&socket).unwrap();
        accepted_rx.recv().unwrap();
        let before = socket_peer(stream.as_raw_fd()).unwrap();
        assert_eq!(before.pid, std::process::id() as i32);
        close_tx.send(()).unwrap();
        worker.join().unwrap();
        let after = socket_peer(stream.as_raw_fd());
        eprintln!("Darwin peer credentials: before close={before:?}; after close={after:?}");
        // Kernels that retain credentials are also safe; discovery never relies on that
        // behavior. On affected Darwin kernels the second query returns EINVAL.
        if let Ok(after) = after {
            assert_eq!(after, before);
        }
    }

    #[test]
    fn discovery_requires_kernel_peer_identity_not_only_valid_json() {
        for wrong in ["pid", "uid"] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("d.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let mut record = DomainDiscovery {
                root: dir.path().to_path_buf(),
                pid: std::process::id() as i32,
                uid: super::super::current_uid(),
            };
            if wrong == "pid" {
                record.pid += 1;
            } else {
                record.uid ^= 1;
            }
            let worker = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let _ = serve_record(stream, &serde_json::to_vec(&record).unwrap());
            });
            let error = read(&socket).unwrap_err();
            assert!(error.to_string().contains("kernel-authenticated"), "{error}");
            worker.join().unwrap();
        }
    }

    #[test]
    fn discovery_has_an_overall_deadline_even_when_peer_dribbles_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("slow.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for _ in 0..100 {
                if stream.write_all(b" ").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        assert!(read(&socket).is_err());
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "a peer cannot extend the total deadline by sending one byte at a time"
        );
        worker.join().unwrap();
    }
}
