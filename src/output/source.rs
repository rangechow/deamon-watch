//! Per-source bounded history and live fan-out.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::Notify;

use super::{LogFrame, LogRecord, RECORD_OVERHEAD, StreamKind, now_ms};

/// Limits applied to every source of a hub.
#[derive(Clone, Copy, Debug)]
pub struct LogLimits {
    /// Max retained history bytes per source (text + fixed overhead per record).
    pub history_bytes: u64,
    /// Max retained history records per source.
    pub history_records: u64,
    /// Max bytes per record; readers split longer lines.
    pub max_line_bytes: u64,
    /// Max queued live records per subscriber before dropping (-> Gap).
    pub subscriber_queue: usize,
}

impl Default for LogLimits {
    fn default() -> Self {
        Self {
            history_bytes: 4 * 1024 * 1024,
            history_records: 20_000,
            max_line_bytes: 16 * 1024,
            subscriber_queue: 1024,
        }
    }
}

/// Summary of one source.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SourceInfo {
    pub source_id: String,
    /// First retained seq (equals `last_seq + 1` when nothing is retained).
    pub first_seq: u64,
    /// High-water mark: last assigned seq (0 if none yet).
    pub last_seq: u64,
    pub records: u64,
    pub bytes: u64,
    pub status: String,
}

/// Result of [`LogSource::history`].
#[derive(Clone, Debug)]
pub struct HistoryPage {
    pub records: Vec<LogRecord>,
    /// `(from, to)` inclusive range requested but no longer retained.
    pub gap: Option<(u64, u64)>,
    /// Last assigned seq at the time of the call.
    pub high_water: u64,
}

/// Disk persistence binding: the sink plus the source selector.
type DiskBinding = (super::disk::DiskSink, fn(&str) -> bool);

/// Registry of sources. Cheap to clone.
pub struct LogHub {
    limits: LogLimits,
    sources: Arc<Mutex<HashMap<String, Arc<LogSource>>>>,
    disk: Arc<Mutex<Option<DiskBinding>>>,
}

impl LogHub {
    pub fn new(limits: LogLimits) -> Self {
        Self {
            limits,
            sources: Arc::new(Mutex::new(HashMap::new())),
            disk: Arc::new(Mutex::new(None)),
        }
    }

    /// Persist records of sources for which `select(source_id)` is true (applies to sources
    /// created afterwards and to already existing ones).
    pub fn set_disk(&self, sink: super::disk::DiskSink, select: fn(&str) -> bool) {
        for s in self.sources.lock().unwrap().values() {
            if select(&s.id) {
                *s.disk.lock().unwrap() = Some(sink.clone());
            }
        }
        *self.disk.lock().unwrap() = Some((sink, select));
    }

    pub fn disk(&self) -> Option<super::disk::DiskSink> {
        self.disk.lock().unwrap().as_ref().map(|(d, _)| d.clone())
    }

    pub fn limits(&self) -> LogLimits {
        self.limits
    }

    /// Get or create the source `id`.
    pub fn source(&self, id: &str) -> Arc<LogSource> {
        let mut map = self.sources.lock().unwrap();
        map.entry(id.to_string())
            .or_insert_with(|| {
                let s = LogSource::new(id, self.limits);
                if let Some((d, sel)) = self.disk.lock().unwrap().as_ref()
                    && sel(id)
                {
                    *s.disk.lock().unwrap() = Some(d.clone());
                }
                s
            })
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<Arc<LogSource>> {
        self.sources.lock().unwrap().get(id).cloned()
    }

    /// Info for all sources, sorted by `source_id`.
    pub fn list(&self) -> Vec<SourceInfo> {
        let srcs: Vec<_> = self.sources.lock().unwrap().values().cloned().collect();
        let mut v: Vec<_> = srcs.iter().map(|s| s.info()).collect();
        v.sort_by(|a, b| a.source_id.cmp(&b.source_id));
        v
    }

    /// Housekeeping needs only the operation IDs, not sorted status projections
    /// or a lock on every live log stream.
    pub(crate) fn operation_ids(&self) -> Vec<String> {
        self.sources
            .lock()
            .unwrap()
            .keys()
            .filter_map(|k| k.strip_prefix("op:").map(str::to_owned))
            .collect()
    }

    /// Remove a source from the hub and close it (subscribers get `End`).
    pub fn remove(&self, id: &str) -> Option<Arc<LogSource>> {
        let s = self.sources.lock().unwrap().remove(id);
        if let Some(s) = &s {
            s.close();
        }
        s
    }
}

enum QItem {
    Rec(Arc<LogRecord>),
    Gap(u64, u64),
}

struct SubState {
    queue: VecDeque<QItem>,
    /// Number of `Rec` items in `queue`.
    recs: usize,
    /// Source closed with this last seq.
    ended: Option<u64>,
}

struct SubShared {
    state: Mutex<SubState>,
    notify: Notify,
}

struct Inner {
    records: VecDeque<Arc<LogRecord>>,
    bytes: u64,
    next_seq: u64,
    status: String,
    closed: bool,
    subs: HashMap<u64, Arc<SubShared>>,
    next_sub: u64,
}

/// One logical output source.
pub struct LogSource {
    id: String,
    limits: LogLimits,
    inner: Arc<Mutex<Inner>>,
    disk: Mutex<Option<super::disk::DiskSink>>,
}

fn rec_bytes(r: &LogRecord) -> u64 {
    r.text.len() as u64 + RECORD_OVERHEAD
}

impl LogSource {
    /// Create a standalone source (normally obtained via [`LogHub::source`]).
    pub fn new(id: &str, limits: LogLimits) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_string(),
            limits,
            inner: Arc::new(Mutex::new(Inner {
                records: VecDeque::new(),
                bytes: 0,
                next_seq: 1,
                status: "open".into(),
                closed: false,
                subs: HashMap::new(),
                next_sub: 1,
            })),
            disk: Mutex::new(None),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn limits(&self) -> LogLimits {
        self.limits
    }

    /// Append a record; returns its seq. Never blocks on subscribers.
    /// Records pushed after [`close`](Self::close) are still retained but
    /// not delivered to (already ended) subscribers.
    pub fn push(&self, stream: StreamKind, generation: Option<&str>, text: &str, truncated: bool) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let seq = g.next_seq;
        g.next_seq += 1;
        let rec = Arc::new(LogRecord {
            source_id: self.id.clone(),
            seq,
            ts_ms: now_ms(),
            stream,
            generation: generation.map(str::to_string),
            text: text.to_string(),
            truncated,
        });
        if let Some(d) = self.disk.lock().unwrap().as_ref() {
            d.record(&rec);
        }
        g.bytes += rec_bytes(&rec);
        g.records.push_back(rec.clone());
        while g.records.len() > 1 && (g.bytes > self.limits.history_bytes || g.records.len() as u64 > self.limits.history_records) {
            if let Some(old) = g.records.pop_front() {
                g.bytes -= rec_bytes(&old);
            }
        }
        let cap = self.limits.subscriber_queue.max(1);
        for sub in g.subs.values() {
            let mut st = sub.state.lock().unwrap();
            if st.ended.is_some() {
                continue;
            }
            if st.recs >= cap {
                // Drop for this subscriber only; extend or add a gap marker.
                // Gap markers do not count against `cap`, so they are never lost.
                match st.queue.back_mut() {
                    Some(QItem::Gap(_, to)) if *to + 1 == seq => *to = seq,
                    _ => st.queue.push_back(QItem::Gap(seq, seq)),
                }
            } else {
                st.queue.push_back(QItem::Rec(rec.clone()));
                st.recs += 1;
            }
            drop(st);
            sub.notify.notify_one();
        }
        seq
    }

    /// Set a free-form status such as `waiting_for_file`, `permission_denied`,
    /// `open`, `read_failed`. Use [`close`](Self::close) for `closed`.
    pub fn set_status(&self, s: &str) {
        if s == "closed" {
            self.close();
            return;
        }
        self.inner.lock().unwrap().status = s.to_string();
    }

    pub fn status(&self) -> String {
        self.inner.lock().unwrap().status.clone()
    }

    /// Mark the source closed; every subscriber receives `End` after its
    /// queued data.
    pub fn close(&self) {
        let mut g = self.inner.lock().unwrap();
        g.status = "closed".into();
        g.closed = true;
        let last = g.next_seq - 1;
        for sub in g.subs.values() {
            sub.state.lock().unwrap().ended.get_or_insert(last);
            sub.notify.notify_one();
        }
    }

    pub fn info(&self) -> SourceInfo {
        let g = self.inner.lock().unwrap();
        let last = g.next_seq - 1;
        SourceInfo {
            source_id: self.id.clone(),
            first_seq: g.records.front().map(|r| r.seq).unwrap_or(last + 1),
            last_seq: last,
            records: g.records.len() as u64,
            bytes: g.bytes,
            status: g.status.clone(),
        }
    }

    pub fn high_water(&self) -> u64 {
        self.inner.lock().unwrap().next_seq - 1
    }

    /// Select retained records per cursor/tail; returns (records, gap, H).
    fn select(g: &Inner, after_seq: Option<u64>, tail: Option<usize>, max_records: usize) -> (Vec<Arc<LogRecord>>, Option<(u64, u64)>, u64) {
        let h = g.next_seq - 1;
        let first = g.records.front().map(|r| r.seq).unwrap_or(h + 1);
        let mut gap = None;
        let start = match (after_seq, tail) {
            (Some(a), _) => {
                let want = a.saturating_add(1);
                if want < first && want <= h {
                    gap = Some((want, first - 1));
                }
                want.max(first)
            }
            (None, Some(n)) => (h + 1).saturating_sub(n.min(max_records) as u64).max(first),
            (None, None) => first,
        };
        let skip = start.saturating_sub(first) as usize;
        let recs = g.records.iter().skip(skip).take(max_records).cloned().collect();
        (recs, gap, h)
    }

    /// Read retained history. With `after_seq`, returns up to `max_records`
    /// records following the cursor; with `tail`, the last `tail` records
    /// (capped at `max_records`, keeping the newest).
    pub fn history(&self, after_seq: Option<u64>, tail: Option<usize>, max_records: usize) -> HistoryPage {
        let g = self.inner.lock().unwrap();
        let (recs, gap, h) = Self::select(&g, after_seq, tail, max_records);
        drop(g);
        HistoryPage {
            records: recs.into_iter().map(|r| (*r).clone()).collect(),
            gap,
            high_water: h,
        }
    }

    /// Open a subscription. In one critical section the retained history up
    /// to the high-water mark H is snapshotted and the live queue registered
    /// from H+1, so history is followed by live data with no duplicates and
    /// no silent loss. `after_seq` wins over `tail`; with neither, all
    /// retained history is delivered.
    pub fn subscribe(&self, after_seq: Option<u64>, tail: Option<usize>) -> LogSubscription {
        let mut g = self.inner.lock().unwrap();
        let (recs, gap, h) = Self::select(&g, after_seq, tail, usize::MAX);
        let mut initial: VecDeque<LogFrame> = VecDeque::new();
        if let Some((from, to)) = gap {
            initial.push_back(LogFrame::Gap {
                source_id: self.id.clone(),
                from_seq: from,
                to_seq: to,
                reason: "evicted".into(),
            });
        }
        let shared = Arc::new(SubShared {
            state: Mutex::new(SubState {
                queue: VecDeque::new(),
                recs: 0,
                ended: if g.closed { Some(h) } else { None },
            }),
            notify: Notify::new(),
        });
        let key = g.next_sub;
        g.next_sub += 1;
        g.subs.insert(key, shared.clone());
        drop(g);
        LogSubscription {
            id: uuid::Uuid::new_v4().to_string(),
            source_id: self.id.clone(),
            key,
            source: Arc::downgrade(&self.inner),
            history: recs.into(),
            initial,
            shared,
            done: false,
        }
    }
}

/// A live subscription: history first, then live records, with `Gap`
/// frames for anything dropped. Dropping it unregisters it from the source.
pub struct LogSubscription {
    id: String,
    source_id: String,
    key: u64,
    source: Weak<Mutex<Inner>>,
    initial: VecDeque<LogFrame>,
    history: VecDeque<Arc<LogRecord>>,
    shared: Arc<SubShared>,
    done: bool,
}

impl LogSubscription {
    pub fn subscription_id(&self) -> &str {
        &self.id
    }

    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    /// Next frame; `None` after `End` has been returned.
    pub async fn next(&mut self) -> Option<LogFrame> {
        if self.done {
            return None;
        }
        if let Some(f) = self.initial.pop_front() {
            return Some(f);
        }
        if let Some(r) = self.history.pop_front() {
            return Some(LogFrame::Record { record: (*r).clone() });
        }
        loop {
            if let Some(f) = self.try_live() {
                return Some(f);
            }
            if self.done {
                return None;
            }
            self.shared.notify.notified().await;
        }
    }

    /// Non-blocking variant of [`next`](Self::next) for live data only
    /// after history; returns `None` if nothing is ready.
    fn try_live(&mut self) -> Option<LogFrame> {
        let mut st = self.shared.state.lock().unwrap();
        match st.queue.pop_front() {
            Some(QItem::Rec(r)) => {
                st.recs -= 1;
                Some(LogFrame::Record { record: (*r).clone() })
            }
            Some(QItem::Gap(from, to)) => Some(LogFrame::Gap {
                source_id: self.source_id.clone(),
                from_seq: from,
                to_seq: to,
                reason: "overflow".into(),
            }),
            None => {
                if let Some(last) = st.ended {
                    self.done = true;
                    Some(LogFrame::End {
                        source_id: self.source_id.clone(),
                        last_seq: last,
                    })
                } else {
                    None
                }
            }
        }
    }
}

impl Drop for LogSubscription {
    fn drop(&mut self) {
        if let Some(inner) = self.source.upgrade()
            && let Ok(mut g) = inner.lock()
        {
            g.subs.remove(&self.key);
        }
    }
}
