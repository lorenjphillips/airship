use crate::decisions::Decision;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const MAX_EVENTS: usize = 256;
const MAX_BYTES: usize = 1024 * 1024;
const GLOBAL_BYTES: usize = 8 * MAX_BYTES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub generation: String,
    #[serde(with = "decimal")]
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub cursor: Cursor,
    pub transaction_id: String,
    pub kind: String,
    pub entity_id: String,
    pub revision: u64,
    pub visibility: String,
    pub payload: String,
    pub created_at: u64,
}

#[derive(Clone, Debug)]
pub enum Frame {
    SnapshotBegin(Cursor),
    SnapshotChunk(Vec<Decision>),
    SnapshotUnits(crate::units::view::Snapshot),
    SnapshotEnd(Cursor),
    Event(Arc<Event>),
    Checkpoint(Cursor),
    CaughtUp(Cursor),
    ResyncRequired,
}

struct Pending {
    event: Arc<Event>,
    bytes: usize,
    queued: Instant,
}

struct Queue {
    pending: VecDeque<Pending>,
    bytes: usize,
    resync: bool,
    closed: bool,
}

pub(crate) struct Subscriber {
    queue: Mutex<Queue>,
    notify: Notify,
    global_bytes: Arc<AtomicUsize>,
    principal: String,
    watermark: u64,
}

pub struct Subscription {
    initial: VecDeque<(Frame, usize)>,
    initial_bytes: Arc<AtomicUsize>,
    pub(crate) subscriber: Arc<Subscriber>,
    last: Option<Cursor>,
    done: bool,
    created: Instant,
}

impl Subscription {
    pub(crate) fn new(
        principal: String,
        watermark: u64,
        global_bytes: Arc<AtomicUsize>,
        initial_bytes: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            initial: VecDeque::new(),
            initial_bytes,
            subscriber: Arc::new(Subscriber {
                queue: Mutex::new(Queue {
                    pending: VecDeque::new(),
                    bytes: 0,
                    resync: false,
                    closed: false,
                }),
                notify: Notify::new(),
                global_bytes,
                principal,
                watermark,
            }),
            last: None,
            done: false,
            created: Instant::now(),
        }
    }

    pub(crate) fn weak(&self) -> Weak<Subscriber> {
        Arc::downgrade(&self.subscriber)
    }

    pub(crate) fn remaining_initial(&self) -> usize {
        (16 * 1024 * 1024usize).saturating_sub(self.initial_bytes.load(Ordering::Relaxed))
    }

    pub(crate) fn push_initial(&mut self, frame: Frame) -> crate::storage::Result<bool> {
        let bytes = match &frame {
            Frame::SnapshotChunk(decisions) => serde_json::to_vec(decisions)?.len(),
            Frame::SnapshotUnits(units) => serde_json::to_vec(units)?.len(),
            Frame::Event(event) => serde_json::to_vec(event.as_ref())?.len(),
            _ => 256,
        };
        if self
            .initial_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
                (total + bytes <= 16 * 1024 * 1024).then_some(total + bytes)
            })
            .is_err()
        {
            self.resync();
            return Ok(false);
        }
        self.initial.push_back((frame, bytes));
        Ok(true)
    }

    fn clear_initial(&mut self) {
        let bytes: usize = self.initial.drain(..).map(|(_, bytes)| bytes).sum();
        self.initial_bytes.fetch_sub(bytes, Ordering::Relaxed);
    }

    pub(crate) fn resync(&mut self) {
        self.clear_initial();
        self.subscriber.invalidate();
    }

    pub async fn next(&mut self) -> Option<Frame> {
        loop {
            if self.done {
                return None;
            }
            let notified = self.subscriber.notify.notified();
            let frame = {
                let mut queue = self.subscriber.queue.lock().ok()?;
                if self.created.elapsed() > Duration::from_secs(30) && !self.initial.is_empty()
                    || queue
                        .pending
                        .front()
                        .is_some_and(|item| item.queued.elapsed() > Duration::from_secs(30))
                {
                    self.subscriber.clear(&mut queue);
                    queue.resync = true;
                }
                if queue.resync {
                    let bytes: usize = self.initial.drain(..).map(|(_, bytes)| bytes).sum();
                    self.initial_bytes.fetch_sub(bytes, Ordering::Relaxed);
                    self.done = true;
                    Some(Frame::ResyncRequired)
                } else if let Some((frame, bytes)) = self.initial.pop_front() {
                    self.initial_bytes.fetch_sub(bytes, Ordering::Relaxed);
                    Some(frame)
                } else if let Some(item) = queue.pending.pop_front() {
                    queue.bytes -= item.bytes;
                    self.subscriber
                        .global_bytes
                        .fetch_sub(item.bytes, Ordering::Relaxed);
                    if item.event.visibility == "public"
                        || item.event.visibility == self.subscriber.principal
                    {
                        Some(Frame::Event(item.event))
                    } else {
                        Some(Frame::Checkpoint(item.event.cursor.clone()))
                    }
                } else if queue.closed {
                    self.done = true;
                    return None;
                } else {
                    None
                }
            };
            if let Some(frame) = frame {
                let cursor = match &frame {
                    Frame::Event(event) => Some(&event.cursor),
                    Frame::Checkpoint(cursor) => Some(cursor),
                    _ => None,
                };
                if let Some(cursor) = cursor {
                    if self.last.as_ref().is_some_and(|last| {
                        last.generation == cursor.generation && last.seq >= cursor.seq
                    }) {
                        continue;
                    }
                    self.last = Some(cursor.clone());
                }
                return Some(frame);
            }
            notified.await;
        }
    }
}

impl Subscriber {
    fn clear(&self, queue: &mut Queue) {
        self.global_bytes.fetch_sub(queue.bytes, Ordering::Relaxed);
        queue.bytes = 0;
        queue.pending.clear();
    }

    pub(crate) fn invalidate(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            self.clear(&mut queue);
            queue.resync = true;
        }
        self.notify.notify_one();
    }

    pub(crate) fn close(&self) {
        if let Ok(mut queue) = self.queue.lock() {
            queue.closed = true;
        }
        self.notify.notify_one();
    }

    pub(crate) fn publish(&self, event: Arc<Event>, bytes: usize) {
        if event.cursor.seq <= self.watermark {
            return;
        }
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        if queue.resync || queue.closed {
            return;
        }
        if queue.pending.len() >= MAX_EVENTS
            || queue.bytes + bytes > MAX_BYTES
            || queue
                .pending
                .front()
                .is_some_and(|item| item.queued.elapsed() > Duration::from_secs(30))
            || self
                .global_bytes
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |total| {
                    (total + bytes <= GLOBAL_BYTES).then_some(total + bytes)
                })
                .is_err()
        {
            self.clear(&mut queue);
            queue.resync = true;
        } else {
            queue.bytes += bytes;
            queue.pending.push_back(Pending {
                event,
                bytes,
                queued: Instant::now(),
            });
        }
        drop(queue);
        self.notify.notify_one();
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        if let Ok(queue) = self.queue.get_mut() {
            self.global_bytes.fetch_sub(queue.bytes, Ordering::Relaxed);
        }
    }
}

mod decimal {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.clear_initial();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64) -> Arc<Event> {
        Arc::new(Event {
            cursor: Cursor {
                generation: "generation-test".into(),
                seq,
            },
            transaction_id: "transaction-test".into(),
            kind: "test".into(),
            entity_id: "entity-test".into(),
            revision: 1,
            visibility: "private:other".into(),
            payload: "{}".into(),
            created_at: 0,
        })
    }

    fn subscription() -> Subscription {
        Subscription::new(
            "principal:test".into(),
            0,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        )
    }

    fn next(subscription: &mut Subscription) -> Result<Option<Frame>, Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        Ok(runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), subscription.next()).await
        })?)
    }

    #[test]
    fn byte_overflow_and_lag_require_resync() -> Result<(), Box<dyn std::error::Error>> {
        let mut bytes = subscription();
        for seq in 1..=65 {
            bytes.subscriber.publish(event(seq), 16384);
        }
        assert!(matches!(next(&mut bytes)?, Some(Frame::ResyncRequired)));
        assert_eq!(bytes.subscriber.global_bytes.load(Ordering::Relaxed), 0);
        let mut lag = subscription();
        lag.subscriber.publish(event(1), 100);
        if let Ok(mut queue) = lag.subscriber.queue.lock()
            && let Some(item) = queue.pending.front_mut()
        {
            item.queued = Instant::now() - Duration::from_secs(31);
        }
        assert!(matches!(next(&mut lag)?, Some(Frame::ResyncRequired)));
        Ok(())
    }

    #[test]
    fn hidden_events_checkpoint_and_duplicate_cursors_are_filtered()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut subscription = subscription();
        subscription.subscriber.publish(event(1), 100);
        subscription.subscriber.publish(event(1), 100);
        subscription.subscriber.publish(event(2), 100);
        for seq in [1, 2] {
            assert!(
                matches!(next(&mut subscription)?,Some(Frame::Checkpoint(cursor)) if cursor.seq == seq)
            );
        }
        assert_eq!(
            subscription.subscriber.global_bytes.load(Ordering::Relaxed),
            0
        );
        Ok(())
    }

    #[test]
    fn snapshot_memory_and_stream_deadline_are_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let global = Arc::new(AtomicUsize::new(16 * 1024 * 1024));
        let mut full = Subscription::new(
            "principal:test".into(),
            0,
            Arc::new(AtomicUsize::new(0)),
            global.clone(),
        );
        assert!(!full.push_initial(Frame::SnapshotBegin(event(1).cursor.clone()))?);
        assert!(matches!(next(&mut full)?, Some(Frame::ResyncRequired)));
        assert_eq!(global.load(Ordering::Relaxed), 16 * 1024 * 1024);
        let mut stalled = subscription();
        stalled.push_initial(Frame::SnapshotBegin(event(1).cursor.clone()))?;
        stalled.created = Instant::now() - Duration::from_secs(31);
        assert!(matches!(next(&mut stalled)?, Some(Frame::ResyncRequired)));
        assert_eq!(stalled.initial_bytes.load(Ordering::Relaxed), 0);
        Ok(())
    }
}
