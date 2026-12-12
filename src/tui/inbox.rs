//! Bounded delivery from asynchronous requests to the render thread.
//! Responses and terminal deltas use backpressure. Views replace older views.
//! Log fan-out cannot await, so an evicted prefix becomes an explicit gap.

use super::background::Msg;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const CONTROL_QUEUE: usize = 64;
const LOG_QUEUE: usize = 512;
const LOG_BYTES: usize = 4 * 1024 * 1024;
const CONTROL_PER_FRAME: usize = 32;
const LOG_PER_FRAME: usize = 128;

#[derive(Default)]
struct Latest {
    config: Option<Value>,
    snapshot: Option<Value>,
    disconnected: Option<String>,
    session: Option<Value>,
}

#[derive(Default)]
struct Logs {
    generation: u64,
    frames: VecDeque<Value>,
    bytes: usize,
    gap: Option<(u64, u64)>,
}

fn text_bytes(frame: &Value) -> usize {
    frame["record"]["text"].as_str().map_or(0, str::len)
}

impl Logs {
    fn push(&mut self, generation: u64, frame: Value) {
        if generation < self.generation {
            return;
        }
        if generation > self.generation {
            *self = Self {
                generation,
                ..Default::default()
            };
        }
        self.bytes += text_bytes(&frame);
        self.frames.push_back(frame);
        while self.frames.len() > LOG_QUEUE || self.bytes > LOG_BYTES {
            let evicted = self.pop().expect("overloaded log queue is not empty");
            // Preserve a server-side gap if the subscriber was already lagging.
            let range = match evicted["type"].as_str() {
                Some("record") => evicted["record"]["seq"].as_u64().map(|seq| (seq, seq)),
                Some("gap") => evicted["from_seq"].as_u64().zip(evicted["to_seq"].as_u64()),
                _ => None,
            };
            if let Some((from, to)) = range {
                self.gap = Some((self.gap.map_or(from, |g| g.0), to));
            }
        }
    }

    fn pop(&mut self) -> Option<Value> {
        let frame = self.frames.pop_front()?;
        self.bytes -= text_bytes(&frame);
        Some(frame)
    }

    fn take_batch(&mut self, batch: &mut Vec<Msg>) {
        let generation = self.generation;
        if let Some((from, to)) = self.gap.take() {
            batch.push(Msg::Log {
                generation,
                frame: json!({"type":"gap", "from_seq":from, "to_seq":to, "reason":"TUI backlog"}),
            });
        }
        for _ in 0..LOG_PER_FRAME {
            let Some(frame) = self.pop() else { break };
            batch.push(Msg::Log { generation, frame });
        }
    }
}

#[derive(Clone)]
pub(super) struct Sender {
    tx: mpsc::Sender<Msg>,
    latest: Arc<Mutex<Latest>>,
    logs: Arc<Mutex<Logs>>,
}

pub(super) struct Receiver {
    rx: mpsc::Receiver<Msg>,
    latest: Arc<Mutex<Latest>>,
    logs: Arc<Mutex<Logs>>,
}

pub(super) fn channel() -> (Sender, Receiver) {
    let (tx, rx) = mpsc::channel(CONTROL_QUEUE);
    let latest = Arc::new(Mutex::new(Latest::default()));
    let logs = Arc::new(Mutex::new(Logs::default()));
    (
        Sender {
            tx,
            latest: latest.clone(),
            logs: logs.clone(),
        },
        Receiver { rx, latest, logs },
    )
}

impl Sender {
    pub(super) async fn send(&self, message: Msg) -> Result<(), ()> {
        if self.tx.is_closed() {
            return Err(());
        }
        match message {
            Msg::Config(config) => self.latest.lock().unwrap().config = Some(config),
            Msg::Snapshot(snapshot) => {
                let mut latest = self.latest.lock().unwrap();
                latest.snapshot = Some(snapshot);
                latest.disconnected = None;
            }
            Msg::Disconnected(reason) => self.latest.lock().unwrap().disconnected = Some(reason),
            Msg::Session(session) => {
                let mut latest = self.latest.lock().unwrap();
                let updated = |v: &Value| v["last_activity_ms"].as_i64().unwrap_or(0);
                if latest.session.as_ref().is_none_or(|v| updated(&session) >= updated(v)) {
                    latest.session = Some(session);
                }
            }
            event => self.tx.send(event).await.map_err(|_| ())?,
        }
        Ok(())
    }

    pub(super) fn log(&self, generation: u64, frame: Value) -> bool {
        if self.tx.is_closed() {
            return false;
        }
        self.logs.lock().unwrap().push(generation, frame);
        true
    }
}

impl Receiver {
    /// Bound work per render pass even if a producer continuously refills a queue.
    /// Never hold a queue lock while updating UI state or drawing.
    pub(super) fn batch(&mut self) -> Vec<Msg> {
        let mut batch = Vec::new();
        for _ in 0..CONTROL_PER_FRAME {
            let Ok(event) = self.rx.try_recv() else { break };
            batch.push(event);
        }
        let latest = std::mem::take(&mut *self.latest.lock().unwrap());
        batch.extend(latest.config.map(Msg::Config));
        batch.extend(latest.snapshot.map(Msg::Snapshot));
        batch.extend(latest.disconnected.map(Msg::Disconnected));
        batch.extend(latest.session.map(Msg::Session));
        self.logs.lock().unwrap().take_batch(&mut batch);
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(seq: u64) -> Value {
        json!({"type":"record","record":{"seq":seq,"text":"hello"}})
    }

    #[tokio::test]
    async fn bursts_keep_the_latest_snapshot_a_visible_gap_and_reliable_responses() {
        let (tx, mut rx) = channel();
        tx.log(1, json!({"type":"gap","from_seq":1,"to_seq":8}));
        for seq in 9..=LOG_QUEUE as u64 + 20 {
            tx.log(1, record(seq));
            tx.send(Msg::Snapshot(json!({"rev":seq}))).await.unwrap();
        }
        tx.send(Msg::Operation(json!({"id":"done"}))).await.unwrap();
        let batch = rx.batch();
        assert_eq!(batch.len(), LOG_PER_FRAME + 3);
        assert!(matches!(&batch[0],Msg::Operation(v) if v["id"]=="done"));
        assert!(matches!(&batch[1],Msg::Snapshot(v) if v["rev"]==LOG_QUEUE+20));
        assert!(matches!(&batch[2],Msg::Log{frame,..} if frame["type"]=="gap" && frame["from_seq"]==1 && frame["to_seq"]==20));
        assert!(matches!(&batch[3],Msg::Log{frame,..} if frame["record"]["seq"]==21));
        assert_eq!(rx.batch().len(), LOG_PER_FRAME);
        tx.log(2, record(1));
        tx.log(1, record(9999));
        assert!(matches!(rx.batch().as_slice(),[Msg::Log{generation:2,frame}] if frame["record"]["seq"]==1));
        drop(rx);
        assert!(!tx.log(2, record(2)));
    }

    #[tokio::test]
    async fn terminal_events_backpressure_in_order_and_logs_have_a_separate_byte_limit() {
        let (tx, mut rx) = channel();
        for n in 0..CONTROL_QUEUE {
            tx.send(Msg::TermClosed {
                generation: n as u64,
                reason: String::new(),
            })
            .await
            .unwrap();
        }
        let waiting = tx.send(Msg::Notice("done".into()));
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let mut large = record(1);
        large["record"]["text"] = Value::String("x".repeat(LOG_BYTES));
        tx.log(1, large);
        tx.log(1, record(2));
        let batch = rx.batch();
        assert_eq!(batch.len(), CONTROL_PER_FRAME + 2);
        assert!(matches!(&batch[CONTROL_PER_FRAME],Msg::Log{frame,..} if frame["type"]=="gap" && frame["to_seq"]==1));
        waiting.await.unwrap();
        let rest = rx.batch();
        for (n, event) in batch[..CONTROL_PER_FRAME].iter().chain(rest.iter()).enumerate() {
            assert!(matches!(event,Msg::TermClosed{generation,..} if *generation==n as u64));
        }
        assert!(matches!(rx.batch().as_slice(),[Msg::Notice(message)] if message=="done"));
    }
}
