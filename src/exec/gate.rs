use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub const GATE_FD: RawFd = 3;

pub const ERR_FD: RawFd = 4;

pub const GATE_SUBCOMMAND: &str = "__gate";

/// Entry point of the gate runner (`dw __gate -- argv...`). Never returns on success.
pub fn gate_main(argv: &[String]) -> ! {
    // Wait for the release byte. EOF/err → do not execute.
    let mut b = [0u8; 1];
    let n = loop {
        let r = unsafe { libc::read(GATE_FD, b.as_mut_ptr() as *mut libc::c_void, 1) };
        if r < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break r;
    };
    if n != 1 || b[0] != b'G' {
        std::process::exit(125);
    }
    unsafe {
        libc::close(GATE_FD);
        // err fd closes on successful exec
        let fl = libc::fcntl(ERR_FD, libc::F_GETFD);
        libc::fcntl(ERR_FD, libc::F_SETFD, fl | libc::FD_CLOEXEC);
    }
    if argv.is_empty() {
        write_err("empty argv");
        std::process::exit(127);
    }
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&argv[0]).args(&argv[1..]).exec();
    write_err(&format!("exec {}: {err}", argv[0]));
    std::process::exit(127);
}

fn write_err(msg: &str) {
    let b = msg.as_bytes();
    unsafe {
        libc::write(ERR_FD, b.as_ptr() as *const libc::c_void, b.len());
    }
}

// Systems without pipe2 must exclude just the short descriptor setup from
// concurrent child creation. Multiple spawns are still allowed in parallel.
#[cfg(not(target_os = "linux"))]
static PIPE_SETUP: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(crate) fn with_spawn_guard<T>(spawn: impl FnOnce() -> T) -> T {
    #[cfg(not(target_os = "linux"))]
    let _guard = PIPE_SETUP.read().unwrap_or_else(|e| e.into_inner());
    spawn()
}

pub(super) fn pipe_cloexec() -> std::io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(not(target_os = "linux"))]
    let _guard = PIPE_SETUP.write().unwrap_or_else(|e| e.into_inner());
    let mut fds = [0 as libc::c_int; 2];
    // A sibling fork between pipe() and F_SETFD could keep the exec-error
    // writer open for the sibling's entire lifetime, preventing startup EOF.
    #[cfg(target_os = "linux")]
    let status = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let status = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    #[cfg(not(target_os = "linux"))]
    {
        crate::platform::set_cloexec(r.as_raw_fd(), true)?;
        crate::platform::set_cloexec(w.as_raw_fd(), true)?;
    }
    Ok((r, w))
}

/// The unique release handle for one prepared executor.
#[derive(Debug)]
pub struct GateHandle {
    pub(super) fd: Option<OwnedFd>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Release {
    Released,
    Deferred,
    NotReleased(String),
    Unknown(String),
}

impl GateHandle {
    /// Single non-blocking release write. Must be called from a short synchronous section
    /// where all permit conditions were just checked.
    pub fn try_release(&mut self) -> Release {
        let Some(fd) = self.fd.as_ref() else {
            return Release::NotReleased("already consumed".into());
        };
        let raw = fd.as_raw_fd();
        unsafe {
            let fl = libc::fcntl(raw, libc::F_GETFL);
            libc::fcntl(raw, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let b = *b"G";
        let r = unsafe { libc::write(raw, b.as_ptr() as *const libc::c_void, 1) };
        if r == 1 {
            self.fd = None;
            return Release::Released;
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EAGAIN) | Some(libc::EINTR) => Release::Deferred,
            Some(libc::EPIPE) => {
                self.fd = None;
                Release::NotReleased("runner gone".into())
            }
            _ => Release::Unknown(e.to_string()),
        }
    }
    /// Drop without releasing: the runner reads EOF and exits without executing.
    pub fn abandon(&mut self) {
        self.fd = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neither_end_of_a_gate_pipe_survives_an_unrelated_exec() {
        let (read, write) = pipe_cloexec().unwrap();
        for end in [read, write] {
            let flags = unsafe { libc::fcntl(end.as_raw_fd(), libc::F_GETFD) };
            assert!(flags >= 0);
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }
    }
}
