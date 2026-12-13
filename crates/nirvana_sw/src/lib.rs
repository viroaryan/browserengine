//! `nirvana_sw` — Sovereign W3C Service Workers Engine (`#![forbid(unsafe_code)]`).
//!
//! Provides:
//! - W3C §4.2 secure-context validation, `Service-Worker-Allowed` max-scope checking,
//!   and longest-prefix scope matching (`scope`).
//! - Full Service Worker lifecycle state machine (`Parsed` -> `Installing` -> `Installed`
//!   -> `Activating` -> `Activated` -> `Redundant`), byte-for-byte update detection,
//!   `skipWaiting()`, `clients.claim()`, and `NSDB` registration persistence (`lifecycle`).
//! - `ServiceWorkerGlobalScope` execution engine with `caches` (connected to `StorageHub`),
//!   `ExtendableEvent.waitUntil`, `FetchEvent.respondWith`, `Response`/`Request`/`Headers`,
//!   `fetch()`, `clients.matchAll()`, Background Sync & Push events (`runtime`).
//! - Offline fetch router & bidirectional client <-> SW messaging (`router`).
#![forbid(unsafe_code)]

pub mod lifecycle;
pub mod router;
pub mod runtime;
pub mod scope;

pub use lifecycle::{
    ServiceWorkerRecord, ServiceWorkerState, SwClientInfo, SwRegistration, SwWorkerId,
};
pub use router::{ClientMessage, RegisterOptions, ServiceWorkerManager, SwScriptLoader};
pub use runtime::{FetchDispatchResult, SwNetworkFetcher, SwRealm, SwTurnEffects};
pub use scope::{
    NavigationPreloadState, SwError, UpdateViaCache, default_scope_for_script, is_secure_sw_url,
    match_longest_scope, resolve_and_validate_scope,
};
