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
pub mod push_sync;
pub mod router;
pub mod runtime;
pub mod scope;

pub use lifecycle::{
    ServiceWorkerRecord, ServiceWorkerState, SwClientInfo, SwRegistration, SwWorkerId,
};
pub use push_sync::{
    DEFAULT_MIN_PERIODIC_INTERVAL_MS, DEFAULT_PERIODIC_BUDGET_WINDOW_MS,
    DEFAULT_PERIODIC_MAX_FIRES_PER_WINDOW, DEFAULT_PUSH_SUBSCRIPTION_TTL_MS,
    DEFAULT_SYNC_BASE_BACKOFF_MS, DEFAULT_SYNC_MAX_ATTEMPTS, DEFAULT_SYNC_MAX_BACKOFF_MS,
    DeviceEnvironment, MAX_PUSH_PAYLOAD_BYTES, MAX_VAPID_JWT_LIFETIME_SECS,
    NAVIGATION_PRELOAD_HEADER_NAME, NavigationPreloadHandle, NavigationPreloadManager,
    NavigationPreloadPlan, NavigationPreloadStatus, PeriodicSyncBudget, PeriodicSyncConfig,
    PeriodicSyncEventRecord, PeriodicSyncManager, PeriodicSyncRegistration, PreloadResponse,
    PushDeliveryHeaders, PushEncryptionKeyName, PushEventRecord, PushManager, PushManagerConfig,
    PushMessageData, PushPermissionState, PushSubscription, PushSubscriptionChangeEvent,
    PushSubscriptionOptions, PushSyncHub, PushUrgency, SchedulerTickResult, SharedPushSyncHub,
    SyncConfig, SyncEventRecord, SyncManager, SyncRegistration, SyncState, VapidAuthHeader,
    VapidKey, base64url_decode, base64url_encode, parse_and_validate_vapid_auth,
    validate_p256_uncompressed_point, validate_preload_header_value,
};
pub use router::{ClientMessage, RegisterOptions, ServiceWorkerManager, SwScriptLoader};
pub use runtime::{FetchDispatchResult, SwNetworkFetcher, SwRealm, SwTurnEffects};
pub use scope::{
    NavigationPreloadState, SwError, UpdateViaCache, default_scope_for_script, is_secure_sw_url,
    match_longest_scope, resolve_and_validate_scope,
};
