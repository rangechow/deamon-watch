use super::gate::{ERR_FD, GATE_FD, GATE_SUBCOMMAND, GateHandle, pipe_cloexec};
use crate::config::CommandSpec;
use crate::platform::{self, OsIdentity, ProcLookup};
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StdioMode {
    /// stdin null, stdout/stderr piped
    Piped,
    /// stdin null, stdout/stderr null
    Null,
}

pub struct Prepared {
    pub child: tokio::process::Child,
    pub pid: i32,
    pub identity: Option<OsIdentity>,
    pub gate: GateHandle,
    err_r: Option<OwnedFd>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttemptResult {
    /// exec succeeded (error pipe reached EOF without data)
    Began,
    ExecFailed(String),
    /// runner exited without exec (gate closed)
    NotExecuted,
    Unknown(String),
}

impl Prepared {
    /// After a successful release, find out whether exec began.
    pub async fn attempt_result(&mut self) -> AttemptResult {
        let Some(fd) = self.err_r.take() else {
            return AttemptResult::Unknown("no error channel".into());
        };
        let file = std::fs::File::from(fd);
        let r = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut f = file;
            let mut s = String::new();
            let _ = f.read_to_string(&mut s);
            s
        })
        .await;
        match r {
            Ok(s) if s.is_empty() => AttemptResult::Began,
            Ok(s) => AttemptResult::ExecFailed(s),
            Err(e) => AttemptResult::Unknown(e.to_string()),
        }
    }
}

/// The `dw` executable used for the gate runner. `DW_EXE` overrides it (in-process tests,
/// where the current executable is a test harness rather than `dw`).
/// In-process override of the gate runner executable (tests embedding the manager).
pub static GATE_EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn self_exe() -> PathBuf {
    if let Some(p) = GATE_EXE.get() {
        return p.clone();
    }
    if let Ok(p) = std::env::var("DW_EXE")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dw"))
}

/// Prepare a gated executor (runner waiting for release). Its own process group is
/// created so the whole executor scope can be signalled.
pub fn prepare(spec: &CommandSpec, extra_env: &BTreeMap<String, String>, stdio: StdioMode) -> std::io::Result<Prepared> {
    let (gate_r, gate_w) = pipe_cloexec()?;
    let (err_r, err_w) = pipe_cloexec()?;
    let mut cmd = tokio::process::Command::new(self_exe());
    cmd.arg(GATE_SUBCOMMAND).arg("--").args(&spec.argv);
    cmd.current_dir(&spec.cwd);
    cmd.env_clear();
    cmd.envs(&spec.env);
    cmd.envs(extra_env);
    cmd.stdin(Stdio::null());
    match stdio {
        StdioMode::Piped => {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
        StdioMode::Null => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    cmd.kill_on_drop(false);
    let gr = gate_r.as_raw_fd();
    let ew = err_w.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            // Only async-signal-safe calls here.
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Move both above the target numbers first so dup2 never aliases them
            // (dup2(fd, fd) would also keep CLOEXEC set).
            let g2 = libc::fcntl(gr, libc::F_DUPFD_CLOEXEC, 10);
            let e2 = libc::fcntl(ew, libc::F_DUPFD_CLOEXEC, 10);
            if g2 < 0 || e2 < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::dup2(g2, GATE_FD) < 0 || libc::dup2(e2, ERR_FD) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(g2);
            libc::close(e2);
            // dup2 to a different number clears CLOEXEC on the new descriptors.
            // reset signal mask & dispositions that tokio may have changed
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            Ok(())
        });
    }
    let child = super::with_spawn_guard(|| cmd.spawn())?;
    drop(gate_r);
    drop(err_w);
    let pid = child.id().map(|p| p as i32).unwrap_or(0);
    let identity = match platform::proc_lookup(pid) {
        ProcLookup::Found(p) => Some(p.identity),
        _ => None,
    };
    Ok(Prepared {
        child,
        pid,
        identity,
        gate: GateHandle { fd: Some(gate_w) },
        err_r: Some(err_r),
    })
}
