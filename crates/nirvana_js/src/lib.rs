//! JavaScript realm sandbox for Nirvana, running on priti12 (Nirvana's own engine).
//!
//! One realm per document (see [`runtime::JsRuntime`]), origin-keyed and quota-limited
//! Web Storage, modular DOM/Web API bindings, and a cooperative per-frame script budget.
#![forbid(unsafe_code)]

pub mod budget;
pub mod console;
pub mod dom;
pub mod dom_binding;
pub mod engine;
pub mod events;
pub(crate) mod host;
pub mod idb;
pub mod module_loader;
pub mod net;
pub mod permissions;
pub mod runtime;
pub mod storage;
pub mod subtle_crypto;
pub mod sw;
pub mod timers;
pub mod wasm;
pub mod webapi;
pub mod webgl;
pub mod workers;
pub mod ws;

pub use budget::{BudgetAbort, ScriptBudget};
pub use console::{LogEntry, LogLevel};
pub use dom::{DomHandle, ScrollIntent, SharedDom};
pub use events::{EventRegistry, EventTargetId};
pub use permissions::{PageRequests, PermissionState, SitePermissions, WebNotification};
pub use runtime::JsRuntime;
pub use storage::{LocalStore, StorageBackend};
pub use timers::{Timer, TimerQueue};
