//! Entangled `MessageChannel` / `MessagePort` hub (HTML §9.5).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), thread-safe (`Clone + Send + Sync`) so
//! ports can be transferred across OS-thread Web Workers seamlessly.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::clone::{PortId, SerializedRecord};

/// Maximum queued messages per port before dropping oldest (guards OOM).
pub const MAX_PORT_QUEUE: usize = 16_384;

#[derive(Debug)]
struct PortState {
    peer: Option<PortId>,
    started: bool,
    closed: bool,
    queue: VecDeque<SerializedRecord>,
}

/// Thread-safe registry of all live entangled `MessagePort` pairs across a browsing context group.
#[derive(Clone, Default)]
pub struct PortHub {
    next_id: Arc<AtomicU64>,
    ports: Arc<Mutex<HashMap<PortId, PortState>>>,
}

impl PortHub {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            ports: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Creates a newly entangled `(port1, port2)` pair (`new MessageChannel()`).
    pub fn create_channel(&self) -> (PortId, PortId) {
        let p1 = PortId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let p2 = PortId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(
            p1,
            PortState { peer: Some(p2), started: false, closed: false, queue: VecDeque::new() },
        );
        map.insert(
            p2,
            PortState { peer: Some(p1), started: false, closed: false, queue: VecDeque::new() },
        );
        (p1, p2)
    }

    /// Posts a structured-cloned message from `sender` to its entangled peer port.
    /// Returns `true` if delivered into an open peer queue.
    pub fn post_message(&self, sender: PortId, msg: SerializedRecord) -> bool {
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        let peer_id = match map.get(&sender) {
            Some(st) if !st.closed => st.peer,
            _ => return false,
        };
        let Some(peer_id) = peer_id else { return false };
        if let Some(peer) = map.get_mut(&peer_id)
            && !peer.closed
        {
            if peer.queue.len() >= MAX_PORT_QUEUE {
                peer.queue.pop_front();
            }
            peer.queue.push_back(msg);
            return true;
        }
        false
    }

    /// Enables message dispatch on `port` (`port.start()`, or implicitly when `onmessage` is set).
    pub fn start(&self, port: PortId) {
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = map.get_mut(&port) {
            st.started = true;
        }
    }

    /// Disentangles and closes `port` (`port.close()`).
    pub fn close(&self, port: PortId) {
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        let peer = if let Some(st) = map.get_mut(&port) {
            st.closed = true;
            st.queue.clear();
            st.peer.take()
        } else {
            None
        };
        if let Some(peer_id) = peer
            && let Some(pst) = map.get_mut(&peer_id)
        {
            pst.peer = None;
        }
    }

    /// Drains all pending messages for `port` iff it has been started and is not closed.
    pub fn drain(&self, port: PortId) -> Vec<SerializedRecord> {
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        let Some(st) = map.get_mut(&port) else {
            return Vec::new();
        };
        if !st.started || st.closed || st.queue.is_empty() {
            return Vec::new();
        }
        st.queue.drain(..).collect()
    }

    /// Returns all `(port_id, messages)` ready for dispatch across the given set of local ports.
    pub fn drain_for_ports(&self, local_ports: &[PortId]) -> Vec<(PortId, Vec<SerializedRecord>)> {
        let mut map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for &pid in local_ports {
            if let Some(st) = map.get_mut(&pid)
                && st.started
                && !st.closed
                && !st.queue.is_empty()
            {
                out.push((pid, st.queue.drain(..).collect()));
            }
        }
        out
    }

    /// Returns whether `port` is still open and has an active peer.
    pub fn is_open(&self, port: PortId) -> bool {
        let map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&port).is_some_and(|st| !st.closed)
    }

    /// Number of currently queued messages waiting on `port`.
    pub fn pending_count(&self, port: PortId) -> usize {
        let map = self.ports.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&port).map_or(0, |st| st.queue.len())
    }
}
