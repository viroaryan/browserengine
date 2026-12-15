//! Phase 5/10 Web Platform Runtime Bridge (`F-04`, `F-05`, `F-06`, `F-07`).
//!
//! Wires Nirvana's sovereign web-platform crates into a single, safe, tab-isolated
//! runtime layer embedded directly by `NirvanaEngine`:
//!
//! - **`F-04` [`WasmRuntimeBridge`]**: Content-addressed `.wasm` / `.wat` compilation
//!   cache, validation, per-tab sandboxed `nirvana_wasm::Store` with memory & fuel
//!   budgets, host import registration, and linear memory read/write/grow helpers.
//! - **`F-05` [`WebGlSurfaceBridge`]**: Per-`<canvas>` `nirvana_webgl::WebGlContext`
//!   registry, GLSL ES 1.00 validation + linking, typed draw command & batch dispatch,
//!   context lost/restored lifecycle management, and top-down RGBA8 compositor readback.
//! - **`F-06` [`WorkerPoolBridge`]**: Per-tab Dedicated Workers & origin-deduplicated
//!   SharedWorkers via `nirvana_workers`, same-origin enforcement, per-tab & per-origin
//!   caps, structured-clone `postMessage` routing, and deterministic tab teardown.
//! - **`F-07` [`ServiceWorkerBridge`] & [`OriginStorageQuotaBridge`]**: W3C Service
//!   Worker registration, longest-prefix scope matching, `FetchEvent` interception with
//!   offline cache fallback via `nirvana_sw`, plus per-origin quota accounting and LRU
//!   eviction via `nirvana_storage`.
//! - **Unified [`WebPlatformRuntime`]**: Single coordinator struct providing
//!   [`WebPlatformRuntime::new`], [`WebPlatformRuntime::on_navigation_reset`],
//!   [`WebPlatformRuntime::on_memory_pressure`], and [`WebPlatformRuntime::snapshot_stats`].
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use nirvana_storage::{
    CacheQueryOptions, CachedRequest, CachedResponse, DEFAULT_GLOBAL_QUOTA_BYTES,
    DEFAULT_ORIGIN_QUOTA_BYTES, QuotaManager, StorageError, StorageEstimate, StorageHub,
    UsageDetails,
};
use nirvana_sw::{
    ClientMessage, FetchDispatchResult, RegisterOptions, ServiceWorkerManager,
    ServiceWorkerRecord, ServiceWorkerState, SwClientInfo, SwError, SwNetworkFetcher,
    SwRegistration, SwScriptLoader, is_secure_sw_url,
};
use nirvana_url::Url;
use nirvana_wasm::{
    DEFAULT_MAX_CALL_DEPTH, DEFAULT_MAX_MEMORY_PAGES, ExportDesc, ExternVal, FuncAddr, FuncType,
    GlobalAddr, GlobalType, HostFunc, ImportDesc, Imports, InstanceAddr, Limits, MemAddr, MemType,
    Module, PAGE_SIZE, Store, TableAddr, TableType, Trap, Val, ValType, WasmError, disassemble,
    validate_bytes, wat2wasm,
};
use nirvana_webgl::{
    ActiveInfo, BufferId, FramebufferId, ProgramId, RenderbufferId, ShaderId, ShaderStage,
    TextureId, WebGlContext, gl, validate_glsl_es, validate_program_link,
};
use nirvana_workers::{
    BroadcastHub, CloneVal, DataCloneError, MAX_WORKERS_PER_PAGE, PortHub, PortId, ScriptLoader,
    SerializedRecord, SharedWorkerClient, SharedWorkerConnect, SharedWorkerError, SharedWorkerHub,
    SharedWorkerId, WorkerConfig, WorkerEvent, WorkerId, WorkerManager,
};

// ============================================================================
// Common Identifiers, Origin Canonicalization, Policy, Errors, & Telemetry
// ============================================================================

/// Default maximum compiled WASM modules retained in the shared LRU cache.
pub const DEFAULT_WASM_MODULE_CACHE_CAP: usize = 64;
/// Default maximum single `.wasm` binary size accepted (32 MiB).
pub const DEFAULT_WASM_MAX_MODULE_BYTES: usize = 32 * 1024 * 1024;
/// Default per-tab WASM instance cap.
pub const DEFAULT_WASM_MAX_INSTANCES_PER_TAB: usize = 64;
/// Default per-invocation WASM execution fuel budget.
pub const DEFAULT_WASM_FUEL_PER_CALL: u64 = 5_000_000;
/// Default cumulative per-tab WASM fuel budget before refill.
pub const DEFAULT_WASM_TOTAL_TAB_FUEL: u64 = 250_000_000;

/// Default maximum active WebGL contexts per tab.
pub const DEFAULT_WEBGL_MAX_CONTEXTS_PER_TAB: usize = 16;
/// Default maximum total active WebGL contexts across the browser.
pub const DEFAULT_WEBGL_MAX_CONTEXTS_GLOBAL: usize = 64;
/// Default maximum WebGL drawing-buffer dimension (width or height).
pub const DEFAULT_WEBGL_MAX_SURFACE_DIM: u32 = 4096;
/// Default maximum draw commands accepted in a single batch.
pub const DEFAULT_WEBGL_MAX_BATCH_COMMANDS: usize = 65_536;
/// Default global VRAM budget across all WebGL surfaces (256 MiB).
pub const DEFAULT_WEBGL_MAX_VRAM_BYTES: u64 = 256 * 1024 * 1024;

/// Default maximum dedicated workers per tab.
pub const DEFAULT_WORKERS_MAX_PER_TAB: usize = MAX_WORKERS_PER_PAGE;
/// Default maximum dedicated workers per origin across all tabs.
pub const DEFAULT_WORKERS_MAX_PER_ORIGIN: usize = 32;
/// Default maximum serialized structured-clone message size (16 MiB).
pub const DEFAULT_WORKER_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Default global storage eviction trigger ratio (evict when usage > 90% of global quota).
pub const DEFAULT_STORAGE_EVICT_TRIGGER_PCT: u8 = 90;
/// Default global storage eviction target ratio (evict down to 75% of global quota).
pub const DEFAULT_STORAGE_EVICT_TARGET_PCT: u8 = 75;

/// Default maximum entries retained in diagnostic ring buffers.
pub const DEFAULT_TELEMETRY_RING_CAP: usize = 256;

/// Opaque browser tab identifier used to partition runtime state across tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tab:{}", self.0)
    }
}

/// Opaque DOM `<canvas>` element identifier owned by a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CanvasElementId(pub u64);

impl fmt::Display for CanvasElementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "canvas:{}", self.0)
    }
}

/// Canonical web origin (`scheme://host[:port]` or `"null"` for opaque origins).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OriginKey {
    canonical: String,
    scheme: String,
    host: String,
    port: Option<u16>,
    opaque: bool,
}

impl OriginKey {
    /// Parses a URL string and extracts its canonical WHATWG tuple origin.
    pub fn from_url(raw_url: &str) -> Result<Self, BridgeError> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err(BridgeError::InvalidOrigin("empty URL".into()));
        }
        if trimmed == "null" {
            return Ok(Self::opaque());
        }
        let parsed = Url::parse(trimmed)
            .map_err(|e| BridgeError::InvalidOrigin(format!("invalid URL '{trimmed}': {e}")))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        match scheme.as_str() {
            "http" | "https" | "ws" | "wss" => {
                let host = parsed.host().unwrap_or("").to_ascii_lowercase();
                if host.is_empty() {
                    return Err(BridgeError::InvalidOrigin(format!(
                        "missing host in URL '{trimmed}'"
                    )));
                }
                let default_port: u16 = match scheme.as_str() {
                    "http" | "ws" => 80,
                    "https" | "wss" => 443,
                    _ => 0,
                };
                let port = parsed.port();
                let explicit_port = (port != 0 && port != default_port).then_some(port);
                let canonical = match explicit_port {
                    Some(p) => format!("{scheme}://{host}:{p}"),
                    None => format!("{scheme}://{host}"),
                };
                Ok(Self {
                    canonical,
                    scheme,
                    host,
                    port: explicit_port,
                    opaque: false,
                })
            }
            "blob" => {
                let inner = trimmed.strip_prefix("blob:").unwrap_or("");
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    Self::from_url(inner)
                } else {
                    Ok(Self::opaque())
                }
            }
            "about" | "data" | "file" => Ok(Self::opaque()),
            _ => Ok(Self::opaque()),
        }
    }

    /// Creates an opaque (`"null"`) origin.
    pub fn opaque() -> Self {
        Self {
            canonical: "null".into(),
            scheme: String::new(),
            host: String::new(),
            port: None,
            opaque: true,
        }
    }

    /// Returns the canonical origin string (`"https://example.com"` or `"null"`).
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Returns the lowercase URL scheme (empty for opaque origins).
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Returns the lowercase host (empty for opaque origins).
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the non-default explicit port, if any.
    pub fn port(&self) -> Option<u16> {
        self.port
    }

    /// Returns `true` if this is an opaque (`"null"`) origin.
    pub fn is_opaque(&self) -> bool {
        self.opaque
    }

    /// Returns `true` if this origin qualifies as a potentially trustworthy secure context
    /// (`https:`, `localhost`, `127.0.0.1`, `[::1]`).
    pub fn is_secure_context(&self) -> bool {
        if self.opaque {
            return false;
        }
        self.scheme == "https"
            || self.host == "localhost"
            || self.host == "127.0.0.1"
            || self.host == "::1"
            || self.host == "[::1]"
            || self.host.ends_with(".localhost")
    }

    /// Returns `true` if `self` and `other` are same-origin (two opaque origins are never same-origin).
    pub fn is_same_origin(&self, other: &Self) -> bool {
        if self.opaque || other.opaque {
            return false;
        }
        self.canonical == other.canonical
    }
}

impl fmt::Display for OriginKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// Memory pressure severity communicated by Android (`ComponentCallbacks2`) or engine watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MemoryPressureLevel {
    /// Mild pressure: trim caches opportunistically.
    Moderate,
    /// High pressure: evict cold WASM modules and enforce storage quota aggressively.
    High,
    /// Critical pressure: also lose idle WebGL contexts to reclaim GPU backing stores.
    Critical,
}

/// Unified error type returned by all Web Platform Runtime Bridge operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// WebAssembly decode, validation, link, or runtime trap error.
    Wasm(String),
    /// WebGL context, shader, program, or command error.
    WebGl(String),
    /// WebGL context is currently lost and cannot accept commands until restored.
    ContextLost { canvas: CanvasElementId, reason: ContextLossReason },
    /// Web Worker spawn, routing, or termination error.
    Worker(String),
    /// Service Worker registration, lifecycle, or dispatch error.
    ServiceWorker(String),
    /// Storage or quota error.
    Storage(String),
    /// Structured clone serialization error.
    DataClone(String),
    /// Invalid or malformed origin / URL.
    InvalidOrigin(String),
    /// Same-origin or secure-context security policy violation.
    CrossOriginDenied(String),
    /// Per-tab or global resource cap exceeded.
    LimitExceeded(String),
    /// Execution fuel, memory, or storage budget exceeded.
    BudgetExceeded(String),
    /// Referenced handle (module, instance, canvas, worker, tab) was not found.
    NotFound(String),
    /// Operation invalid in the current lifecycle state.
    InvalidState(String),
    /// Caller supplied invalid argument(s).
    InvalidArgument(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wasm(m) => write!(f, "WasmError: {m}"),
            Self::WebGl(m) => write!(f, "WebGlError: {m}"),
            Self::ContextLost { canvas, reason } => {
                write!(f, "WebGlContextLost ({canvas}): {reason:?}")
            }
            Self::Worker(m) => write!(f, "WorkerError: {m}"),
            Self::ServiceWorker(m) => write!(f, "ServiceWorkerError: {m}"),
            Self::Storage(m) => write!(f, "StorageError: {m}"),
            Self::DataClone(m) => write!(f, "DataCloneError: {m}"),
            Self::InvalidOrigin(m) => write!(f, "InvalidOrigin: {m}"),
            Self::CrossOriginDenied(m) => write!(f, "CrossOriginDenied: {m}"),
            Self::LimitExceeded(m) => write!(f, "LimitExceeded: {m}"),
            Self::BudgetExceeded(m) => write!(f, "BudgetExceeded: {m}"),
            Self::NotFound(m) => write!(f, "NotFound: {m}"),
            Self::InvalidState(m) => write!(f, "InvalidState: {m}"),
            Self::InvalidArgument(m) => write!(f, "InvalidArgument: {m}"),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<WasmError> for BridgeError {
    fn from(e: WasmError) -> Self {
        match e {
            WasmError::Trap(Trap::FuelExhausted) => {
                Self::BudgetExceeded("WebAssembly execution fuel exhausted".into())
            }
            other => Self::Wasm(other.to_string()),
        }
    }
}

impl From<Trap> for BridgeError {
    fn from(t: Trap) -> Self {
        match t {
            Trap::FuelExhausted => {
                Self::BudgetExceeded("WebAssembly execution fuel exhausted".into())
            }
            other => Self::Wasm(other.to_string()),
        }
    }
}

impl From<SwError> for BridgeError {
    fn from(e: SwError) -> Self {
        match e {
            SwError::SecurityError(msg) => Self::CrossOriginDenied(msg),
            other => Self::ServiceWorker(other.to_string()),
        }
    }
}

impl From<StorageError> for BridgeError {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::QuotaExceededError(msg) => Self::BudgetExceeded(msg),
            other => Self::Storage(other.to_string()),
        }
    }
}

impl From<DataCloneError> for BridgeError {
    fn from(e: DataCloneError) -> Self {
        Self::DataClone(e.to_string())
    }
}

/// Global runtime policy & safety limits across all Phase 5 Web Platform subsystems.
#[derive(Debug, Clone)]
pub struct WebPlatformPolicy {
    // F-04 WASM
    pub wasm_module_cache_cap: usize,
    pub wasm_max_module_bytes: usize,
    pub wasm_default_tab_budget: WasmTabBudget,

    // F-05 WebGL
    pub webgl_max_contexts_per_tab: usize,
    pub webgl_max_contexts_global: usize,
    pub webgl_max_surface_dim: u32,
    pub webgl_max_batch_commands: usize,
    pub webgl_max_vram_bytes: u64,

    // F-06 Workers
    pub workers_max_per_tab: usize,
    pub workers_max_per_origin: usize,
    pub worker_max_message_bytes: usize,
    pub allow_blob_workers: bool,
    pub allow_data_workers: bool,

    // F-07 Storage & Service Workers
    pub storage_origin_quota_bytes: u64,
    pub storage_global_quota_bytes: u64,
    pub storage_evict_trigger_pct: u8,
    pub storage_evict_target_pct: u8,
    pub sw_allow_offline_cache_fallback: bool,
}

impl Default for WebPlatformPolicy {
    fn default() -> Self {
        Self {
            wasm_module_cache_cap: DEFAULT_WASM_MODULE_CACHE_CAP,
            wasm_max_module_bytes: DEFAULT_WASM_MAX_MODULE_BYTES,
            wasm_default_tab_budget: WasmTabBudget::default(),
            webgl_max_contexts_per_tab: DEFAULT_WEBGL_MAX_CONTEXTS_PER_TAB,
            webgl_max_contexts_global: DEFAULT_WEBGL_MAX_CONTEXTS_GLOBAL,
            webgl_max_surface_dim: DEFAULT_WEBGL_MAX_SURFACE_DIM,
            webgl_max_batch_commands: DEFAULT_WEBGL_MAX_BATCH_COMMANDS,
            webgl_max_vram_bytes: DEFAULT_WEBGL_MAX_VRAM_BYTES,
            workers_max_per_tab: DEFAULT_WORKERS_MAX_PER_TAB,
            workers_max_per_origin: DEFAULT_WORKERS_MAX_PER_ORIGIN,
            worker_max_message_bytes: DEFAULT_WORKER_MAX_MESSAGE_BYTES,
            allow_blob_workers: true,
            allow_data_workers: false,
            storage_origin_quota_bytes: DEFAULT_ORIGIN_QUOTA_BYTES,
            storage_global_quota_bytes: DEFAULT_GLOBAL_QUOTA_BYTES,
            storage_evict_trigger_pct: DEFAULT_STORAGE_EVICT_TRIGGER_PCT,
            storage_evict_target_pct: DEFAULT_STORAGE_EVICT_TARGET_PCT,
            sw_allow_offline_cache_fallback: true,
        }
    }
}

/// 64-bit FNV-1a content hash used for WASM module deduplication & framebuffer checksums.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Bounded ring buffer for retaining recent diagnostic events without unbounded heap growth.
#[derive(Debug, Clone)]
pub struct TelemetryRing<T> {
    cap: usize,
    items: VecDeque<T>,
    dropped: u64,
}

impl<T> TelemetryRing<T> {
    pub fn with_capacity(cap: usize) -> Self {
        let cap = cap.max(1);
        Self { cap, items: VecDeque::with_capacity(cap.min(64)), dropped: 0 }
    }

    pub fn push(&mut self, item: T) {
        if self.items.len() >= self.cap {
            self.items.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.items.push_back(item);
    }

    pub fn drain_all(&mut self) -> Vec<T> {
        self.items.drain(..).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn dropped_count(&self) -> u64 {
        self.dropped
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }
}

// ============================================================================
// F-04: WebAssembly Runtime Bridge (`WasmRuntimeBridge`)
// ============================================================================

/// Opaque handle to a compiled, validated `.wasm` module in the shared cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WasmModuleId(pub u64);

impl fmt::Display for WasmModuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wasm-mod:{}", self.0)
    }
}

/// Opaque handle to a live instantiated WebAssembly module inside a specific tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WasmInstanceHandle(pub u64);

impl fmt::Display for WasmInstanceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wasm-inst:{}", self.0)
    }
}

/// Per-tab WebAssembly safety & resource budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmTabBudget {
    /// Maximum linear memory pages (64 KiB each) permitted per memory in this tab.
    pub max_memory_pages: u32,
    /// Maximum total linear memory pages across all memories allocated in this tab.
    pub max_total_tab_pages: u32,
    /// Maximum live module instances per tab.
    pub max_instances: usize,
    /// Maximum WebAssembly call-stack depth.
    pub max_call_depth: usize,
    /// Execution fuel ceiling applied to each individual exported function invocation.
    pub fuel_per_invocation: u64,
    /// Cumulative execution fuel pool for the tab before requiring refill.
    pub total_fuel_budget: u64,
}

impl Default for WasmTabBudget {
    fn default() -> Self {
        Self {
            max_memory_pages: DEFAULT_MAX_MEMORY_PAGES,
            max_total_tab_pages: DEFAULT_MAX_MEMORY_PAGES * 2,
            max_instances: DEFAULT_WASM_MAX_INSTANCES_PER_TAB,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
            fuel_per_invocation: DEFAULT_WASM_FUEL_PER_CALL,
            total_fuel_budget: DEFAULT_WASM_TOTAL_TAB_FUEL,
        }
    }
}

/// Static export descriptor extracted from a compiled [`Module`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmExportDescriptor {
    pub name: String,
    pub kind: WasmExternKind,
    pub index: u32,
}

/// Static import descriptor extracted from a compiled [`Module`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmImportDescriptor {
    pub module: String,
    pub name: String,
    pub kind: WasmExternKind,
}

/// Classification of a WebAssembly external entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasmExternKind {
    Func,
    Table,
    Memory,
    Global,
}

/// Full introspection descriptor for a compiled WebAssembly module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmModuleDescriptor {
    pub id: WasmModuleId,
    pub content_hash: u64,
    pub binary_bytes: usize,
    pub defined_func_count: usize,
    pub type_count: usize,
    pub memory_count: usize,
    pub table_count: usize,
    pub global_count: usize,
    pub data_segment_count: usize,
    pub custom_section_names: Vec<String>,
    pub has_start_function: bool,
    pub exports: Vec<WasmExportDescriptor>,
    pub imports: Vec<WasmImportDescriptor>,
    pub instantiation_count: u64,
}

/// Result of executing an exported WebAssembly function via [`WasmRuntimeBridge::call_export`].
#[derive(Debug, Clone, PartialEq)]
pub struct WasmCallOutcome {
    pub values: Vec<Val>,
    pub fuel_consumed: u64,
    pub tab_fuel_remaining: u64,
    pub elapsed: Duration,
}

/// Diagnostic record of a WebAssembly runtime trap or budget violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmTrapEvent {
    pub tab: TabId,
    pub instance: WasmInstanceHandle,
    pub export_name: String,
    pub reason: String,
    pub fuel_consumed: u64,
}

/// Aggregate telemetry snapshot for [`WasmRuntimeBridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WasmRuntimeStats {
    pub cached_modules: usize,
    pub cached_module_bytes: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub validations_passed: u64,
    pub validations_failed: u64,
    pub active_tabs: usize,
    pub active_instances: usize,
    pub total_instantiations: u64,
    pub total_invocations: u64,
    pub total_traps: u64,
    pub total_fuel_consumed: u64,
    pub total_memory_pages_allocated: u64,
    pub total_memory_bytes_allocated: u64,
}

/// Per-tab snapshot of WebAssembly usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmTabStats {
    pub tab: TabId,
    pub instance_count: usize,
    pub memory_pages: u32,
    pub memory_bytes: usize,
    pub fuel_remaining: u64,
    pub fuel_consumed: u64,
    pub invocations: u64,
    pub traps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ModuleCacheKey {
    hash: u64,
    byte_len: usize,
}

struct CachedModuleEntry {
    id: WasmModuleId,
    key: ModuleCacheKey,
    module: Module,
    binary_bytes: usize,
    last_used_seq: u64,
    instantiation_count: u64,
}

struct WasmInstanceRecord {
    handle: WasmInstanceHandle,
    module_id: WasmModuleId,
    store_addr: InstanceAddr,
    export_names: Vec<String>,
    invocations: u64,
}

struct WasmTabState {
    store: Store,
    budget: WasmTabBudget,
    fuel_remaining: u64,
    fuel_consumed: u64,
    invocations: u64,
    traps: u64,
    instances: HashMap<WasmInstanceHandle, WasmInstanceRecord>,
    allocated_memories: Vec<MemAddr>,
    allocated_tables: Vec<TableAddr>,
    allocated_globals: Vec<GlobalAddr>,
}

impl WasmTabState {
    fn new(budget: WasmTabBudget) -> Self {
        let mut store = Store::new();
        store.max_memory_pages = budget.max_memory_pages;
        store.max_call_depth = budget.max_call_depth;
        Self {
            store,
            budget,
            fuel_remaining: budget.total_fuel_budget,
            fuel_consumed: 0,
            invocations: 0,
            traps: 0,
            instances: HashMap::new(),
            allocated_memories: Vec::new(),
            allocated_tables: Vec::new(),
            allocated_globals: Vec::new(),
        }
    }

    fn total_memory_pages(&self) -> u32 {
        let mut seen = HashSet::new();
        let mut pages: u32 = 0;
        for &m in &self.allocated_memories {
            if seen.insert(m)
                && let Some(mem) = self.store.try_memory(m)
            {
                pages = pages.saturating_add(mem.page_count());
            }
        }
        for rec in self.instances.values() {
            let inst = self.store.instance(rec.store_addr);
            for &m in &inst.mem_addrs {
                if seen.insert(m)
                    && let Some(mem) = self.store.try_memory(m)
                {
                    pages = pages.saturating_add(mem.page_count());
                }
            }
        }
        pages
    }
}

/// `F-04` WebAssembly Runtime Bridge.
///
/// Compiles, caches, validates, and instantiates `.wasm` / `.wat` modules via
/// `nirvana_wasm`, enforces per-tab memory and execution fuel budgets, tracks
/// module & invocation telemetry, and exposes safe linear-memory accessors.
pub struct WasmRuntimeBridge {
    cache_cap: usize,
    max_module_bytes: usize,
    default_budget: WasmTabBudget,
    seq: u64,
    next_module_id: u64,
    next_instance_id: u64,
    modules_by_id: HashMap<WasmModuleId, CachedModuleEntry>,
    module_key_index: HashMap<ModuleCacheKey, WasmModuleId>,
    tabs: HashMap<TabId, WasmTabState>,
    trap_log: TelemetryRing<WasmTrapEvent>,
    cache_hits: u64,
    cache_misses: u64,
    cache_evictions: u64,
    validations_passed: u64,
    validations_failed: u64,
    total_instantiations: u64,
    total_invocations: u64,
    total_traps: u64,
    total_fuel_consumed: u64,
}

impl Default for WasmRuntimeBridge {
    fn default() -> Self {
        Self::new(
            DEFAULT_WASM_MODULE_CACHE_CAP,
            DEFAULT_WASM_MAX_MODULE_BYTES,
            WasmTabBudget::default(),
        )
    }
}

impl WasmRuntimeBridge {
    /// Creates a new `WasmRuntimeBridge` with the specified cache capacity, module size
    /// ceiling, and default per-tab budget.
    pub fn new(
        cache_cap: usize,
        max_module_bytes: usize,
        default_budget: WasmTabBudget,
    ) -> Self {
        Self {
            cache_cap: cache_cap.max(1),
            max_module_bytes: max_module_bytes.max(1024),
            default_budget,
            seq: 1,
            next_module_id: 1,
            next_instance_id: 1,
            modules_by_id: HashMap::new(),
            module_key_index: HashMap::new(),
            tabs: HashMap::new(),
            trap_log: TelemetryRing::with_capacity(DEFAULT_TELEMETRY_RING_CAP),
            cache_hits: 0,
            cache_misses: 0,
            cache_evictions: 0,
            validations_passed: 0,
            validations_failed: 0,
            total_instantiations: 0,
            total_invocations: 0,
            total_traps: 0,
            total_fuel_consumed: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq = self.seq.saturating_add(1);
        s
    }

    fn ensure_tab_mut(&mut self, tab: TabId) -> &mut WasmTabState {
        let default_budget = self.default_budget;
        self.tabs.entry(tab).or_insert_with(|| WasmTabState::new(default_budget))
    }

    /// Validates raw WebAssembly binary bytes (`WebAssembly.validate`) without caching.
    pub fn validate(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() || bytes.len() > self.max_module_bytes {
            self.validations_failed = self.validations_failed.saturating_add(1);
            return false;
        }
        let ok = validate_bytes(bytes);
        if ok {
            self.validations_passed = self.validations_passed.saturating_add(1);
        } else {
            self.validations_failed = self.validations_failed.saturating_add(1);
        }
        ok
    }

    /// Compiles and validates a `.wasm` binary, returning a cached [`WasmModuleId`] if
    /// an identical module is already present in the content-addressed LRU cache.
    pub fn compile_bytes(&mut self, bytes: &[u8]) -> Result<WasmModuleId, BridgeError> {
        if bytes.is_empty() {
            return Err(BridgeError::InvalidArgument("empty WebAssembly binary".into()));
        }
        if bytes.len() > self.max_module_bytes {
            return Err(BridgeError::BudgetExceeded(format!(
                "WebAssembly binary ({} bytes) exceeds maximum ({} bytes)",
                bytes.len(),
                self.max_module_bytes
            )));
        }

        let key = ModuleCacheKey { hash: fnv1a_64(bytes), byte_len: bytes.len() };
        if let Some(&existing_id) = self.module_key_index.get(&key) {
            let seq = self.next_seq();
            if let Some(entry) = self.modules_by_id.get_mut(&existing_id) {
                entry.last_used_seq = seq;
                self.cache_hits = self.cache_hits.saturating_add(1);
                return Ok(existing_id);
            }
        }

        self.cache_misses = self.cache_misses.saturating_add(1);
        let module = Module::from_bytes(bytes)?;
        self.validations_passed = self.validations_passed.saturating_add(1);

        if self.modules_by_id.len() >= self.cache_cap {
            self.evict_lru_module();
        }

        let id = WasmModuleId(self.next_module_id);
        self.next_module_id = self.next_module_id.saturating_add(1);
        let seq = self.next_seq();

        self.modules_by_id.insert(
            id,
            CachedModuleEntry {
                id,
                key,
                module,
                binary_bytes: bytes.len(),
                last_used_seq: seq,
                instantiation_count: 0,
            },
        );
        self.module_key_index.insert(key, id);
        Ok(id)
    }

    /// Parses WebAssembly Text Format (`.wat`), encodes to `.wasm` binary, validates,
    /// and caches the compiled module.
    pub fn compile_wat(&mut self, wat_src: &str) -> Result<WasmModuleId, BridgeError> {
        let bytes = wat2wasm(wat_src)?;
        self.compile_bytes(&bytes)
    }

    /// Returns static reflection metadata for a cached module.
    pub fn describe_module(&self, id: WasmModuleId) -> Option<WasmModuleDescriptor> {
        let entry = self.modules_by_id.get(&id)?;
        let raw = entry.module.raw();
        let exports = entry
            .module
            .exports()
            .iter()
            .map(|e| {
                let (kind, index) = match e.desc {
                    ExportDesc::Func(i) => (WasmExternKind::Func, i),
                    ExportDesc::Table(i) => (WasmExternKind::Table, i),
                    ExportDesc::Memory(i) => (WasmExternKind::Memory, i),
                    ExportDesc::Global(i) => (WasmExternKind::Global, i),
                };
                WasmExportDescriptor { name: e.name.clone(), kind, index }
            })
            .collect();
        let imports = entry
            .module
            .imports()
            .iter()
            .map(|imp| {
                let kind = match imp.desc {
                    ImportDesc::Func(_) => WasmExternKind::Func,
                    ImportDesc::Table(_) => WasmExternKind::Table,
                    ImportDesc::Memory(_) => WasmExternKind::Memory,
                    ImportDesc::Global(_) => WasmExternKind::Global,
                };
                WasmImportDescriptor {
                    module: imp.module.clone(),
                    name: imp.name.clone(),
                    kind,
                }
            })
            .collect();
        let custom_section_names = raw.custom_sections.iter().map(|s| s.name.clone()).collect();
        Some(WasmModuleDescriptor {
            id: entry.id,
            content_hash: entry.key.hash,
            binary_bytes: entry.binary_bytes,
            defined_func_count: raw.codes.len(),
            type_count: raw.types.len(),
            memory_count: raw.memories.len(),
            table_count: raw.tables.len(),
            global_count: raw.globals.len(),
            data_segment_count: raw.data.len(),
            custom_section_names,
            has_start_function: raw.start.is_some(),
            exports,
            imports,
            instantiation_count: entry.instantiation_count,
        })
    }

    /// Reads custom section payloads by name from a cached module (`WebAssembly.Module.customSections`).
    pub fn custom_sections(&self, id: WasmModuleId, name: &str) -> Option<Vec<Vec<u8>>> {
        let entry = self.modules_by_id.get(&id)?;
        Some(
            entry
                .module
                .custom_sections(name)
                .into_iter()
                .map(|s| s.to_vec())
                .collect(),
        )
    }

    /// Disassembles a cached module into human-readable WAT text (for DevTools Sources panel).
    pub fn disassemble_module(&self, id: WasmModuleId) -> Option<String> {
        let entry = self.modules_by_id.get(&id)?;
        Some(disassemble(entry.module.raw()))
    }

    /// Configures or updates the resource budget for a specific tab.
    pub fn set_tab_budget(&mut self, tab: TabId, budget: WasmTabBudget) {
        let st = self.ensure_tab_mut(tab);
        st.budget = budget;
        st.store.max_memory_pages = budget.max_memory_pages;
        st.store.max_call_depth = budget.max_call_depth;
        st.fuel_remaining = st.fuel_remaining.min(budget.total_fuel_budget);
    }

    /// Refills a tab's execution fuel pool up to its configured `total_fuel_budget`.
    pub fn refill_tab_fuel(&mut self, tab: TabId, additional_fuel: u64) -> u64 {
        let st = self.ensure_tab_mut(tab);
        st.fuel_remaining =
            st.fuel_remaining.saturating_add(additional_fuel).min(st.budget.total_fuel_budget);
        st.fuel_remaining
    }

    /// Registers a host function in `tab`'s `Store` so it can be supplied via [`Imports`].
    pub fn register_host_func(
        &mut self,
        tab: TabId,
        ty: FuncType,
        callback: HostFunc,
    ) -> FuncAddr {
        let st = self.ensure_tab_mut(tab);
        st.store.alloc_host_func(ty, callback)
    }

    /// Allocates a standalone `WebAssembly.Memory` in `tab`'s `Store`, enforcing tab page budgets.
    pub fn alloc_memory(
        &mut self,
        tab: TabId,
        min_pages: u32,
        max_pages: Option<u32>,
    ) -> Result<MemAddr, BridgeError> {
        let st = self.ensure_tab_mut(tab);
        let current_pages = st.total_memory_pages();
        if current_pages.saturating_add(min_pages) > st.budget.max_total_tab_pages {
            return Err(BridgeError::BudgetExceeded(format!(
                "tab {tab} memory allocation of {min_pages} pages exceeds tab ceiling ({} / {} pages)",
                current_pages, st.budget.max_total_tab_pages
            )));
        }
        let ty = MemType { limits: Limits { min: min_pages, max: max_pages } };
        let addr = st.store.alloc_memory(ty).map_err(WasmError::from)?;
        st.allocated_memories.push(addr);
        Ok(addr)
    }

    /// Allocates a standalone `WebAssembly.Table` in `tab`'s `Store`.
    pub fn alloc_table(&mut self, tab: TabId, ty: TableType) -> Result<TableAddr, BridgeError> {
        let st = self.ensure_tab_mut(tab);
        let addr = st.store.alloc_table(ty).map_err(WasmError::from)?;
        st.allocated_tables.push(addr);
        Ok(addr)
    }

    /// Allocates a standalone `WebAssembly.Global` in `tab`'s `Store`.
    pub fn alloc_global(
        &mut self,
        tab: TabId,
        ty: GlobalType,
        initial: Val,
    ) -> Result<GlobalAddr, BridgeError> {
        let st = self.ensure_tab_mut(tab);
        let addr = st.store.alloc_global(ty, initial).map_err(WasmError::from)?;
        st.allocated_globals.push(addr);
        Ok(addr)
    }

    /// Instantiates a cached module inside `tab`'s sandboxed `Store`, enforcing instance,
    /// linear-memory, and `start`-function fuel budgets.
    pub fn instantiate(
        &mut self,
        tab: TabId,
        module_id: WasmModuleId,
        imports: &Imports,
    ) -> Result<WasmInstanceHandle, BridgeError> {
        let seq = self.next_seq();
        let (module, required_initial_pages) = {
            let entry = self.modules_by_id.get_mut(&module_id).ok_or_else(|| {
                BridgeError::NotFound(format!("WASM module {module_id} not in cache"))
            })?;
            entry.last_used_seq = seq;
            let pages: u32 = entry
                .module
                .raw()
                .memories
                .iter()
                .fold(0u32, |acc, m| acc.saturating_add(m.limits.min));
            (entry.module.clone(), pages)
        };

        let handle = WasmInstanceHandle(self.next_instance_id);
        self.next_instance_id = self.next_instance_id.saturating_add(1);

        let st = self.ensure_tab_mut(tab);
        if st.instances.len() >= st.budget.max_instances {
            return Err(BridgeError::LimitExceeded(format!(
                "tab {tab} reached maximum WASM instance cap ({})",
                st.budget.max_instances
            )));
        }
        let current_pages = st.total_memory_pages();
        if current_pages.saturating_add(required_initial_pages) > st.budget.max_total_tab_pages {
            return Err(BridgeError::BudgetExceeded(format!(
                "instantiating {module_id} needs {required_initial_pages} pages, exceeding tab {tab} budget ({} / {})",
                current_pages, st.budget.max_total_tab_pages
            )));
        }

        // Apply fuel limit for any `start` function executed during instantiation.
        let call_fuel = st.fuel_remaining.min(st.budget.fuel_per_invocation);
        if module.raw().start.is_some() && call_fuel == 0 {
            return Err(BridgeError::BudgetExceeded(format!(
                "tab {tab} has 0 remaining WASM fuel for module start function"
            )));
        }
        st.store.set_fuel(Some(call_fuel));
        let inst_res = st.store.instantiate(&module, imports);
        let remaining_after = st.store.remaining_fuel().unwrap_or(0);
        let consumed = call_fuel.saturating_sub(remaining_after);
        st.fuel_remaining = st.fuel_remaining.saturating_sub(consumed);
        st.fuel_consumed = st.fuel_consumed.saturating_add(consumed);
        st.store.set_fuel(None);

        let store_addr = match inst_res {
            Ok(addr) => addr,
            Err(err) => {
                st.traps = st.traps.saturating_add(1);
                self.total_traps = self.total_traps.saturating_add(1);
                self.total_fuel_consumed = self.total_fuel_consumed.saturating_add(consumed);
                return Err(BridgeError::from(err));
            }
        };

        let export_names: Vec<String> = st
            .store
            .instance(store_addr)
            .exports
            .keys()
            .cloned()
            .collect();
        st.instances.insert(
            handle,
            WasmInstanceRecord {
                handle,
                module_id,
                store_addr,
                export_names,
                invocations: 0,
            },
        );

        if let Some(entry) = self.modules_by_id.get_mut(&module_id) {
            entry.instantiation_count = entry.instantiation_count.saturating_add(1);
        }
        self.total_instantiations = self.total_instantiations.saturating_add(1);
        self.total_fuel_consumed = self.total_fuel_consumed.saturating_add(consumed);
        Ok(handle)
    }

    /// Compiles (with cache lookup) and instantiates raw `.wasm` bytes in one step.
    pub fn instantiate_bytes(
        &mut self,
        tab: TabId,
        bytes: &[u8],
        imports: &Imports,
    ) -> Result<(WasmModuleId, WasmInstanceHandle), BridgeError> {
        let mod_id = self.compile_bytes(bytes)?;
        let inst = self.instantiate(tab, mod_id, imports)?;
        Ok((mod_id, inst))
    }

    /// Executes an exported WebAssembly function on `inst` within `tab`'s fuel & call-depth limits.
    pub fn call_export(
        &mut self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
        args: &[Val],
    ) -> Result<WasmCallOutcome, BridgeError> {
        let started = Instant::now();
        let st = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("WASM tab {tab} not found")))?;
        let store_addr = st
            .instances
            .get(&inst)
            .ok_or_else(|| BridgeError::NotFound(format!("WASM instance {inst} not found in {tab}")))?
            .store_addr;

        let call_fuel = st.fuel_remaining.min(st.budget.fuel_per_invocation);
        if call_fuel == 0 {
            return Err(BridgeError::BudgetExceeded(format!(
                "tab {tab} exhausted its WASM fuel budget"
            )));
        }

        st.store.set_fuel(Some(call_fuel));
        let call_res = st.store.call_export(store_addr, export_name, args);
        let remaining_after = st.store.remaining_fuel().unwrap_or(0);
        let consumed = call_fuel.saturating_sub(remaining_after);
        st.fuel_remaining = st.fuel_remaining.saturating_sub(consumed);
        st.fuel_consumed = st.fuel_consumed.saturating_add(consumed);
        st.invocations = st.invocations.saturating_add(1);
        st.store.set_fuel(None);

        if let Some(rec) = st.instances.get_mut(&inst) {
            rec.invocations = rec.invocations.saturating_add(1);
        }
        let tab_fuel_remaining = st.fuel_remaining;
        let elapsed = started.elapsed();

        self.total_invocations = self.total_invocations.saturating_add(1);
        self.total_fuel_consumed = self.total_fuel_consumed.saturating_add(consumed);

        match call_res {
            Ok(values) => Ok(WasmCallOutcome {
                values,
                fuel_consumed: consumed,
                tab_fuel_remaining,
                elapsed,
            }),
            Err(err) => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    t.traps = t.traps.saturating_add(1);
                }
                self.total_traps = self.total_traps.saturating_add(1);
                self.trap_log.push(WasmTrapEvent {
                    tab,
                    instance: inst,
                    export_name: export_name.to_string(),
                    reason: err.to_string(),
                    fuel_consumed: consumed,
                });
                Err(BridgeError::from(err))
            }
        }
    }

    /// Lists all export names exposed by a live instance.
    pub fn instance_exports(&self, tab: TabId, inst: WasmInstanceHandle) -> Option<Vec<String>> {
        let st = self.tabs.get(&tab)?;
        let rec = st.instances.get(&inst)?;
        Some(rec.export_names.clone())
    }

    /// Returns the module ID and invocation count for a live instance.
    pub fn instance_metadata(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
    ) -> Option<(WasmInstanceHandle, WasmModuleId, u64)> {
        let st = self.tabs.get(&tab)?;
        let rec = st.instances.get(&inst)?;
        Some((rec.handle, rec.module_id, rec.invocations))
    }

    /// Looks up an exported [`ExternVal`] on `inst` (useful for cross-instance linking in the same tab).
    pub fn get_export(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
    ) -> Option<ExternVal> {
        let st = self.tabs.get(&tab)?;
        let rec = st.instances.get(&inst)?;
        st.store.instance(rec.store_addr).exports.get(export_name).copied()
    }

    /// Reads an exported global value from a live instance.
    pub fn read_global(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
    ) -> Result<Val, BridgeError> {
        let ext = self
            .get_export(tab, inst, export_name)
            .ok_or_else(|| BridgeError::NotFound(format!("export '{export_name}' not found")))?;
        let ExternVal::Global(ga) = ext else {
            return Err(BridgeError::InvalidArgument(format!(
                "export '{export_name}' is not a global"
            )));
        };
        let st = self.tabs.get(&tab).ok_or_else(|| BridgeError::NotFound(format!("{tab}")))?;
        Ok(st.store.global(ga).value)
    }

    /// Writes a new value to an exported mutable global on a live instance.
    pub fn write_global(
        &mut self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
        value: Val,
    ) -> Result<(), BridgeError> {
        let ext = self
            .get_export(tab, inst, export_name)
            .ok_or_else(|| BridgeError::NotFound(format!("export '{export_name}' not found")))?;
        let ExternVal::Global(ga) = ext else {
            return Err(BridgeError::InvalidArgument(format!(
                "export '{export_name}' is not a global"
            )));
        };
        let st = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("{tab}")))?;
        let g = st.store.global_mut(ga);
        if !g.ty.mutable {
            return Err(BridgeError::InvalidState(format!(
                "global '{export_name}' is immutable"
            )));
        }
        if g.ty.val_type != value.val_type() {
            return Err(BridgeError::InvalidArgument(format!(
                "global '{export_name}' type mismatch: expected {:?}, got {:?}",
                g.ty.val_type,
                value.val_type()
            )));
        }
        g.value = value;
        Ok(())
    }

    /// Safely reads `len` bytes from an exported linear memory at `offset`.
    pub fn read_memory(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
        offset: u32,
        len: usize,
    ) -> Result<Vec<u8>, BridgeError> {
        let mem_addr = self.resolve_exported_memory(tab, inst, export_name)?;
        let st = self.tabs.get(&tab).ok_or_else(|| BridgeError::NotFound(format!("{tab}")))?;
        let mem = st.store.memory(mem_addr);
        let start = offset as usize;
        let end = start
            .checked_add(len)
            .ok_or_else(|| BridgeError::InvalidArgument("memory read range overflow".into()))?;
        if end > mem.data.len() {
            return Err(BridgeError::Wasm(format!(
                "out-of-bounds memory read [{start}..{end}] (size {})",
                mem.data.len()
            )));
        }
        Ok(mem.data[start..end].to_vec())
    }

    /// Safely writes `data` into an exported linear memory at `offset`.
    pub fn write_memory(
        &mut self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
        offset: u32,
        data: &[u8],
    ) -> Result<(), BridgeError> {
        let mem_addr = self.resolve_exported_memory(tab, inst, export_name)?;
        let st = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("{tab}")))?;
        let mem = st.store.memory_mut(mem_addr);
        let start = offset as usize;
        let end = start
            .checked_add(data.len())
            .ok_or_else(|| BridgeError::InvalidArgument("memory write range overflow".into()))?;
        if end > mem.data.len() {
            return Err(BridgeError::Wasm(format!(
                "out-of-bounds memory write [{start}..{end}] (size {})",
                mem.data.len()
            )));
        }
        mem.data[start..end].copy_from_slice(data);
        Ok(())
    }

    /// Grows an exported linear memory by `delta_pages`, enforcing the tab's aggregate page cap.
    pub fn grow_memory(
        &mut self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
        delta_pages: u32,
    ) -> Result<i32, BridgeError> {
        let mem_addr = self.resolve_exported_memory(tab, inst, export_name)?;
        let st = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("{tab}")))?;
        let current_tab_pages = st.total_memory_pages();
        if current_tab_pages.saturating_add(delta_pages) > st.budget.max_total_tab_pages {
            return Err(BridgeError::BudgetExceeded(format!(
                "growing memory by {delta_pages} pages exceeds tab {tab} page cap ({} / {})",
                current_tab_pages, st.budget.max_total_tab_pages
            )));
        }
        let prev = st.store.memory_mut(mem_addr).grow(delta_pages);
        Ok(prev)
    }

    /// Returns the signature (`FuncType`) of an exported function on `inst`.
    pub fn exported_func_type(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
    ) -> Option<(Vec<ValType>, Vec<ValType>)> {
        let ExternVal::Func(fa) = self.get_export(tab, inst, export_name)? else {
            return None;
        };
        let st = self.tabs.get(&tab)?;
        let ty = st.store.try_func_type(fa)?;
        Some((ty.params.clone(), ty.results.clone()))
    }

    fn resolve_exported_memory(
        &self,
        tab: TabId,
        inst: WasmInstanceHandle,
        export_name: &str,
    ) -> Result<MemAddr, BridgeError> {
        let ext = self
            .get_export(tab, inst, export_name)
            .ok_or_else(|| BridgeError::NotFound(format!("export '{export_name}' not found")))?;
        match ext {
            ExternVal::Memory(ma) => Ok(ma),
            _ => Err(BridgeError::InvalidArgument(format!(
                "export '{export_name}' is not a linear memory"
            ))),
        }
    }

    /// Destroys a tab's `Store` and all its live instances/memories (called on navigation/close).
    /// Returns the number of instances torn down.
    pub fn reset_tab(&mut self, tab: TabId) -> usize {
        self.tabs.remove(&tab).map(|st| st.instances.len()).unwrap_or(0)
    }

    /// Evicts up to `count` least-recently-used modules from the shared compilation cache.
    pub fn evict_cached_modules(&mut self, count: usize) -> usize {
        let mut evicted = 0;
        for _ in 0..count {
            if self.evict_lru_module() {
                evicted += 1;
            } else {
                break;
            }
        }
        evicted
    }

    fn evict_lru_module(&mut self) -> bool {
        let Some((&victim_id, victim_key)) = self
            .modules_by_id
            .iter()
            .min_by_key(|(_, e)| e.last_used_seq)
            .map(|(id, e)| (id, e.key))
        else {
            return false;
        };
        self.modules_by_id.remove(&victim_id);
        self.module_key_index.remove(&victim_key);
        self.cache_evictions = self.cache_evictions.saturating_add(1);
        true
    }

    /// Drains recent WASM trap diagnostic events.
    pub fn drain_trap_events(&mut self) -> Vec<WasmTrapEvent> {
        self.trap_log.drain_all()
    }

    /// Returns per-tab WebAssembly usage stats, if the tab has initialized WASM state.
    pub fn tab_stats(&self, tab: TabId) -> Option<WasmTabStats> {
        let st = self.tabs.get(&tab)?;
        let pages = st.total_memory_pages();
        Some(WasmTabStats {
            tab,
            instance_count: st.instances.len(),
            memory_pages: pages,
            memory_bytes: (pages as usize).saturating_mul(PAGE_SIZE),
            fuel_remaining: st.fuel_remaining,
            fuel_consumed: st.fuel_consumed,
            invocations: st.invocations,
            traps: st.traps,
        })
    }

    /// Returns an aggregate telemetry snapshot across all tabs and the module cache.
    pub fn stats(&self) -> WasmRuntimeStats {
        let cached_module_bytes: usize =
            self.modules_by_id.values().map(|e| e.binary_bytes).sum();
        let active_instances: usize = self.tabs.values().map(|t| t.instances.len()).sum();
        let total_memory_pages_allocated: u64 =
            self.tabs.values().map(|t| t.total_memory_pages() as u64).sum();
        WasmRuntimeStats {
            cached_modules: self.modules_by_id.len(),
            cached_module_bytes,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            cache_evictions: self.cache_evictions,
            validations_passed: self.validations_passed,
            validations_failed: self.validations_failed,
            active_tabs: self.tabs.len(),
            active_instances,
            total_instantiations: self.total_instantiations,
            total_invocations: self.total_invocations,
            total_traps: self.total_traps,
            total_fuel_consumed: self.total_fuel_consumed,
            total_memory_pages_allocated,
            total_memory_bytes_allocated: total_memory_pages_allocated
                .saturating_mul(PAGE_SIZE as u64),
        }
    }
}

// ============================================================================
// F-05: WebGL 1.0 Surface & Compositor Bridge (`WebGlSurfaceBridge`)
// ============================================================================

/// WebGL `powerPreference` creation attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebGlPowerPreference {
    #[default]
    Default,
    LowPower,
    HighPerformance,
}

/// W3C WebGL 1.0 `WebGLContextAttributes` passed to `canvas.getContext("webgl", attrs)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebGlContextAttributes {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub premultiplied_alpha: bool,
    pub preserve_drawing_buffer: bool,
    pub fail_if_major_performance_caveat: bool,
    pub power_preference: WebGlPowerPreference,
}

impl Default for WebGlContextAttributes {
    fn default() -> Self {
        Self {
            alpha: true,
            depth: true,
            stencil: false,
            antialias: true,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
            fail_if_major_performance_caveat: false,
            power_preference: WebGlPowerPreference::Default,
        }
    }
}

/// Reason a WebGL context entered the lost state (`webglcontextlost`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextLossReason {
    /// Explicitly triggered by page/test (`WEBGL_lose_context.loseContext()`).
    Explicit,
    /// Evicted because global context count or VRAM budget was exceeded.
    ResourcePressure,
    /// Evicted due to OS memory pressure (`MemoryPressureLevel::Critical`).
    MemoryPressure,
    /// GPU/surface reset or backgrounding.
    DeviceReset,
}

/// Lifecycle state of a WebGL canvas context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebGlContextState {
    Active,
    Lost { reason: ContextLossReason, lost_at_seq: u64 },
}

/// Lifecycle notification emitted when a WebGL context is lost or restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebGlLifecycleEvent {
    ContextCreated {
        tab: TabId,
        canvas: CanvasElementId,
        width: u32,
        height: u32,
    },
    ContextLost {
        tab: TabId,
        canvas: CanvasElementId,
        reason: ContextLossReason,
    },
    ContextRestored {
        tab: TabId,
        canvas: CanvasElementId,
        width: u32,
        height: u32,
    },
    ContextDestroyed {
        tab: TabId,
        canvas: CanvasElementId,
    },
}

/// Typed WebGL 1.0 command stream entry dispatched through [`WebGlSurfaceBridge`].
#[derive(Debug, Clone)]
pub enum WebGlCommand {
    Viewport { x: i32, y: i32, width: i32, height: i32 },
    Scissor { x: i32, y: i32, width: i32, height: i32 },
    ClearColor { r: f32, g: f32, b: f32, a: f32 },
    ClearDepth(f32),
    Clear(gl::GLbitfield),
    Enable(gl::GLenum),
    Disable(gl::GLenum),
    ColorMask { r: bool, g: bool, b: bool, a: bool },
    DepthMask(bool),
    DepthFunc(gl::GLenum),
    CullFace(gl::GLenum),
    FrontFace(gl::GLenum),
    BlendFunc { sfactor: gl::GLenum, dfactor: gl::GLenum },
    BlendFuncSeparate {
        src_rgb: gl::GLenum,
        dst_rgb: gl::GLenum,
        src_alpha: gl::GLenum,
        dst_alpha: gl::GLenum,
    },
    BlendEquation(gl::GLenum),
    BlendEquationSeparate { mode_rgb: gl::GLenum, mode_alpha: gl::GLenum },
    BlendColor { r: f32, g: f32, b: f32, a: f32 },
    PixelStoreI { pname: gl::GLenum, param: i32 },
    BindBuffer { target: gl::GLenum, buffer: Option<BufferId> },
    BufferData { target: gl::GLenum, data: Vec<u8> },
    BufferSubData { target: gl::GLenum, offset: usize, data: Vec<u8> },
    UseProgram(Option<ProgramId>),
    Uniform1f { location: i32, x: f32 },
    Uniform2f { location: i32, x: f32, y: f32 },
    Uniform3f { location: i32, x: f32, y: f32, z: f32 },
    Uniform4f { location: i32, x: f32, y: f32, z: f32, w: f32 },
    Uniform1i { location: i32, x: i32 },
    Uniform2i { location: i32, x: i32, y: i32 },
    Uniform3i { location: i32, x: i32, y: i32, z: i32 },
    Uniform4i { location: i32, x: i32, y: i32, z: i32, w: i32 },
    UniformMatrix2fv { location: i32, transpose: bool, values: [f32; 4] },
    UniformMatrix3fv { location: i32, transpose: bool, values: [f32; 9] },
    UniformMatrix4fv { location: i32, transpose: bool, values: [f32; 16] },
    EnableVertexAttribArray(u32),
    DisableVertexAttribArray(u32),
    VertexAttribPointer {
        index: u32,
        size: i32,
        data_type: gl::GLenum,
        normalized: bool,
        stride: i32,
        offset: usize,
    },
    VertexAttrib4f { index: u32, x: f32, y: f32, z: f32, w: f32 },
    ActiveTexture(gl::GLenum),
    BindTexture { target: gl::GLenum, texture: Option<TextureId> },
    TexImage2D {
        target: gl::GLenum,
        width: u32,
        height: u32,
        format: gl::GLenum,
        pixels: Option<Vec<u8>>,
    },
    TexParameterI { target: gl::GLenum, pname: gl::GLenum, param: i32 },
    GenerateMipmap(gl::GLenum),
    BindFramebuffer { target: gl::GLenum, framebuffer: Option<FramebufferId> },
    FramebufferTexture2D {
        target: gl::GLenum,
        attachment: gl::GLenum,
        textarget: gl::GLenum,
        texture: Option<TextureId>,
    },
    BindRenderbuffer { target: gl::GLenum, renderbuffer: Option<RenderbufferId> },
    RenderbufferStorage {
        target: gl::GLenum,
        internal_format: gl::GLenum,
        width: u32,
        height: u32,
    },
    FramebufferRenderbuffer {
        target: gl::GLenum,
        attachment: gl::GLenum,
        rb_target: gl::GLenum,
        renderbuffer: Option<RenderbufferId>,
    },
    DrawArrays { mode: gl::GLenum, first: i32, count: i32 },
    DrawElements { mode: gl::GLenum, count: i32, index_type: gl::GLenum, offset: usize },
}

/// Ordered sequence of [`WebGlCommand`]s submitted for a single animation frame or draw pass.
#[derive(Debug, Clone, Default)]
pub struct WebGlDrawBatch {
    pub label: Option<String>,
    pub stop_on_gl_error: bool,
    pub commands: Vec<WebGlCommand>,
}

impl WebGlDrawBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_label(label: impl Into<String>) -> Self {
        Self { label: Some(label.into()), stop_on_gl_error: false, commands: Vec::new() }
    }

    pub fn push(&mut self, cmd: WebGlCommand) {
        self.commands.push(cmd);
    }
}

/// Execution report returned by [`WebGlSurfaceBridge::dispatch_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebGlBatchReport {
    pub commands_executed: usize,
    pub draw_calls: u64,
    pub vertices_submitted: u64,
    pub first_gl_error: gl::GLenum,
    pub framebuffer_dirty: bool,
}

/// Reflection metadata returned after compiling and linking a vertex + fragment shader pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebGlLinkedProgram {
    pub program_id: ProgramId,
    pub vertex_shader_id: ShaderId,
    pub fragment_shader_id: ShaderId,
    pub attributes: Vec<ActiveInfo>,
    pub uniforms: Vec<ActiveInfo>,
    pub has_vertex_spirv: bool,
    pub has_fragment_spirv: bool,
}

/// Static capability query returned for a WebGL context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebGlCapabilities {
    pub vendor: String,
    pub renderer: String,
    pub version: String,
    pub shading_language_version: String,
    pub max_texture_size: i32,
    pub max_renderbuffer_size: i32,
    pub max_vertex_attribs: i32,
    pub max_texture_image_units: i32,
    pub max_vertex_uniform_vectors: i32,
    pub max_fragment_uniform_vectors: i32,
    pub max_varying_vectors: i32,
    pub supported_extensions: Vec<String>,
}

/// Top-down RGBA8 compositing frame read back from a `<canvas>` WebGL surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositorFrame {
    pub canvas: CanvasElementId,
    pub tab: TabId,
    pub width: u32,
    pub height: u32,
    pub stride_bytes: usize,
    pub premultiplied_alpha: bool,
    pub generation: u64,
    pub content_hash: u64,
    pub pixels_rgba8: Vec<u8>,
}

/// Aggregate telemetry snapshot for [`WebGlSurfaceBridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebGlSurfaceStats {
    pub active_contexts: usize,
    pub lost_contexts: usize,
    pub total_contexts_created: u64,
    pub total_contexts_lost: u64,
    pub total_contexts_restored: u64,
    pub total_draw_calls: u64,
    pub total_vertices_submitted: u64,
    pub total_readbacks: u64,
    pub total_programs_linked: u64,
    pub estimated_vram_bytes: u64,
    pub vram_budget_bytes: u64,
}

struct WebGlSurfaceRecord {
    tab: TabId,
    canvas: CanvasElementId,
    attrs: WebGlContextAttributes,
    state: WebGlContextState,
    ctx: WebGlContext,
    width: u32,
    height: u32,
    dirty: bool,
    generation: u64,
    last_used_seq: u64,
    draw_calls: u64,
    vertices_submitted: u64,
    readbacks: u64,
    buffer_bytes: HashMap<BufferId, usize>,
    texture_bytes: HashMap<TextureId, usize>,
}

impl WebGlSurfaceRecord {
    fn estimated_vram_bytes(&self) -> u64 {
        let px = (self.width as u64).saturating_mul(self.height as u64);
        let color_bytes = px.saturating_mul(4);
        let depth_bytes = if self.attrs.depth { px.saturating_mul(4) } else { 0 };
        let stencil_bytes = if self.attrs.stencil { px } else { 0 };
        let buf_sum: u64 = self.buffer_bytes.values().map(|&v| v as u64).sum();
        let tex_sum: u64 = self.texture_bytes.values().map(|&v| v as u64).sum();
        color_bytes
            .saturating_add(depth_bytes)
            .saturating_add(stencil_bytes)
            .saturating_add(buf_sum)
            .saturating_add(tex_sum)
    }
}

/// `F-05` WebGL 1.0 Surface Bridge.
///
/// Manages `<canvas>` WebGL 1.0 contexts per canvas element via `nirvana_webgl`,
/// enforcing per-tab & global context caps, surface dimension ceilings, VRAM budgets,
/// GLSL ES 1.00 static validation, context lost/restored lifecycles, and top-down
/// RGBA8 framebuffer readback for the browser compositor.
pub struct WebGlSurfaceBridge {
    max_contexts_per_tab: usize,
    max_contexts_global: usize,
    max_surface_dim: u32,
    max_batch_commands: usize,
    max_vram_bytes: u64,
    seq: u64,
    surfaces: HashMap<CanvasElementId, WebGlSurfaceRecord>,
    lifecycle_events: TelemetryRing<WebGlLifecycleEvent>,
    total_contexts_created: u64,
    total_contexts_lost: u64,
    total_contexts_restored: u64,
    total_draw_calls: u64,
    total_vertices_submitted: u64,
    total_readbacks: u64,
    total_programs_linked: u64,
}

impl Default for WebGlSurfaceBridge {
    fn default() -> Self {
        Self::new(
            DEFAULT_WEBGL_MAX_CONTEXTS_PER_TAB,
            DEFAULT_WEBGL_MAX_CONTEXTS_GLOBAL,
            DEFAULT_WEBGL_MAX_SURFACE_DIM,
            DEFAULT_WEBGL_MAX_BATCH_COMMANDS,
            DEFAULT_WEBGL_MAX_VRAM_BYTES,
        )
    }
}

impl WebGlSurfaceBridge {
    /// Creates a new `WebGlSurfaceBridge` with explicit caps and VRAM budget.
    pub fn new(
        max_contexts_per_tab: usize,
        max_contexts_global: usize,
        max_surface_dim: u32,
        max_batch_commands: usize,
        max_vram_bytes: u64,
    ) -> Self {
        Self {
            max_contexts_per_tab: max_contexts_per_tab.max(1),
            max_contexts_global: max_contexts_global.max(1),
            max_surface_dim: max_surface_dim.clamp(64, 16_384),
            max_batch_commands: max_batch_commands.max(64),
            max_vram_bytes: max_vram_bytes.max(1024 * 1024),
            seq: 1,
            surfaces: HashMap::new(),
            lifecycle_events: TelemetryRing::with_capacity(DEFAULT_TELEMETRY_RING_CAP),
            total_contexts_created: 0,
            total_contexts_lost: 0,
            total_contexts_restored: 0,
            total_draw_calls: 0,
            total_vertices_submitted: 0,
            total_readbacks: 0,
            total_programs_linked: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq = self.seq.saturating_add(1);
        s
    }

    fn active_context_count(&self) -> usize {
        self.surfaces
            .values()
            .filter(|s| matches!(s.state, WebGlContextState::Active))
            .count()
    }

    fn tab_active_context_count(&self, tab: TabId) -> usize {
        self.surfaces
            .values()
            .filter(|s| s.tab == tab && matches!(s.state, WebGlContextState::Active))
            .count()
    }

    fn total_vram_bytes(&self) -> u64 {
        self.surfaces
            .values()
            .filter(|s| matches!(s.state, WebGlContextState::Active))
            .map(WebGlSurfaceRecord::estimated_vram_bytes)
            .sum()
    }

    fn validate_dimensions(&self, width: u32, height: u32) -> Result<(u32, u32), BridgeError> {
        if width == 0 || height == 0 {
            return Err(BridgeError::InvalidArgument(format!(
                "WebGL canvas dimensions must be non-zero (got {width}x{height})"
            )));
        }
        if width > self.max_surface_dim || height > self.max_surface_dim {
            return Err(BridgeError::LimitExceeded(format!(
                "WebGL surface {width}x{height} exceeds max dimension {}",
                self.max_surface_dim
            )));
        }
        Ok((width, height))
    }

    /// Creates (or returns existing) WebGL 1.0 rendering context for `canvas` in `tab`.
    ///
    /// If the per-tab or global context cap is reached, the least-recently-used active
    /// context is transitioned to `Lost { reason: ResourcePressure }` per browser practice.
    pub fn create_context(
        &mut self,
        tab: TabId,
        canvas: CanvasElementId,
        width: u32,
        height: u32,
        attrs: WebGlContextAttributes,
    ) -> Result<CanvasElementId, BridgeError> {
        let (w, h) = self.validate_dimensions(width, height)?;
        if let Some(existing) = self.surfaces.get(&canvas) {
            if existing.tab != tab {
                return Err(BridgeError::InvalidState(format!(
                    "canvas {canvas} is already owned by {} (not {tab})",
                    existing.tab
                )));
            }
            return Ok(canvas);
        }

        // Enforce per-tab context cap by losing the LRU context in the same tab.
        if self.tab_active_context_count(tab) >= self.max_contexts_per_tab
            && let Some(lru_canvas) = self.find_lru_active_context(Some(tab))
        {
            let _ = self.lose_context(lru_canvas, ContextLossReason::ResourcePressure);
        }

        // Enforce global context cap by losing the LRU context across all tabs.
        if self.active_context_count() >= self.max_contexts_global
            && let Some(lru_canvas) = self.find_lru_active_context(None)
        {
            let _ = self.lose_context(lru_canvas, ContextLossReason::ResourcePressure);
        }

        let estimated_new = (w as u64)
            .saturating_mul(h as u64)
            .saturating_mul(if attrs.depth { 8 } else { 4 });
        if self.total_vram_bytes().saturating_add(estimated_new) > self.max_vram_bytes {
            return Err(BridgeError::BudgetExceeded(format!(
                "WebGL VRAM budget ({} bytes) exceeded by {w}x{h} surface",
                self.max_vram_bytes
            )));
        }

        let seq = self.next_seq();
        let ctx = WebGlContext::new(w, h);
        self.surfaces.insert(
            canvas,
            WebGlSurfaceRecord {
                tab,
                canvas,
                attrs,
                state: WebGlContextState::Active,
                ctx,
                width: w,
                height: h,
                dirty: true,
                generation: 1,
                last_used_seq: seq,
                draw_calls: 0,
                vertices_submitted: 0,
                readbacks: 0,
                buffer_bytes: HashMap::new(),
                texture_bytes: HashMap::new(),
            },
        );
        self.total_contexts_created = self.total_contexts_created.saturating_add(1);
        self.lifecycle_events.push(WebGlLifecycleEvent::ContextCreated {
            tab,
            canvas,
            width: w,
            height: h,
        });
        Ok(canvas)
    }

    /// Returns the current lifecycle state of `canvas`.
    pub fn context_state(&self, canvas: CanvasElementId) -> Option<WebGlContextState> {
        self.surfaces.get(&canvas).map(|s| s.state)
    }

    /// Returns `(width, height)` of the canvas drawing buffer.
    pub fn surface_dimensions(&self, canvas: CanvasElementId) -> Option<(u32, u32)> {
        self.surfaces.get(&canvas).map(|s| (s.width, s.height))
    }

    /// Resizes a canvas's WebGL drawing buffer and resets its viewport to `(0, 0, w, h)`.
    pub fn resize_surface(
        &mut self,
        canvas: CanvasElementId,
        width: u32,
        height: u32,
    ) -> Result<(), BridgeError> {
        let (w, h) = self.validate_dimensions(width, height)?;
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.ctx.resize(w, h);
        rec.width = w;
        rec.height = h;
        rec.dirty = true;
        rec.generation = rec.generation.saturating_add(1);
        rec.last_used_seq = seq;
        Ok(())
    }

    /// Allocates a new WebGL buffer object on `canvas`.
    pub fn create_buffer(&mut self, canvas: CanvasElementId) -> Result<BufferId, BridgeError> {
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;
        let id = rec.ctx.create_buffer();
        rec.buffer_bytes.insert(id, 0);
        Ok(id)
    }

    /// Deletes a WebGL buffer object on `canvas`.
    pub fn delete_buffer(&mut self, canvas: CanvasElementId, id: BufferId) -> Result<(), BridgeError> {
        let rec = self.get_active_surface_mut(canvas)?;
        rec.ctx.delete_buffer(id);
        rec.buffer_bytes.remove(&id);
        Ok(())
    }

    /// Allocates a new WebGL texture object on `canvas`.
    pub fn create_texture(&mut self, canvas: CanvasElementId) -> Result<TextureId, BridgeError> {
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;
        let id = rec.ctx.create_texture();
        rec.texture_bytes.insert(id, 0);
        Ok(id)
    }

    /// Deletes a WebGL texture object on `canvas`.
    pub fn delete_texture(
        &mut self,
        canvas: CanvasElementId,
        id: TextureId,
    ) -> Result<(), BridgeError> {
        let rec = self.get_active_surface_mut(canvas)?;
        rec.ctx.delete_texture(id);
        rec.texture_bytes.remove(&id);
        Ok(())
    }

    /// Allocates a new offscreen framebuffer object on `canvas`.
    pub fn create_framebuffer(
        &mut self,
        canvas: CanvasElementId,
    ) -> Result<FramebufferId, BridgeError> {
        let rec = self.get_active_surface_mut(canvas)?;
        Ok(rec.ctx.create_framebuffer())
    }

    /// Allocates a new renderbuffer object on `canvas`.
    pub fn create_renderbuffer(
        &mut self,
        canvas: CanvasElementId,
    ) -> Result<RenderbufferId, BridgeError> {
        let rec = self.get_active_surface_mut(canvas)?;
        Ok(rec.ctx.create_renderbuffer())
    }

    /// Checks completeness of the currently bound framebuffer (`gl.checkFramebufferStatus`).
    pub fn check_framebuffer_status(
        &self,
        canvas: CanvasElementId,
        target: gl::GLenum,
    ) -> Result<gl::GLenum, BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(rec.ctx.check_framebuffer_status(target))
    }

    /// Validates GLSL ES 1.00 sources statically, compiles both shaders, links the program,
    /// and returns reflected active attributes/uniforms and SPIR-V compilation status.
    pub fn compile_and_link_program(
        &mut self,
        canvas: CanvasElementId,
        vertex_src: &str,
        fragment_src: &str,
    ) -> Result<WebGlLinkedProgram, BridgeError> {
        // Static GLSL ES 1.00 validation & cross-stage link verification.
        let v_val = validate_glsl_es(vertex_src, ShaderStage::Vertex);
        if !v_val.is_ok() {
            return Err(BridgeError::WebGl(format!(
                "vertex shader validation failed:\n{}",
                v_val.info_log()
            )));
        }
        let f_val = validate_glsl_es(fragment_src, ShaderStage::Fragment);
        if !f_val.is_ok() {
            return Err(BridgeError::WebGl(format!(
                "fragment shader validation failed:\n{}",
                f_val.info_log()
            )));
        }
        let link_val = validate_program_link(
            vertex_src,
            fragment_src,
            nirvana_webgl::GlslLimits::default(),
        );
        if !link_val.is_ok() {
            let msg = link_val
                .link_diagnostics
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            return Err(BridgeError::WebGl(format!("program link validation failed:\n{msg}")));
        }

        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;

        let vs = rec
            .ctx
            .create_shader(gl::VERTEX_SHADER)
            .ok_or_else(|| BridgeError::WebGl("failed to allocate vertex shader".into()))?;
        rec.ctx.shader_source(vs, vertex_src);
        rec.ctx.compile_shader(vs);
        if !rec.ctx.get_shader_compile_status(vs) {
            let log = rec.ctx.get_shader_info_log(vs);
            rec.ctx.delete_shader(vs);
            return Err(BridgeError::WebGl(format!("vertex shader compile error: {log}")));
        }

        let fs = rec
            .ctx
            .create_shader(gl::FRAGMENT_SHADER)
            .ok_or_else(|| BridgeError::WebGl("failed to allocate fragment shader".into()))?;
        rec.ctx.shader_source(fs, fragment_src);
        rec.ctx.compile_shader(fs);
        if !rec.ctx.get_shader_compile_status(fs) {
            let log = rec.ctx.get_shader_info_log(fs);
            rec.ctx.delete_shader(vs);
            rec.ctx.delete_shader(fs);
            return Err(BridgeError::WebGl(format!("fragment shader compile error: {log}")));
        }

        let pid = rec.ctx.create_program();
        rec.ctx.attach_shader(pid, vs);
        rec.ctx.attach_shader(pid, fs);
        rec.ctx.link_program(pid);
        if !rec.ctx.get_program_link_status(pid) {
            let log = rec.ctx.get_program_info_log(pid);
            rec.ctx.delete_program(pid);
            rec.ctx.delete_shader(vs);
            rec.ctx.delete_shader(fs);
            return Err(BridgeError::WebGl(format!("program link error: {log}")));
        }

        let attrib_count = rec.ctx.active_attrib_count(pid);
        let mut attributes = Vec::with_capacity(attrib_count);
        for i in 0..attrib_count {
            if let Some(info) = rec.ctx.get_active_attrib(pid, i) {
                attributes.push(info);
            }
        }
        let uniform_count = rec.ctx.active_uniform_count(pid);
        let mut uniforms = Vec::with_capacity(uniform_count);
        for i in 0..uniform_count {
            if let Some(info) = rec.ctx.get_active_uniform(pid, i) {
                uniforms.push(info);
            }
        }
        let (has_vertex_spirv, has_fragment_spirv) = rec
            .ctx
            .program_spirv(pid)
            .map(|(v, f)| (v.is_some(), f.is_some()))
            .unwrap_or((false, false));

        self.total_programs_linked = self.total_programs_linked.saturating_add(1);
        Ok(WebGlLinkedProgram {
            program_id: pid,
            vertex_shader_id: vs,
            fragment_shader_id: fs,
            attributes,
            uniforms,
            has_vertex_spirv,
            has_fragment_spirv,
        })
    }

    /// Looks up an attribute location on a linked program.
    pub fn get_attrib_location(
        &self,
        canvas: CanvasElementId,
        program: ProgramId,
        name: &str,
    ) -> Result<i32, BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(rec.ctx.get_attrib_location(program, name))
    }

    /// Looks up a uniform location on a linked program.
    pub fn get_uniform_location(
        &self,
        canvas: CanvasElementId,
        program: ProgramId,
        name: &str,
    ) -> Result<Option<i32>, BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(rec.ctx.get_uniform_location(program, name))
    }

    /// Dispatches a single [`WebGlCommand`] onto `canvas` and returns `gl.getError()`.
    pub fn dispatch_command(
        &mut self,
        canvas: CanvasElementId,
        cmd: &WebGlCommand,
    ) -> Result<gl::GLenum, BridgeError> {
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;
        let (is_draw, verts) = apply_webgl_command(rec, cmd);
        let err = rec.ctx.get_error();
        if is_draw {
            self.total_draw_calls = self.total_draw_calls.saturating_add(1);
            self.total_vertices_submitted = self.total_vertices_submitted.saturating_add(verts);
        }
        Ok(err)
    }

    /// Dispatches an ordered [`WebGlDrawBatch`] onto `canvas`, enforcing batch size limits.
    pub fn dispatch_batch(
        &mut self,
        canvas: CanvasElementId,
        batch: &WebGlDrawBatch,
    ) -> Result<WebGlBatchReport, BridgeError> {
        if batch.commands.len() > self.max_batch_commands {
            return Err(BridgeError::LimitExceeded(format!(
                "WebGL batch ({} commands) exceeds max ({})",
                batch.commands.len(),
                self.max_batch_commands
            )));
        }
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;

        let mut executed = 0usize;
        let mut draw_calls = 0u64;
        let mut vertices_submitted = 0u64;
        let mut first_gl_error = gl::NO_ERROR;

        for cmd in &batch.commands {
            let (is_draw, verts) = apply_webgl_command(rec, cmd);
            executed += 1;
            if is_draw {
                draw_calls = draw_calls.saturating_add(1);
                vertices_submitted = vertices_submitted.saturating_add(verts);
            }
            let err = rec.ctx.get_error();
            if err != gl::NO_ERROR && first_gl_error == gl::NO_ERROR {
                first_gl_error = err;
                if batch.stop_on_gl_error {
                    break;
                }
            }
        }
        let framebuffer_dirty = rec.dirty;
        self.total_draw_calls = self.total_draw_calls.saturating_add(draw_calls);
        self.total_vertices_submitted =
            self.total_vertices_submitted.saturating_add(vertices_submitted);

        Ok(WebGlBatchReport {
            commands_executed: executed,
            draw_calls,
            vertices_submitted,
            first_gl_error,
            framebuffer_dirty,
        })
    }

    /// Transitions `canvas` into the lost state (`webglcontextlost`), clearing GPU resource tracking.
    pub fn lose_context(
        &mut self,
        canvas: CanvasElementId,
        reason: ContextLossReason,
    ) -> Result<(), BridgeError> {
        let seq = self.next_seq();
        let rec = self
            .surfaces
            .get_mut(&canvas)
            .ok_or_else(|| BridgeError::NotFound(format!("WebGL canvas {canvas} not found")))?;
        if matches!(rec.state, WebGlContextState::Lost { .. }) {
            return Ok(());
        }
        rec.state = WebGlContextState::Lost { reason, lost_at_seq: seq };
        rec.buffer_bytes.clear();
        rec.texture_bytes.clear();
        let tab = rec.tab;
        self.total_contexts_lost = self.total_contexts_lost.saturating_add(1);
        self.lifecycle_events.push(WebGlLifecycleEvent::ContextLost { tab, canvas, reason });
        Ok(())
    }

    /// Restores a previously lost WebGL context (`webglcontextrestored`) with a fresh state machine.
    pub fn restore_context(&mut self, canvas: CanvasElementId) -> Result<(), BridgeError> {
        let seq = self.next_seq();
        let rec = self
            .surfaces
            .get_mut(&canvas)
            .ok_or_else(|| BridgeError::NotFound(format!("WebGL canvas {canvas} not found")))?;
        if matches!(rec.state, WebGlContextState::Active) {
            return Ok(());
        }
        rec.ctx = WebGlContext::new(rec.width, rec.height);
        rec.state = WebGlContextState::Active;
        rec.dirty = true;
        rec.generation = rec.generation.saturating_add(1);
        rec.last_used_seq = seq;
        let tab = rec.tab;
        let w = rec.width;
        let h = rec.height;
        self.total_contexts_restored = self.total_contexts_restored.saturating_add(1);
        self.lifecycle_events.push(WebGlLifecycleEvent::ContextRestored {
            tab,
            canvas,
            width: w,
            height: h,
        });
        Ok(())
    }

    /// Loses all active WebGL contexts belonging to `tab` (e.g. backgrounding or memory pressure).
    pub fn lose_tab_contexts(&mut self, tab: TabId, reason: ContextLossReason) -> usize {
        let ids: Vec<CanvasElementId> = self
            .surfaces
            .values()
            .filter(|s| s.tab == tab && matches!(s.state, WebGlContextState::Active))
            .map(|s| s.canvas)
            .collect();
        let mut count = 0;
        for id in ids {
            if self.lose_context(id, reason).is_ok() {
                count += 1;
            }
        }
        count
    }

    /// Loses up to `count` least-recently-used active WebGL contexts across all tabs.
    pub fn lose_lru_contexts(&mut self, count: usize, reason: ContextLossReason) -> usize {
        let mut lost = 0;
        for _ in 0..count {
            let Some(victim) = self.find_lru_active_context(None) else {
                break;
            };
            if self.lose_context(victim, reason).is_ok() {
                lost += 1;
            }
        }
        lost
    }

    /// Reads back the default framebuffer as top-down RGBA8 pixels ready for compositing.
    ///
    /// If `preserve_drawing_buffer` is `false`, marks the drawing buffer clean after
    /// snapshotting and clears the default color buffer for the next frame per WebGL §2.2.
    pub fn readback_compositor_frame(
        &mut self,
        canvas: CanvasElementId,
    ) -> Result<CompositorFrame, BridgeError> {
        let seq = self.next_seq();
        let rec = self.get_active_surface_mut(canvas)?;
        rec.last_used_seq = seq;
        let pixels_rgba8 = rec.ctx.framebuffer_rgba8_top_down();
        let content_hash = fnv1a_64(&pixels_rgba8);
        let frame = CompositorFrame {
            canvas: rec.canvas,
            tab: rec.tab,
            width: rec.width,
            height: rec.height,
            stride_bytes: (rec.width as usize).saturating_mul(4),
            premultiplied_alpha: rec.attrs.premultiplied_alpha,
            generation: rec.generation,
            content_hash,
            pixels_rgba8,
        };
        rec.readbacks = rec.readbacks.saturating_add(1);
        rec.dirty = false;
        if !rec.attrs.preserve_drawing_buffer {
            rec.ctx.clear_color(0.0, 0.0, 0.0, 0.0);
            rec.ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
        }
        self.total_readbacks = self.total_readbacks.saturating_add(1);
        Ok(frame)
    }

    /// Reads an RGBA8 rectangle directly via `gl.readPixels` (bottom-up per OpenGL ES 2.0).
    pub fn read_pixels_rect(
        &self,
        canvas: CanvasElementId,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Result<Vec<u8>, BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(rec.ctx.read_pixels(x, y, width, height))
    }

    /// Queries static renderer/driver capabilities for `canvas`.
    pub fn query_capabilities(
        &self,
        canvas: CanvasElementId,
    ) -> Result<WebGlCapabilities, BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(WebGlCapabilities {
            vendor: rec.ctx.get_parameter_string(gl::VENDOR).unwrap_or("").into(),
            renderer: rec.ctx.get_parameter_string(gl::RENDERER).unwrap_or("").into(),
            version: rec.ctx.get_parameter_string(gl::VERSION).unwrap_or("").into(),
            shading_language_version: rec
                .ctx
                .get_parameter_string(gl::SHADING_LANGUAGE_VERSION)
                .unwrap_or("")
                .into(),
            max_texture_size: rec.ctx.get_parameter_int(gl::MAX_TEXTURE_SIZE).unwrap_or(0),
            max_renderbuffer_size: rec
                .ctx
                .get_parameter_int(gl::MAX_RENDERBUFFER_SIZE)
                .unwrap_or(0),
            max_vertex_attribs: rec.ctx.get_parameter_int(gl::MAX_VERTEX_ATTRIBS).unwrap_or(0),
            max_texture_image_units: rec
                .ctx
                .get_parameter_int(gl::MAX_TEXTURE_IMAGE_UNITS)
                .unwrap_or(0),
            max_vertex_uniform_vectors: rec
                .ctx
                .get_parameter_int(gl::MAX_VERTEX_UNIFORM_VECTORS)
                .unwrap_or(0),
            max_fragment_uniform_vectors: rec
                .ctx
                .get_parameter_int(gl::MAX_FRAGMENT_UNIFORM_VECTORS)
                .unwrap_or(0),
            max_varying_vectors: rec.ctx.get_parameter_int(gl::MAX_VARYING_VECTORS).unwrap_or(0),
            supported_extensions: rec
                .ctx
                .supported_extensions()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        })
    }

    /// Returns the current viewport `[x, y, width, height]` of `canvas`.
    pub fn viewport_rect(&self, canvas: CanvasElementId) -> Result<[i32; 4], BridgeError> {
        let rec = self.get_active_surface(canvas)?;
        Ok(rec.ctx.viewport_rect())
    }

    /// Destroys a single WebGL surface and frees its backing buffers.
    pub fn destroy_context(&mut self, canvas: CanvasElementId) -> bool {
        if let Some(rec) = self.surfaces.remove(&canvas) {
            self.lifecycle_events.push(WebGlLifecycleEvent::ContextDestroyed {
                tab: rec.tab,
                canvas: rec.canvas,
            });
            true
        } else {
            false
        }
    }

    /// Destroys all WebGL surfaces owned by `tab` (called on navigation/close).
    pub fn destroy_tab_contexts(&mut self, tab: TabId) -> usize {
        let ids: Vec<CanvasElementId> = self
            .surfaces
            .values()
            .filter(|s| s.tab == tab)
            .map(|s| s.canvas)
            .collect();
        let mut count = 0;
        for id in ids {
            if self.destroy_context(id) {
                count += 1;
            }
        }
        count
    }

    /// Drains queued WebGL context lifecycle notifications.
    pub fn drain_lifecycle_events(&mut self) -> Vec<WebGlLifecycleEvent> {
        self.lifecycle_events.drain_all()
    }

    /// Returns an aggregate telemetry snapshot across all WebGL surfaces.
    pub fn stats(&self) -> WebGlSurfaceStats {
        let mut active_contexts = 0usize;
        let mut lost_contexts = 0usize;
        for rec in self.surfaces.values() {
            match rec.state {
                WebGlContextState::Active => active_contexts += 1,
                WebGlContextState::Lost { .. } => lost_contexts += 1,
            }
        }
        WebGlSurfaceStats {
            active_contexts,
            lost_contexts,
            total_contexts_created: self.total_contexts_created,
            total_contexts_lost: self.total_contexts_lost,
            total_contexts_restored: self.total_contexts_restored,
            total_draw_calls: self.total_draw_calls,
            total_vertices_submitted: self.total_vertices_submitted,
            total_readbacks: self.total_readbacks,
            total_programs_linked: self.total_programs_linked,
            estimated_vram_bytes: self.total_vram_bytes(),
            vram_budget_bytes: self.max_vram_bytes,
        }
    }

    fn find_lru_active_context(&self, tab_filter: Option<TabId>) -> Option<CanvasElementId> {
        self.surfaces
            .values()
            .filter(|s| {
                matches!(s.state, WebGlContextState::Active)
                    && tab_filter.is_none_or(|t| s.tab == t)
            })
            .min_by_key(|s| s.last_used_seq)
            .map(|s| s.canvas)
    }

    fn get_active_surface(
        &self,
        canvas: CanvasElementId,
    ) -> Result<&WebGlSurfaceRecord, BridgeError> {
        let rec = self
            .surfaces
            .get(&canvas)
            .ok_or_else(|| BridgeError::NotFound(format!("WebGL canvas {canvas} not found")))?;
        if let WebGlContextState::Lost { reason, .. } = rec.state {
            return Err(BridgeError::ContextLost { canvas, reason });
        }
        Ok(rec)
    }

    fn get_active_surface_mut(
        &mut self,
        canvas: CanvasElementId,
    ) -> Result<&mut WebGlSurfaceRecord, BridgeError> {
        let rec = self
            .surfaces
            .get_mut(&canvas)
            .ok_or_else(|| BridgeError::NotFound(format!("WebGL canvas {canvas} not found")))?;
        if let WebGlContextState::Lost { reason, .. } = rec.state {
            return Err(BridgeError::ContextLost { canvas, reason });
        }
        Ok(rec)
    }
}

/// Applies a single [`WebGlCommand`] to `rec.ctx`, returning `(is_draw_call, vertex_count)`.
fn apply_webgl_command(rec: &mut WebGlSurfaceRecord, cmd: &WebGlCommand) -> (bool, u64) {
    match cmd {
        WebGlCommand::Viewport { x, y, width, height } => {
            rec.ctx.viewport(*x, *y, *width, *height);
            (false, 0)
        }
        WebGlCommand::Scissor { x, y, width, height } => {
            rec.ctx.scissor(*x, *y, *width, *height);
            (false, 0)
        }
        WebGlCommand::ClearColor { r, g, b, a } => {
            rec.ctx.clear_color(*r, *g, *b, *a);
            (false, 0)
        }
        WebGlCommand::ClearDepth(d) => {
            rec.ctx.clear_depth(*d);
            (false, 0)
        }
        WebGlCommand::Clear(mask) => {
            rec.ctx.clear(*mask);
            rec.dirty = true;
            rec.generation = rec.generation.saturating_add(1);
            (false, 0)
        }
        WebGlCommand::Enable(cap) => {
            rec.ctx.enable(*cap);
            (false, 0)
        }
        WebGlCommand::Disable(cap) => {
            rec.ctx.disable(*cap);
            (false, 0)
        }
        WebGlCommand::ColorMask { r, g, b, a } => {
            rec.ctx.color_mask(*r, *g, *b, *a);
            (false, 0)
        }
        WebGlCommand::DepthMask(flag) => {
            rec.ctx.depth_mask(*flag);
            (false, 0)
        }
        WebGlCommand::DepthFunc(func) => {
            rec.ctx.depth_func(*func);
            (false, 0)
        }
        WebGlCommand::CullFace(mode) => {
            rec.ctx.cull_face(*mode);
            (false, 0)
        }
        WebGlCommand::FrontFace(mode) => {
            rec.ctx.front_face(*mode);
            (false, 0)
        }
        WebGlCommand::BlendFunc { sfactor, dfactor } => {
            rec.ctx.blend_func(*sfactor, *dfactor);
            (false, 0)
        }
        WebGlCommand::BlendFuncSeparate { src_rgb, dst_rgb, src_alpha, dst_alpha } => {
            rec.ctx.blend_func_separate(*src_rgb, *dst_rgb, *src_alpha, *dst_alpha);
            (false, 0)
        }
        WebGlCommand::BlendEquation(mode) => {
            rec.ctx.blend_equation(*mode);
            (false, 0)
        }
        WebGlCommand::BlendEquationSeparate { mode_rgb, mode_alpha } => {
            rec.ctx.blend_equation_separate(*mode_rgb, *mode_alpha);
            (false, 0)
        }
        WebGlCommand::BlendColor { r, g, b, a } => {
            rec.ctx.blend_color(*r, *g, *b, *a);
            (false, 0)
        }
        WebGlCommand::PixelStoreI { pname, param } => {
            rec.ctx.pixel_storei(*pname, *param);
            (false, 0)
        }
        WebGlCommand::BindBuffer { target, buffer } => {
            rec.ctx.bind_buffer(*target, *buffer);
            (false, 0)
        }
        WebGlCommand::BufferData { target, data } => {
            rec.ctx.buffer_data(*target, data);
            (false, 0)
        }
        WebGlCommand::BufferSubData { target, offset, data } => {
            rec.ctx.buffer_sub_data(*target, *offset, data);
            (false, 0)
        }
        WebGlCommand::UseProgram(pid) => {
            rec.ctx.use_program(*pid);
            (false, 0)
        }
        WebGlCommand::Uniform1f { location, x } => {
            rec.ctx.uniform1f(*location, *x);
            (false, 0)
        }
        WebGlCommand::Uniform2f { location, x, y } => {
            rec.ctx.uniform2f(*location, *x, *y);
            (false, 0)
        }
        WebGlCommand::Uniform3f { location, x, y, z } => {
            rec.ctx.uniform3f(*location, *x, *y, *z);
            (false, 0)
        }
        WebGlCommand::Uniform4f { location, x, y, z, w } => {
            rec.ctx.uniform4f(*location, *x, *y, *z, *w);
            (false, 0)
        }
        WebGlCommand::Uniform1i { location, x } => {
            rec.ctx.uniform1i(*location, *x);
            (false, 0)
        }
        WebGlCommand::Uniform2i { location, x, y } => {
            rec.ctx.uniform2i(*location, *x, *y);
            (false, 0)
        }
        WebGlCommand::Uniform3i { location, x, y, z } => {
            rec.ctx.uniform3i(*location, *x, *y, *z);
            (false, 0)
        }
        WebGlCommand::Uniform4i { location, x, y, z, w } => {
            rec.ctx.uniform4i(*location, *x, *y, *z, *w);
            (false, 0)
        }
        WebGlCommand::UniformMatrix2fv { location, transpose, values } => {
            rec.ctx.uniform_matrix2fv(*location, *transpose, values);
            (false, 0)
        }
        WebGlCommand::UniformMatrix3fv { location, transpose, values } => {
            rec.ctx.uniform_matrix3fv(*location, *transpose, values);
            (false, 0)
        }
        WebGlCommand::UniformMatrix4fv { location, transpose, values } => {
            rec.ctx.uniform_matrix4fv(*location, *transpose, values);
            (false, 0)
        }
        WebGlCommand::EnableVertexAttribArray(index) => {
            rec.ctx.enable_vertex_attrib_array(*index);
            (false, 0)
        }
        WebGlCommand::DisableVertexAttribArray(index) => {
            rec.ctx.disable_vertex_attrib_array(*index);
            (false, 0)
        }
        WebGlCommand::VertexAttribPointer {
            index,
            size,
            data_type,
            normalized,
            stride,
            offset,
        } => {
            rec.ctx.vertex_attrib_pointer(*index, *size, *data_type, *normalized, *stride, *offset);
            (false, 0)
        }
        WebGlCommand::VertexAttrib4f { index, x, y, z, w } => {
            rec.ctx.vertex_attrib4f(*index, *x, *y, *z, *w);
            (false, 0)
        }
        WebGlCommand::ActiveTexture(unit) => {
            rec.ctx.active_texture(*unit);
            (false, 0)
        }
        WebGlCommand::BindTexture { target, texture } => {
            rec.ctx.bind_texture(*target, *texture);
            (false, 0)
        }
        WebGlCommand::TexImage2D { target, width, height, format, pixels } => {
            rec.ctx.tex_image_2d(*target, *width, *height, *format, pixels.as_deref());
            (false, 0)
        }
        WebGlCommand::TexParameterI { target, pname, param } => {
            rec.ctx.tex_parameteri(*target, *pname, *param);
            (false, 0)
        }
        WebGlCommand::GenerateMipmap(target) => {
            rec.ctx.generate_mipmap(*target);
            (false, 0)
        }
        WebGlCommand::BindFramebuffer { target, framebuffer } => {
            rec.ctx.bind_framebuffer(*target, *framebuffer);
            (false, 0)
        }
        WebGlCommand::FramebufferTexture2D { target, attachment, textarget, texture } => {
            rec.ctx.framebuffer_texture_2d(*target, *attachment, *textarget, *texture);
            (false, 0)
        }
        WebGlCommand::BindRenderbuffer { target, renderbuffer } => {
            rec.ctx.bind_renderbuffer(*target, *renderbuffer);
            (false, 0)
        }
        WebGlCommand::RenderbufferStorage { target, internal_format, width, height } => {
            rec.ctx.renderbuffer_storage(*target, *internal_format, *width, *height);
            (false, 0)
        }
        WebGlCommand::FramebufferRenderbuffer { target, attachment, rb_target, renderbuffer } => {
            rec.ctx.framebuffer_renderbuffer(*target, *attachment, *rb_target, *renderbuffer);
            (false, 0)
        }
        WebGlCommand::DrawArrays { mode, first, count } => {
            rec.ctx.draw_arrays(*mode, *first, *count);
            rec.dirty = true;
            rec.generation = rec.generation.saturating_add(1);
            let verts = (*count).max(0) as u64;
            rec.draw_calls = rec.draw_calls.saturating_add(1);
            rec.vertices_submitted = rec.vertices_submitted.saturating_add(verts);
            (true, verts)
        }
        WebGlCommand::DrawElements { mode, count, index_type, offset } => {
            rec.ctx.draw_elements(*mode, *count, *index_type, *offset);
            rec.dirty = true;
            rec.generation = rec.generation.saturating_add(1);
            let verts = (*count).max(0) as u64;
            rec.draw_calls = rec.draw_calls.saturating_add(1);
            rec.vertices_submitted = rec.vertices_submitted.saturating_add(verts);
            (true, verts)
        }
    }
}

// ============================================================================
// F-06: Dedicated & Shared Web Worker Pool Bridge (`WorkerPoolBridge`)
// ============================================================================

/// Kind of Web Worker managed by [`WorkerPoolBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerKind {
    Dedicated,
    Shared,
}

/// Metadata tracked for an active dedicated worker in a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DedicatedWorkerInfo {
    pub worker_id: WorkerId,
    pub tab: TabId,
    pub origin: String,
    pub script_url: String,
    pub name: String,
    pub messages_posted: u64,
    pub messages_received: u64,
    pub error_count: u64,
    pub terminated: bool,
}

/// Metadata tracked for a tab's connection to a deduplicated `SharedWorker`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedWorkerAttachment {
    pub tab: TabId,
    pub worker_id: SharedWorkerId,
    pub client_port: PortId,
    pub origin: String,
    pub script_url: String,
    pub name: String,
    pub messages_posted: u64,
    pub messages_received: u64,
}

/// Summary returned when tearing down all workers owned by a tab on navigation or close.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabWorkerTerminationReport {
    pub tab: Option<TabId>,
    pub dedicated_terminated: usize,
    pub shared_ports_closed: usize,
    pub remaining_events_drained: usize,
}

/// Aggregate telemetry snapshot for [`WorkerPoolBridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerPoolBridgeStats {
    pub active_tabs: usize,
    pub live_dedicated_workers: usize,
    pub active_shared_workers: usize,
    pub active_shared_attachments: usize,
    pub total_dedicated_spawned: u64,
    pub total_dedicated_terminated: u64,
    pub total_shared_connections: u64,
    pub total_messages_posted: u64,
    pub total_messages_received: u64,
    pub total_policy_rejections: u64,
    pub total_worker_errors: u64,
}

struct TabWorkerBucket {
    manager: WorkerManager,
    dedicated: HashMap<WorkerId, DedicatedWorkerInfo>,
    shared_attachments: HashMap<PortId, SharedWorkerAttachment>,
}

impl TabWorkerBucket {
    fn new(ports: PortHub, broadcasts: BroadcastHub, loader: Option<ScriptLoader>) -> Self {
        let mut manager = WorkerManager::new(ports, broadcasts);
        manager.default_loader = loader;
        Self {
            manager,
            dedicated: HashMap::new(),
            shared_attachments: HashMap::new(),
        }
    }
}

/// `F-06` Dedicated & Shared Web Worker Pool Bridge.
///
/// Manages dedicated OS-thread Web Workers per tab and origin-deduplicated `SharedWorker`
/// threads via `nirvana_workers`, enforces same-origin script loading, per-tab and
/// per-origin concurrency caps, structured-clone payload size limits, and deterministic
/// cleanup on tab navigation or close.
pub struct WorkerPoolBridge {
    max_per_tab: usize,
    max_per_origin: usize,
    max_message_bytes: usize,
    allow_blob_workers: bool,
    allow_data_workers: bool,
    ports: PortHub,
    broadcasts: BroadcastHub,
    shared_hub: SharedWorkerHub,
    default_loader: Option<ScriptLoader>,
    tabs: HashMap<TabId, TabWorkerBucket>,
    origin_worker_counts: HashMap<String, usize>,
    total_dedicated_spawned: u64,
    total_dedicated_terminated: u64,
    total_shared_connections: u64,
    total_messages_posted: u64,
    total_messages_received: u64,
    total_policy_rejections: u64,
    total_worker_errors: u64,
}

impl Default for WorkerPoolBridge {
    fn default() -> Self {
        Self::new(
            DEFAULT_WORKERS_MAX_PER_TAB,
            DEFAULT_WORKERS_MAX_PER_ORIGIN,
            DEFAULT_WORKER_MAX_MESSAGE_BYTES,
            true,
            false,
        )
    }
}

impl WorkerPoolBridge {
    /// Creates a new `WorkerPoolBridge` with explicit concurrency and message-size policies.
    pub fn new(
        max_per_tab: usize,
        max_per_origin: usize,
        max_message_bytes: usize,
        allow_blob_workers: bool,
        allow_data_workers: bool,
    ) -> Self {
        let ports = PortHub::new();
        let broadcasts = BroadcastHub::new();
        let shared_hub = SharedWorkerHub::new(ports.clone(), broadcasts.clone());
        Self {
            max_per_tab: max_per_tab.clamp(1, MAX_WORKERS_PER_PAGE),
            max_per_origin: max_per_origin.max(1),
            max_message_bytes: max_message_bytes.max(1024),
            allow_blob_workers,
            allow_data_workers,
            ports,
            broadcasts,
            shared_hub,
            default_loader: None,
            tabs: HashMap::new(),
            origin_worker_counts: HashMap::new(),
            total_dedicated_spawned: 0,
            total_dedicated_terminated: 0,
            total_shared_connections: 0,
            total_messages_posted: 0,
            total_messages_received: 0,
            total_policy_rejections: 0,
            total_worker_errors: 0,
        }
    }

    /// Installs a default script loader used for fetching worker entry scripts and `importScripts`.
    pub fn set_script_loader(&mut self, loader: ScriptLoader) {
        self.default_loader = Some(loader.clone());
        for bucket in self.tabs.values_mut() {
            bucket.manager.default_loader = Some(loader.clone());
        }
    }

    /// Returns a clone of the shared [`PortHub`] for `MessageChannel` / `MessagePort` routing.
    pub fn port_hub(&self) -> PortHub {
        self.ports.clone()
    }

    /// Returns a clone of the shared [`BroadcastHub`] for `BroadcastChannel` routing.
    pub fn broadcast_hub(&self) -> BroadcastHub {
        self.broadcasts.clone()
    }

    /// Creates a newly entangled `(port1, port2)` pair (`new MessageChannel()`).
    pub fn create_message_channel(&self) -> (PortId, PortId) {
        let (p1, p2) = self.ports.create_channel();
        self.ports.start(p1);
        self.ports.start(p2);
        (p1, p2)
    }

    /// Resolves `script_url` against `page_url` and enforces the HTML §10.2 same-origin policy.
    pub fn resolve_and_validate_worker_url(
        &mut self,
        page_url: &str,
        script_url: &str,
    ) -> Result<(OriginKey, String), BridgeError> {
        let page_origin = OriginKey::from_url(page_url)?;
        let resolved_str = if let Ok(base) = Url::parse(page_url) {
            base.join(script_url)
                .map(|u| u.as_str())
                .unwrap_or_else(|_| script_url.to_string())
        } else {
            script_url.to_string()
        };

        let lower = resolved_str.to_ascii_lowercase();
        if lower.starts_with("blob:") {
            if !self.allow_blob_workers {
                self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
                return Err(BridgeError::CrossOriginDenied(
                    "blob: worker URLs are disabled by policy".into(),
                ));
            }
            let blob_origin = OriginKey::from_url(&resolved_str)?;
            if !blob_origin.is_opaque() && !page_origin.is_same_origin(&blob_origin) {
                self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
                return Err(BridgeError::CrossOriginDenied(format!(
                    "cross-origin blob worker '{resolved_str}' denied for page origin '{page_origin}'"
                )));
            }
            return Ok((page_origin, resolved_str));
        }

        if lower.starts_with("data:") {
            if !self.allow_data_workers {
                self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
                return Err(BridgeError::CrossOriginDenied(
                    "data: worker URLs are denied by same-origin policy".into(),
                ));
            }
            return Ok((page_origin, resolved_str));
        }

        let script_origin = OriginKey::from_url(&resolved_str)?;
        if !page_origin.is_same_origin(&script_origin) {
            self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
            return Err(BridgeError::CrossOriginDenied(format!(
                "worker script '{resolved_str}' (origin '{script_origin}') violates same-origin policy for '{page_origin}'"
            )));
        }
        Ok((page_origin, resolved_str))
    }

    fn validate_message_size(&self, msg: &SerializedRecord) -> Result<usize, BridgeError> {
        let bytes = msg.to_bytes().len();
        if bytes > self.max_message_bytes {
            return Err(BridgeError::BudgetExceeded(format!(
                "structured-clone message ({bytes} bytes) exceeds limit ({} bytes)",
                self.max_message_bytes
            )));
        }
        Ok(bytes)
    }

    /// Spawns a new OS-thread Dedicated Web Worker for `tab` after validating same-origin
    /// policy and per-tab / per-origin worker caps.
    pub fn spawn_dedicated_worker(
        &mut self,
        tab: TabId,
        page_url: &str,
        script_url: &str,
        name: &str,
        inline_source: Option<String>,
    ) -> Result<WorkerId, BridgeError> {
        let (origin, resolved_url) = self.resolve_and_validate_worker_url(page_url, script_url)?;
        let origin_str = origin.as_str().to_string();

        // Check per-origin cap across all tabs.
        let origin_live = self.origin_worker_counts.get(&origin_str).copied().unwrap_or(0);
        if origin_live >= self.max_per_origin {
            self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
            return Err(BridgeError::LimitExceeded(format!(
                "origin '{origin_str}' reached max dedicated worker cap ({})",
                self.max_per_origin
            )));
        }

        let ports = self.ports.clone();
        let broadcasts = self.broadcasts.clone();
        let loader = self.default_loader.clone();
        let max_per_tab = self.max_per_tab;

        let bucket = self
            .tabs
            .entry(tab)
            .or_insert_with(|| TabWorkerBucket::new(ports.clone(), broadcasts.clone(), loader.clone()));

        if bucket.manager.live_count() >= max_per_tab {
            self.total_policy_rejections = self.total_policy_rejections.saturating_add(1);
            return Err(BridgeError::LimitExceeded(format!(
                "tab {tab} reached max dedicated worker cap ({max_per_tab})"
            )));
        }

        let cfg = WorkerConfig {
            script_url: resolved_url.clone(),
            origin: origin_str.clone(),
            name: name.to_string(),
            inline_source,
            ports,
            broadcasts,
            loader,
            scope_init: Some(nirvana_js::workers::worker_scope_init()),
        };
        let worker_id = bucket.manager.spawn(cfg).map_err(BridgeError::Worker)?;
        bucket.dedicated.insert(
            worker_id,
            DedicatedWorkerInfo {
                worker_id,
                tab,
                origin: origin_str.clone(),
                script_url: resolved_url,
                name: name.to_string(),
                messages_posted: 0,
                messages_received: 0,
                error_count: 0,
                terminated: false,
            },
        );
        *self.origin_worker_counts.entry(origin_str).or_insert(0) += 1;
        self.total_dedicated_spawned = self.total_dedicated_spawned.saturating_add(1);
        Ok(worker_id)
    }

    /// Connects `tab` to an origin+URL+name deduplicated `SharedWorker`, returning its
    /// [`SharedWorkerClient`] handle and entangled client `PortId`.
    pub fn connect_shared_worker(
        &mut self,
        tab: TabId,
        page_url: &str,
        script_url: &str,
        name: &str,
        inline_source: Option<String>,
    ) -> Result<SharedWorkerClient, BridgeError> {
        let (origin, resolved_url) = self.resolve_and_validate_worker_url(page_url, script_url)?;
        let origin_str = origin.as_str().to_string();

        let client = self
            .shared_hub
            .connect(SharedWorkerConnect {
                origin: origin_str.clone(),
                script_url: resolved_url.clone(),
                name: name.to_string(),
                inline_source,
                loader: self.default_loader.clone(),
            })
            .map_err(BridgeError::Worker)?;

        let ports = self.ports.clone();
        let broadcasts = self.broadcasts.clone();
        let loader = self.default_loader.clone();
        let bucket = self
            .tabs
            .entry(tab)
            .or_insert_with(|| TabWorkerBucket::new(ports, broadcasts, loader));
        bucket.shared_attachments.insert(
            client.client_port,
            SharedWorkerAttachment {
                tab,
                worker_id: client.worker_id,
                client_port: client.client_port,
                origin: origin_str,
                script_url: resolved_url,
                name: name.to_string(),
                messages_posted: 0,
                messages_received: 0,
            },
        );
        self.total_shared_connections = self.total_shared_connections.saturating_add(1);
        Ok(client)
    }

    /// Posts a structured-cloned [`SerializedRecord`] to a dedicated worker owned by `tab`.
    pub fn post_to_dedicated(
        &mut self,
        tab: TabId,
        worker_id: WorkerId,
        msg: SerializedRecord,
    ) -> Result<(), BridgeError> {
        let _ = self.validate_message_size(&msg)?;
        let bucket = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("worker tab {tab} not found")))?;
        if !bucket.manager.post_message(worker_id, msg) {
            return Err(BridgeError::InvalidState(format!(
                "dedicated worker {worker_id:?} in {tab} is terminated or missing"
            )));
        }
        if let Some(info) = bucket.dedicated.get_mut(&worker_id) {
            info.messages_posted = info.messages_posted.saturating_add(1);
        }
        self.total_messages_posted = self.total_messages_posted.saturating_add(1);
        Ok(())
    }

    /// Convenience helper to post a plain string message to a dedicated worker.
    pub fn post_string_to_dedicated(
        &mut self,
        tab: TabId,
        worker_id: WorkerId,
        text: impl Into<String>,
    ) -> Result<(), BridgeError> {
        self.post_to_dedicated(tab, worker_id, SerializedRecord::from_string(text))
    }

    /// Posts a structured-cloned message over a `SharedWorker` client port owned by `tab`.
    pub fn post_to_shared_port(
        &mut self,
        tab: TabId,
        client_port: PortId,
        msg: SerializedRecord,
    ) -> Result<(), BridgeError> {
        let _ = self.validate_message_size(&msg)?;
        let bucket = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("worker tab {tab} not found")))?;
        let attach = bucket.shared_attachments.get_mut(&client_port).ok_or_else(|| {
            BridgeError::NotFound(format!("shared worker port {client_port:?} not owned by {tab}"))
        })?;
        if !self.ports.post_message(client_port, msg) {
            return Err(BridgeError::InvalidState(format!(
                "shared worker port {client_port:?} is closed"
            )));
        }
        attach.messages_posted = attach.messages_posted.saturating_add(1);
        self.total_messages_posted = self.total_messages_posted.saturating_add(1);
        Ok(())
    }

    /// Drains all structured-cloned messages received on a `SharedWorker` client port.
    pub fn drain_shared_port(
        &mut self,
        tab: TabId,
        client_port: PortId,
    ) -> Result<Vec<SerializedRecord>, BridgeError> {
        let bucket = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| BridgeError::NotFound(format!("worker tab {tab} not found")))?;
        let attach = bucket.shared_attachments.get_mut(&client_port).ok_or_else(|| {
            BridgeError::NotFound(format!("shared worker port {client_port:?} not owned by {tab}"))
        })?;
        let msgs = self.ports.drain(client_port);
        let n = msgs.len() as u64;
        attach.messages_received = attach.messages_received.saturating_add(n);
        self.total_messages_received = self.total_messages_received.saturating_add(n);
        Ok(msgs)
    }

    /// Drains all pending [`WorkerEvent`]s produced by dedicated workers in `tab`.
    pub fn drain_tab_events(&mut self, tab: TabId) -> Vec<WorkerEvent> {
        let Some(bucket) = self.tabs.get_mut(&tab) else {
            return Vec::new();
        };
        let events = bucket.manager.drain_events();
        for ev in &events {
            match ev {
                WorkerEvent::Message { worker_id, .. } => {
                    if let Some(info) = bucket.dedicated.get_mut(worker_id) {
                        info.messages_received = info.messages_received.saturating_add(1);
                    }
                    self.total_messages_received = self.total_messages_received.saturating_add(1);
                }
                WorkerEvent::Error { worker_id, .. } => {
                    if let Some(info) = bucket.dedicated.get_mut(worker_id) {
                        info.error_count = info.error_count.saturating_add(1);
                    }
                    self.total_worker_errors = self.total_worker_errors.saturating_add(1);
                }
                WorkerEvent::Terminated { worker_id } => {
                    if let Some(info) = bucket.dedicated.get_mut(worker_id)
                        && !info.terminated
                    {
                        info.terminated = true;
                        decrement_origin_count(&mut self.origin_worker_counts, &info.origin);
                    }
                }
                WorkerEvent::Console { .. } => {}
            }
        }
        events
    }

    /// Drains pending events from all active tabs.
    pub fn drain_all_events(&mut self) -> Vec<(TabId, WorkerEvent)> {
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();
        let mut all = Vec::new();
        for tid in tab_ids {
            for ev in self.drain_tab_events(tid) {
                all.push((tid, ev));
            }
        }
        all
    }

    /// Drains runtime errors reported by `SharedWorker` threads.
    pub fn drain_shared_errors(&mut self) -> Vec<SharedWorkerError> {
        let errs = self.shared_hub.drain_errors();
        self.total_worker_errors = self.total_worker_errors.saturating_add(errs.len() as u64);
        errs
    }

    /// Terminates a single dedicated worker owned by `tab` (`worker.terminate()`).
    pub fn terminate_worker(&mut self, tab: TabId, worker_id: WorkerId) -> bool {
        let Some(bucket) = self.tabs.get_mut(&tab) else {
            return false;
        };
        let existed = bucket.dedicated.remove(&worker_id);
        bucket.manager.terminate(worker_id);
        if let Some(info) = existed {
            if !info.terminated {
                decrement_origin_count(&mut self.origin_worker_counts, &info.origin);
            }
            self.total_dedicated_terminated = self.total_dedicated_terminated.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Terminates all dedicated workers and closes all `SharedWorker` client ports for `tab`
    /// (called on cross-document navigation or tab close).
    pub fn terminate_tab_workers(&mut self, tab: TabId) -> TabWorkerTerminationReport {
        let Some(mut bucket) = self.tabs.remove(&tab) else {
            return TabWorkerTerminationReport { tab: Some(tab), ..Default::default() };
        };

        let mut dedicated_terminated = 0usize;
        for info in bucket.dedicated.values() {
            if !info.terminated {
                decrement_origin_count(&mut self.origin_worker_counts, &info.origin);
            }
            dedicated_terminated += 1;
        }
        bucket.manager.terminate_all();
        let remaining_events_drained = bucket.manager.drain_events().len();

        let shared_ports_closed = bucket.shared_attachments.len();
        for &port in bucket.shared_attachments.keys() {
            self.ports.close(port);
        }

        self.total_dedicated_terminated =
            self.total_dedicated_terminated.saturating_add(dedicated_terminated as u64);

        TabWorkerTerminationReport {
            tab: Some(tab),
            dedicated_terminated,
            shared_ports_closed,
            remaining_events_drained,
        }
    }

    /// Lists metadata for all dedicated workers currently registered under `tab`.
    pub fn list_tab_dedicated_workers(&self, tab: TabId) -> Vec<DedicatedWorkerInfo> {
        self.tabs
            .get(&tab)
            .map(|b| b.dedicated.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lists all active `SharedWorker` client attachments owned by `tab`.
    pub fn list_tab_shared_attachments(&self, tab: TabId) -> Vec<SharedWorkerAttachment> {
        self.tabs
            .get(&tab)
            .map(|b| b.shared_attachments.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Gracefully terminates every dedicated worker across all tabs and shuts down the `SharedWorkerHub`.
    pub fn shutdown_all(&mut self) {
        let tab_ids: Vec<TabId> = self.tabs.keys().copied().collect();
        for tid in tab_ids {
            let _ = self.terminate_tab_workers(tid);
        }
        self.shared_hub.shutdown_all();
        self.origin_worker_counts.clear();
    }

    /// Returns an aggregate telemetry snapshot for all dedicated and shared workers.
    pub fn stats(&self) -> WorkerPoolBridgeStats {
        let live_dedicated_workers: usize =
            self.tabs.values().map(|b| b.manager.live_count()).sum();
        let active_shared_attachments: usize =
            self.tabs.values().map(|b| b.shared_attachments.len()).sum();
        WorkerPoolBridgeStats {
            active_tabs: self.tabs.len(),
            live_dedicated_workers,
            active_shared_workers: self.shared_hub.active_count(),
            active_shared_attachments,
            total_dedicated_spawned: self.total_dedicated_spawned,
            total_dedicated_terminated: self.total_dedicated_terminated,
            total_shared_connections: self.total_shared_connections,
            total_messages_posted: self.total_messages_posted,
            total_messages_received: self.total_messages_received,
            total_policy_rejections: self.total_policy_rejections,
            total_worker_errors: self.total_worker_errors,
        }
    }
}

impl Drop for WorkerPoolBridge {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

fn decrement_origin_count(map: &mut HashMap<String, usize>, origin: &str) {
    if let Some(cnt) = map.get_mut(origin) {
        *cnt = cnt.saturating_sub(1);
        if *cnt == 0 {
            map.remove(origin);
        }
    }
}

/// Helper to extract a UTF-8 string payload from a [`SerializedRecord`] if its root is `CloneVal::String`.
pub fn extract_cloned_string(record: &SerializedRecord) -> Option<&str> {
    match &record.root {
        CloneVal::String(s) => Some(s.as_str()),
        _ => None,
    }
}

// ============================================================================
// F-07: Origin Storage Quota Bridge (`OriginStorageQuotaBridge`)
// ============================================================================

/// Audit record emitted whenever an origin is evicted under global storage pressure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageEvictionRecord {
    pub origin: String,
    pub bytes_reclaimed: u64,
    pub reason: StorageEvictionReason,
}

/// Reason why an origin's storage bucket was cleared or evicted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageEvictionReason {
    /// Evicted automatically by LRU policy when global usage exceeded trigger watermark.
    GlobalQuotaPressure,
    /// Evicted during an explicit OS memory/storage pressure callback.
    MemoryPressure,
    /// Cleared explicitly by user action (`Clear-Site-Data` / settings).
    ExplicitClear,
}

/// Summary returned by [`OriginStorageQuotaBridge::enforce_global_quota`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageEvictionReport {
    pub origins_evicted: Vec<String>,
    pub bytes_reclaimed: u64,
    pub usage_before: u64,
    pub usage_after: u64,
    pub persisted_origins_skipped: usize,
}

/// Per-origin quota & usage snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginStorageSnapshot {
    pub origin: String,
    pub persisted: bool,
    pub estimate: StorageEstimate,
    pub last_touch_seq: u64,
}

/// Aggregate telemetry snapshot for [`OriginStorageQuotaBridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginStorageStats {
    pub tracked_origins: usize,
    pub persisted_origins: usize,
    pub total_usage_bytes: u64,
    pub global_quota_bytes: u64,
    pub origin_quota_bytes: u64,
    pub total_evictions: u64,
    pub total_bytes_reclaimed: u64,
    pub total_quota_rejections: u64,
}

/// `F-07` Origin Storage Quota & LRU Eviction Bridge.
///
/// Wraps `nirvana_storage::StorageHub` with origin tracking, `localStorage` byte
/// accounting, per-origin write budget enforcement, persistent storage grants, and
/// deterministic LRU eviction of best-effort origins under global pool pressure.
pub struct OriginStorageQuotaBridge {
    hub: StorageHub,
    evict_trigger_pct: u8,
    evict_target_pct: u8,
    seq: u64,
    tracked_origins: BTreeMap<String, u64>,
    local_storage_bytes: HashMap<String, u64>,
    eviction_log: TelemetryRing<StorageEvictionRecord>,
    total_evictions: u64,
    total_bytes_reclaimed: u64,
    total_quota_rejections: u64,
}

impl Default for OriginStorageQuotaBridge {
    fn default() -> Self {
        Self::in_memory(
            DEFAULT_ORIGIN_QUOTA_BYTES,
            DEFAULT_GLOBAL_QUOTA_BYTES,
            DEFAULT_STORAGE_EVICT_TRIGGER_PCT,
            DEFAULT_STORAGE_EVICT_TARGET_PCT,
        )
    }
}

impl OriginStorageQuotaBridge {
    /// Creates an ephemeral in-memory storage quota bridge (for private browsing & tests).
    pub fn in_memory(
        origin_quota_bytes: u64,
        global_quota_bytes: u64,
        evict_trigger_pct: u8,
        evict_target_pct: u8,
    ) -> Self {
        let mut hub = StorageHub::in_memory();
        hub.quota = QuotaManager::new(origin_quota_bytes, global_quota_bytes);
        Self::with_storage_hub(hub, evict_trigger_pct, evict_target_pct)
    }

    /// Creates a disk-backed storage quota bridge persisting under `root_dir`.
    pub fn persistent(
        root_dir: impl AsRef<Path>,
        origin_quota_bytes: u64,
        global_quota_bytes: u64,
        evict_trigger_pct: u8,
        evict_target_pct: u8,
    ) -> Self {
        let mut hub = StorageHub::persistent(root_dir);
        hub.quota = QuotaManager::new(origin_quota_bytes, global_quota_bytes);
        Self::with_storage_hub(hub, evict_trigger_pct, evict_target_pct)
    }

    /// Wraps an existing [`StorageHub`] with quota enforcement & LRU eviction accounting.
    pub fn with_storage_hub(
        hub: StorageHub,
        evict_trigger_pct: u8,
        evict_target_pct: u8,
    ) -> Self {
        let trigger = evict_trigger_pct.clamp(10, 100);
        let target = evict_target_pct.clamp(5, trigger);
        Self {
            hub,
            evict_trigger_pct: trigger,
            evict_target_pct: target,
            seq: 1,
            tracked_origins: BTreeMap::new(),
            local_storage_bytes: HashMap::new(),
            eviction_log: TelemetryRing::with_capacity(DEFAULT_TELEMETRY_RING_CAP),
            total_evictions: 0,
            total_bytes_reclaimed: 0,
            total_quota_rejections: 0,
        }
    }

    /// Returns a reference to the underlying thread-safe [`StorageHub`].
    pub fn storage_hub(&self) -> &StorageHub {
        &self.hub
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq = self.seq.saturating_add(1);
        s
    }

    /// Marks `origin` as recently active in both local monotonic LRU order and `StorageHub`.
    pub fn touch_origin(&mut self, origin: &str) {
        if origin.is_empty() || origin == "null" {
            return;
        }
        let seq = self.next_seq();
        self.tracked_origins.insert(origin.to_string(), seq);
        self.hub.quota.touch(origin);
    }

    /// Updates the tracked `localStorage` byte count for `origin`.
    pub fn record_local_storage_bytes(&mut self, origin: &str, bytes: u64) {
        self.touch_origin(origin);
        self.local_storage_bytes.insert(origin.to_string(), bytes);
    }

    /// Computes W3C `navigator.storage.estimate()` for `origin`.
    pub fn estimate(&mut self, origin: &str) -> StorageEstimate {
        self.touch_origin(origin);
        let ls_bytes = self.local_storage_bytes.get(origin).copied().unwrap_or(0);
        self.hub.estimate(origin, ls_bytes)
    }

    /// Computes a read-only estimate for `origin` without mutating LRU timestamps.
    pub fn peek_estimate(&self, origin: &str) -> StorageEstimate {
        let ls_bytes = self.local_storage_bytes.get(origin).copied().unwrap_or(0);
        let details = UsageDetails {
            indexed_db: self.hub.idb.origin_usage_bytes(origin),
            caches: self.hub.caches.origin_usage_bytes(origin),
            opfs: self.hub.opfs.origin_usage_bytes(origin),
            local_storage: ls_bytes,
        };
        StorageEstimate {
            usage: details.total(),
            quota: self.hub.quota.origin_quota(),
            usage_details: details,
        }
    }

    /// Requests persistent storage bucket status (`navigator.storage.persist()`).
    pub fn request_persist(&mut self, origin: &str) -> bool {
        self.touch_origin(origin);
        self.hub.quota.request_persist(origin)
    }

    /// Returns whether `origin` currently holds persistent storage protection.
    pub fn is_persisted(&self, origin: &str) -> bool {
        self.hub.quota.is_persisted(origin)
    }

    /// Verifies whether `origin` can allocate `additional_bytes` within its per-origin quota.
    pub fn check_write_budget(
        &mut self,
        origin: &str,
        additional_bytes: u64,
    ) -> Result<(), BridgeError> {
        let est = self.estimate(origin);
        if let Err(err) = self.hub.quota.check_origin_budget(origin, est.usage, additional_bytes) {
            self.total_quota_rejections = self.total_quota_rejections.saturating_add(1);
            return Err(BridgeError::from(err));
        }
        Ok(())
    }

    /// Stores a CacheStorage entry for `origin`, enforcing per-origin quota and triggering
    /// global LRU eviction if the global pool exceeds the trigger watermark.
    pub fn put_cache_entry(
        &mut self,
        origin: &str,
        cache_name: &str,
        request: CachedRequest,
        response: CachedResponse,
    ) -> Result<Option<StorageEvictionReport>, BridgeError> {
        let approx = (request.url.len() + response.approx_bytes()) as u64;
        self.check_write_budget(origin, approx)?;

        // Check if global pool needs eviction before committing the write.
        let global_quota = self.hub.quota.global_quota();
        let trigger_bytes = (global_quota / 100).saturating_mul(self.evict_trigger_pct as u64);
        let mut eviction_report = None;
        if self.total_global_usage().saturating_add(approx) > trigger_bytes {
            let report = self.enforce_global_quota_with_reason(
                StorageEvictionReason::GlobalQuotaPressure,
                Some(origin),
            );
            if !report.origins_evicted.is_empty() {
                eviction_report = Some(report);
            }
        }

        self.hub.caches.put(origin, cache_name, request, response)?;
        self.touch_origin(origin);
        Ok(eviction_report)
    }

    /// Queries CacheStorage for `origin`.
    pub fn match_cache_entry(
        &mut self,
        origin: &str,
        request: &CachedRequest,
        opts: &CacheQueryOptions,
    ) -> Option<CachedResponse> {
        self.touch_origin(origin);
        self.hub.caches.match_request(origin, request, opts)
    }

    /// Evicts least-recently-used best-effort (non-persisted) origins until total global
    /// storage usage drops at or below the configured target watermark.
    pub fn enforce_global_quota(&mut self) -> StorageEvictionReport {
        self.enforce_global_quota_with_reason(StorageEvictionReason::GlobalQuotaPressure, None)
    }

    /// Evicts best-effort origins down to `target_ratio_pct` of global quota (for memory pressure).
    pub fn evict_for_pressure(&mut self, target_ratio_pct: u8) -> StorageEvictionReport {
        let saved_target = self.evict_target_pct;
        self.evict_target_pct = target_ratio_pct.clamp(0, 100);
        let report =
            self.enforce_global_quota_with_reason(StorageEvictionReason::MemoryPressure, None);
        self.evict_target_pct = saved_target;
        report
    }

    fn enforce_global_quota_with_reason(
        &mut self,
        reason: StorageEvictionReason,
        protected_origin: Option<&str>,
    ) -> StorageEvictionReport {
        let usage_before = self.total_global_usage();
        let global_quota = self.hub.quota.global_quota();
        let target_bytes = (global_quota / 100).saturating_mul(self.evict_target_pct as u64);

        if usage_before <= target_bytes {
            return StorageEvictionReport {
                origins_evicted: Vec::new(),
                bytes_reclaimed: 0,
                usage_before,
                usage_after: usage_before,
                persisted_origins_skipped: 0,
            };
        }

        // Order tracked origins by monotonic `last_touch_seq` ascending (oldest first),
        // cross-referencing `hub.quota.is_persisted` so persisted origins are never evicted.
        let mut candidates: Vec<(String, u64)> = self
            .tracked_origins
            .iter()
            .map(|(orig, &seq)| (orig.clone(), seq))
            .collect();
        // Also merge any origins known to `hub.quota.eviction_candidates()` not yet in `tracked_origins`.
        for extra in self.hub.quota.eviction_candidates() {
            if !self.tracked_origins.contains_key(&extra) {
                candidates.push((extra, 0));
            }
        }
        candidates.sort_by_key(|(_, seq)| *seq);

        let mut origins_evicted = Vec::new();
        let mut bytes_reclaimed = 0u64;
        let mut persisted_origins_skipped = 0usize;
        let mut current_usage = usage_before;

        for (origin, _) in candidates {
            if current_usage <= target_bytes {
                break;
            }
            if protected_origin == Some(origin.as_str()) {
                continue;
            }
            if self.hub.quota.is_persisted(&origin) {
                persisted_origins_skipped += 1;
                continue;
            }
            let reclaimed = self.clear_origin_internal(&origin, reason);
            if reclaimed > 0 {
                current_usage = current_usage.saturating_sub(reclaimed);
                bytes_reclaimed = bytes_reclaimed.saturating_add(reclaimed);
                origins_evicted.push(origin);
            }
        }

        let usage_after = self.total_global_usage();
        StorageEvictionReport {
            origins_evicted,
            bytes_reclaimed,
            usage_before,
            usage_after,
            persisted_origins_skipped,
        }
    }

    /// Explicitly clears all IndexedDB, CacheStorage, OPFS, and localStorage data for `origin`.
    pub fn clear_origin(&mut self, origin: &str) -> u64 {
        self.clear_origin_internal(origin, StorageEvictionReason::ExplicitClear)
    }

    fn clear_origin_internal(&mut self, origin: &str, reason: StorageEvictionReason) -> u64 {
        let before = self.peek_estimate(origin).usage;
        self.hub.clear_origin(origin);
        self.local_storage_bytes.remove(origin);
        self.tracked_origins.remove(origin);
        if before > 0 {
            self.total_evictions = self.total_evictions.saturating_add(1);
            self.total_bytes_reclaimed = self.total_bytes_reclaimed.saturating_add(before);
            self.eviction_log.push(StorageEvictionRecord {
                origin: origin.to_string(),
                bytes_reclaimed: before,
                reason,
            });
        }
        before
    }

    /// Returns total storage usage in bytes across all tracked origins.
    pub fn total_global_usage(&self) -> u64 {
        self.tracked_origins
            .keys()
            .map(|orig| self.peek_estimate(orig).usage)
            .fold(0u64, u64::saturating_add)
    }

    /// Lists per-origin storage snapshots ordered by origin name.
    pub fn list_origin_snapshots(&self) -> Vec<OriginStorageSnapshot> {
        self.tracked_origins
            .iter()
            .map(|(orig, &seq)| OriginStorageSnapshot {
                origin: orig.clone(),
                persisted: self.hub.quota.is_persisted(orig),
                estimate: self.peek_estimate(orig),
                last_touch_seq: seq,
            })
            .collect()
    }

    /// Drains recent storage eviction audit records.
    pub fn drain_eviction_log(&mut self) -> Vec<StorageEvictionRecord> {
        self.eviction_log.drain_all()
    }

    /// Returns an aggregate telemetry snapshot for origin storage and quotas.
    pub fn stats(&self) -> OriginStorageStats {
        let persisted_origins = self
            .tracked_origins
            .keys()
            .filter(|o| self.hub.quota.is_persisted(o))
            .count();
        OriginStorageStats {
            tracked_origins: self.tracked_origins.len(),
            persisted_origins,
            total_usage_bytes: self.total_global_usage(),
            global_quota_bytes: self.hub.quota.global_quota(),
            origin_quota_bytes: self.hub.quota.origin_quota(),
            total_evictions: self.total_evictions,
            total_bytes_reclaimed: self.total_bytes_reclaimed,
            total_quota_rejections: self.total_quota_rejections,
        }
    }
}

// ============================================================================
// F-07: Service Worker & Offline Fetch Interception Bridge (`ServiceWorkerBridge`)
// ============================================================================

/// Result of routing an HTTP request through [`ServiceWorkerBridge::intercept_fetch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwFetchOutcome {
    /// Active Service Worker intercepted the request via `FetchEvent.respondWith(...)`.
    SwHandled { scope: String, response: CachedResponse },
    /// Network is offline and no SW responded, so a cached response from `StorageHub` was served.
    OfflineCacheFallback { origin: String, response: CachedResponse },
    /// No active SW handled the request (and browser is online); proceed to network stack.
    NetworkPassthrough,
    /// Browser is offline and neither an active SW nor CacheStorage could satisfy the request.
    OfflineUnavailable { url: String, reason: String },
    /// Active Service Worker threw or rejected `respondWith(...)`.
    SwNetworkError { scope: String, message: String },
}

/// Aggregate telemetry snapshot for [`ServiceWorkerBridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceWorkerBridgeStats {
    pub offline_mode: bool,
    pub active_clients: usize,
    pub total_registrations: u64,
    pub total_unregistrations: u64,
    pub total_fetch_intercepts: u64,
    pub total_sw_handled: u64,
    pub total_offline_fallbacks: u64,
    pub total_passthroughs: u64,
    pub total_sw_errors: u64,
    pub total_messages_sent: u64,
    pub total_background_events: u64,
}

/// `F-07` Service Worker Lifecycle & Offline Fetch Bridge.
///
/// Wires `nirvana_sw::ServiceWorkerManager` into tab lifecycles, scope matching,
/// `FetchEvent` interception, offline CacheStorage fallback, and bidirectional
/// client <-> Service Worker messaging.
pub struct ServiceWorkerBridge {
    manager: ServiceWorkerManager,
    storage: StorageHub,
    offline_mode: bool,
    allow_offline_cache_fallback: bool,
    tab_clients: HashMap<TabId, SwClientInfo>,
    total_registrations: u64,
    total_unregistrations: u64,
    total_fetch_intercepts: u64,
    total_sw_handled: u64,
    total_offline_fallbacks: u64,
    total_passthroughs: u64,
    total_sw_errors: u64,
    total_messages_sent: u64,
    total_background_events: u64,
}

impl ServiceWorkerBridge {
    /// Creates an in-memory `ServiceWorkerBridge` sharing `storage`.
    pub fn in_memory(storage: StorageHub, allow_offline_cache_fallback: bool) -> Self {
        let manager = ServiceWorkerManager::in_memory(storage.clone());
        Self {
            manager,
            storage,
            offline_mode: false,
            allow_offline_cache_fallback,
            tab_clients: HashMap::new(),
            total_registrations: 0,
            total_unregistrations: 0,
            total_fetch_intercepts: 0,
            total_sw_handled: 0,
            total_offline_fallbacks: 0,
            total_passthroughs: 0,
            total_sw_errors: 0,
            total_messages_sent: 0,
            total_background_events: 0,
        }
    }

    /// Creates a persistent disk-backed `ServiceWorkerBridge` sharing `storage`.
    pub fn persistent(
        root_dir: impl AsRef<Path>,
        storage: StorageHub,
        allow_offline_cache_fallback: bool,
    ) -> Self {
        let manager = ServiceWorkerManager::persistent(root_dir, storage.clone());
        Self {
            manager,
            storage,
            offline_mode: false,
            allow_offline_cache_fallback,
            tab_clients: HashMap::new(),
            total_registrations: 0,
            total_unregistrations: 0,
            total_fetch_intercepts: 0,
            total_sw_handled: 0,
            total_offline_fallbacks: 0,
            total_passthroughs: 0,
            total_sw_errors: 0,
            total_messages_sent: 0,
            total_background_events: 0,
        }
    }

    /// Returns a reference to the underlying [`ServiceWorkerManager`].
    pub fn manager(&self) -> &ServiceWorkerManager {
        &self.manager
    }

    /// Sets a custom script loader for fetching Service Worker scripts.
    pub fn set_script_loader(&self, loader: SwScriptLoader) {
        self.manager.set_script_loader(loader);
    }

    /// Sets a custom network fetcher invoked when a Service Worker calls `fetch(...)`.
    pub fn set_network_fetcher(&self, fetcher: SwNetworkFetcher) {
        self.manager.set_network_fetcher(fetcher);
    }

    /// Enables or disables offline mode (when enabled, unhandled fetches try CacheStorage
    /// fallback or return `OfflineUnavailable` instead of passing through to the network).
    pub fn set_offline_mode(&mut self, offline: bool) {
        self.offline_mode = offline;
    }

    /// Returns whether offline mode is currently active.
    pub fn is_offline_mode(&self) -> bool {
        self.offline_mode
    }

    /// Computes the canonical Service Worker client ID string for `tab`.
    pub fn client_id_for_tab(tab: TabId) -> String {
        format!("nirvana-client-tab-{}", tab.0)
    }

    /// Registers a browsing-context window client for `tab` at `url` so `clients.matchAll()`
    /// and `clients.claim()` observe it.
    pub fn register_tab_client(
        &mut self,
        tab: TabId,
        url: &str,
    ) -> Result<SwClientInfo, BridgeError> {
        let origin = OriginKey::from_url(url)?;
        let client_id = Self::client_id_for_tab(tab);
        let client = SwClientInfo::window(client_id, url, origin.as_str());
        self.manager.register_client(client.clone());
        self.tab_clients.insert(tab, client.clone());
        Ok(client)
    }

    /// Unregisters `tab`'s Service Worker window client (called on navigation or close).
    pub fn unregister_tab_client(&mut self, tab: TabId) -> bool {
        if let Some(info) = self.tab_clients.remove(&tab) {
            self.manager.unregister_client(&info.id);
            true
        } else {
            false
        }
    }

    /// Registers (or updates) a Service Worker per `navigator.serviceWorker.register(url, opts)`.
    pub fn register_worker(
        &mut self,
        page_url: &str,
        script_url: &str,
        opts: RegisterOptions,
    ) -> Result<SwRegistration, BridgeError> {
        let parsed_page = Url::parse(page_url).map_err(|e| {
            BridgeError::InvalidOrigin(format!("invalid Service Worker page URL '{page_url}': {e}"))
        })?;
        if !is_secure_sw_url(&parsed_page) {
            return Err(BridgeError::CrossOriginDenied(format!(
                "Service Worker registration requires a secure context (got '{page_url}')"
            )));
        }
        let reg = self.manager.register(page_url, script_url, opts)?;
        self.total_registrations = self.total_registrations.saturating_add(1);
        Ok(reg)
    }

    /// Unregisters a Service Worker by `scope` (`registration.unregister()`).
    pub fn unregister_worker(&mut self, scope: &str) -> Result<bool, BridgeError> {
        let removed = self.manager.unregister(scope)?;
        if removed {
            self.total_unregistrations = self.total_unregistrations.saturating_add(1);
        }
        Ok(removed)
    }

    /// Finds the longest-prefix registration matching `url`.
    pub fn get_registration(&self, url: &str) -> Option<SwRegistration> {
        self.manager.get_registration(url)
    }

    /// Lists all Service Worker registrations for `origin`.
    pub fn get_registrations(&self, origin: &str) -> Vec<SwRegistration> {
        self.manager.get_registrations(origin)
    }

    /// Returns the active controller `(scope, ServiceWorkerRecord)` for `tab` at `url`.
    pub fn controller_for_tab(
        &self,
        tab: TabId,
        url: &str,
    ) -> Option<(String, ServiceWorkerRecord)> {
        let cid = Self::client_id_for_tab(tab);
        self.manager.controller_for(&cid, url)
    }

    /// Intercepts an outgoing HTTP request through the longest-prefix active Service Worker
    /// (`FetchEvent`), with automatic CacheStorage offline fallback when offline mode is active.
    pub fn intercept_fetch(&mut self, tab: TabId, req: &CachedRequest) -> SwFetchOutcome {
        self.total_fetch_intercepts = self.total_fetch_intercepts.saturating_add(1);
        let client_id = Self::client_id_for_tab(tab);
        let matched_scope = self
            .manager
            .get_registration(&req.url)
            .filter(|r| {
                r.active
                    .as_ref()
                    .is_some_and(|w| w.state == ServiceWorkerState::Activated)
            })
            .map(|r| r.scope);

        match self.manager.intercept_fetch(req, &client_id) {
            Ok(FetchDispatchResult::Responded(resp)) => {
                self.total_sw_handled = self.total_sw_handled.saturating_add(1);
                SwFetchOutcome::SwHandled {
                    scope: matched_scope.unwrap_or_default(),
                    response: resp,
                }
            }
            Ok(FetchDispatchResult::Passthrough) => {
                if self.offline_mode {
                    self.try_offline_fallback(req)
                } else {
                    self.total_passthroughs = self.total_passthroughs.saturating_add(1);
                    SwFetchOutcome::NetworkPassthrough
                }
            }
            Ok(FetchDispatchResult::NetworkError(msg)) => {
                self.total_sw_errors = self.total_sw_errors.saturating_add(1);
                if self.offline_mode
                    && let SwFetchOutcome::OfflineCacheFallback { origin, response } =
                        self.try_offline_fallback(req)
                {
                    return SwFetchOutcome::OfflineCacheFallback { origin, response };
                }
                SwFetchOutcome::SwNetworkError {
                    scope: matched_scope.unwrap_or_default(),
                    message: msg,
                }
            }
            Err(err) => {
                self.total_sw_errors = self.total_sw_errors.saturating_add(1);
                SwFetchOutcome::SwNetworkError {
                    scope: matched_scope.unwrap_or_default(),
                    message: err.to_string(),
                }
            }
        }
    }

    fn try_offline_fallback(&mut self, req: &CachedRequest) -> SwFetchOutcome {
        if self.allow_offline_cache_fallback
            && let Ok(origin) = OriginKey::from_url(&req.url)
            && !origin.is_opaque()
        {
            let opts = CacheQueryOptions::default();
            if let Some(resp) = self.storage.caches.match_request(origin.as_str(), req, &opts) {
                self.total_offline_fallbacks = self.total_offline_fallbacks.saturating_add(1);
                return SwFetchOutcome::OfflineCacheFallback {
                    origin: origin.as_str().to_string(),
                    response: resp,
                };
            }
        }
        SwFetchOutcome::OfflineUnavailable {
            url: req.url.clone(),
            reason: "browser is offline and no cached response matched".into(),
        }
    }

    /// Sends a structured-cloned message from `tab` to the active Service Worker for `scope`.
    pub fn post_message_to_sw(
        &mut self,
        tab: TabId,
        scope: &str,
        data: SerializedRecord,
    ) -> Result<(), BridgeError> {
        let client_id = Self::client_id_for_tab(tab);
        self.manager.post_message(scope, &client_id, data)?;
        self.total_messages_sent = self.total_messages_sent.saturating_add(1);
        Ok(())
    }

    /// Dispatches a `sync` or `push` background event to the active Service Worker for `scope`.
    pub fn dispatch_background_event(
        &mut self,
        scope: &str,
        event_type: &str,
        payload: &str,
    ) -> Result<(), BridgeError> {
        self.manager.dispatch_background_event(scope, event_type, payload)?;
        self.total_background_events = self.total_background_events.saturating_add(1);
        Ok(())
    }

    /// Drains all messages posted from Service Workers back to `tab` via `client.postMessage(...)`.
    pub fn drain_tab_messages(&self, tab: TabId) -> Vec<ClientMessage> {
        let client_id = Self::client_id_for_tab(tab);
        self.manager.drain_client_messages(&client_id)
    }

    /// Returns an aggregate telemetry snapshot for Service Workers.
    pub fn stats(&self) -> ServiceWorkerBridgeStats {
        ServiceWorkerBridgeStats {
            offline_mode: self.offline_mode,
            active_clients: self.tab_clients.len(),
            total_registrations: self.total_registrations,
            total_unregistrations: self.total_unregistrations,
            total_fetch_intercepts: self.total_fetch_intercepts,
            total_sw_handled: self.total_sw_handled,
            total_offline_fallbacks: self.total_offline_fallbacks,
            total_passthroughs: self.total_passthroughs,
            total_sw_errors: self.total_sw_errors,
            total_messages_sent: self.total_messages_sent,
            total_background_events: self.total_background_events,
        }
    }
}

// ============================================================================
// Unified Web Platform Runtime Coordinator (`WebPlatformRuntime`)
// ============================================================================

/// Summary returned by [`WebPlatformRuntime::on_navigation_reset`] and
/// [`WebPlatformRuntime::on_tab_closed`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavigationResetReport {
    pub tab: Option<TabId>,
    pub previous_origin: Option<String>,
    pub new_origin: Option<String>,
    pub wasm_instances_destroyed: usize,
    pub webgl_contexts_destroyed: usize,
    pub workers_report: TabWorkerTerminationReport,
    pub sw_client_unregistered: bool,
    pub sw_client_registered: bool,
}

/// Summary returned by [`WebPlatformRuntime::on_memory_pressure`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPressureReport {
    pub level: MemoryPressureLevel,
    pub wasm_modules_evicted: usize,
    pub webgl_contexts_lost: usize,
    pub storage_eviction: StorageEvictionReport,
}

/// Result of executing `Clear-Site-Data` for a specific origin across all subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearOriginDataReport {
    pub origin: String,
    pub storage_bytes_reclaimed: u64,
    pub service_workers_unregistered: usize,
}

/// Unified telemetry snapshot across all Phase 5 Web Platform Runtime subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPlatformStats {
    pub active_tabs: usize,
    pub total_navigations: u64,
    pub total_memory_pressure_events: u64,
    pub wasm: WasmRuntimeStats,
    pub webgl: WebGlSurfaceStats,
    pub workers: WorkerPoolBridgeStats,
    pub sw: ServiceWorkerBridgeStats,
    pub storage: OriginStorageStats,
}

/// Unified Web Platform Runtime Coordinator embedded directly by `NirvanaEngine`.
///
/// Coordinates lifecycle resets, memory pressure handling, origin storage quotas,
/// and unified telemetry across:
/// - `F-04` [`WasmRuntimeBridge`]
/// - `F-05` [`WebGlSurfaceBridge`]
/// - `F-06` [`WorkerPoolBridge`]
/// - `F-07` [`ServiceWorkerBridge`] & [`OriginStorageQuotaBridge`]
pub struct WebPlatformRuntime {
    pub wasm: WasmRuntimeBridge,
    pub webgl: WebGlSurfaceBridge,
    pub workers: WorkerPoolBridge,
    pub storage: OriginStorageQuotaBridge,
    pub sw: ServiceWorkerBridge,
    policy: WebPlatformPolicy,
    tab_origins: HashMap<TabId, OriginKey>,
    total_navigations: u64,
    total_memory_pressure_events: u64,
}

impl std::fmt::Debug for WebPlatformRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebPlatformRuntime")
            .field("tab_origins", &self.tab_origins.len())
            .field("total_navigations", &self.total_navigations)
            .field("total_memory_pressure_events", &self.total_memory_pressure_events)
            .finish()
    }
}

impl Default for WebPlatformRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl WebPlatformRuntime {
    /// Creates an ephemeral in-memory `WebPlatformRuntime` with default safety policies.
    pub fn new() -> Self {
        Self::with_policy(WebPlatformPolicy::default())
    }

    /// Creates an ephemeral in-memory `WebPlatformRuntime` with custom [`WebPlatformPolicy`].
    pub fn with_policy(policy: WebPlatformPolicy) -> Self {
        let storage = OriginStorageQuotaBridge::in_memory(
            policy.storage_origin_quota_bytes,
            policy.storage_global_quota_bytes,
            policy.storage_evict_trigger_pct,
            policy.storage_evict_target_pct,
        );
        let sw = ServiceWorkerBridge::in_memory(
            storage.storage_hub().clone(),
            policy.sw_allow_offline_cache_fallback,
        );
        Self::assemble(policy, storage, sw)
    }

    /// Creates a persistent disk-backed `WebPlatformRuntime` storing IndexedDB, CacheStorage,
    /// OPFS, and Service Worker registrations under `root_dir`.
    pub fn persistent(root_dir: impl AsRef<Path>, policy: WebPlatformPolicy) -> Self {
        let root = root_dir.as_ref();
        let storage = OriginStorageQuotaBridge::persistent(
            root,
            policy.storage_origin_quota_bytes,
            policy.storage_global_quota_bytes,
            policy.storage_evict_trigger_pct,
            policy.storage_evict_target_pct,
        );
        let sw = ServiceWorkerBridge::persistent(
            root,
            storage.storage_hub().clone(),
            policy.sw_allow_offline_cache_fallback,
        );
        Self::assemble(policy, storage, sw)
    }

    fn assemble(
        policy: WebPlatformPolicy,
        storage: OriginStorageQuotaBridge,
        sw: ServiceWorkerBridge,
    ) -> Self {
        let wasm = WasmRuntimeBridge::new(
            policy.wasm_module_cache_cap,
            policy.wasm_max_module_bytes,
            policy.wasm_default_tab_budget,
        );
        let webgl = WebGlSurfaceBridge::new(
            policy.webgl_max_contexts_per_tab,
            policy.webgl_max_contexts_global,
            policy.webgl_max_surface_dim,
            policy.webgl_max_batch_commands,
            policy.webgl_max_vram_bytes,
        );
        let workers = WorkerPoolBridge::new(
            policy.workers_max_per_tab,
            policy.workers_max_per_origin,
            policy.worker_max_message_bytes,
            policy.allow_blob_workers,
            policy.allow_data_workers,
        );
        Self {
            wasm,
            webgl,
            workers,
            storage,
            sw,
            policy,
            tab_origins: HashMap::new(),
            total_navigations: 0,
            total_memory_pressure_events: 0,
        }
    }

    /// Returns the active [`WebPlatformPolicy`].
    pub fn policy(&self) -> &WebPlatformPolicy {
        &self.policy
    }

    /// Returns the currently tracked origin for `tab`, if registered via navigation.
    pub fn tab_origin(&self, tab: TabId) -> Option<&OriginKey> {
        self.tab_origins.get(&tab)
    }

    /// Returns the number of tabs currently tracked by the runtime.
    pub fn active_tab_count(&self) -> usize {
        self.tab_origins.len()
    }

    /// Enables or disables offline mode on the Service Worker fetch router.
    pub fn set_offline_mode(&mut self, offline: bool) {
        self.sw.set_offline_mode(offline);
    }

    /// Returns whether offline mode is currently enabled.
    pub fn is_offline_mode(&self) -> bool {
        self.sw.is_offline_mode()
    }

    /// Tears down all per-document runtime state for `tab` and binds it to `new_url`:
    /// 1. Destroys the tab's WASM `Store` and all live instances (`F-04`).
    /// 2. Destroys all WebGL `<canvas>` contexts owned by the tab (`F-05`).
    /// 3. Terminates all Dedicated Workers and closes SharedWorker ports for the tab (`F-06`).
    /// 4. Unregisters the old Service Worker client and registers a new window client (`F-07`).
    /// 5. Touches the destination origin in the storage LRU tracker (`F-07`).
    pub fn on_navigation_reset(&mut self, tab: TabId, new_url: &str) -> NavigationResetReport {
        let previous_origin = self.tab_origins.remove(&tab).map(|o| o.as_str().to_string());
        let wasm_instances_destroyed = self.wasm.reset_tab(tab);
        let webgl_contexts_destroyed = self.webgl.destroy_tab_contexts(tab);
        let workers_report = self.workers.terminate_tab_workers(tab);
        let sw_client_unregistered = self.sw.unregister_tab_client(tab);

        let mut sw_client_registered = false;
        let new_origin = if let Ok(origin) = OriginKey::from_url(new_url) {
            let origin_str = origin.as_str().to_string();
            if !origin.is_opaque() {
                self.storage.touch_origin(&origin_str);
            }
            if self.sw.register_tab_client(tab, new_url).is_ok() {
                sw_client_registered = true;
            }
            self.tab_origins.insert(tab, origin);
            Some(origin_str)
        } else {
            None
        };

        self.total_navigations = self.total_navigations.saturating_add(1);
        NavigationResetReport {
            tab: Some(tab),
            previous_origin,
            new_origin,
            wasm_instances_destroyed,
            webgl_contexts_destroyed,
            workers_report,
            sw_client_unregistered,
            sw_client_registered,
        }
    }

    /// Cleanly tears down all runtime state belonging to a closed tab without registering a new URL.
    pub fn on_tab_closed(&mut self, tab: TabId) -> NavigationResetReport {
        let previous_origin = self.tab_origins.remove(&tab).map(|o| o.as_str().to_string());
        let wasm_instances_destroyed = self.wasm.reset_tab(tab);
        let webgl_contexts_destroyed = self.webgl.destroy_tab_contexts(tab);
        let workers_report = self.workers.terminate_tab_workers(tab);
        let sw_client_unregistered = self.sw.unregister_tab_client(tab);

        NavigationResetReport {
            tab: Some(tab),
            previous_origin,
            new_origin: None,
            wasm_instances_destroyed,
            webgl_contexts_destroyed,
            workers_report,
            sw_client_unregistered,
            sw_client_registered: false,
        }
    }

    /// Responds to Android / OS memory pressure by trimming caches and reclaiming GPU & storage.
    pub fn on_memory_pressure(&mut self, level: MemoryPressureLevel) -> MemoryPressureReport {
        self.total_memory_pressure_events = self.total_memory_pressure_events.saturating_add(1);
        let cached_mods = self.wasm.stats().cached_modules;
        let active_gl = self.webgl.stats().active_contexts;

        let (wasm_evict_target, gl_lose_target, storage_target_pct) = match level {
            MemoryPressureLevel::Moderate => (cached_mods / 4, 0, 80u8),
            MemoryPressureLevel::High => (cached_mods / 2, active_gl / 2, 50u8),
            MemoryPressureLevel::Critical => (cached_mods, active_gl, 25u8),
        };

        let wasm_modules_evicted = self.wasm.evict_cached_modules(wasm_evict_target);
        let webgl_contexts_lost = if gl_lose_target > 0 {
            self.webgl.lose_lru_contexts(gl_lose_target, ContextLossReason::MemoryPressure)
        } else {
            0
        };
        let storage_eviction = self.storage.evict_for_pressure(storage_target_pct);

        MemoryPressureReport {
            level,
            wasm_modules_evicted,
            webgl_contexts_lost,
            storage_eviction,
        }
    }

    /// Routes an outgoing fetch for `tab` through the Service Worker & offline fallback bridge.
    pub fn intercept_tab_fetch(&mut self, tab: TabId, req: &CachedRequest) -> SwFetchOutcome {
        if let Ok(origin) = OriginKey::from_url(&req.url)
            && !origin.is_opaque()
        {
            self.storage.touch_origin(origin.as_str());
        }
        self.sw.intercept_fetch(tab, req)
    }

    /// Clears all storage and unregisters all Service Workers for `origin` (`Clear-Site-Data`).
    pub fn clear_site_data_for_origin(&mut self, origin: &str) -> ClearOriginDataReport {
        let storage_bytes_reclaimed = self.storage.clear_origin(origin);
        let regs = self.sw.get_registrations(origin);
        let mut service_workers_unregistered = 0usize;
        for reg in regs {
            if self.sw.unregister_worker(&reg.scope).unwrap_or(false) {
                service_workers_unregistered += 1;
            }
        }
        ClearOriginDataReport {
            origin: origin.to_string(),
            storage_bytes_reclaimed,
            service_workers_unregistered,
        }
    }

    /// Returns a unified telemetry snapshot across all five bridged subsystems.
    pub fn snapshot_stats(&self) -> WebPlatformStats {
        WebPlatformStats {
            active_tabs: self.tab_origins.len(),
            total_navigations: self.total_navigations,
            total_memory_pressure_events: self.total_memory_pressure_events,
            wasm: self.wasm.stats(),
            webgl: self.webgl.stats(),
            workers: self.workers.stats(),
            sw: self.sw.stats(),
            storage: self.storage.stats(),
        }
    }

    /// Gracefully shuts down all live OS worker threads and clears active tab bindings.
    pub fn shutdown(&mut self) {
        let tabs: Vec<TabId> = self.tab_origins.keys().copied().collect();
        for tab in tabs {
            let _ = self.on_tab_closed(tab);
        }
        self.workers.shutdown_all();
    }
}
