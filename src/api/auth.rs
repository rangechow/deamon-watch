use super::response::{ApiError, err};
use super::server::Ctx;
use axum::http::HeaderMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Read,
    Control,
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub uid: Option<u32>,
    pub pid: Option<i32>,
    /// All groups of the peer process (effective + supplementary), read from the OS.
    pub gids: Vec<u32>,
}

/// Groups of a local peer process.
///
/// The authoritative source is the OS: on Linux the `Groups:` line of `/proc/<pid>/status`,
/// on macOS the account database for the peer's uid (supplementary groups are not exposed per
/// pid through a portable API, so the uid's group membership is used, which is what a local
/// authorization decision needs).
fn peer_groups(#[allow(unused_variables)] pid: Option<i32>, uid: Option<u32>) -> Vec<u32> {
    let mut v: Vec<u32> = vec![];
    #[cfg(target_os = "linux")]
    if let Some(pid) = pid {
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Groups:") {
                    v.extend(rest.split_whitespace().filter_map(|x| x.parse::<u32>().ok()));
                }
            }
        }
    }
    if let Some(uid) = uid
        && let Some(name) = user_name(uid)
    {
        v.extend(groups_for_user(&name));
    }
    v.sort_unstable();
    v.dedup();
    v
}

fn user_name(uid: u32) -> Option<String> {
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as libc::c_char; 8192];
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut res) == 0 && !res.is_null() {
            return Some(std::ffi::CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned());
        }
        None
    }
}

/// Primary group plus every group that lists `user` as a member.
fn groups_for_user(user: &str) -> Vec<u32> {
    let Ok(cs) = std::ffi::CString::new(user) else { return vec![] };
    unsafe {
        // bytes needed for the full group database
        let mut need: libc::c_int = 0;
        libc::getgrouplist(cs.as_ptr(), libc::getgid() as libc::c_int, std::ptr::null_mut(), &mut need);
        if need <= 0 {
            return vec![];
        }
        // gid_t is i32 on macOS and u32 on Linux; the C buffer is a plain integer array.
        let mut gids = vec![0 as libc::c_int; need as usize];
        let mut count = need;
        if libc::getgrouplist(cs.as_ptr(), libc::getgid() as libc::c_int, gids.as_mut_ptr(), &mut count) < 0 {
            return vec![];
        }
        gids.truncate(count.max(0) as usize);
        gids.into_iter().map(|g| g as u32).collect()
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::UnixListener>> for Peer {
    fn connect_info(s: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        let c = s.io().peer_cred().ok();
        let uid = c.as_ref().map(|c| c.uid());
        let pid = c.and_then(|c| c.pid());
        Peer {
            uid,
            pid,
            gids: peer_groups(pid, uid),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    Read,
    Control,
}

/// Capability = intersection of entry, OS peer identity authorization and the
/// connection's voluntary read-only choice.
pub(super) fn authorize(ctx: &Ctx, peer: &Peer, headers: &HeaderMap, need: Cap) -> Result<Cap, ApiError> {
    let Some(uid) = peer.uid else {
        return Err(err("forbidden", "cannot determine peer credentials"));
    };
    let cfg = ctx.m.cfg();
    let owner = ctx.m.ident.uid;
    let peer = peer.gids.iter().copied();
    let in_gid = |list: &[u32]| peer.clone().any(|g| list.contains(&g));
    let may_control = uid == owner || uid == 0 || cfg.access.control_uids.contains(&uid) || in_gid(&cfg.access.control_gids);
    let may_read = may_control || cfg.access.read_uids.contains(&uid) || in_gid(&cfg.access.read_gids);
    if !may_read {
        return Err(err("forbidden", format!("uid {uid} is not authorized for this manager")));
    }
    let ro = headers.get("x-dw-read-only").map(|v| v == "1" || v == "true").unwrap_or(false);
    let cap = if ctx.entry == Entry::Control && may_control && !ro {
        Cap::Control
    } else {
        Cap::Read
    };
    if need == Cap::Control && cap != Cap::Control {
        return Err(err(
            "forbidden",
            if ctx.entry == Entry::Read {
                "this connection uses the read-only entry; open a new control connection".to_string()
            } else if ro {
                "this connection is read-only by choice".to_string()
            } else {
                format!("uid {uid} has no control permission")
            },
        ));
    }
    Ok(cap)
}
