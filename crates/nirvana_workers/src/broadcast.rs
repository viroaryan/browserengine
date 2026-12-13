//! Origin-scoped `BroadcastChannel` pub-sub hub (HTML §9.6).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), thread-safe (`Clone + Send + Sync`) so
//! sibling tabs and dedicated Web Workers sharing an origin exchange messages cleanly.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::clone::SerializedRecord;

pub const MAX_BROADCAST_QUEUE: usize = 4_096;

/// Opaque subscriber handle for one `BroadcastChannel` instance.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct BroadcastId(pub u64);

#[derive(Debug)]
struct Subscriber {
    origin: String,
    name: String,
    closed: bool,
    queue: VecDeque<SerializedRecord>,
}

/// Shared origin-keyed `BroadcastChannel` broker.
#[derive(Clone, Default)]
pub struct BroadcastHub {
    next_id: Arc<AtomicU64>,
    subs: Arc<Mutex<HashMap<BroadcastId, Subscriber>>>,
}

impl BroadcastHub {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            subs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Opens a new `BroadcastChannel` subscriber bound to `(origin, name)`.
    pub fn open(&self, origin: impl Into<String>, name: impl Into<String>) -> BroadcastId {
        let id = BroadcastId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            id,
            Subscriber {
                origin: origin.into(),
                name: name.into(),
                closed: false,
                queue: VecDeque::new(),
            },
        );
        id
    }

    /// Broadcasts `msg` to EVERY OTHER open subscriber matching `(sender.origin, sender.name)`.
    /// Per HTML §9.6, a channel never delivers its own `postMessage()` back to itself!
    /// Returns the number of recipient channels that received a copy.
    pub fn post_message(&self, sender: BroadcastId, msg: &SerializedRecord) -> Result<usize, &'static str> {
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        let (origin, name) = match map.get(&sender) {
            Some(s) if !s.closed => (s.origin.clone(), s.name.clone()),
            _ => return Err("InvalidStateError: BroadcastChannel is closed"),
        };
        let mut delivered = 0usize;
        for (&id, sub) in map.iter_mut() {
            if id != sender && !sub.closed && sub.origin == origin && sub.name == name {
                if sub.queue.len() >= MAX_BROADCAST_QUEUE {
                    sub.queue.pop_front();
                }
                sub.queue.push_back(msg.clone());
                delivered += 1;
            }
        }
        Ok(delivered)
    }

    /// Drains all queued messages for `id`.
    pub fn drain(&self, id: BroadcastId) -> Vec<SerializedRecord> {
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sub) = map.get_mut(&id) else {
            return Vec::new();
        };
        if sub.closed || sub.queue.is_empty() {
            return Vec::new();
        }
        sub.queue.drain(..).collect()
    }

    /// Closes and removes a `BroadcastChannel` subscriber.
    pub fn close(&self, id: BroadcastId) {
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sub) = map.get_mut(&id) {
            sub.closed = true;
            sub.queue.clear();
        }
    }

    /// True if the channel is still open.
    pub fn is_open(&self, id: BroadcastId) -> bool {
        let map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&id).is_some_and(|s| !s.closed)
    }
}
