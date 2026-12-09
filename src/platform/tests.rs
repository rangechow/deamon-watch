use super::*;

#[test]
fn self_lookup() {
    let me = std::process::id() as i32;
    match proc_lookup(me) {
        ProcLookup::Found(p) => {
            assert!(!p.zombie);
            assert_eq!(p.uid, current_uid());
            assert!(matches!(verify(me, &p.identity), ProcLookup::Found(_)));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(proc_lookup(0), ProcLookup::Absent));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_enumeration_matches_current_parent_group_and_session() {
    let me = std::process::id() as i32;
    let (_, ppid, pgid, sid, zombie) = list_processes()
        .into_iter()
        .find(|&(pid, ..)| pid == me)
        .expect("current process in procfs listing");
    assert_eq!((ppid, pgid, sid), unsafe { (libc::getppid(), libc::getpgrp(), libc::getsid(0)) });
    assert!(!zombie);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_zombie_keeps_group_present_until_reaped() {
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    let mut child = Command::new("/bin/sh").args(["-c", "exit 7"]).process_group(0).spawn().unwrap();
    let pid = child.id() as i32;
    let deadline = Instant::now() + Duration::from_secs(5);
    let observed = loop {
        let current = proc_lookup(pid);
        if matches!(&current, ProcLookup::Found(p) if p.zombie) || Instant::now() >= deadline {
            break current;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let present_before_wait = group_alive(pid);
    let status = child.wait().unwrap();
    assert!(matches!(observed, ProcLookup::Found(p) if p.zombie && p.pgid == pid));
    assert!(present_before_wait, "a zombie still occupies its process group");
    assert_eq!(status.code(), Some(7));
    assert!(!group_alive(pid));
    assert!(matches!(proc_lookup(pid), ProcLookup::Absent));
}

#[test]
fn lock_exclusive() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("x.lock");
    let l = FileLock::try_acquire(&p).unwrap().unwrap();
    assert!(FileLock::try_acquire(&p).unwrap().is_none());
    drop(l);
    assert!(FileLock::try_acquire(&p).unwrap().is_some());
}
