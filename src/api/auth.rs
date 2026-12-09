use super::response::{ApiError, err};
use super::server::Ctx;
use crate::config::AccessConfig;
use axum::http::HeaderMap;
use tokio::net::UnixStream;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Read,
    Control,
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub uid: Option<u32>,
    pub pid: Option<i32>,
    /// Group IDs accepted for authorization; see the platform-specific sources below.
    pub gids: Vec<u32>,
}

impl Peer {
    fn from_stream(stream: &UnixStream) -> Self {
        let cred = stream.peer_cred().ok();
        let uid = cred.map(|c| c.uid()).filter(|&uid| uid != u32::MAX);
        let pid = cred.and_then(|c| c.pid()).filter(|&pid| pid > 0);
        let mut gids = Vec::new();
        if let Some((uid, gid)) = uid.zip(cred.map(|c| c.gid())).filter(|&(_, gid)| gid != u32::MAX) {
            gids.push(gid);
            gids.extend(additional_groups(stream, uid).unwrap_or_default());
            gids.retain(|&gid| gid != u32::MAX);
            gids.sort_unstable();
            gids.dedup();
        }
        Self { uid, pid, gids }
    }

    fn configured_cap(&self, owner: u32, access: &AccessConfig) -> Option<Cap> {
        let uid = self.uid?;
        let in_gid = |list: &[u32]| self.gids.iter().any(|g| list.contains(g));
        if uid == owner || uid == 0 || access.control_uids.contains(&uid) || in_gid(&access.control_gids) {
            Some(Cap::Control)
        } else if access.read_uids.contains(&uid) || in_gid(&access.read_gids) {
            Some(Cap::Read)
        } else {
            None
        }
    }
}

/// SO_PEERGROUPS reads the same per-connection credential snapshot as SO_PEERCRED.
/// Legacy kernels (including tlinux 3.10) lack it: keep the effective GID only. Neither
/// a numeric peer PID plus /proc (PID reuse and credentials that can differ from those
/// at connect time) nor the account database establishes supplementary socket groups.
#[cfg(target_os = "linux")]
fn additional_groups(stream: &UnixStream, _uid: u32) -> Option<Vec<u32>> {
    use std::os::fd::AsRawFd;
    const LINUX_NGROUPS_MAX: usize = 65_536;
    const GID_SIZE: usize = size_of::<libc::gid_t>();
    let read = |groups: &mut [libc::gid_t]| -> Result<usize, (std::io::Error, usize)> {
        let mut bytes = std::mem::size_of_val(groups) as libc::socklen_t;
        // SAFETY: groups and bytes are writable for their declared lengths.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                groups.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        let bytes = bytes as usize;
        if rc != 0 {
            return Err((std::io::Error::last_os_error(), bytes));
        }
        if !bytes.is_multiple_of(GID_SIZE) || bytes > std::mem::size_of_val(groups) {
            return Err((std::io::Error::from(std::io::ErrorKind::InvalidData), bytes));
        }
        Ok(bytes / GID_SIZE)
    };
    let mut small = [u32::MAX; 16];
    match read(&mut small) {
        Ok(count) => Some(small[..count].to_vec()),
        Err((e, bytes)) if e.raw_os_error() == Some(libc::ERANGE) && bytes.is_multiple_of(GID_SIZE) => {
            let count = bytes / GID_SIZE;
            if !(small.len() + 1..=LINUX_NGROUPS_MAX).contains(&count) {
                return None;
            }
            let mut groups = vec![u32::MAX; count];
            let found = read(&mut groups).ok()?;
            groups.truncate(found);
            Some(groups)
        }
        Err(_) => None,
    }
}

/// macOS group rules use account membership for the authenticated peer UID. Darwin's
/// getgrouplist ABI uses C int for both the base GID and the group array, unlike Linux.
#[cfg(target_os = "macos")]
fn additional_groups(_stream: &UnixStream, uid: u32) -> Option<Vec<u32>> {
    use std::ffi::CStr;
    const MAX_LOOKUP: usize = 65_536;
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 1024];
    loop {
        let mut found = std::ptr::null_mut();
        // SAFETY: valid output fields; pwd's string pointers are borrowed from buf on success.
        let rc = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut found) };
        if rc == 0 && !found.is_null() && pwd.pw_uid == uid && !pwd.pw_name.is_null() && pwd.pw_gid != u32::MAX {
            break;
        }
        if rc != libc::ERANGE || buf.len() >= MAX_LOOKUP {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
    // SAFETY: getpwuid_r succeeded and the buffer remains alive for the whole lookup.
    let user = unsafe { CStr::from_ptr(pwd.pw_name) };
    let base_gid = pwd.pw_gid as libc::c_int;
    let mut groups = vec![-1 as libc::c_int; 32];
    loop {
        let mut count = groups.len() as libc::c_int;
        // SAFETY: the name is NUL-terminated and the group buffer has count writable int slots.
        let rc = unsafe { libc::getgrouplist(user.as_ptr(), base_gid, groups.as_mut_ptr(), &mut count) };
        let count = usize::try_from(count).ok()?;
        if rc == 0 {
            let gids = groups.get(..count)?;
            return gids.contains(&base_gid).then(|| gids.iter().map(|&gid| gid as u32).collect());
        }
        if rc != -1 || count > MAX_LOOKUP || groups.len() >= MAX_LOOKUP {
            return None;
        }
        // Darwin need not report the required size. Never use the partial list on error.
        let capacity = count.max(groups.len() * 2).min(MAX_LOOKUP);
        groups = vec![-1; capacity];
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn additional_groups(_stream: &UnixStream, _uid: u32) -> Option<Vec<u32>> {
    None
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::UnixListener>> for Peer {
    fn connect_info(s: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        Self::from_stream(s.io())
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
    let Some(configured) = peer.configured_cap(ctx.m.ident.uid, &cfg.access) else {
        return Err(err("forbidden", format!("uid {uid} is not authorized for this manager")));
    };
    let ro = headers.get("x-dw-read-only").map(|v| v == "1" || v == "true").unwrap_or(false);
    let cap = if ctx.entry == Entry::Control && configured == Cap::Control && !ro {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_group_caps_for_non_owner() {
        let access = AccessConfig {
            read_gids: vec![40],
            control_gids: vec![50],
            ..Default::default()
        };
        for (gids, expected) in [
            (vec![40], Some(Cap::Read)),
            (vec![50], Some(Cap::Control)),
            (vec![40, 50], Some(Cap::Control)),
            (vec![60], None),
            (vec![], None),
        ] {
            let peer = Peer {
                uid: Some(2001),
                pid: Some(77),
                gids,
            };
            assert_eq!(peer.configured_cap(2000, &access), expected);
        }
        // Group IDs are not accepted if the connecting UID is unknown.
        let peer = Peer {
            uid: None,
            pid: Some(77),
            gids: vec![50],
        };
        assert_eq!(peer.configured_cap(2000, &access), None);
    }

    #[test]
    fn uid_caps_do_not_require_groups_or_pid() {
        let access = AccessConfig {
            read_uids: vec![2001],
            control_uids: vec![2002],
            ..Default::default()
        };
        for (uid, expected) in [
            (0, Some(Cap::Control)),
            (2000, Some(Cap::Control)),
            (2001, Some(Cap::Read)),
            (2002, Some(Cap::Control)),
            (2003, None),
        ] {
            let peer = Peer {
                uid: Some(uid),
                pid: None,
                gids: vec![],
            };
            assert_eq!(peer.configured_cap(2000, &access), expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_socket_credentials_use_only_kernel_peer_groups() {
        use std::os::fd::AsRawFd;
        let (receiver, _peer) = UnixStream::pair().unwrap();
        let peer = Peer::from_stream(&receiver);
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        assert_eq!(peer.uid, Some(uid));
        assert_eq!(peer.pid, Some(std::process::id() as i32));

        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        assert!(count >= 0);
        let mut actual = vec![0 as libc::gid_t; (count as usize).max(1)];
        // Probe the kernel option independently of the production helper, so a bug
        // in that helper cannot silently look like an unsupported kernel in this test.
        let mut bytes = std::mem::size_of_val(actual.as_slice()) as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                receiver.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                actual.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        let mut expected = if rc == 0 {
            assert_eq!(bytes as usize, count as usize * size_of::<libc::gid_t>());
            assert_eq!(unsafe { libc::getgroups(count, actual.as_mut_ptr()) }, count);
            actual.truncate(count as usize);
            actual
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error();
            assert!(
                matches!(errno, Some(libc::ENOPROTOOPT | libc::EOPNOTSUPP | libc::EPERM | libc::EACCES)),
                "unexpected SO_PEERGROUPS failure: {errno:?}"
            );
            assert_eq!(peer.gids, vec![gid], "unverifiable groups must not be inferred");
            vec![]
        };
        expected.push(gid);
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(peer.gids, expected);
    }
}
