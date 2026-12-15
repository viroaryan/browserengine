//! The bytes behind `ArrayBuffer` and `SharedArrayBuffer` objects.
//!
//! An `ArrayBuffer` owns its bytes. A `SharedArrayBuffer` holds a [`SharedMemory`],
//! which other agents (a `Vm` on another thread) can hold too: that is how a worker
//! and its page see the same memory, and how `Atomics.wait` in one is woken by
//! `Atomics.notify` in the other.
//!
//! All access to shared bytes goes through one mutex per buffer, so plain reads never
//! tear and every `Atomics` read-modify-write is atomic against every other agent.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A block of bytes that several agents can use at once. Cloning the handle
/// shares the bytes.
#[derive(Clone, Debug)]
pub struct SharedMemory(Arc<Block>);

#[derive(Debug)]
struct Block {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Debug)]
pub(crate) struct State {
    bytes: Vec<u8>,
    /// Agents suspended on this block, oldest first.
    waiters: Vec<(usize, WaitToken)>,
}

/// Set by the `Atomics.notify` that wakes one waiter.
#[derive(Clone, Debug, Default)]
pub(crate) struct WaitToken(Arc<AtomicBool>);

impl WaitToken {
    pub(crate) fn is_woken(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

fn lock(block: &Block) -> MutexGuard<'_, State> {
    // A panic while holding the lock leaves plain bytes, which stay usable.
    block.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Two handles are equal when they are the same block.
impl PartialEq for SharedMemory {
    fn eq(&self, other: &Self) -> bool {
        self.same_block(other)
    }
}

impl SharedMemory {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        SharedMemory(Arc::new(Block { state: Mutex::new(State { bytes, waiters: Vec::new() }), wake: Condvar::new() }))
    }

    /// The current length in bytes (a growable buffer can grow under any holder).
    pub fn len(&self) -> usize {
        lock(&self.0).bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn same_block(&self, other: &SharedMemory) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// How many handles hold the block: buffers, waiters and host handles.
    pub(crate) fn holders(&self) -> usize {
        Arc::strong_count(&self.0)
    }

    /// Registers a waiter at `index` if `still_expected` holds for the bytes. The check
    /// and the registration are one step, so no notify can fall between them.
    pub(crate) fn enqueue_waiter(&self, index: usize, still_expected: impl FnOnce(&[u8]) -> bool) -> Option<WaitToken> {
        let mut state = lock(&self.0);
        if !still_expected(&state.bytes) {
            return None;
        }
        let token = WaitToken::default();
        state.waiters.push((index, token.clone()));
        Some(token)
    }

    /// Blocks until `token` is woken, `deadline` passes or `interrupt` is raised.
    /// Returns whether it was woken.
    pub(crate) fn block_on(&self, token: &WaitToken, deadline: Instant, interrupt: Option<&AtomicBool>) -> bool {
        let mut state = lock(&self.0);
        while !token.is_woken() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || interrupt.is_some_and(|i| i.load(Ordering::Acquire)) {
                break;
            }
            // Look at `interrupt` now and then; nothing signals the condvar for it.
            let left = if interrupt.is_some() { left.min(Duration::from_millis(10)) } else { left };
            state = self.0.wake.wait_timeout(state, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        state.waiters.retain(|(_, t)| !Arc::ptr_eq(&t.0, &token.0));
        token.is_woken()
    }

    /// Drops a waiter that gave up without blocking (an expired `waitAsync`).
    pub(crate) fn cancel_waiter(&self, token: &WaitToken) {
        lock(&self.0).waiters.retain(|(_, t)| !Arc::ptr_eq(&t.0, &token.0));
    }

    /// Wakes up to `count` waiters on `index`, oldest first, and returns how many.
    pub(crate) fn notify(&self, index: usize, count: f64) -> usize {
        let mut state = lock(&self.0);
        let mut woken = 0usize;
        state.waiters.retain(|(i, token)| {
            if *i != index || woken as f64 >= count {
                return true;
            }
            token.0.store(true, Ordering::Release);
            woken += 1;
            false
        });
        drop(state);
        self.0.wake.notify_all();
        woken
    }
}

/// The storage of one buffer object.
#[derive(Clone, Debug)]
pub(crate) enum BufData {
    Local(Vec<u8>),
    Shared(SharedMemory),
}

impl From<Vec<u8>> for BufData {
    fn from(bytes: Vec<u8>) -> Self {
        BufData::Local(bytes)
    }
}

impl BufData {
    pub(crate) fn len(&self) -> usize {
        match self {
            BufData::Local(b) => b.len(),
            BufData::Shared(m) => m.len(),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.bytes().capacity()
    }

    /// The bytes, locked while the guard lives. Don't hold two guards at once.
    pub(crate) fn bytes(&self) -> Bytes<'_> {
        match self {
            BufData::Local(b) => Bytes::Local(b),
            BufData::Shared(m) => Bytes::Shared(lock(&m.0)),
        }
    }

    pub(crate) fn bytes_mut(&mut self) -> BytesMut<'_> {
        match self {
            BufData::Local(b) => BytesMut::Local(b),
            BufData::Shared(m) => BytesMut::Shared(lock(&m.0)),
        }
    }
}

pub(crate) enum Bytes<'a> {
    Local(&'a Vec<u8>),
    Shared(MutexGuard<'a, State>),
}

impl Deref for Bytes<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        match self {
            Bytes::Local(b) => b,
            Bytes::Shared(s) => &s.bytes,
        }
    }
}

pub(crate) enum BytesMut<'a> {
    Local(&'a mut Vec<u8>),
    Shared(MutexGuard<'a, State>),
}

impl Deref for BytesMut<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        match self {
            BytesMut::Local(b) => b,
            BytesMut::Shared(s) => &s.bytes,
        }
    }
}

impl DerefMut for BytesMut<'_> {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        match self {
            BytesMut::Local(b) => b,
            BytesMut::Shared(s) => &mut s.bytes,
        }
    }
}
