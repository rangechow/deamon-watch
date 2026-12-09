//! Linux procfs process snapshots. Keep PID addressing and stat field layout in one place.

use super::process::{OsIdentity, ProcInfo, ProcLookup};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;

pub(super) struct Stat<'a> {
    pub comm: &'a [u8],
    pub state: u8,
    pub ppid: i32,
    pub pgid: i32,
    pub sid: i32,
    pub start_ticks: u64,
    pub user_ticks: u64,
    pub system_ticks: u64,
    pub rss_pages: i64,
}

impl Stat<'_> {
    pub(super) fn zombie(&self) -> bool {
        self.state == b'Z'
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
    std::str::from_utf8(field).ok()?.parse().ok()
}

fn words(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty())
}

pub(super) fn parse_stat(pid: i32, bytes: &[u8]) -> io::Result<Stat<'_>> {
    // comm can contain spaces, newlines, parentheses and arbitrary non-NUL bytes.
    let open = bytes.iter().position(|&c| c == b'(').ok_or_else(|| invalid("missing stat comm"))?;
    let close = bytes.iter().rposition(|&c| c == b')').ok_or_else(|| invalid("unclosed stat comm"))?;
    if close <= open || bytes[..open].strip_suffix(b" ").and_then(number::<i32>) != Some(pid) {
        return Err(invalid("invalid stat PID/comm"));
    }
    let rest = bytes[close + 1..].strip_prefix(b" ").ok_or_else(|| invalid("missing stat delimiter"))?;
    let mut fields = words(rest);
    // 0-based after comm: state=0, ppid=1, pgrp=2, session=3, tty_nr=4,
    // utime=11, stime=12, starttime=19, rss=21 (fields 14, 15, 22, 24 overall).
    let f: [&[u8]; 22] = std::array::from_fn(|_| fields.next().unwrap_or_default());
    let [state] = f[0] else { return Err(invalid("invalid stat state")) };
    if !state.is_ascii_alphabetic() {
        return Err(invalid("invalid stat state"));
    }
    let pid_field = |n: usize, reason| number::<i32>(f[n]).filter(|&n| n >= 0).ok_or_else(|| invalid(reason));
    Ok(Stat {
        comm: &bytes[open + 1..close],
        state: *state,
        ppid: pid_field(1, "invalid stat parent PID")?,
        pgid: pid_field(2, "invalid stat process group ID")?,
        sid: pid_field(3, "invalid stat session ID")?,
        start_ticks: number(f[19]).ok_or_else(|| invalid("invalid stat starttime"))?,
        user_ticks: number(f[11]).ok_or_else(|| invalid("invalid stat utime"))?,
        system_ticks: number(f[12]).ok_or_else(|| invalid("invalid stat stime"))?,
        rss_pages: number(f[21]).ok_or_else(|| invalid("invalid stat RSS"))?,
    })
}

fn status_field<'a>(bytes: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    bytes.split(|&c| c == b'\n').find_map(|line| line.strip_prefix(prefix))
}

fn same_pid_view(pid: i32, self_link: &[u8], status: &[u8]) -> bool {
    if number::<i32>(self_link) != Some(pid) || status_field(status, b"Tgid:").and_then(|ids| words(ids).next()).and_then(number::<i32>) != Some(pid) {
        return false;
    }
    // When present, NStgid lists IDs from the procfs mount's namespace down to the
    // task's current namespace. A numeric match alone could be coincidental.
    match status_field(status, b"NStgid:") {
        None => true, // not available on all 3.10 kernels
        Some(ids) => {
            let mut ids = words(ids);
            ids.next().and_then(number::<i32>) == Some(pid) && ids.next().is_none()
        }
    }
}

fn check_pid_view() -> io::Result<()> {
    let pid = std::process::id() as i32;
    let link = fs::read_link("/proc/self")?;
    let status = fs::read("/proc/self/status")?;
    if !same_pid_view(pid, link.as_os_str().as_encoded_bytes(), &status) {
        return Err(invalid("/proc PID namespace does not match the caller"));
    }
    if status_field(&status, b"NStgid:").is_none() {
        // Cross-check IDs from the mount against the syscall view on older kernels.
        // A race (e.g. reparenting while reading stat) errs on the side of Unknown.
        let self_stat = fs::read("/proc/self/stat")?;
        let s = parse_stat(pid, &self_stat)?;
        let (ppid, pgid, sid) = unsafe { (libc::getppid(), libc::getpgrp(), libc::getsid(0)) };
        if (s.ppid, s.pgid, s.sid) != (ppid, pgid, sid) {
            return Err(invalid("cannot confirm that /proc uses the caller's PID namespace"));
        }
    }
    Ok(())
}

struct ProcessDir(File);

impl ProcessDir {
    fn open(pid: i32) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(format!("/proc/{pid}"))
            .map(Self)
    }

    fn read(&self, name: &std::ffi::CStr) -> io::Result<Vec<u8>> {
        // Holding the directory FD keeps repeated reads associated with the same procfs
        // task, not with whoever happens to own the numeric PID after a reuse.
        let fd = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = Vec::new();
        unsafe { File::from_raw_fd(fd) }.read_to_end(&mut buf)?;
        Ok(buf)
    }
}

fn open_failure(pid: i32, error: io::Error, probe: impl FnOnce(i32) -> Option<i32>) -> ProcLookup {
    // hidepid=2 returns ENOENT for processes that do still exist. kill(0) is an
    // existence probe, not proof of identity; only ESRCH in the verified PID view
    // confirms absence. EPERM (and other errors) do not.
    if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) && probe(pid) == Some(libc::ESRCH) {
        ProcLookup::Absent
    } else {
        ProcLookup::Unknown(format!("cannot inspect /proc/{pid}: {error}"))
    }
}

fn inspect(pid: i32, dir: ProcessDir) -> io::Result<ProcInfo> {
    let first = dir.read(c"stat")?;
    let before = parse_stat(pid, &first)?;
    let status = dir.read(c"status")?;
    let uid = status_field(&status, b"Uid:")
        .and_then(|rest| words(rest).nth(1).and_then(number::<u32>))
        .ok_or_else(|| invalid("effective UID unavailable"))?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let boot_id = boot.trim();
    if boot_id.is_empty() {
        return Err(invalid("boot identity unavailable"));
    }
    let last = dir.read(c"stat")?;
    let after = parse_stat(pid, &last)?;
    if before.start_ticks != after.start_ticks {
        return Err(invalid("process birth identity changed during inspection"));
    }
    Ok(ProcInfo {
        pid,
        ppid: after.ppid,
        pgid: after.pgid,
        uid,
        zombie: after.zombie(),
        identity: OsIdentity::Linux {
            boot_id: boot_id.to_owned(),
            start_ticks: after.start_ticks.to_string(),
        },
        comm: String::from_utf8_lossy(after.comm).into_owned(),
    })
}

fn inspect_open_dir(pid: i32, dir: ProcessDir) -> ProcLookup {
    // An error after opening the task directory is a failed observation, not absence.
    match inspect(pid, dir) {
        Ok(info) => ProcLookup::Found(info),
        Err(error) => ProcLookup::Unknown(format!("cannot verify /proc/{pid}: {error}")),
    }
}

pub fn proc_lookup(pid: i32) -> ProcLookup {
    if pid <= 0 {
        return ProcLookup::Absent;
    }
    if let Err(error) = check_pid_view() {
        return ProcLookup::Unknown(format!("cannot verify procfs PID view: {error}"));
    }
    match ProcessDir::open(pid) {
        Ok(dir) => inspect_open_dir(pid, dir),
        Err(error) => open_failure(pid, error, |pid| {
            if unsafe { libc::kill(pid, 0) } == 0 {
                None
            } else {
                io::Error::last_os_error().raw_os_error()
            }
        }),
    }
}

pub(super) fn read_stat(pid: i32) -> io::Result<Vec<u8>> {
    check_pid_view()?;
    ProcessDir::open(pid)?.read(c"stat")
}

/// Best-effort `(pid, ppid, pgid, sid, zombie)` snapshot. `hidepid` and process churn may
/// omit entries. This can detect reported descendants, not prove others do not exist.
pub fn list_processes() -> Vec<(i32, i32, i32, i32, bool)> {
    if check_pid_view().is_err() {
        return vec![];
    }
    let Ok(entries) = fs::read_dir("/proc") else { return vec![] };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = number::<i32>(entry.file_name().as_encoded_bytes())?;
            let bytes = ProcessDir::open(pid).ok()?.read(c"stat").ok()?;
            let stat = parse_stat(pid, &bytes).ok()?;
            Some((pid, stat.ppid, stat.pgid, stat.sid, stat.zombie()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arbitrary_comm_and_correct_session_and_resource_fields() {
        let mut bytes = b"93 ((worker)\n\xff ) ".to_vec();
        bytes.extend_from_slice(b"Z 111 222 333 444 0 0 0 0 0 0 55 66 0 0 0 0 0 0 777 0 88\n");
        let s = parse_stat(93, &bytes).unwrap();
        assert_eq!(s.comm, b"(worker)\n\xff ");
        assert!(s.zombie());
        assert_eq!((s.ppid, s.pgid, s.sid), (111, 222, 333));
        assert_eq!((s.user_ticks, s.system_ticks, s.start_ticks, s.rss_pages), (55, 66, 777, 88));
        assert!(parse_stat(92, &bytes).is_err());
        assert!(parse_stat(93, &bytes[..bytes.len() - 3]).is_err());
        assert!(parse_stat(93, b"93 ) ( Z 0 0 0").is_err());
    }

    #[test]
    fn hidden_pid_and_permission_failures_are_not_absence() {
        let missing = || io::Error::from_raw_os_error(libc::ENOENT);
        assert!(matches!(open_failure(93, missing(), |_| Some(libc::ESRCH)), ProcLookup::Absent));
        for errno in [None, Some(libc::EPERM), Some(libc::EIO)] {
            assert!(matches!(open_failure(93, missing(), |_| errno), ProcLookup::Unknown(_)));
        }
        let denied = io::Error::from_raw_os_error(libc::EACCES);
        assert!(matches!(open_failure(93, denied, |_| panic!("must not probe")), ProcLookup::Unknown(_)));
    }

    #[test]
    fn rejects_mismatched_procfs_namespace_ids() {
        assert!(same_pid_view(93, b"93", b"Tgid:\t93\nNStgid:\t93\n"));
        assert!(same_pid_view(93, b"93", b"Tgid:\t93\n"));
        assert!(!same_pid_view(93, b"92", b"Tgid:\t92\nNStgid:\t92\t93\n"));
        assert!(!same_pid_view(93, b"93", b"Tgid:\t93\nNStgid:\t93\t93\n"));
        assert!(!same_pid_view(93, b"93", b"Tgid:\t92\n"));
    }

    #[test]
    fn open_task_directory_does_not_become_absent_when_task_disappears() {
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id() as i32;
        let dir = ProcessDir::open(pid);
        assert!(child.wait().unwrap().success());
        assert!(matches!(inspect_open_dir(pid, dir.unwrap()), ProcLookup::Unknown(_)));
    }
}
