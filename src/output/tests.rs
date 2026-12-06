use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, ReadBuf};
use tokio_util::sync::CancellationToken;

fn limits(bytes: u64, recs: u64, q: usize) -> LogLimits {
    LogLimits {
        history_bytes: bytes,
        history_records: recs,
        max_line_bytes: 1024,
        subscriber_queue: q,
    }
}

fn seq_of(f: &LogFrame) -> u64 {
    match f {
        LogFrame::Record { record } => record.seq,
        other => panic!("expected record, got {other:?}"),
    }
}

#[test]
fn seq_eviction_and_gap() {
    let hub = LogHub::new(limits(u64::MAX, 3, 16));
    let s = hub.source("a");
    for i in 1..=5 {
        assert_eq!(s.push(StreamKind::Stdout, None, &format!("l{i}"), false), i);
    }
    let info = &hub.list()[0];
    assert_eq!((info.first_seq, info.last_seq, info.records), (3, 5, 3));
    let p = s.history(Some(0), None, 100);
    assert_eq!(p.gap, Some((1, 2)));
    assert_eq!(p.records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    assert_eq!(p.high_water, 5);
    let p = s.history(Some(3), None, 1);
    assert_eq!((p.gap, p.records[0].seq), (None, 4));
    let p = s.history(None, Some(2), 100);
    assert_eq!(p.records.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![4, 5]);

    // byte-based eviction
    let s2 = LogSource::new("b", limits(RECORD_OVERHEAD * 2 + 20, 100, 16));
    for _ in 0..5 {
        s2.push(StreamKind::Stdout, None, "0123456789", false);
    }
    assert_eq!(s2.info().records, 2);
}

#[tokio::test]
async fn subscribe_history_then_live() {
    let s = LogSource::new("a", limits(u64::MAX, 100, 100));
    s.push(StreamKind::Stdout, None, "1", false);
    s.push(StreamKind::Stdout, None, "2", false);
    let mut sub = s.subscribe(Some(0), None);
    s.push(StreamKind::Stdout, None, "3", false);
    let mut sub2 = s.subscribe(None, Some(1));
    s.push(StreamKind::Stdout, None, "4", false);
    let mut got = vec![];
    for _ in 0..4 {
        got.push(seq_of(&sub.next().await.unwrap()));
    }
    assert_eq!(got, vec![1, 2, 3, 4]);
    assert_eq!(seq_of(&sub2.next().await.unwrap()), 3);
    assert_eq!(seq_of(&sub2.next().await.unwrap()), 4);
    drop(sub2);
    // live wakeup from another task
    let s2 = s.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        s2.push(StreamKind::Stdout, None, "5", false);
        s2.close();
    });
    assert_eq!(seq_of(&sub.next().await.unwrap()), 5);
    assert!(matches!(sub.next().await, Some(LogFrame::End { last_seq: 5, .. })));
    assert!(sub.next().await.is_none());
}

#[tokio::test]
async fn evicted_cursor_gap_in_subscription() {
    let s = LogSource::new("a", limits(u64::MAX, 2, 100));
    for _ in 0..5 {
        s.push(StreamKind::Stdout, None, "x", false);
    }
    let mut sub = s.subscribe(Some(1), None);
    match sub.next().await.unwrap() {
        LogFrame::Gap { from_seq, to_seq, reason, .. } => {
            assert_eq!((from_seq, to_seq, reason.as_str()), (2, 3, "evicted"))
        }
        f => panic!("{f:?}"),
    }
    assert_eq!(seq_of(&sub.next().await.unwrap()), 4);
}

#[tokio::test]
async fn overflow_produces_gap() {
    let s = LogSource::new("a", limits(u64::MAX, 1000, 3));
    let mut slow = s.subscribe(None, None);
    let mut other = s.subscribe(None, None);
    for _ in 0..10 {
        s.push(StreamKind::Stdout, None, "x", false);
    }
    let mut frames = vec![];
    for _ in 0..4 {
        frames.push(slow.next().await.unwrap());
    }
    assert_eq!(seq_of(&frames[0]), 1);
    assert_eq!(seq_of(&frames[2]), 3);
    assert!(matches!(
        &frames[3],
        LogFrame::Gap { from_seq: 4, to_seq: 10, reason, .. } if reason == "overflow"
    ));
    // After draining, new data flows again.
    s.push(StreamKind::Stdout, None, "y", false);
    assert_eq!(seq_of(&slow.next().await.unwrap()), 11);
    // Closing one subscription leaves the other intact.
    drop(slow);
    assert_eq!(seq_of(&other.next().await.unwrap()), 1);
    assert_eq!(s.high_water(), 11);
    let json = serde_json::to_string(&frames[3]).unwrap();
    assert!(json.contains("\"type\":\"gap\""));
}

/// AsyncRead yielding predefined chunks.
struct Chunks(Vec<Vec<u8>>);
impl AsyncRead for Chunks {
    fn poll_read(mut self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if !self.0.is_empty() {
            let c = self.0.remove(0);
            buf.put_slice(&c);
        }
        Poll::Ready(Ok(()))
    }
}

fn texts(s: &LogSource) -> Vec<(String, bool)> {
    s.history(None, None, 1000).records.into_iter().map(|r| (r.text, r.truncated)).collect()
}

#[tokio::test]
async fn pipe_reader_utf8_split_truncation_partial() {
    let s = LogSource::new("p", LogLimits::default());
    let zh = "中文".as_bytes(); // 6 bytes
    let chunks = vec![
        b"hi ".to_vec(),
        zh[..1].to_vec(),
        zh[1..4].to_vec(),
        [&zh[4..], b"\r\nbad\xff!\n"].concat(),
        b"abcdefghij\n".to_vec(),
        b"tail".to_vec(),
    ];
    let r = spawn_pipe_reader(s.clone(), Chunks(chunks), StreamKind::Stdout, Some("g1".into()), 4)
        .await
        .unwrap();
    assert!(r.error.is_none());
    let t = texts(&s);
    let want: Vec<(String, bool)> = vec![
        ("hi ".into(), true),
        ("中".into(), true),
        ("文".into(), true),
        ("bad".into(), true),
        ("\u{FFFD}!".into(), true),
        ("abcd".into(), true),
        ("efgh".into(), true),
        ("ij".into(), true),
        ("tail".into(), false),
    ];
    assert_eq!(t, want);
    assert_eq!(r.lines, 9);

    // With a generous limit: plain lines, CRLF stripped.
    let s = LogSource::new("q", LogLimits::default());
    let (mut w, rd) = tokio::io::duplex(8);
    let h = spawn_pipe_reader(s.clone(), rd, StreamKind::Stderr, None, 1024);
    use tokio::io::AsyncWriteExt;
    w.write_all("hello 中文\r\nsecond\nlast".as_bytes()).await.unwrap();
    drop(w);
    h.await.unwrap();
    assert_eq!(
        texts(&s),
        vec![("hello 中文".to_string(), false), ("second".into(), false), ("last".into(), false)]
    );
}

async fn wait_for(s: &LogSource, pred: impl Fn(&[(String, bool)]) -> bool) -> Vec<(String, bool)> {
    for _ in 0..200 {
        let t = texts(s);
        if pred(&t) {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timeout; have {:?} status {}", texts(s), s.status());
}

#[tokio::test]
async fn file_tailer_append_rotate_truncate() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.log");
    let s = LogSource::new("f", LogLimits::default());
    let cancel = CancellationToken::new();
    let h = spawn_file_tailer(s.clone(), path.clone(), 1024, Duration::from_millis(20), cancel.clone());

    // Missing file -> waiting.
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(s.status(), "waiting_for_file");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(b"one\ntw").unwrap();
    wait_for(&s, |t| t.iter().any(|x| x.0 == "one")).await;
    f.write_all(b"o\n").unwrap();
    wait_for(&s, |t| t.iter().any(|x| x.0 == "two")).await;
    assert_eq!(s.status(), "open");

    // Rotation: write to old, rename, create new.
    f.write_all(b"old-last\n").unwrap();
    std::fs::rename(&path, dir.path().join("app.log.1")).unwrap();
    let mut f2 = std::fs::File::create(&path).unwrap();
    f2.write_all(b"new-first\n").unwrap();
    let t = wait_for(&s, |t| t.iter().any(|x| x.0 == "new-first")).await;
    let pos_old = t.iter().position(|x| x.0 == "old-last").unwrap();
    let pos_new = t.iter().position(|x| x.0 == "new-first").unwrap();
    assert!(pos_old < pos_new);
    drop(f);

    // Truncation.
    f2.write_all(b"more-before-trunc\n").unwrap();
    wait_for(&s, |t| t.iter().any(|x| x.0 == "more-before-trunc")).await;
    f2.set_len(0).unwrap();
    drop(f2);
    let mut f3 = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f3.write_all(b"after\n").unwrap();
    let t = wait_for(&s, |t| t.iter().any(|x| x.0 == "after")).await;
    assert!(t.iter().any(|x| x.0 == "[dw] file truncated"));

    cancel.cancel();
    h.await.unwrap();
    let recs = s.history(None, None, 1000).records;
    assert!(recs.iter().any(|r| r.stream == StreamKind::Event));
    assert!(recs.iter().filter(|r| r.text == "one").all(|r| r.stream == StreamKind::File));
}

#[tokio::test]
async fn file_tailer_starts_at_end_of_existing_file() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.log");
    std::fs::write(&path, "preexisting\n").unwrap();
    let s = LogSource::new("f", LogLimits::default());
    let cancel = CancellationToken::new();
    let h = spawn_file_tailer(s.clone(), path.clone(), 1024, Duration::from_millis(20), cancel.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(b"fresh\n").unwrap();
    let t = wait_for(&s, |t| t.iter().any(|x| x.0 == "fresh")).await;
    assert!(!t.iter().any(|x| x.0 == "preexisting"));
    cancel.cancel();
    h.await.unwrap();
}
