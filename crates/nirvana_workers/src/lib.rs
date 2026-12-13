//! `nirvana_workers` — Sovereign Thread-Backed Web Workers, `MessageChannel`/`MessagePort`,
//! `BroadcastChannel`, `importScripts`, and HTML §2.7.3 Structured Clone Algorithm.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`).

pub mod atomics;
pub mod broadcast;
pub mod channel;
pub mod clone;
pub mod pool;
pub mod shared_worker;
pub mod worker;

pub use atomics::{
    AsyncWaitHandle, AtomicByteBuffer, AtomicElementKind, AtomicValue, AtomicsError,
    DEFAULT_MAX_SHARED_BUFFER_BYTES, DEFAULT_MAX_SHARED_BUFFERS, DEFAULT_MAX_TOTAL_SHARED_BYTES,
    SharedBarrier, SharedBufferId, SharedI32Queue, SharedLatch, SharedMemoryBlock,
    SharedMemoryConfig, SharedMemoryHub, SharedMemoryStats, SharedMutex, SharedOnce,
    SharedRingBuffer, SharedRwLock, SharedSemaphore, SharedSeqLock, SharedTypedView,
    WaitAsyncResult, WaitResult, WaitableI32Cell, WaitableI64Cell, js_notify_count,
    js_number_to_atomic_value, js_timeout_to_duration, js_to_int8, js_to_int16, js_to_int32,
    js_to_uint8, js_to_uint16, js_to_uint32,
};
pub use broadcast::{BroadcastHub, BroadcastId};
pub use channel::PortHub;
pub use clone::{
    CloneNode, CloneTypedArrayKind, CloneVal, DataCloneError, PortId, SerializedRecord,
    structured_deserialize, structured_serialize,
};
pub use pool::{DEFAULT_ORIGIN_WORKER_CAP, WorkerPoolStats, WorkerTelemetry};
pub use shared_worker::{
    MAX_SHARED_WORKERS, SharedWorkerClient, SharedWorkerConnect, SharedWorkerError,
    SharedWorkerHub, SharedWorkerId, SharedWorkerKey,
};
pub use worker::{
    MAX_WORKERS_PER_PAGE, ScriptLoader, WorkerConfig, WorkerEvent, WorkerHandle, WorkerId,
    WorkerManager,
};
