//! `nirvana_workers` — Sovereign Thread-Backed Web Workers, `MessageChannel`/`MessagePort`,
//! `BroadcastChannel`, `importScripts`, and HTML §2.7.3 Structured Clone Algorithm.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`).

pub mod broadcast;
pub mod channel;
pub mod clone;
pub mod pool;
pub mod shared_worker;
pub mod worker;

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
