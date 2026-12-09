use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

fn spec(argv: &[&str], retain: bool) -> ToolSpec {
    let mut env = BTreeMap::new();
    env.insert("PATH".into(), "/usr/bin:/bin".into());
    env.insert("LANG".into(), "en_US.UTF-8".into());
    env.insert("LC_ALL".into(), "en_US.UTF-8".into());
    ToolSpec {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cwd: std::env::temp_dir(),
        env,
        cols: 80,
        rows: 24,
        retain_output: retain,
        scrollback: 100,
    }
}

fn pty_available() -> bool {
    match portable_pty::native_pty_system().openpty(portable_pty::PtySize::default()) {
        Ok(_) => true,
        Err(e) => {
            assert!(std::env::var_os("DW_TEST_REQUIRE_PTY").is_none(), "a real PTY is required: {e}");
            false
        }
    }
}

/// Spawn with a real PTY; if this environment forbids opening PTYs (e.g. a
/// sandbox returning EPERM from openpty) fall back to the test-only piped
/// backend so the parser/lease/terminate logic is still exercised.
fn try_spawn(id: &str, spec: ToolSpec) -> Option<Arc<TerminalTask>> {
    if pty_available() {
        return Some(spawn_tool(id, spec).expect("spawn_tool"));
    }
    eprintln!("NOTE {id}: PTY unavailable here; using piped test backend");
    Some(super::task::spawn_piped(id, spec).expect("spawn_piped"))
}

async fn wait_screen(t: &Arc<TerminalTask>, a: &AttachHandle, needle: &str) -> ScreenSnapshot {
    let mut rx = t.revision();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let s = t.snapshot(a);
        if s.text_lines().iter().any(|l| l.contains(needle)) {
            return s;
        }
        if tokio::time::timeout_at(deadline, rx.changed()).await.is_err() {
            panic!("timeout waiting for {needle:?}; screen: {:#?}", s.text_lines());
        }
    }
}

#[tokio::test]
async fn hello_utf8_and_exit_status() {
    let Some(t) = try_spawn("t1", spec(&["/bin/sh", "-c", "printf 'hello 中文\\n'; sleep 0.2; exit 3"], true)) else {
        return;
    };
    assert!(t.pid().is_some());
    let a = t.attach();
    let s = wait_screen(&t, &a, "hello 中文").await;
    assert!(s.retained);
    // Wide char: '中' followed by a continuation cell.
    let row = s.lines.iter().find(|l| l[0].t == "h").unwrap();
    assert_eq!(row[6].t, "中");
    assert_eq!(row[7].t, "");
    let mut ex = t.exited();
    tokio::time::timeout(Duration::from_secs(5), ex.wait_for(|v| *v)).await.unwrap().unwrap();
    assert_eq!(t.status(), TaskStatus::Exited { code: Some(3), signal: None });
    assert_eq!(t.acquire_lease("s", "c"), Err(LeaseError::NotInteractive));
    let json = serde_json::to_string(&TermFrame::Snapshot { snapshot: s }).unwrap();
    assert!(json.contains("\"type\":\"snapshot\""));
}

#[tokio::test]
async fn lease_and_cat_echo() {
    let Some(t) = try_spawn("t2", spec(&["/bin/cat"], true)) else {
        return;
    };
    let a = t.attach();
    let l1 = t.acquire_lease("sess-a", "conn-1").unwrap();
    assert_eq!(
        t.acquire_lease("sess-b", "conn-2"),
        Err(LeaseError::Busy {
            owner_session: "sess-a".into()
        })
    );
    let before = t.last_input_ms();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let data = decode_b64(&encode_b64(b"ping-123\r")).unwrap();
    t.write_input(&l1, 1, &data).unwrap();
    assert!(t.last_input_ms() > before);
    assert_eq!(t.write_input(&l1, 1, b"x"), Err(InputError::OutOfOrder));
    let base = t.snapshot(&a);
    wait_screen(&t, &a, "ping-123").await;
    let d = t.diff(&a, &base);
    assert!(d.is_some());
    let s = t.snapshot(&a);
    assert!(t.diff(&a, &s).is_none());

    // Queue limit.
    assert_eq!(t.write_input(&l1, 2, &vec![b'a'; 70 * 1024]), Err(InputError::QueueFull));

    // Revoke -> stale; other session can acquire.
    t.revoke_all_leases();
    assert_eq!(t.write_input(&l1, 3, b"zzz\r"), Err(InputError::StaleLease));
    let l2 = t.acquire_lease("sess-b", "conn-2").unwrap();
    assert!(l2.generation > l1.generation);
    t.resize(&l2, 100, 30).unwrap();
    let s = t.snapshot(&a);
    assert_eq!((s.cols, s.rows), (100, 30));
    t.release_lease(&l2);
    assert!(t.lease_holder().is_none());

    let st = t.terminate(Duration::from_millis(500)).await;
    assert!(matches!(st, TaskStatus::Exited { .. }), "{st:?}");
    assert_eq!(t.acquire_lease("x", "y"), Err(LeaseError::NotInteractive));
}

#[tokio::test]
async fn terminate_kills_sleep() {
    let Some(t) = try_spawn("t3", spec(&["/bin/sleep", "100"], true)) else {
        return;
    };
    let start = std::time::Instant::now();
    let st = t.terminate(Duration::from_millis(500)).await;
    assert!(matches!(st, TaskStatus::Exited { .. }), "{st:?}");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(*t.exited().borrow());
}

#[tokio::test]
async fn terminate_escalates_to_sigkill() {
    // Ignores HUP/TERM; must be killed after grace.
    let Some(t) = try_spawn("t3b", spec(&["/bin/sh", "-c", "trap '' HUP TERM; echo ready; while :; do sleep 1; done"], true)) else {
        return;
    };
    let a = t.attach();
    wait_screen(&t, &a, "ready").await;
    let st = t.terminate(Duration::from_millis(200)).await;
    assert!(matches!(st, TaskStatus::Exited { .. }), "{st:?}");
}

#[tokio::test]
async fn retain_output_false_hides_pre_attach() {
    let Some(t) = try_spawn(
        "t4",
        spec(&["/bin/sh", "-c", "sleep 0.3; echo secret-before; read x; echo after-$x; sleep 5"], false),
    ) else {
        return;
    };
    let full = t.attach(); // screen still empty: hides nothing
    // Wait until pre-attach output is on screen (via a probing handle that
    // was created before the output, so it is not hidden).
    wait_screen(&t, &full, "secret-before").await;
    let a = t.attach();
    let s = t.snapshot(&a);
    assert!(!s.retained);
    assert!(!s.text_lines().iter().any(|l| l.contains("secret")), "{:?}", s.text_lines());
    let l = t.acquire_lease("s", "c").unwrap();
    t.write_input(&l, 1, b"ok\n").unwrap();
    let s = wait_screen(&t, &a, "after-ok").await;
    assert!(!s.text_lines().iter().any(|l| l.contains("secret")));
    t.terminate(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn answers_cursor_position_query() {
    if !pty_available() {
        eprintln!("SKIP answers_cursor_position_query: PTY unavailable");
        return;
    }
    // The shell asks for DSR; the owner answers ESC[row;colR on stdin.
    let Some(t) = try_spawn(
        "t5",
        spec(
            &[
                "/bin/sh",
                "-c",
                "stty raw -echo; printf 'abc\\033[6n'; r=$(dd bs=1 count=6 2>/dev/null | od -An -c | tr -d ' \\n'); stty sane; echo; echo got:$r; sleep 2",
            ],
            true,
        ),
    ) else {
        return;
    };
    let a = t.attach();
    let s = wait_screen(&t, &a, "got:").await;
    let line = s.text_lines().into_iter().find(|l| l.contains("got:")).unwrap();
    assert!(line.contains("[1;4R"), "{line}");
    t.terminate(Duration::from_millis(300)).await;
}

#[test]
fn b64_roundtrip() {
    for n in 0..10 {
        let v: Vec<u8> = (0..n).map(|i| (i * 37 + 1) as u8).collect();
        assert_eq!(decode_b64(&encode_b64(&v)).unwrap(), v);
    }
    assert_eq!(encode_b64(b"hi"), "aGk=");
    let f: TermClientFrame = serde_json::from_str(r#"{"type":"input","seq":1,"data_b64":"aGk="}"#).unwrap();
    assert!(matches!(f, TermClientFrame::Input { seq: 1, .. }));
}

/// A partial escape sequence beyond the bound is not silently tolerated: the terminal state is
/// marked invalid and the snapshot says so (TECHNICAL-DESIGN §12.2).
///
/// The parser is driven directly: a PTY would rewrite control bytes through termios, which is
/// a property of the terminal device and not of dw's parser.
#[test]
fn overlong_partial_sequence_marks_state_invalid() {
    let t = super::task::Shared::for_test("inv", 24, 80, 100);
    // a legal DSR query is answered and stays valid
    t.feed(b"\x1b[6n");
    assert!(!t.is_invalid_for_test(), "a short query must not invalidate the state");
    // an endless CSI parameter run exceeds the bound
    let mut junk = vec![0x1bu8, b'['];
    junk.extend(std::iter::repeat_n(b'1', 200));
    t.feed(&junk);
    assert!(t.is_invalid_for_test(), "an over-long partial sequence must invalidate the state");
    let snap = t.snapshot_for_test(None, 0);
    assert!(snap.invalid, "the snapshot must tell the client the state is unreliable");
    assert!(*t.invalid_guard_for_test().borrow(), "the invalid guard fires for subscribers");
}

/// A parser that keeps up never sets the invalid flag: normal output must not degrade.
#[tokio::test]
async fn normal_output_stays_valid() {
    let t = try_spawn("ok", spec(&["/bin/sh", "-c", "printf 'hello\\033[2Jworld\\n'; sleep 0.3"], true)).expect("spawn");
    let a = t.attach();
    let snap = wait_screen(&t, &a, "world").await;
    assert!(!snap.invalid, "normal output must not mark the state invalid");
    assert!(!t.is_invalid());
    let _ = t.terminate(Duration::from_secs(2)).await;
}

/// The `retain_output=false` projection works per cell: text written before the attach is
/// hidden even if the same row is later partly overwritten, while new text in the same row is
/// visible (TECHNICAL-DESIGN §12.3).
#[test]
fn retain_output_projection_is_per_cell() {
    let t = super::task::Shared::for_test("cells", 5, 20, 10);
    // pre-attach content on row 0 (no scrolling)
    t.feed(b"OLDOLDOOLD");
    let attach_seq = t.revision_for_test();
    // after the attach: rewrite only the first three columns of the same row
    t.feed(b"\x1b[1;1HNEW");
    let snap = super::task::project_for_test(&t, attach_seq);
    let row0: String = snap.lines[0].iter().map(|c| c.t.as_str()).collect();
    assert!(row0.starts_with("NEW"), "new text is visible: {row0:?}");
    assert!(!row0.contains("OLD"), "pre-attach cells stay hidden: {row0:?}");
    assert!(!snap.retained);
    // the untouched tail of row 0 was written before the attach, so it is not visible
    assert!(!t.cell_visible_for_test(0, 10, attach_seq));
    // the cells the new write covered are visible
    assert!(t.cell_visible_for_test(0, 0, attach_seq));
}

#[test]
fn hidden_output_stays_hidden_through_scrolling_and_line_edits() {
    for movement in ["\r\n", "\x1b[1S", "\x1b[1;1H\x1b[1M"] {
        let shared = super::task::Shared::for_test("scroll", 2, 10, 10);
        shared.feed(b"AAAAAA\r\nSECRET");
        let attach = shared.revision_for_test();
        shared.feed(movement.as_bytes());
        let snapshot = super::task::project_for_test(&shared, attach);
        assert!(snapshot.text_lines().iter().all(|l| l.is_empty()), "{movement:?}: {:?}", snapshot.text_lines());
        shared.feed(b"\x1b[2;1HNEW");
        let snapshot = super::task::project_for_test(&shared, attach);
        assert_eq!(snapshot.text_lines(), vec!["", "NEW"]);
    }
}

#[test]
fn provenance_tracks_insert_delete_wide_characters_and_same_text_rewrites() {
    let shared = super::task::Shared::for_test("edits", 3, 20, 10);
    shared.feed("秘密OLD".as_bytes());
    let attach = shared.revision_for_test();
    // Move old wide cells right, then write a new wide character with application colours.
    shared.feed("\x1b[1;1H\x1b[2@\x1b[38;2;5;6;7m新".as_bytes());
    assert_eq!(super::task::project_for_test(&shared, attach).text_lines()[0], "新");
    assert!(shared.cell_visible_for_test(0, 0, attach));
    assert!(shared.cell_visible_for_test(0, 1, attach), "wide continuation moves with its leading cell");
    shared.feed(b"\x1b[1;3H\x1b[2P");
    assert_eq!(super::task::project_for_test(&shared, attach).text_lines()[0], "新");
    // Rewriting identical text still constitutes new output.
    shared.feed("\x1b[1;3H密".as_bytes());
    assert_eq!(super::task::project_for_test(&shared, attach).text_lines()[0], "新密");
}

#[test]
fn provenance_preserves_both_screens_and_resized_scrollback() {
    let shared = super::task::Shared::for_test("screens", 2, 10, 10);
    shared.feed(b"MAIN\x1b[?47hALT");
    let attach = shared.revision_for_test();
    shared.feed(b"\x1b[?47l");
    assert!(super::task::project_for_test(&shared, attach).text_lines().iter().all(|l| l.is_empty()));
    shared.feed(b"\x1b[?47h\x1b[2;1HNEW");
    assert_eq!(super::task::project_for_test(&shared, attach).text_lines(), vec!["", "NEW"]);
    shared.feed(b"\x1b[?47l\x1b[2;1H\r\nFRESH");
    shared.resize_for_test(3, 10);
    let rows = super::task::project_for_test(&shared, attach).text_lines();
    assert!(!rows.iter().any(|l| l.contains("MAIN")), "{rows:?}");
    assert!(rows.iter().any(|l| l.contains("FRESH")), "{rows:?}");
}
