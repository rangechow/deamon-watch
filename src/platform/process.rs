use serde::{Deserialize, Serialize};

/// OS birth identity of a process, as defined by dw-script-v1 §5.1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OsIdentity {
    Linux {
        boot_id: String,
        start_ticks: String,
    },
    Macos {
        boot_sec: String,
        boot_usec: String,
        start_sec: String,
        start_usec: String,
    },
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub uid: u32,
    pub zombie: bool,
    pub identity: OsIdentity,
    pub comm: String,
}

#[derive(Debug)]
pub enum ProcLookup {
    Found(ProcInfo),
    Absent,
    /// Could not determine (permission or transient error).
    Unknown(String),
}

#[cfg(target_os = "macos")]
pub fn boot_time() -> Option<(i64, i64)> {
    unsafe {
        let mut tv: libc::timeval = std::mem::zeroed();
        let mut sz = std::mem::size_of::<libc::timeval>();
        let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
        let r = libc::sysctl(mib.as_mut_ptr(), 2, &mut tv as *mut _ as *mut libc::c_void, &mut sz, std::ptr::null_mut(), 0);
        if r != 0 {
            return None;
        }
        Some((tv.tv_sec as i64, tv.tv_usec as i64))
    }
}

#[cfg(target_os = "macos")]
pub fn proc_lookup(pid: i32) -> ProcLookup {
    if pid <= 0 {
        return ProcLookup::Absent;
    }
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let r = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, sz);
        if r != sz {
            let e = std::io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ESRCH) => ProcLookup::Absent,
                // proc_pidinfo returns 0 with errno ESRCH or EPERM; zero-size with no error means gone
                Some(libc::EPERM) => ProcLookup::Unknown("permission denied".into()),
                _ => {
                    // fall back to kill(0) to distinguish
                    if libc::kill(pid, 0) == 0 {
                        ProcLookup::Unknown(format!("proc_pidinfo failed: {e}"))
                    } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                        ProcLookup::Absent
                    } else {
                        ProcLookup::Unknown(format!("proc_pidinfo failed: {e}"))
                    }
                }
            };
        }
        let Some((bs, bu)) = boot_time() else {
            return ProcLookup::Unknown("boot time unavailable".into());
        };
        let comm = std::ffi::CStr::from_ptr(info.pbi_comm.as_ptr()).to_string_lossy().into_owned();
        // SZOMB == 5
        let zombie = info.pbi_status == 5;
        ProcLookup::Found(ProcInfo {
            pid,
            ppid: info.pbi_ppid as i32,
            pgid: info.pbi_pgid as i32,
            uid: info.pbi_uid,
            zombie,
            identity: OsIdentity::Macos {
                boot_sec: bs.to_string(),
                boot_usec: bu.to_string(),
                start_sec: info.pbi_start_tvsec.to_string(),
                start_usec: info.pbi_start_tvusec.to_string(),
            },
            comm,
        })
    }
}

#[cfg(target_os = "linux")]
pub fn proc_lookup(pid: i32) -> ProcLookup {
    if pid <= 0 {
        return ProcLookup::Absent;
    }
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ProcLookup::Absent,
        Err(e) => return ProcLookup::Unknown(e.to_string()),
    };
    let Some(close) = stat.rfind(')') else {
        return ProcLookup::Unknown("bad stat".into());
    };
    let comm = stat[stat.find('(').map(|i| i + 1).unwrap_or(0)..close].to_string();
    let rest: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    // fields after comm: state(0) ppid(1) pgrp(2) ... starttime is field 22 overall → index 19
    if rest.len() < 20 {
        return ProcLookup::Unknown("short stat".into());
    }
    let zombie = rest[0] == "Z";
    let ppid = rest[1].parse().unwrap_or(0);
    let pgid = rest[2].parse().unwrap_or(0);
    let start_ticks = rest[19].to_string();
    let boot_id = match std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => return ProcLookup::Unknown("boot identity unavailable".into()),
    };
    let status = match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(s) => s,
        Err(e) => return ProcLookup::Unknown(format!("process uid: {e}")),
    };
    let Some(uid) = status
        .lines()
        .find(|l| l.starts_with("Uid:"))
        .and_then(|l| l.split_whitespace().nth(2).and_then(|x| x.parse().ok()))
    else {
        return ProcLookup::Unknown("process uid unavailable".into());
    };
    // re-read to make sure the same process (starttime unchanged)
    if let Ok(s2) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(c2) = s2.rfind(')') {
            let r2: Vec<&str> = s2[c2 + 2..].split_whitespace().collect();
            if r2.get(19) != Some(&start_ticks.as_str()) {
                return ProcLookup::Unknown("process changed during inspection".into());
            }
        }
    } else {
        return ProcLookup::Absent;
    }
    ProcLookup::Found(ProcInfo {
        pid,
        ppid,
        pgid,
        uid,
        zombie,
        identity: OsIdentity::Linux { boot_id, start_ticks },
        comm,
    })
}

/// Verify that `pid` still has the expected birth identity.
pub fn verify(pid: i32, ident: &OsIdentity) -> ProcLookup {
    match proc_lookup(pid) {
        ProcLookup::Found(p) if &p.identity == ident => ProcLookup::Found(p),
        ProcLookup::Found(_) => ProcLookup::Absent, // pid reused: the original process is gone
        other => other,
    }
}

/// Send `sig` to a verified process; refuses if the identity no longer matches.
pub fn signal_verified(pid: i32, ident: &OsIdentity, sig: i32) -> Result<bool, String> {
    match verify(pid, ident) {
        ProcLookup::Found(_) => {
            let r = unsafe { libc::kill(pid, sig) };
            if r == 0 { Ok(true) } else { Err(std::io::Error::last_os_error().to_string()) }
        }
        ProcLookup::Absent => Ok(false),
        ProcLookup::Unknown(e) => Err(format!("identity unknown: {e}")),
    }
}

/// Signal a process group whose leader identity is verified (or whose leader exited but
/// which was created by us for this instance).
pub fn signal_group(pgid: i32, sig: i32) -> Result<bool, String> {
    if pgid <= 1 {
        return Err("refusing to signal invalid process group".into());
    }
    let r = unsafe { libc::kill(-pgid, sig) };
    if r == 0 {
        Ok(true)
    } else {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(e.to_string())
        }
    }
}

/// True if any process in the group still exists.
pub fn group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    let r = unsafe { libc::kill(-pgid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// All live processes on the machine as `(pid, ppid, pgid, sid, zombie)`.
///
/// Used only for *detecting* descendants that escaped a managed process group. dw never
/// signals a process found this way unless its identity was recorded and re-verified.
pub fn list_processes() -> Vec<(i32, i32, i32, i32, bool)> {
    #[cfg(target_os = "linux")]
    {
        let mut out = vec![];
        let Ok(rd) = std::fs::read_dir("/proc") else { return out };
        for e in rd.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else {
                continue;
            };
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                && let Some(c) = stat.rfind(')')
            {
                let r: Vec<&str> = stat[c + 2..].split_whitespace().collect();
                if r.len() > 5 {
                    let sid = r[4].parse().unwrap_or(0);
                    let pgid = r[2].parse().unwrap_or(0);
                    out.push((pid, r[1].parse().unwrap_or(0), pgid, sid, r[0] == "Z"));
                }
            }
        }
        out
    }
    #[cfg(target_os = "macos")]
    {
        // proc_listpids + proc_pidinfo(PROC_PIDTBSDINFO) gives ppid/pgid; session id is not
        // exposed, so sid is reported as 0 (the caller falls back to the ancestry walk).
        let mut out = vec![];
        let want: u32 = 1; // PROC_ALL_PIDS
        let count = unsafe { libc::proc_listpids(want, 0, std::ptr::null_mut(), 0) };
        if count <= 0 {
            return out;
        }
        let n = (count as usize / std::mem::size_of::<libc::c_int>()) + 32;
        let mut pids = vec![0 as libc::c_int; n];
        let got = unsafe {
            libc::proc_listpids(
                want,
                0,
                pids.as_mut_ptr() as *mut libc::c_void,
                (pids.len() * std::mem::size_of::<libc::c_int>()) as libc::c_int,
            )
        };
        if got <= 0 {
            return out;
        }
        let used = got as usize / std::mem::size_of::<libc::c_int>();
        for &pid in &pids[..used.min(pids.len())] {
            if pid <= 0 {
                continue;
            }
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let sz = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, sz) } == sz {
                out.push((pid, info.pbi_ppid as i32, info.pbi_pgid as i32, 0, info.pbi_status == 5));
            }
        }
        out
    }
}

/// Descendants of `roots` that are *not* in `own_groups`.
///
/// A business script may move a child into a new session/process group, which puts it outside
/// the executor's process group. Such a process is still a descendant of the executor by
/// ancestry, and dw must report it as an unconfirmed cleanup fact instead of believing the
/// target is fully gone (TECHNICAL-DESIGN §6.3, SCRIPT-PROTOCOL §9).
/// `session_ids` are the managed sessions: a process still in one of them is inside the
/// managed scope even if it created its own process group.
pub fn escaped_descendants(roots: &[i32], own_groups: &[i32], session_ids: &[i32]) -> Vec<i32> {
    let procs = list_processes();
    let mut children: std::collections::HashMap<i32, Vec<i32>> = std::collections::HashMap::new();
    for (pid, ppid, _, _, _) in &procs {
        children.entry(*ppid).or_default().push(*pid);
    }
    let mut seen: std::collections::BTreeSet<i32> = Default::default();
    let mut stack: Vec<i32> = roots.to_vec();
    while let Some(p) = stack.pop() {
        for c in children.get(&p).into_iter().flatten() {
            if seen.insert(*c) {
                stack.push(*c);
            }
        }
    }
    let me = std::process::id() as i32;
    let mut out: Vec<i32> = vec![];
    for (pid, _ppid, pgid, sid, zombie) in &procs {
        if *pid == me || *zombie {
            continue;
        }
        let in_own_group = own_groups.contains(pgid);
        let in_own_session = *sid != 0 && session_ids.contains(sid);
        let by_ancestry = seen.contains(pid);
        // An escape is either: a descendant that left every managed group and session, or a
        // process of a managed session that created its own group. A process merely in a
        // managed session+group is inside the scope and is handled by the group kill.
        // Only a real descendant can escape: `by_ancestry` is required. A process that merely
        // shares the session id (macOS does not expose it, so sid is 0 there and this branch is
        // inert) or an unrelated process must never be reported.
        let escaped = by_ancestry && !in_own_group && !in_own_session;
        if escaped {
            out.push(*pid);
        }
    }
    out.sort_unstable();
    out
}

pub fn self_identity() -> Option<OsIdentity> {
    match proc_lookup(std::process::id() as i32) {
        ProcLookup::Found(p) => Some(p.identity),
        _ => None,
    }
}

pub fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}
