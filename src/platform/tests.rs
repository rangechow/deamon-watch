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

#[test]
fn lock_exclusive() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("x.lock");
    let l = FileLock::try_acquire(&p).unwrap().unwrap();
    assert!(FileLock::try_acquire(&p).unwrap().is_none());
    drop(l);
    assert!(FileLock::try_acquire(&p).unwrap().is_some());
}
