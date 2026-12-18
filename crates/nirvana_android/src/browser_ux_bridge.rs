//! Phase 5/10 — DevTools, Multi-Process Tab Isolation, Downloads, Reader Mode & Find-in-Page Bridge.
//!
//! Wires `nirvana_devtools` and `nirvana_ipc` into `nirvana_android` (`nirvana_engine`)
//! through four cohesive, zero-`unsafe` subsystems:
//! - **`I-11` [`DevToolsBridge`]**: JSON-RPC 2.0 domain routing (`DOM`, `CSS`, `Runtime`,
//!   `Console`, `Network`/HAR 1.2, `Performance`, `Profiler`), structured console capture,
//!   network request/response instrumentation with throttling & HAR redaction, and
//!   self-contained Inspector HTML view generation.
//! - **`I-12` / `K-06` / `S-19` [`TabIsolationBridge`]**: Site-isolation process assignment
//!   via `ProcessManager`, watchdog heartbeat supervision, automatic crash detection and
//!   session restore snapshots, and `S-19` background-tab freeze/thaw lifecycle management
//!   (suspending timers/animations and releasing non-essential caches on backgrounded tabs).
//! - **`I-13` [`DownloadsReaderFindBridge`]**: Resumable HTTP `Range` download orchestration
//!   with retry backoff and persistence, Readability-style `ReaderModeExtractor` with theme
//!   and typography preferences, and Unicode `FindInPageEngine` with layout highlight rects
//!   and scrollbar tick projection.
//! - **[`BrowserUxBridge`]**: Unified coordinator embedded directly by `NirvanaEngine`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::{self, Write as _};

use nirvana_devtools::{
    ActiveHighlight, BoxModelOverlay, CallFrame, ConsoleFilterState, ConsoleLevel,
    ConsoleLevelCounts, ConsoleMessage, CpuProfile, DevToolsServerConfig, DevToolsSession,
    DevToolsTarget, EvalResult, FilteredConsoleRow, FlamegraphSpan, FlattenedDomNode,
    InspectorHtmlOptions, InspectorTab, InspectorTheme, InspectorViewModel, JsonArrayBuilder,
    JsonObjectBuilder, JsonValue, NetworkEntry, NetworkEntryStatus, NetworkFilterState,
    NetworkWaterfallRow, NetworkWaterfallSummary, PerformancePanelSnapshot, RemoteObject,
    ResourceTiming, RpcError, RpcEvent, RpcRequest, RpcResponse, SerializeOptions,
    TrackedCssRule, HighlightConfig, compute_box_model_overlay, console_level_counts, escape_html,
    find_layout_box_for_node, format_network_waterfall, generate_inspector_html,
    hit_test_layout_box, parse_json, RPC_INVALID_REQUEST, RPC_PARSE_ERROR,
};
use nirvana_dom::{DomTree, NodeId};
use nirvana_ipc::downloads::{
    DownloadError, DownloadId, DownloadItem, DownloadManager, DownloadRequest, DownloadState,
    ResumeResponseAction,
};
use nirvana_ipc::isolation::{
    CrashLoopPolicy, CrashSnapshot, FormDraft, HistoryEntry, IsolationError, IsolationMode,
    ProcessManager, ProcessManagerConfig, ProcessManagerStats, RecoveryDecision, RecoveryOutcome,
    RendererProcess, ResourceLimits, SandboxCapabilities, SiteInstance, SiteInstanceId,
    TabAttachResult, TabProcessState, TabRecord, WatchdogConfig, WatchdogTickReport,
};
use nirvana_ipc::protocol::{CrashDumpInfo, CrashSignal, FindMatchSummary, ProcessId, TabId};
use nirvana_ipc::reader_find::{
    FindInPageEngine, FindMatch, FindQuery, FindSession, FindStepResult, ReaderConfig,
    ReaderDocument, ReaderModeExtractor, ReadingTimeEstimate,
};
use nirvana_layout::LayoutBox;
use nirvana_style::StyleTree;

// ============================================================================
// Common Errors, Telemetry & Configuration
// ============================================================================

/// Unified error type returned by [`BrowserUxBridge`] subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UxBridgeError {
    /// Underlying site-isolation / multi-process manager error.
    Isolation(String),
    /// Underlying download manager error.
    Download(String),
    /// Tab is exempt from freezing due to an active lifecycle guard.
    FreezeExempt {
        tab_id: TabId,
        reason: FreezeExemptionReason,
    },
    /// Tab was not found in the lifecycle registry.
    TabNotTracked(TabId),
    /// Requested session restore snapshot does not exist.
    SnapshotNotFound(TabId),
    /// Invalid state transition or precondition failure.
    InvalidState(String),
    /// Reader mode could not extract a valid article from the DOM.
    NotReaderable,
    /// Serialization or deserialization failure.
    Codec(String),
}

impl fmt::Display for UxBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Isolation(msg) => write!(f, "tab isolation error: {msg}"),
            Self::Download(msg) => write!(f, "download error: {msg}"),
            Self::FreezeExempt { tab_id, reason } => {
                write!(f, "tab {tab_id} is exempt from freezing: {reason:?}")
            }
            Self::TabNotTracked(tab_id) => write!(f, "tab {tab_id} is not tracked"),
            Self::SnapshotNotFound(tab_id) => {
                write!(f, "no session restore snapshot found for tab {tab_id}")
            }
            Self::InvalidState(msg) => write!(f, "invalid UX bridge state: {msg}"),
            Self::NotReaderable => write!(f, "document is not suitable for reader mode"),
            Self::Codec(msg) => write!(f, "codec error: {msg}"),
        }
    }
}

impl std::error::Error for UxBridgeError {}

impl From<IsolationError> for UxBridgeError {
    fn from(err: IsolationError) -> Self {
        Self::Isolation(err.to_string())
    }
}

impl From<DownloadError> for UxBridgeError {
    fn from(err: DownloadError) -> Self {
        Self::Download(err.to_string())
    }
}

/// High-level category for UX bridge audit events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UxAuditCategory {
    DevTools,
    TabIsolation,
    TabLifecycle,
    CrashRecovery,
    Downloads,
    ReaderMode,
    FindInPage,
    Navigation,
}

impl UxAuditCategory {
    /// Returns a stable lowercase identifier for JSON export.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DevTools => "devtools",
            Self::TabIsolation => "tab_isolation",
            Self::TabLifecycle => "tab_lifecycle",
            Self::CrashRecovery => "crash_recovery",
            Self::Downloads => "downloads",
            Self::ReaderMode => "reader_mode",
            Self::FindInPage => "find_in_page",
            Self::Navigation => "navigation",
        }
    }
}

/// Structured audit event recorded by [`BrowserUxBridge`] for diagnostics and telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UxAuditEvent {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub category: UxAuditCategory,
    pub action: String,
    pub detail: String,
}

impl UxAuditEvent {
    /// Serializes this audit event into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("sequence", self.sequence)
            .field("timestampMs", self.timestamp_ms)
            .field("category", self.category.as_str())
            .field("action", self.action.as_str())
            .field("detail", self.detail.as_str())
            .build()
    }
}

/// Bounded ring buffer of [`UxAuditEvent`] records.
#[derive(Debug, Clone)]
pub struct UxAuditRing {
    capacity: usize,
    next_sequence: u64,
    events: VecDeque<UxAuditEvent>,
}

impl Default for UxAuditRing {
    fn default() -> Self {
        Self::new(512)
    }
}

impl UxAuditRing {
    /// Creates a new audit ring buffer retaining up to `capacity` events.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(16);
        Self {
            capacity: cap,
            next_sequence: 1,
            events: VecDeque::with_capacity(cap.min(1024)),
        }
    }

    /// Appends a new audit event, evicting the oldest entry if full.
    pub fn record(
        &mut self,
        timestamp_ms: u64,
        category: UxAuditCategory,
        action: impl Into<String>,
        detail: impl Into<String>,
    ) -> u64 {
        let seq = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        if self.events.len() >= self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(UxAuditEvent {
            sequence: seq,
            timestamp_ms,
            category,
            action: action.into(),
            detail: detail.into(),
        });
        seq
    }

    /// Returns all retained audit events in chronological order.
    pub fn events(&self) -> &VecDeque<UxAuditEvent> {
        &self.events
    }

    /// Returns retained audit events matching `category`.
    pub fn events_by_category(&self, category: UxAuditCategory) -> Vec<&UxAuditEvent> {
        self.events
            .iter()
            .filter(|ev| ev.category == category)
            .collect()
    }

    /// Returns the number of retained events.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns `true` if no events are currently retained.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Clears all retained audit events.
    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// Exports all retained audit events as a JSON array.
    pub fn to_json(&self) -> JsonValue {
        let mut arr = JsonArrayBuilder::new();
        for ev in &self.events {
            arr = arr.item(ev.to_json());
        }
        arr.build()
    }
}

// ============================================================================
// SECTION 1: I-11 DevToolsBridge
// ============================================================================

/// DevTools protocol domains exposed through [`DevToolsBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DevToolsDomain {
    Dom,
    Css,
    Runtime,
    Console,
    Network,
    Performance,
    Profiler,
}

impl DevToolsDomain {
    /// Returns the CDP domain name string.
    pub const fn as_cdp_name(self) -> &'static str {
        match self {
            Self::Dom => "DOM",
            Self::Css => "CSS",
            Self::Runtime => "Runtime",
            Self::Console => "Console",
            Self::Network => "Network",
            Self::Performance => "Performance",
            Self::Profiler => "Profiler",
        }
    }

    /// Returns all supported DevTools domains.
    pub const fn all() -> [Self; 7] {
        [
            Self::Dom,
            Self::Css,
            Self::Runtime,
            Self::Console,
            Self::Network,
            Self::Performance,
            Self::Profiler,
        ]
    }
}

/// Network throttling presets modeled after Chromium DevTools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkThrottlingProfile {
    /// No artificial latency or bandwidth cap.
    #[default]
    NoThrottling,
    /// Simulated offline network (all requests fail).
    Offline,
    /// Slow 3G (~50 KB/s down, ~50 KB/s up, 2000ms RTT).
    Slow3G,
    /// Fast 3G (~180 KB/s down, ~84 KB/s up, 562ms RTT).
    Fast3G,
    /// Regular 4G (~500 KB/s down, ~375 KB/s up, 170ms RTT).
    Regular4G,
    /// Custom bandwidth and latency parameters.
    Custom {
        download_bps: u64,
        upload_bps: u64,
        latency_ms: u32,
    },
}

impl NetworkThrottlingProfile {
    /// Returns `(download_bytes_per_sec, upload_bytes_per_sec, latency_ms)` if throttled.
    pub const fn parameters(self) -> Option<(u64, u64, u32)> {
        match self {
            Self::NoThrottling => None,
            Self::Offline => Some((0, 0, 0)),
            Self::Slow3G => Some((50_000, 50_000, 2_000)),
            Self::Fast3G => Some((180_000, 84_000, 562)),
            Self::Regular4G => Some((500_000, 375_000, 170)),
            Self::Custom {
                download_bps,
                upload_bps,
                latency_ms,
            } => Some((download_bps, upload_bps, latency_ms)),
        }
    }

    /// Returns `true` when the profile simulates an offline connection.
    pub const fn is_offline(self) -> bool {
        matches!(self, Self::Offline)
    }

    /// Estimates simulated transfer duration in milliseconds for `bytes`.
    pub fn estimate_transfer_ms(self, bytes: usize) -> f64 {
        match self.parameters() {
            None => 0.0,
            Some((0, _, _)) => f64::INFINITY,
            Some((down_bps, _, latency_ms)) => {
                let transfer_ms = (bytes as f64 / down_bps as f64) * 1000.0;
                f64::from(latency_ms) + transfer_ms
            }
        }
    }

    /// Returns a human-readable profile name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::NoThrottling => "No throttling",
            Self::Offline => "Offline",
            Self::Slow3G => "Slow 3G",
            Self::Fast3G => "Fast 3G",
            Self::Regular4G => "Regular 4G",
            Self::Custom { .. } => "Custom",
        }
    }
}

/// Options governing HAR 1.2 export sanitization and formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarExportOptions {
    /// Redact sensitive headers (`Authorization`, `Cookie`, `Set-Cookie`, `X-Api-Key`).
    pub redact_sensitive_headers: bool,
    /// Pretty-print the exported JSON string.
    pub pretty: bool,
    /// Optional creator comment attached to the HAR `log` object.
    pub comment: Option<String>,
}

impl Default for HarExportOptions {
    fn default() -> Self {
        Self {
            redact_sensitive_headers: true,
            pretty: true,
            comment: None,
        }
    }
}

/// Configuration for [`DevToolsBridge`].
#[derive(Debug, Clone)]
pub struct DevToolsBridgeConfig {
    /// Loopback TCP port advertised in Inspector HTML and discovery endpoints.
    pub loopback_port: u16,
    /// Initial viewport width used by [`InspectorViewModel`].
    pub viewport_width: f32,
    /// Initial viewport height used by [`InspectorViewModel`].
    pub viewport_height: f32,
    /// Device pixel ratio for overlay calculations.
    pub device_pixel_ratio: f32,
    /// Default Inspector UI theme.
    pub theme: InspectorTheme,
    /// Keep console & network logs across top-level navigations.
    pub preserve_log_on_navigation: bool,
    /// Maximum response body size (in bytes) retained per network entry.
    pub max_retained_body_bytes: usize,
    /// Target identifier exposed in `/json/list` discovery responses.
    pub target_id: String,
    /// Browser version string advertised in `/json/version`.
    pub browser_version: String,
}

impl Default for DevToolsBridgeConfig {
    fn default() -> Self {
        Self {
            loopback_port: 9222,
            viewport_width: 1080.0,
            viewport_height: 1920.0,
            device_pixel_ratio: 2.0,
            theme: InspectorTheme::Dark,
            preserve_log_on_navigation: false,
            max_retained_body_bytes: 2 * 1024 * 1024,
            target_id: "nirvana-main-page".to_string(),
            browser_version: "Nirvana/1.0".to_string(),
        }
    }
}

/// Aggregate network instrumentation summary computed from [`DevToolsBridge`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkStatsSummary {
    pub total_requests: usize,
    pub completed_requests: usize,
    pub failed_requests: usize,
    pub pending_requests: usize,
    pub total_encoded_bytes: usize,
    pub total_decoded_bytes: usize,
    pub average_wait_ms: f64,
    pub requests_by_type: BTreeMap<String, usize>,
}

impl NetworkStatsSummary {
    /// Serializes the summary into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut by_type = JsonObjectBuilder::new();
        for (k, v) in &self.requests_by_type {
            by_type = by_type.field(k.as_str(), *v);
        }
        JsonObjectBuilder::new()
            .field("totalRequests", self.total_requests)
            .field("completedRequests", self.completed_requests)
            .field("failedRequests", self.failed_requests)
            .field("pendingRequests", self.pending_requests)
            .field("totalEncodedBytes", self.total_encoded_bytes)
            .field("totalDecodedBytes", self.total_decoded_bytes)
            .field("averageWaitMs", self.average_wait_ms)
            .field("requestsByType", by_type.build())
            .build()
    }
}

/// Telemetry snapshot for [`DevToolsBridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct DevToolsStats {
    pub enabled_domains: Vec<DevToolsDomain>,
    pub console_message_count: usize,
    pub console_error_count: usize,
    pub console_warning_count: usize,
    pub network_entry_count: usize,
    pub total_rpc_dispatched: u64,
    pub total_rpc_errors: u64,
    pub pending_protocol_events: usize,
    pub profiler_running: bool,
    pub throttling_profile: NetworkThrottlingProfile,
    pub preserve_log: bool,
    pub recorded_frames: u64,
    pub estimated_fps: f64,
}

impl DevToolsStats {
    /// Serializes these DevTools metrics into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut domains = JsonArrayBuilder::new();
        for d in &self.enabled_domains {
            domains = domains.item(d.as_cdp_name());
        }
        JsonObjectBuilder::new()
            .field("enabledDomains", domains.build())
            .field("consoleMessageCount", self.console_message_count)
            .field("consoleErrorCount", self.console_error_count)
            .field("consoleWarningCount", self.console_warning_count)
            .field("networkEntryCount", self.network_entry_count)
            .field("totalRpcDispatched", self.total_rpc_dispatched)
            .field("totalRpcErrors", self.total_rpc_errors)
            .field("pendingProtocolEvents", self.pending_protocol_events)
            .field("profilerRunning", self.profiler_running)
            .field("throttlingProfile", self.throttling_profile.label())
            .field("preserveLog", self.preserve_log)
            .field("recordedFrames", self.recorded_frames)
            .field("estimatedFps", self.estimated_fps)
            .build()
    }
}

/// `I-11` DevTools Protocol & Inspector Bridge.
///
/// Wires [`DevToolsSession`] and [`InspectorViewModel`] directly into `nirvana_android`,
/// providing JSON-RPC 2.0 single & batch dispatch, console capture with grouping/counters/timers,
/// network request/response instrumentation with HAR 1.2 export & header redaction,
/// performance/CPU profiling hooks, and self-contained Inspector HTML generation.
pub struct DevToolsBridge {
    config: DevToolsBridgeConfig,
    session: DevToolsSession,
    view_model: InspectorViewModel,
    enabled_domains: BTreeSet<DevToolsDomain>,
    throttling: NetworkThrottlingProfile,
    next_request_seq: u64,
    total_rpc_dispatched: u64,
    total_rpc_errors: u64,
    console_group_depth: u32,
    console_counters: HashMap<String, u64>,
    console_timers_ms: HashMap<String, f64>,
    page_url: String,
    page_title: String,
}

impl Default for DevToolsBridge {
    fn default() -> Self {
        Self::new(DevToolsBridgeConfig::default())
    }
}

impl DevToolsBridge {
    /// Creates a new [`DevToolsBridge`] with the specified configuration.
    pub fn new(config: DevToolsBridgeConfig) -> Self {
        let mut view_model = InspectorViewModel::new(config.viewport_width, config.viewport_height);
        view_model.set_viewport(
            config.viewport_width,
            config.viewport_height,
            config.device_pixel_ratio,
        );
        view_model.theme = config.theme;

        Self {
            config,
            session: DevToolsSession::new(),
            view_model,
            enabled_domains: BTreeSet::new(),
            throttling: NetworkThrottlingProfile::NoThrottling,
            next_request_seq: 1,
            total_rpc_dispatched: 0,
            total_rpc_errors: 0,
            console_group_depth: 0,
            console_counters: HashMap::new(),
            console_timers_ms: HashMap::new(),
            page_url: "about:blank".to_string(),
            page_title: "New Tab".to_string(),
        }
    }

    /// Returns a reference to the current bridge configuration.
    pub fn config(&self) -> &DevToolsBridgeConfig {
        &self.config
    }

    /// Returns an immutable reference to the underlying [`DevToolsSession`].
    pub fn session(&self) -> &DevToolsSession {
        &self.session
    }

    /// Returns a mutable reference to the underlying [`DevToolsSession`].
    pub fn session_mut(&mut self) -> &mut DevToolsSession {
        &mut self.session
    }

    /// Returns an immutable reference to the underlying [`InspectorViewModel`].
    pub fn view_model(&self) -> &InspectorViewModel {
        &self.view_model
    }

    /// Returns a mutable reference to the underlying [`InspectorViewModel`].
    pub fn view_model_mut(&mut self) -> &mut InspectorViewModel {
        &mut self.view_model
    }

    /// Updates the internal DevTools session clock (in milliseconds).
    pub fn set_clock_ms(&mut self, now_ms: f64) {
        self.session.set_clock_ms(now_ms);
    }

    /// Updates the inspected page metadata shown in discovery endpoints and Inspector UI.
    pub fn set_page_metadata(&mut self, url: impl Into<String>, title: impl Into<String>) {
        self.page_url = url.into();
        self.page_title = title.into();
    }

    /// Updates the viewport geometry used by box-model overlays and Inspector UI.
    pub fn set_viewport(&mut self, width: f32, height: f32, dpr: f32) {
        self.config.viewport_width = width.max(1.0);
        self.config.viewport_height = height.max(1.0);
        self.config.device_pixel_ratio = dpr.max(0.5);
        self.view_model.set_viewport(width, height, dpr);
    }

    /// Configures whether console and network logs survive top-level navigations.
    pub fn set_preserve_log(&mut self, preserve: bool) {
        self.config.preserve_log_on_navigation = preserve;
    }

    /// Returns whether logs are preserved across navigations.
    pub fn preserve_log(&self) -> bool {
        self.config.preserve_log_on_navigation
    }

    /// Configures the simulated network throttling profile.
    pub fn set_throttling_profile(&mut self, profile: NetworkThrottlingProfile) {
        self.throttling = profile;
    }

    /// Returns the active network throttling profile.
    pub fn throttling_profile(&self) -> NetworkThrottlingProfile {
        self.throttling
    }

    /// Registers a JavaScript evaluation callback used by `Runtime.evaluate`.
    pub fn set_js_evaluator<F>(&mut self, callback: F)
    where
        F: FnMut(&str) -> EvalResult + Send + 'static,
    {
        self.session.set_evaluator(callback);
    }

    /// Adds a tracked CSS stylesheet rule for `CSS.getMatchedStylesForNode`.
    pub fn add_tracked_css_rule(&mut self, rule: TrackedCssRule) {
        self.session.add_tracked_css_rule(rule);
    }

    /// Returns all currently tracked CSS rules.
    pub fn tracked_css_rules(&self) -> &[TrackedCssRule] {
        self.session.tracked_css_rules()
    }

    /// Returns the currently active DOM element highlight, if any.
    pub fn active_highlight(&self) -> Option<&ActiveHighlight> {
        self.session.active_highlight()
    }

    /// Enables a DevTools domain by dispatching its `<Domain>.enable` RPC method.
    pub fn enable_domain(&mut self, domain: DevToolsDomain, dom: &mut DomTree) -> RpcResponse {
        let method = format!("{}.enable", domain.as_cdp_name());
        let req = RpcRequest {
            id: JsonValue::Int(self.total_rpc_dispatched as i64 + 1),
            method,
            params: JsonValue::empty_object(),
            session_id: None,
        };
        let resp = self.dispatch_rpc_request(&req, dom, None, None);
        if resp.error.is_none() {
            self.enabled_domains.insert(domain);
        }
        resp
    }

    /// Disables a DevTools domain by dispatching its `<Domain>.disable` RPC method.
    pub fn disable_domain(&mut self, domain: DevToolsDomain, dom: &mut DomTree) -> RpcResponse {
        let method = format!("{}.disable", domain.as_cdp_name());
        let req = RpcRequest {
            id: JsonValue::Int(self.total_rpc_dispatched as i64 + 1),
            method,
            params: JsonValue::empty_object(),
            session_id: None,
        };
        let resp = self.dispatch_rpc_request(&req, dom, None, None);
        self.enabled_domains.remove(&domain);
        resp
    }

    /// Enables all standard domains (`DOM`, `CSS`, `Runtime`, `Console`, `Network`, `Performance`).
    pub fn enable_standard_domains(&mut self, dom: &mut DomTree) {
        for domain in [
            DevToolsDomain::Dom,
            DevToolsDomain::Css,
            DevToolsDomain::Runtime,
            DevToolsDomain::Console,
            DevToolsDomain::Network,
            DevToolsDomain::Performance,
        ] {
            let _ = self.enable_domain(domain, dom);
        }
    }

    /// Returns `true` if `domain` is currently enabled.
    pub fn is_domain_enabled(&self, domain: DevToolsDomain) -> bool {
        self.enabled_domains.contains(&domain)
    }

    // ------------------------------------------------------------------------
    // JSON-RPC 2.0 Dispatch (Single & Batch)
    // ------------------------------------------------------------------------

    /// Dispatches a parsed [`RpcRequest`] through [`DevToolsSession`], updating
    /// domain-tracking state and RPC telemetry counters.
    pub fn dispatch_rpc_request(
        &mut self,
        req: &RpcRequest,
        dom: &mut DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> RpcResponse {
        self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
        let resp = self.session.dispatch(req, dom, styles, layout);
        if resp.error.is_some() {
            self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
        } else {
            self.sync_domain_toggle(&req.method);
        }
        resp
    }

    /// Parses and dispatches a raw JSON-RPC 2.0 payload (either a single request object
    /// or a JSON-RPC 2.0 batch array `[req1, req2, ...]`), returning the serialized JSON response.
    pub fn dispatch_rpc_raw(
        &mut self,
        raw_json: &str,
        dom: &mut DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> String {
        let parsed = match parse_json(raw_json) {
            Ok(v) => v,
            Err(err) => {
                self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
                self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
                return RpcResponse::err(
                    JsonValue::Null,
                    RpcError::new(RPC_PARSE_ERROR, format!("JSON parse error: {err}")),
                    None,
                )
                .to_json()
                .to_json_string();
            }
        };

        if let JsonValue::Array(items) = parsed {
            if items.is_empty() {
                self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
                self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
                return RpcResponse::err(
                    JsonValue::Null,
                    RpcError::new(RPC_INVALID_REQUEST, "empty JSON-RPC batch"),
                    None,
                )
                .to_json()
                .to_json_string();
            }
            let mut responses = JsonArrayBuilder::new();
            for item in &items {
                let resp = match RpcRequest::from_json(item) {
                    Ok(req) => self.dispatch_rpc_request(&req, dom, styles, layout),
                    Err(err) => {
                        self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
                        self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
                        let id = item.get("id").cloned().unwrap_or(JsonValue::Null);
                        RpcResponse::err(id, err, None)
                    }
                };
                responses = responses.item(resp.to_json());
            }
            return responses.build().to_json_string();
        }

        match RpcRequest::from_json(&parsed) {
            Ok(req) => self
                .dispatch_rpc_request(&req, dom, styles, layout)
                .to_json()
                .to_json_string(),
            Err(err) => {
                self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
                self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
                let id = parsed.get("id").cloned().unwrap_or(JsonValue::Null);
                RpcResponse::err(id, err, None).to_json().to_json_string()
            }
        }
    }

    /// Convenience helper that forwards directly to [`DevToolsSession::handle_json_message`].
    pub fn handle_json_message(
        &mut self,
        raw: &str,
        dom: &mut DomTree,
        styles: Option<&StyleTree>,
        layout: Option<&LayoutBox>,
    ) -> String {
        self.total_rpc_dispatched = self.total_rpc_dispatched.saturating_add(1);
        let out = self.session.handle_json_message(raw, dom, styles, layout);
        if let Ok(v) = parse_json(&out)
            && v.get("error").is_some()
        {
            self.total_rpc_errors = self.total_rpc_errors.saturating_add(1);
        }
        out
    }

    /// Drains all queued DevTools protocol events (`RpcEvent`) in FIFO order.
    pub fn drain_protocol_events(&mut self) -> Vec<RpcEvent> {
        self.session.drain_events()
    }

    /// Drains all queued protocol events as serialized JSON strings ready for WebSocket framing.
    pub fn drain_protocol_events_json(&mut self) -> Vec<String> {
        self.session
            .drain_events()
            .into_iter()
            .map(|ev| ev.to_json().to_json_string())
            .collect()
    }

    fn sync_domain_toggle(&mut self, method: &str) {
        let Some((domain_str, action)) = method.split_once('.') else {
            return;
        };
        let domain = match domain_str {
            "DOM" => Some(DevToolsDomain::Dom),
            "CSS" => Some(DevToolsDomain::Css),
            "Runtime" => Some(DevToolsDomain::Runtime),
            "Console" => Some(DevToolsDomain::Console),
            "Network" => Some(DevToolsDomain::Network),
            "Performance" => Some(DevToolsDomain::Performance),
            "Profiler" => Some(DevToolsDomain::Profiler),
            _ => None,
        };
        if let Some(d) = domain {
            match action {
                "enable" => {
                    self.enabled_domains.insert(d);
                }
                "disable" => {
                    self.enabled_domains.remove(&d);
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------------------
    // Console Log Capture, Grouping, Counters & Timers
    // ------------------------------------------------------------------------

    /// Captures a plain text console message at the specified severity level.
    pub fn log_console_text(
        &mut self,
        level: ConsoleLevel,
        text: impl Into<String>,
        stack_trace: Vec<CallFrame>,
    ) -> ConsoleMessage {
        let indent = "  ".repeat(self.console_group_depth as usize);
        let formatted = if indent.is_empty() {
            text.into()
        } else {
            format!("{indent}{}", text.into())
        };
        self.session
            .log_console(level, vec![RemoteObject::string(formatted)], stack_trace)
    }

    /// Captures a structured console API call with typed [`RemoteObject`] arguments.
    pub fn log_console_structured(
        &mut self,
        level: ConsoleLevel,
        args: Vec<RemoteObject>,
        stack_trace: Vec<CallFrame>,
    ) -> ConsoleMessage {
        self.session.log_console(level, args, stack_trace)
    }

    /// Captures an uncaught JS or engine exception as a `ConsoleLevel::Error` entry.
    pub fn log_exception(
        &mut self,
        name: &str,
        message: &str,
        source_url: Option<&str>,
        line: u32,
        column: u32,
    ) -> ConsoleMessage {
        let frame = CallFrame::new(
            "(anonymous)",
            source_url.unwrap_or(self.page_url.as_str()),
            line,
            column,
        );
        self.session.log_console(
            ConsoleLevel::Error,
            vec![RemoteObject::string(format!("Uncaught {name}: {message}"))],
            vec![frame],
        )
    }

    /// Begins a nested console group (`console.group`), returning the new nesting depth.
    pub fn console_group_start(&mut self, label: &str) -> u32 {
        let _ = self.log_console_text(ConsoleLevel::Log, format!("▼ {label}"), Vec::new());
        self.console_group_depth = self.console_group_depth.saturating_add(1);
        self.console_group_depth
    }

    /// Ends the innermost console group (`console.groupEnd`), returning the new depth.
    pub fn console_group_end(&mut self) -> u32 {
        self.console_group_depth = self.console_group_depth.saturating_sub(1);
        self.console_group_depth
    }

    /// Increments a named console counter (`console.count`) and logs its value.
    pub fn console_count(&mut self, label: &str) -> u64 {
        let key = if label.is_empty() { "default" } else { label };
        let entry = self.console_counters.entry(key.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        let count = *entry;
        let _ = self.log_console_text(ConsoleLevel::Log, format!("{key}: {count}"), Vec::new());
        count
    }

    /// Resets a named console counter (`console.countReset`).
    pub fn console_count_reset(&mut self, label: &str) {
        let key = if label.is_empty() { "default" } else { label };
        self.console_counters.remove(key);
    }

    /// Starts a named console timer (`console.time`) at `now_ms`.
    pub fn console_time_start(&mut self, label: &str, now_ms: f64) {
        let key = if label.is_empty() { "default" } else { label };
        self.console_timers_ms.insert(key.to_string(), now_ms);
    }

    /// Stops a named console timer (`console.timeEnd`), logging elapsed milliseconds.
    pub fn console_time_end(&mut self, label: &str, now_ms: f64) -> Option<f64> {
        let key = if label.is_empty() { "default" } else { label };
        let start = self.console_timers_ms.remove(key)?;
        let elapsed = (now_ms - start).max(0.0);
        let _ = self.log_console_text(
            ConsoleLevel::Log,
            format!("{key}: {elapsed:.2} ms"),
            Vec::new(),
        );
        Some(elapsed)
    }

    /// Returns per-level counts across all retained console messages.
    pub fn console_level_counts(&self) -> ConsoleLevelCounts {
        console_level_counts(self.session.console())
    }

    /// Returns console messages filtered through the current [`InspectorViewModel`] filter state.
    pub fn filtered_console_rows(&self) -> Vec<FilteredConsoleRow> {
        self.view_model.snapshot_console(&self.session)
    }

    /// Updates the Inspector console filter state.
    pub fn set_console_filter(&mut self, filter: ConsoleFilterState) {
        self.view_model.console_filter = filter;
    }

    /// Clears all retained console messages, counters, timers, and group nesting.
    pub fn clear_console(&mut self) {
        self.session.console_mut().clear();
        self.console_group_depth = 0;
        self.console_counters.clear();
        self.console_timers_ms.clear();
    }

    /// Exports all retained console messages as a JSON array.
    pub fn export_console_json(&self) -> JsonValue {
        let mut arr = JsonArrayBuilder::new();
        for msg in self.session.console().messages() {
            arr = arr.item(
                JsonObjectBuilder::new()
                    .field("id", msg.id)
                    .field("level", msg.level.as_cdp_str())
                    .field("text", msg.text.as_str())
                    .field("timestampMs", msg.timestamp_ms)
                    .build(),
            );
        }
        arr.build()
    }

    // ------------------------------------------------------------------------
    // Network Instrumentation, Throttling & HAR 1.2 Export
    // ------------------------------------------------------------------------

    /// Allocates a new monotonic network request ID and records the outgoing request.
    ///
    /// If [`NetworkThrottlingProfile::Offline`] is active, the request is immediately
    /// recorded as failed with `net::ERR_INTERNET_DISCONNECTED` and `Err` is returned.
    pub fn begin_network_request(
        &mut self,
        url: impl Into<String>,
        method: impl Into<String>,
        resource_type: impl Into<String>,
        headers: Vec<(String, String)>,
        post_data: Option<String>,
    ) -> Result<String, String> {
        let req_id = format!("req-{}", self.next_request_seq);
        self.next_request_seq = self.next_request_seq.saturating_add(1);

        self.session.record_network_request(
            req_id.clone(),
            url,
            method,
            resource_type,
            headers,
            post_data,
        );

        if self.throttling.is_offline() {
            let err = "net::ERR_INTERNET_DISCONNECTED".to_string();
            self.session.record_network_failure(&req_id, err.clone());
            return Err(err);
        }

        Ok(req_id)
    }

    /// Records the HTTP response headers, status, MIME type, and timing breakdown for `request_id`.
    pub fn record_network_response(
        &mut self,
        request_id: &str,
        status_code: u16,
        status_text: impl Into<String>,
        mime_type: impl Into<String>,
        headers: Vec<(String, String)>,
        mut timing: ResourceTiming,
    ) {
        if let Some((_, _, latency_ms)) = self.throttling.parameters()
            && !self.throttling.is_offline()
        {
            timing.wait_ms = (timing.wait_ms.max(0.0)) + f64::from(latency_ms);
        }
        self.session.record_network_response(
            request_id,
            status_code,
            status_text,
            mime_type,
            headers,
            timing,
        );
    }

    /// Records successful body completion for `request_id`, enforcing `max_retained_body_bytes`.
    pub fn record_network_finish(
        &mut self,
        request_id: &str,
        mut body: Vec<u8>,
        encoded_data_length: usize,
    ) {
        if body.len() > self.config.max_retained_body_bytes {
            body.truncate(self.config.max_retained_body_bytes);
        }
        self.session
            .record_network_finish(request_id, body, encoded_data_length);
    }

    /// Records a transport or protocol failure for `request_id`.
    pub fn record_network_failure(&mut self, request_id: &str, error_text: impl Into<String>) {
        self.session.record_network_failure(request_id, error_text);
    }

    /// Returns a reference to all captured network entries.
    pub fn network_entries(&self) -> &[NetworkEntry] {
        self.session.network().entries()
    }

    /// Computes aggregate network telemetry across all captured requests.
    pub fn network_stats_summary(&self) -> NetworkStatsSummary {
        let entries = self.session.network().entries();
        let mut summary = NetworkStatsSummary {
            total_requests: entries.len(),
            ..Default::default()
        };
        let mut wait_sum = 0.0f64;
        let mut wait_count = 0usize;

        for entry in entries {
            match entry.status {
                NetworkEntryStatus::Finished => summary.completed_requests += 1,
                NetworkEntryStatus::Failed => summary.failed_requests += 1,
                NetworkEntryStatus::Pending | NetworkEntryStatus::Receiving => {
                    summary.pending_requests += 1;
                }
            }
            summary.total_encoded_bytes = summary
                .total_encoded_bytes
                .saturating_add(entry.encoded_data_length);
            let decoded_len = entry
                .response_body
                .as_ref()
                .map(|b| b.len())
                .unwrap_or(0);
            summary.total_decoded_bytes = summary
                .total_decoded_bytes
                .saturating_add(decoded_len);
            if entry.status != NetworkEntryStatus::Failed && entry.timing.wait_ms >= 0.0 {
                wait_sum += entry.timing.wait_ms;
                wait_count += 1;
            }
            *summary
                .requests_by_type
                .entry(entry.resource_type.clone())
                .or_insert(0) += 1;
        }
        if wait_count > 0 {
            summary.average_wait_ms = wait_sum / (wait_count as f64);
        }
        summary
    }

    /// Formats the network waterfall view using the provided [`NetworkFilterState`].
    pub fn network_waterfall(
        &self,
        filter: &NetworkFilterState,
    ) -> (Vec<NetworkWaterfallRow>, NetworkWaterfallSummary) {
        format_network_waterfall(self.session.network(), filter)
    }

    /// Exports captured network traffic as a HAR 1.2 [`JsonValue`], applying header redaction
    /// and optional comment metadata according to `options`.
    pub fn export_har_json(&self, options: &HarExportOptions) -> JsonValue {
        let mut har = self.session.export_har();
        if options.redact_sensitive_headers {
            redact_har_sensitive_headers(&mut har);
        }
        if let Some(ref comment) = options.comment
            && let JsonValue::Object(ref mut root_pairs) = har
        {
            for (k, v) in root_pairs.iter_mut() {
                if k == "log"
                    && let JsonValue::Object(ref mut log_pairs) = *v
                {
                    log_pairs.push(("comment".to_string(), JsonValue::String(comment.clone())));
                }
            }
        }
        har
    }

    /// Exports captured network traffic as a serialized HAR 1.2 JSON string.
    pub fn export_har_string(&self, options: &HarExportOptions) -> String {
        let har = self.export_har_json(options);
        if options.pretty {
            har.to_json_with_options(&SerializeOptions {
                pretty: true,
                indent: "  ".to_string(),
                escape_non_ascii: false,
                sort_keys: false,
            })
        } else {
            har.to_json_string()
        }
    }

    /// Clears all captured network entries.
    pub fn clear_network(&mut self) {
        self.session.network_mut().clear();
    }

    // ------------------------------------------------------------------------
    // Performance Metrics & CPU Profiling
    // ------------------------------------------------------------------------

    /// Records a single compositor/engine frame duration and optional pipeline timings.
    pub fn record_performance_frame(
        &mut self,
        frame_duration_ms: f64,
        layout_duration_sec: f64,
        script_duration_sec: f64,
        paint_duration_sec: f64,
        composite_duration_sec: f64,
        js_heap_used_bytes: u64,
        js_heap_total_bytes: u64,
    ) {
        let perf = self.session.performance_mut();
        perf.frames = perf.frames.saturating_add(1);
        perf.layout_duration_sec += layout_duration_sec.max(0.0);
        perf.script_duration_sec += script_duration_sec.max(0.0);
        perf.paint_duration_sec += paint_duration_sec.max(0.0);
        perf.composite_duration_sec += composite_duration_sec.max(0.0);
        perf.heap.js_heap_used_bytes = js_heap_used_bytes;
        perf.heap.js_heap_total_bytes = js_heap_total_bytes.max(js_heap_used_bytes);
        perf.frame_histogram.record_frame_ms(frame_duration_ms);
    }

    /// Starts the sampling CPU profiler at `start_time_us`.
    pub fn start_cpu_profile(&mut self, start_time_us: u64, sampling_interval_us: u64) {
        let profiler = self.session.profiler_mut();
        profiler.set_sampling_interval_us(sampling_interval_us.max(50));
        profiler.start(start_time_us);
    }

    /// Records a stack sample into the active CPU profiler.
    pub fn record_cpu_sample(&mut self, stack: &[CallFrame], delta_us: u64) {
        self.session.profiler_mut().record_sample(stack, delta_us);
    }

    /// Stops the active CPU profiler and returns the completed [`CpuProfile`] and flamegraph spans.
    pub fn stop_cpu_profile(&mut self) -> Option<(CpuProfile, Vec<FlamegraphSpan>)> {
        let profile = self.session.profiler_mut().stop()?;
        let spans = profile.to_flamegraph_spans();
        Some((profile, spans))
    }

    /// Produces a [`PerformancePanelSnapshot`] for the Inspector Performance tab.
    pub fn snapshot_performance(&self, dom: &DomTree) -> PerformancePanelSnapshot {
        self.view_model.snapshot_performance(&self.session, dom)
    }

    // ------------------------------------------------------------------------
    // Inspector HTML View, DOM Inspection & Discovery Endpoints
    // ------------------------------------------------------------------------

    /// Switches the active Inspector UI tab.
    pub fn set_inspector_tab(&mut self, tab: InspectorTab) {
        self.view_model.set_tab(tab);
    }

    /// Switches the Inspector UI color theme.
    pub fn set_inspector_theme(&mut self, theme: InspectorTheme) {
        self.config.theme = theme;
        self.view_model.theme = theme;
    }

    /// Expands the DOM tree to `initial_depth` and returns flattened DOM nodes.
    pub fn flatten_dom_tree(&mut self, dom: &DomTree, initial_depth: usize) -> Vec<FlattenedDomNode> {
        self.view_model.dom_tree.expand_initial(dom, initial_depth);
        self.view_model.snapshot_dom(dom)
    }

    /// Selects a DOM node in the Inspector tree and computes its box-model overlay if laid out.
    pub fn select_and_inspect_node(
        &mut self,
        dom: &DomTree,
        node_id: NodeId,
        layout_root: Option<&LayoutBox>,
        styles: Option<&StyleTree>,
    ) -> Option<BoxModelOverlay> {
        self.view_model.dom_tree.select(dom, node_id);
        let root = layout_root?;
        compute_box_model_overlay(
            dom,
            Some(root),
            styles,
            node_id,
            &HighlightConfig::default(),
            self.view_model.viewport_width,
            self.view_model.viewport_height,
        )
    }

    /// Hit-tests `(x, y)` against `layout_root`, selects the hit node, and returns its overlay.
    pub fn hit_test_inspect(
        &mut self,
        dom: &DomTree,
        layout_root: &LayoutBox,
        styles: Option<&StyleTree>,
        x: f32,
        y: f32,
    ) -> Option<(NodeId, BoxModelOverlay)> {
        let hit_node = hit_test_layout_box(layout_root, x, y)?;
        self.view_model.dom_tree.set_hovered(Some(hit_node));
        let overlay = compute_box_model_overlay(
            dom,
            Some(layout_root),
            styles,
            hit_node,
            &HighlightConfig::default(),
            self.view_model.viewport_width,
            self.view_model.viewport_height,
        )?;
        Some((hit_node, overlay))
    }

    /// Searches DOM nodes in the Inspector tree by tag, attribute, or text query.
    pub fn search_inspector_dom(&mut self, dom: &DomTree, query: &str) -> Vec<NodeId> {
        self.view_model.dom_tree.search(dom, query).to_vec()
    }

    /// Produces a full Inspector UI JSON snapshot across Elements, Console, Network, and Performance.
    pub fn snapshot_inspector_json(
        &self,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
        styles: Option<&StyleTree>,
    ) -> JsonValue {
        self.view_model
            .to_json_snapshot(&self.session, dom, layout_root, styles)
    }

    /// Generates the complete, self-contained HTML5/CSS3/JS DevTools Inspector view.
    pub fn generate_inspector_html(
        &self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
        styles: Option<&StyleTree>,
        include_snapshot_data: bool,
    ) -> String {
        let ws_url = format!(
            "ws://127.0.0.1:{}/devtools/page/{}",
            self.config.loopback_port, self.config.target_id
        );
        let options = InspectorHtmlOptions {
            ws_url,
            title: format!("Nirvana DevTools — {}", self.page_title),
            theme: self.config.theme,
            initial_tab: self.view_model.active_tab,
            include_snapshot_data,
        };
        generate_inspector_html(
            &self.view_model,
            Some(&self.session),
            dom,
            layout_root,
            styles,
            &options,
        )
    }

    /// Builds a loopback-only [`DevToolsServerConfig`] synchronized with this bridge.
    pub fn build_server_config(&self) -> DevToolsServerConfig {
        DevToolsServerConfig {
            bind_addr: std::net::SocketAddr::from(([127, 0, 0, 1], self.config.loopback_port)),
            ..Default::default()
        }
    }

    /// Builds the `/json/version` discovery payload JSON.
    pub fn discovery_version_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("Browser", self.config.browser_version.as_str())
            .field("Protocol-Version", "1.3")
            .field("User-Agent", "Mozilla/5.0 NirvanaBrowserEngine/1.0")
            .field(
                "webSocketDebuggerUrl",
                format!(
                    "ws://127.0.0.1:{}/devtools/page/{}",
                    self.config.loopback_port, self.config.target_id
                ),
            )
            .build()
    }

    /// Builds the `/json/list` discovery target descriptor.
    pub fn discovery_target(&self) -> DevToolsTarget {
        DevToolsTarget {
            id: self.config.target_id.clone(),
            title: self.page_title.clone(),
            url: self.page_url.clone(),
            target_type: "page".to_string(),
            description: String::new(),
            favicon_url: None,
        }
    }

    /// Resets per-document DevTools state on top-level navigation (respecting `preserve_log`).
    pub fn on_navigation_reset(&mut self, new_url: &str) {
        self.page_url = new_url.to_string();
        self.view_model.dom_tree.clear_selection();
        self.view_model.dom_tree.set_hovered(None);
        self.console_group_depth = 0;
        self.console_counters.clear();
        self.console_timers_ms.clear();

        if !self.config.preserve_log_on_navigation {
            self.session.console_mut().clear();
            self.session.network_mut().clear();
        }
        let perf = self.session.performance_mut();
        perf.documents = perf.documents.saturating_add(1);
    }

    /// Returns a structured telemetry snapshot of this [`DevToolsBridge`].
    pub fn stats(&self) -> DevToolsStats {
        let counts = self.console_level_counts();
        let perf = self.session.performance();
        DevToolsStats {
            enabled_domains: self.enabled_domains.iter().copied().collect(),
            console_message_count: self.session.console().len(),
            console_error_count: counts.errors,
            console_warning_count: counts.warnings,
            network_entry_count: self.session.network().entries().len(),
            total_rpc_dispatched: self.total_rpc_dispatched,
            total_rpc_errors: self.total_rpc_errors,
            pending_protocol_events: self.session.pending_event_count(),
            profiler_running: self.session.profiler().is_running(),
            throttling_profile: self.throttling,
            preserve_log: self.config.preserve_log_on_navigation,
            recorded_frames: perf.frame_histogram.total_frames(),
            estimated_fps: perf.frame_histogram.estimated_fps(),
        }
    }
}

/// Redacts sensitive HTTP headers inside a HAR 1.2 [`JsonValue`] tree in-place.
fn redact_har_sensitive_headers(har: &mut JsonValue) {
    const SENSITIVE: [&str; 6] = [
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
        "x-api-key",
        "x-auth-token",
    ];

    fn redact_header_array(val: &mut JsonValue) {
        let JsonValue::Array(items) = val else {
            return;
        };
        for item in items.iter_mut() {
            let JsonValue::Object(pairs) = item else {
                continue;
            };
            let is_sensitive = pairs.iter().any(|(k, v)| {
                k == "name"
                    && matches!(v, JsonValue::String(s) if SENSITIVE.iter().any(|h| s.eq_ignore_ascii_case(h)))
            });
            if is_sensitive {
                for (k, v) in pairs.iter_mut() {
                    if k == "value" {
                        *v = JsonValue::String("[REDACTED]".to_string());
                    }
                }
            }
        }
    }

    let JsonValue::Object(root_pairs) = har else {
        return;
    };
    for (rk, rv) in root_pairs.iter_mut() {
        if rk != "log" {
            continue;
        }
        let JsonValue::Object(log_pairs) = rv else {
            continue;
        };
        for (lk, lv) in log_pairs.iter_mut() {
            if lk != "entries" {
                continue;
            }
            let JsonValue::Array(entries) = lv else {
                continue;
            };
            for entry in entries.iter_mut() {
                let JsonValue::Object(entry_pairs) = entry else {
                    continue;
                };
                for (ek, ev) in entry_pairs.iter_mut() {
                    if (ek == "request" || ek == "response")
                        && let JsonValue::Object(msg_pairs) = ev {
                            for (mk, mv) in msg_pairs.iter_mut() {
                                if mk == "headers" {
                                    redact_header_array(mv);
                                }
                            }
                        }
                }
            }
        }
    }
}

// ============================================================================
// SECTION 2: I-12 / K-06 / S-19 TabIsolationBridge
// ============================================================================

/// `S-19` background-tab lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabLifecycleState {
    /// Tab is currently visible and focused in the foreground.
    ActiveForeground,
    /// Tab is in the background with normal execution.
    BackgroundRunning,
    /// Tab is in the background with throttled JS timers (`>= 1000ms` clamping).
    BackgroundThrottled,
    /// Tab is frozen: timers & animations suspended, non-essential caches released.
    Frozen,
    /// Tab renderer was evicted under extreme memory pressure; session snapshot retained.
    Discarded,
}

impl TabLifecycleState {
    /// Returns a stable lowercase identifier for JSON export.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActiveForeground => "active_foreground",
            Self::BackgroundRunning => "background_running",
            Self::BackgroundThrottled => "background_throttled",
            Self::Frozen => "frozen",
            Self::Discarded => "discarded",
        }
    }

    /// Returns `true` if timers and animations are suspended in this state.
    pub const fn is_suspended(self) -> bool {
        matches!(self, Self::Frozen | Self::Discarded)
    }
}

/// Reasons a background tab may be exempt from automatic `S-19` freezing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FreezeExemptionReason {
    /// Tab is currently the active foreground tab.
    ForegroundActive,
    /// Tab is actively playing audio (media playback).
    PlayingAudio,
    /// Tab holds an active WebRTC / camera / microphone capture stream.
    ActiveMediaCapture,
    /// Tab has an active in-progress download associated with it.
    ActiveDownload,
    /// Tab has unsaved non-empty form drafts that must not be discarded silently.
    UnsavedFormDraft,
    /// User pinned this tab to keep it live.
    PinnedTab,
    /// DevTools inspector is attached to this tab.
    DevToolsAttached,
    /// Explicit per-tab opt-out from automatic freezing.
    ManualOptOut,
}

impl FreezeExemptionReason {
    /// Returns a stable lowercase string describing the exemption.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForegroundActive => "foreground_active",
            Self::PlayingAudio => "playing_audio",
            Self::ActiveMediaCapture => "active_media_capture",
            Self::ActiveDownload => "active_download",
            Self::UnsavedFormDraft => "unsaved_form_draft",
            Self::PinnedTab => "pinned_tab",
            Self::DevToolsAttached => "devtools_attached",
            Self::ManualOptOut => "manual_opt_out",
        }
    }
}

/// System memory pressure tier used to drive proactive `S-19` freezing and cache eviction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemoryPressureLevel {
    /// Normal memory headroom; standard time-based freeze policy applies.
    None,
    /// Moderate pressure: throttle and freeze eligible background tabs older than half threshold.
    Moderate,
    /// Critical pressure: freeze all eligible background tabs immediately and release caches.
    Critical,
    /// Emergency pressure: freeze all non-foreground tabs (except active media/capture) and
    /// discard the oldest frozen tabs while preserving session restore snapshots.
    Emergency,
}

impl MemoryPressureLevel {
    /// Returns a stable lowercase identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Moderate => "moderate",
            Self::Critical => "critical",
            Self::Emergency => "emergency",
        }
    }
}

/// Bitmask of renderer subsystems suspended or released during `S-19` tab freeze.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SuspendedSubsystemMask(pub u32);

impl SuspendedSubsystemMask {
    pub const NONE: Self = Self(0);
    pub const JS_TIMERS: Self = Self(1 << 0);
    pub const RAF_ANIMATIONS: Self = Self(1 << 1);
    pub const CSS_ANIMATIONS: Self = Self(1 << 2);
    pub const DECODED_IMAGE_CACHE: Self = Self(1 << 3);
    pub const STYLE_LAYOUT_CACHE: Self = Self(1 << 4);
    pub const JS_HEAP_COMPACT: Self = Self(1 << 5);
    pub const MEDIA_DECODER_CACHE: Self = Self(1 << 6);
    pub const NETWORK_PREFETCH: Self = Self(1 << 7);

    /// Standard full freeze mask suspending timers/animations and releasing non-essential caches.
    pub const fn full_freeze() -> Self {
        Self(
            Self::JS_TIMERS.0
                | Self::RAF_ANIMATIONS.0
                | Self::CSS_ANIMATIONS.0
                | Self::DECODED_IMAGE_CACHE.0
                | Self::STYLE_LAYOUT_CACHE.0
                | Self::JS_HEAP_COMPACT.0
                | Self::MEDIA_DECODER_CACHE.0
                | Self::NETWORK_PREFETCH.0,
        )
    }

    /// Returns `true` if `flag` is present in this mask.
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Combines two subsystem masks.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Lists human-readable names of all suspended subsystems in this mask.
    pub fn names(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.contains(Self::JS_TIMERS) {
            out.push("js_timers");
        }
        if self.contains(Self::RAF_ANIMATIONS) {
            out.push("raf_animations");
        }
        if self.contains(Self::CSS_ANIMATIONS) {
            out.push("css_animations");
        }
        if self.contains(Self::DECODED_IMAGE_CACHE) {
            out.push("decoded_image_cache");
        }
        if self.contains(Self::STYLE_LAYOUT_CACHE) {
            out.push("style_layout_cache");
        }
        if self.contains(Self::JS_HEAP_COMPACT) {
            out.push("js_heap_compact");
        }
        if self.contains(Self::MEDIA_DECODER_CACHE) {
            out.push("media_decoder_cache");
        }
        if self.contains(Self::NETWORK_PREFETCH) {
            out.push("network_prefetch");
        }
        out
    }
}

/// Policy thresholds governing `S-19` background-tab throttling, freezing, and discarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreezePolicyConfig {
    /// Duration in background before JS timers are throttled (default: 10 seconds).
    pub throttle_after_ms: u64,
    /// Timer wake-up clamping interval while in `BackgroundThrottled` (default: 1,000 ms).
    pub throttled_timer_interval_ms: u64,
    /// Duration in background before eligible tabs are frozen (default: 5 minutes).
    pub freeze_after_ms: u64,
    /// Duration frozen before emergency discard eligibility (default: 30 minutes).
    pub discard_after_frozen_ms: u64,
    /// Maximum simultaneous `BackgroundRunning` tabs before LRU tabs are throttled/frozen.
    pub max_background_running_tabs: usize,
    /// Exempt tabs currently playing audio from automatic freezing.
    pub exempt_audible_tabs: bool,
    /// Exempt tabs with active WebRTC/camera/mic capture from automatic freezing.
    pub exempt_media_capture_tabs: bool,
    /// Exempt user-pinned tabs from automatic freezing.
    pub exempt_pinned_tabs: bool,
    /// Exempt tabs with unsaved form drafts from automatic freezing.
    pub exempt_form_draft_tabs: bool,
    /// Exempt tabs with DevTools attached from automatic freezing.
    pub exempt_devtools_tabs: bool,
}

impl Default for FreezePolicyConfig {
    fn default() -> Self {
        Self {
            throttle_after_ms: 10_000,
            throttled_timer_interval_ms: 1_000,
            freeze_after_ms: 300_000,
            discard_after_frozen_ms: 1_800_000,
            max_background_running_tabs: 4,
            exempt_audible_tabs: true,
            exempt_media_capture_tabs: true,
            exempt_pinned_tabs: true,
            exempt_form_draft_tabs: true,
            exempt_devtools_tabs: true,
        }
    }
}

/// Non-essential cache footprint tracked per tab for `S-19` freeze reclamation accounting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TabCacheFootprint {
    pub decoded_image_bytes: u64,
    pub style_layout_cache_bytes: u64,
    pub media_decoder_cache_bytes: u64,
    pub network_prefetch_bytes: u64,
    pub js_reclaimable_heap_bytes: u64,
}

impl TabCacheFootprint {
    /// Total non-essential cache bytes releasable when this tab is frozen.
    pub const fn total_releasable_bytes(self) -> u64 {
        self.decoded_image_bytes
            .saturating_add(self.style_layout_cache_bytes)
            .saturating_add(self.media_decoder_cache_bytes)
            .saturating_add(self.network_prefetch_bytes)
            .saturating_add(self.js_reclaimable_heap_bytes)
    }
}

/// A single recorded lifecycle transition for a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabLifecycleTransition {
    pub from: TabLifecycleState,
    pub to: TabLifecycleState,
    pub timestamp_ms: u64,
    pub reason: String,
}

/// Per-tab `S-19` lifecycle state, exemptions, cache accounting, and freeze/thaw history.
#[derive(Debug, Clone)]
pub struct TabLifecycleRecord {
    pub tab_id: TabId,
    pub state: TabLifecycleState,
    pub suspended_subsystems: SuspendedSubsystemMask,
    pub timer_interval_ms: u64,
    pub animations_paused: bool,
    pub last_foreground_ms: u64,
    pub backgrounded_at_ms: Option<u64>,
    pub frozen_at_ms: Option<u64>,
    pub thawed_at_ms: Option<u64>,
    pub freeze_count: u32,
    pub thaw_count: u32,
    pub deferred_timer_callbacks: u64,
    pub cache_footprint: TabCacheFootprint,
    pub cumulative_reclaimed_bytes: u64,
    pub is_audible: bool,
    pub has_active_media_capture: bool,
    pub has_active_download: bool,
    pub is_pinned: bool,
    pub devtools_attached: bool,
    pub manual_freeze_opt_out: bool,
    pub transitions: VecDeque<TabLifecycleTransition>,
}

impl TabLifecycleRecord {
    fn new(tab_id: TabId, is_foreground: bool, now_ms: u64) -> Self {
        Self {
            tab_id,
            state: if is_foreground {
                TabLifecycleState::ActiveForeground
            } else {
                TabLifecycleState::BackgroundRunning
            },
            suspended_subsystems: SuspendedSubsystemMask::NONE,
            timer_interval_ms: 4,
            animations_paused: false,
            last_foreground_ms: now_ms,
            backgrounded_at_ms: if is_foreground { None } else { Some(now_ms) },
            frozen_at_ms: None,
            thawed_at_ms: None,
            freeze_count: 0,
            thaw_count: 0,
            deferred_timer_callbacks: 0,
            cache_footprint: TabCacheFootprint::default(),
            cumulative_reclaimed_bytes: 0,
            is_audible: false,
            has_active_media_capture: false,
            has_active_download: false,
            is_pinned: false,
            devtools_attached: false,
            manual_freeze_opt_out: false,
            transitions: VecDeque::with_capacity(32),
        }
    }

    fn push_transition(&mut self, next: TabLifecycleState, now_ms: u64, reason: impl Into<String>) {
        let from = self.state;
        self.state = next;
        if self.transitions.len() >= 32 {
            self.transitions.pop_front();
        }
        self.transitions.push_back(TabLifecycleTransition {
            from,
            to: next,
            timestamp_ms: now_ms,
            reason: reason.into(),
        });
    }

    /// Serializes this lifecycle record into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut suspended = JsonArrayBuilder::new();
        for name in self.suspended_subsystems.names() {
            suspended = suspended.item(name);
        }
        JsonObjectBuilder::new()
            .field("tabId", self.tab_id.0)
            .field("state", self.state.as_str())
            .field("timerIntervalMs", self.timer_interval_ms)
            .field("animationsPaused", self.animations_paused)
            .field("suspendedSubsystems", suspended.build())
            .field("freezeCount", self.freeze_count)
            .field("thawCount", self.thaw_count)
            .field("deferredTimerCallbacks", self.deferred_timer_callbacks)
            .field("cumulativeReclaimedBytes", self.cumulative_reclaimed_bytes)
            .field("isAudible", self.is_audible)
            .field("isPinned", self.is_pinned)
            .field("devtoolsAttached", self.devtools_attached)
            .build()
    }
}

/// Engine directives produced when a background tab is frozen (`S-19`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabFreezeAction {
    pub tab_id: TabId,
    pub process_id: ProcessId,
    pub suspended_subsystems: SuspendedSubsystemMask,
    pub released_cache_bytes: u64,
    pub dispatch_page_lifecycle_freeze_event: bool,
    pub frozen_at_ms: u64,
}

/// Engine directives produced when a frozen or discarded tab is thawed (`S-19`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabThawAction {
    pub tab_id: TabId,
    pub process_id: ProcessId,
    pub restored_from_discard: bool,
    pub deferred_timers_to_flush: u64,
    pub dispatch_page_lifecycle_resume_event: bool,
    pub freeze_duration_ms: u64,
    pub thawed_at_ms: u64,
}

/// Summary report returned by [`TabIsolationBridge::evaluate_background_lifecycle`].
#[derive(Debug, Clone, Default)]
pub struct LifecycleSweepReport {
    pub throttled_tabs: Vec<TabId>,
    pub frozen_actions: Vec<TabFreezeAction>,
    pub skipped_exempt_tabs: Vec<(TabId, FreezeExemptionReason)>,
    pub total_reclaimed_bytes: u64,
}

/// Summary report returned by [`TabIsolationBridge::handle_memory_pressure`].
#[derive(Debug, Clone)]
pub struct MemoryPressureReport {
    pub level: MemoryPressureLevel,
    pub frozen_actions: Vec<TabFreezeAction>,
    pub discarded_tabs: Vec<TabId>,
    pub total_reclaimed_bytes: u64,
}

/// Persistent session restore snapshot captured on crash, discard, or manual checkpoint.
#[derive(Debug, Clone)]
pub struct TabSessionSnapshot {
    pub tab_id: TabId,
    pub url: String,
    pub title: String,
    pub history_stack: Vec<HistoryEntry>,
    pub history_index: usize,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom_level: f32,
    pub form_drafts: Vec<FormDraft>,
    pub is_pinned: bool,
    pub captured_at_ms: u64,
    pub crash_signal: Option<CrashSignal>,
    pub crash_reason: Option<String>,
    pub crash_count: u32,
}

impl TabSessionSnapshot {
    /// Builds a snapshot from a live [`TabRecord`] and optional lifecycle metadata.
    pub fn from_tab_record(
        tab: &TabRecord,
        is_pinned: bool,
        now_ms: u64,
        crash_signal: Option<CrashSignal>,
        crash_reason: Option<String>,
    ) -> Self {
        Self {
            tab_id: tab.id,
            url: tab.current_url.clone(),
            title: tab.title.clone(),
            history_stack: tab.history_stack.clone(),
            history_index: tab.history_index,
            scroll_x: tab.scroll_x,
            scroll_y: tab.scroll_y,
            zoom_level: tab.zoom_level,
            form_drafts: tab.form_drafts.values().cloned().collect(),
            is_pinned,
            captured_at_ms: now_ms,
            crash_signal,
            crash_reason,
            crash_count: tab.total_crashes,
        }
    }

    /// Builds a snapshot from a `nirvana_ipc` [`CrashSnapshot`].
    pub fn from_crash_snapshot(snap: &CrashSnapshot, is_pinned: bool, crash_count: u32) -> Self {
        Self {
            tab_id: snap.tab_id,
            url: snap.current_url.clone(),
            title: snap.title.clone(),
            history_stack: snap.history_stack.clone(),
            history_index: snap.history_index,
            scroll_x: snap.scroll_x,
            scroll_y: snap.scroll_y,
            zoom_level: snap.zoom_level,
            form_drafts: snap.form_drafts.clone(),
            is_pinned,
            captured_at_ms: snap.captured_at_ms,
            crash_signal: Some(snap.crash_signal),
            crash_reason: Some(snap.crash_reason.clone()),
            crash_count,
        }
    }

    /// Serializes this session restore snapshot to a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut hist = JsonArrayBuilder::new();
        for entry in &self.history_stack {
            hist = hist.item(
                JsonObjectBuilder::new()
                    .field("url", entry.url.as_str())
                    .field("title", entry.title.as_str())
                    .field("scrollX", f64::from(entry.scroll_x))
                    .field("scrollY", f64::from(entry.scroll_y))
                    .build(),
            );
        }
        let mut drafts = JsonArrayBuilder::new();
        for d in &self.form_drafts {
            drafts = drafts.item(
                JsonObjectBuilder::new()
                    .field("selector", d.element_selector.as_str())
                    .field("fieldName", d.field_name.as_str())
                    .field("value", d.value.as_str())
                    .field("redacted", d.redacted)
                    .build(),
            );
        }
        JsonObjectBuilder::new()
            .field("tabId", self.tab_id.0)
            .field("url", self.url.as_str())
            .field("title", self.title.as_str())
            .field("historyIndex", self.history_index)
            .field("historyStack", hist.build())
            .field("scrollX", f64::from(self.scroll_x))
            .field("scrollY", f64::from(self.scroll_y))
            .field("zoomLevel", f64::from(self.zoom_level))
            .field("formDrafts", drafts.build())
            .field("isPinned", self.is_pinned)
            .field("capturedAtMs", self.captured_at_ms)
            .field("crashCount", self.crash_count)
            .build()
    }
}

/// Detailed report produced per affected tab when a renderer process crashes.
#[derive(Debug, Clone)]
pub struct CrashHandlingReport {
    pub tab_id: TabId,
    pub crashed_process_id: ProcessId,
    pub recovery_decision: RecoveryDecision,
    pub snapshot: TabSessionSnapshot,
}

/// Summary of an active site-isolation process assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteIsolationEntry {
    pub site_instance_id: SiteInstanceId,
    pub site_key: String,
    pub process_id: ProcessId,
    pub process_state: TabProcessState,
    pub capabilities: SandboxCapabilities,
    pub tab_ids: Vec<TabId>,
    pub memory_rss_bytes: u64,
}

/// Configuration for [`TabIsolationBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabIsolationConfig {
    pub process_manager: ProcessManagerConfig,
    pub freeze_policy: FreezePolicyConfig,
    /// Maximum retained session restore snapshots (LRU eviction when exceeded).
    pub max_session_snapshots: usize,
}

impl Default for TabIsolationConfig {
    fn default() -> Self {
        Self {
            process_manager: ProcessManagerConfig::default(),
            freeze_policy: FreezePolicyConfig::default(),
            max_session_snapshots: 64,
        }
    }
}

/// Aggregate telemetry for [`TabIsolationBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TabIsolationStats {
    pub process_stats: ProcessManagerStats,
    pub active_foreground_tabs: usize,
    pub background_running_tabs: usize,
    pub background_throttled_tabs: usize,
    pub frozen_tabs: usize,
    pub discarded_tabs: usize,
    pub total_freezes: u64,
    pub total_thaws: u64,
    pub total_reclaimed_cache_bytes: u64,
    pub retained_session_snapshots: usize,
    pub total_watchdog_ticks: u64,
    pub total_pongs_received: u64,
}

impl TabIsolationStats {
    /// Serializes these isolation & lifecycle metrics into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("activeProcesses", self.process_stats.active_processes)
            .field("totalTabs", self.process_stats.total_tabs)
            .field("totalSpawns", self.process_stats.total_spawns)
            .field("totalCrossSiteSwaps", self.process_stats.total_cross_site_swaps)
            .field("totalCrashes", self.process_stats.total_crashes)
            .field("totalRecoveries", self.process_stats.total_recoveries)
            .field("quarantinedTabs", self.process_stats.quarantined_tabs)
            .field("totalMemoryRssBytes", self.process_stats.total_memory_rss_bytes)
            .field("activeForegroundTabs", self.active_foreground_tabs)
            .field("backgroundRunningTabs", self.background_running_tabs)
            .field("backgroundThrottledTabs", self.background_throttled_tabs)
            .field("frozenTabs", self.frozen_tabs)
            .field("discardedTabs", self.discarded_tabs)
            .field("totalFreezes", self.total_freezes)
            .field("totalThaws", self.total_thaws)
            .field("totalReclaimedCacheBytes", self.total_reclaimed_cache_bytes)
            .field("retainedSessionSnapshots", self.retained_session_snapshots)
            .field("totalWatchdogTicks", self.total_watchdog_ticks)
            .field("totalPongsReceived", self.total_pongs_received)
            .build()
    }
}

/// Combined tick output from [`TabIsolationBridge::tick`].
#[derive(Debug, Default)]
pub struct IsolationTickOutcome {
    pub watchdog: WatchdogTickReport,
    pub lifecycle: LifecycleSweepReport,
    pub snapshots_updated_from_crashes: Vec<TabId>,
}

/// `I-12` / `K-06` / `S-19` Multi-Process Tab Isolation & Background Lifecycle Bridge.
///
/// Wraps [`ProcessManager`] to enforce strict site-per-process isolation, watchdog
/// heartbeat supervision, crash detection with automatic session restore snapshots,
/// and `S-19` background-tab throttling, freezing, thawing, and memory-pressure eviction.
pub struct TabIsolationBridge {
    config: TabIsolationConfig,
    process_manager: ProcessManager,
    active_tab_id: Option<TabId>,
    lifecycles: BTreeMap<TabId, TabLifecycleRecord>,
    session_snapshots: BTreeMap<TabId, TabSessionSnapshot>,
    total_freezes: u64,
    total_thaws: u64,
    total_reclaimed_cache_bytes: u64,
    total_watchdog_ticks: u64,
    total_pongs_received: u64,
}

impl Default for TabIsolationBridge {
    fn default() -> Self {
        Self::new(TabIsolationConfig::default())
    }
}

impl TabIsolationBridge {
    /// Creates a new [`TabIsolationBridge`] with the given configuration.
    pub fn new(config: TabIsolationConfig) -> Self {
        Self {
            process_manager: ProcessManager::new(config.process_manager),
            config,
            active_tab_id: None,
            lifecycles: BTreeMap::new(),
            session_snapshots: BTreeMap::new(),
            total_freezes: 0,
            total_thaws: 0,
            total_reclaimed_cache_bytes: 0,
            total_watchdog_ticks: 0,
            total_pongs_received: 0,
        }
    }

    /// Creates a [`TabIsolationBridge`] with a specific [`IsolationMode`] and custom limits.
    pub fn with_isolation_mode(
        mode: IsolationMode,
        limits: ResourceLimits,
        watchdog: WatchdogConfig,
        crash_policy: CrashLoopPolicy,
    ) -> Self {
        let mut cfg = TabIsolationConfig::default();
        cfg.process_manager.isolation_mode = mode;
        cfg.process_manager.resource_limits = limits;
        cfg.process_manager.watchdog = watchdog;
        cfg.process_manager.crash_loop_policy = crash_policy;
        Self::new(cfg)
    }

    /// Returns the bridge configuration.
    pub fn config(&self) -> TabIsolationConfig {
        self.config
    }

    /// Updates the `S-19` background freeze policy at runtime.
    pub fn set_freeze_policy(&mut self, policy: FreezePolicyConfig) {
        self.config.freeze_policy = policy;
    }

    /// Returns an immutable reference to the underlying [`ProcessManager`].
    pub fn process_manager(&self) -> &ProcessManager {
        &self.process_manager
    }

    /// Returns a mutable reference to the underlying [`ProcessManager`].
    pub fn process_manager_mut(&mut self) -> &mut ProcessManager {
        &mut self.process_manager
    }

    /// Returns the currently focused foreground tab ID, if any.
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab_id
    }

    // ------------------------------------------------------------------------
    // Site-Isolation Process Assignment (I-12)
    // ------------------------------------------------------------------------

    /// Opens a new tab navigated to `url`, assigns it to a site-isolated renderer process,
    /// and registers its `S-19` lifecycle record.
    ///
    /// If `make_foreground` is `true` (or no tab is currently active), the new tab becomes
    /// `ActiveForeground` and the previous active tab transitions to `BackgroundRunning`.
    pub fn open_tab(
        &mut self,
        url: &str,
        make_foreground: bool,
        now_ms: u64,
    ) -> Result<TabAttachResult, UxBridgeError> {
        let attach = self.process_manager.open_tab(url, now_ms)?;
        let become_active = make_foreground || self.active_tab_id.is_none();

        if become_active {
            if let Some(prev_id) = self.active_tab_id
                && prev_id != attach.tab_id
            {
                self.transition_to_background(prev_id, now_ms, "new_foreground_tab");
            }
            self.active_tab_id = Some(attach.tab_id);
        }

        let record = TabLifecycleRecord::new(attach.tab_id, become_active, now_ms);
        self.lifecycles.insert(attach.tab_id, record);
        Ok(attach)
    }

    /// Navigates an existing tab to `url`, triggering a cross-site process swap when required.
    pub fn navigate_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        now_ms: u64,
    ) -> Result<TabAttachResult, UxBridgeError> {
        // Thaw automatically if the user navigates a frozen tab.
        if let Some(lc) = self.lifecycles.get(&tab_id)
            && lc.state.is_suspended()
        {
            let _ = self.thaw_tab(tab_id, now_ms);
        }
        let attach = self.process_manager.navigate_tab(tab_id, url, now_ms)?;
        Ok(attach)
    }

    /// Traverses a tab's session history (`delta < 0` for back, `delta > 0` for forward).
    pub fn traverse_history(
        &mut self,
        tab_id: TabId,
        delta: i32,
        now_ms: u64,
    ) -> Result<TabAttachResult, UxBridgeError> {
        Ok(self
            .process_manager
            .traverse_history(tab_id, delta, now_ms)?)
    }

    /// Closes a tab, releases its process if empty, and removes its lifecycle record.
    ///
    /// A final session restore snapshot is captured before closing so "Reopen Closed Tab"
    /// remains available.
    pub fn close_tab(&mut self, tab_id: TabId, now_ms: u64) -> Result<(), UxBridgeError> {
        let _ = self.capture_tab_snapshot(tab_id, now_ms);
        self.process_manager.close_tab(tab_id, now_ms)?;
        self.lifecycles.remove(&tab_id);

        if self.active_tab_id == Some(tab_id) {
            self.active_tab_id = self.lifecycles.keys().next_back().copied();
            if let Some(next_active) = self.active_tab_id {
                let _ = self.set_active_tab(next_active, now_ms);
            }
        }
        Ok(())
    }

    /// Marks a spawned renderer process as `Running` after IPC handshake completion.
    pub fn mark_process_ready(
        &mut self,
        process_id: ProcessId,
        now_ms: u64,
    ) -> Result<(), UxBridgeError> {
        Ok(self.process_manager.mark_process_ready(process_id, now_ms)?)
    }

    /// Updates a tab's live scroll offset, title, and zoom level for crash/session snapshots.
    pub fn update_tab_view_state(
        &mut self,
        tab_id: TabId,
        title: Option<String>,
        scroll_x: f32,
        scroll_y: f32,
        zoom_level: f32,
    ) -> Result<(), UxBridgeError> {
        Ok(self.process_manager.update_tab_view_state(
            tab_id, title, scroll_x, scroll_y, zoom_level,
        )?)
    }

    /// Records a sanitized form input draft for crash/session recovery.
    pub fn record_form_draft(
        &mut self,
        tab_id: TabId,
        element_selector: &str,
        field_name: &str,
        value: &str,
        is_password_input: bool,
    ) -> Result<(), UxBridgeError> {
        Ok(self.process_manager.record_form_draft(
            tab_id,
            element_selector,
            field_name,
            value,
            is_password_input,
        )?)
    }

    /// Verifies whether two open tabs are isolated in distinct renderer processes.
    pub fn verify_cross_origin_isolation(
        &self,
        tab_a: TabId,
        tab_b: TabId,
    ) -> Result<bool, UxBridgeError> {
        let a = self
            .process_manager
            .tab(tab_a)
            .ok_or(UxBridgeError::TabNotTracked(tab_a))?;
        let b = self
            .process_manager
            .tab(tab_b)
            .ok_or(UxBridgeError::TabNotTracked(tab_b))?;
        Ok(a.process_id != b.process_id && a.site_instance_id != b.site_instance_id)
    }

    /// Returns a reference to the underlying [`TabRecord`] for `tab_id`.
    pub fn tab(&self, tab_id: TabId) -> Option<&TabRecord> {
        self.process_manager.tab(tab_id)
    }

    /// Returns a reference to the underlying [`RendererProcess`] for `process_id`.
    pub fn process(&self, process_id: ProcessId) -> Option<&RendererProcess> {
        self.process_manager.process(process_id)
    }

    /// Returns a reference to the underlying [`SiteInstance`] for `site_instance_id`.
    pub fn site_instance(&self, id: SiteInstanceId) -> Option<&SiteInstance> {
        self.process_manager.site_instance(id)
    }

    /// Returns the `S-19` lifecycle record for `tab_id`.
    pub fn lifecycle(&self, tab_id: TabId) -> Option<&TabLifecycleRecord> {
        self.lifecycles.get(&tab_id)
    }

    /// Returns a complete site-isolation map of all active [`SiteInstance`]s and their tabs.
    pub fn site_isolation_summary(&self) -> Vec<SiteIsolationEntry> {
        let mut by_site: BTreeMap<SiteInstanceId, Vec<TabId>> = BTreeMap::new();
        for &tab_id in self.lifecycles.keys() {
            if let Some(tab) = self.process_manager.tab(tab_id) {
                by_site
                    .entry(tab.site_instance_id)
                    .or_default()
                    .push(tab_id);
            }
        }
        let mut out = Vec::with_capacity(by_site.len());
        for (site_id, tab_ids) in by_site {
            if let Some(site) = self.process_manager.site_instance(site_id)
                && let Some(proc) = self.process_manager.process(site.process_id)
            {
                out.push(SiteIsolationEntry {
                    site_instance_id: site_id,
                    site_key: site.site_key.clone(),
                    process_id: proc.id,
                    process_state: proc.state,
                    capabilities: proc.capabilities,
                    tab_ids,
                    memory_rss_bytes: proc.memory_rss_bytes,
                });
            }
        }
        out
    }

    // ------------------------------------------------------------------------
    // Watchdog Heartbeats, Crash Detection & Session Restore (I-12 / K-06)
    // ------------------------------------------------------------------------

    /// Records a renderer `Pong` heartbeat reply, updating RTT and heap RSS telemetry.
    pub fn handle_renderer_pong(
        &mut self,
        process_id: ProcessId,
        nonce: u64,
        heap_used_bytes: u64,
        now_ms: u64,
    ) -> Result<bool, UxBridgeError> {
        let matched = self
            .process_manager
            .handle_pong(process_id, nonce, heap_used_bytes, now_ms)?;
        if matched {
            self.total_pongs_received = self.total_pongs_received.saturating_add(1);
        }
        Ok(matched)
    }

    /// Reports a renderer crash, captures [`TabSessionSnapshot`]s for every affected tab,
    /// evaluates crash-loop backoff/quarantine, and returns per-tab crash reports.
    pub fn report_process_crash(
        &mut self,
        dump: CrashDumpInfo,
        now_ms: u64,
    ) -> Result<Vec<CrashHandlingReport>, UxBridgeError> {
        let crashed_pid = dump.process_id;
        let decisions = self.process_manager.record_crash(dump, now_ms)?;
        let mut reports = Vec::with_capacity(decisions.len());

        for (tab_id, decision) in decisions {
            let is_pinned = self
                .lifecycles
                .get(&tab_id)
                .map(|lc| lc.is_pinned)
                .unwrap_or(false);
            let snapshot = if let Some(tab) = self.process_manager.tab(tab_id) {
                if let Some(ref crash_snap) = tab.last_crash_snapshot {
                    TabSessionSnapshot::from_crash_snapshot(
                        crash_snap,
                        is_pinned,
                        tab.total_crashes,
                    )
                } else {
                    TabSessionSnapshot::from_tab_record(tab, is_pinned, now_ms, None, None)
                }
            } else {
                continue;
            };

            self.store_session_snapshot(snapshot.clone());
            reports.push(CrashHandlingReport {
                tab_id,
                crashed_process_id: crashed_pid,
                recovery_decision: decision,
                snapshot,
            });
        }

        Ok(reports)
    }

    /// Manually reloads a crash-loop-quarantined tab into a fresh renderer process.
    pub fn manual_reload_quarantined_tab(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<RecoveryOutcome, UxBridgeError> {
        let (outcome, _endpoint) = self
            .process_manager
            .manual_reload_quarantined_tab(tab_id, now_ms)?;
        if let Some(lc) = self.lifecycles.get_mut(&tab_id)
            && lc.state == TabLifecycleState::Discarded
        {
            lc.push_transition(TabLifecycleState::BackgroundRunning, now_ms, "manual_reload");
        }
        Ok(outcome)
    }

    /// Captures a live [`TabSessionSnapshot`] for `tab_id` and stores it for session restore.
    pub fn capture_tab_snapshot(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<TabSessionSnapshot, UxBridgeError> {
        let tab = self
            .process_manager
            .tab(tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        let is_pinned = self
            .lifecycles
            .get(&tab_id)
            .map(|lc| lc.is_pinned)
            .unwrap_or(false);
        let snap = TabSessionSnapshot::from_tab_record(tab, is_pinned, now_ms, None, None);
        self.store_session_snapshot(snap.clone());
        Ok(snap)
    }

    /// Captures session restore snapshots for all currently open tabs.
    pub fn capture_all_snapshots(&mut self, now_ms: u64) -> Vec<TabSessionSnapshot> {
        let ids: Vec<TabId> = self.lifecycles.keys().copied().collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(snap) = self.capture_tab_snapshot(id, now_ms) {
                out.push(snap);
            }
        }
        out
    }

    /// Returns the most recent session restore snapshot for `tab_id`, if any.
    pub fn latest_snapshot(&self, tab_id: TabId) -> Option<&TabSessionSnapshot> {
        self.session_snapshots.get(&tab_id)
    }

    /// Restores a previously captured snapshot (from a closed, crashed, or discarded tab)
    /// into a live tab, re-applying title, scroll position, zoom level, pinned flag,
    /// and sanitized form drafts.
    pub fn restore_tab_from_snapshot(
        &mut self,
        snapshot_tab_id: TabId,
        make_foreground: bool,
        now_ms: u64,
    ) -> Result<TabAttachResult, UxBridgeError> {
        let snap = self
            .session_snapshots
            .get(&snapshot_tab_id)
            .cloned()
            .ok_or(UxBridgeError::SnapshotNotFound(snapshot_tab_id))?;

        let attach = self.open_tab(&snap.url, make_foreground, now_ms)?;
        let _ = self.update_tab_view_state(
            attach.tab_id,
            Some(snap.title.clone()),
            snap.scroll_x,
            snap.scroll_y,
            snap.zoom_level,
        );
        for draft in &snap.form_drafts {
            let _ = self.record_form_draft(
                attach.tab_id,
                &draft.element_selector,
                &draft.field_name,
                &draft.value,
                draft.redacted,
            );
        }
        if snap.is_pinned {
            let _ = self.set_tab_pinned(attach.tab_id, true);
        }
        Ok(attach)
    }

    /// Exports all retained session restore snapshots as a JSON array.
    pub fn export_session_snapshots_json(&self) -> JsonValue {
        let mut arr = JsonArrayBuilder::new();
        for snap in self.session_snapshots.values() {
            arr = arr.item(snap.to_json());
        }
        arr.build()
    }

    fn store_session_snapshot(&mut self, snapshot: TabSessionSnapshot) {
        let max_snaps = self.config.max_session_snapshots.max(1);
        if self.session_snapshots.len() >= max_snaps
            && !self.session_snapshots.contains_key(&snapshot.tab_id)
            && let Some(oldest_key) = self
                .session_snapshots
                .iter()
                .min_by_key(|(_, s)| s.captured_at_ms)
                .map(|(k, _)| *k)
            {
                self.session_snapshots.remove(&oldest_key);
            }
        self.session_snapshots.insert(snapshot.tab_id, snapshot);
    }

    // ------------------------------------------------------------------------
    // S-19 Background-Tab Freeze / Thaw Lifecycle
    // ------------------------------------------------------------------------

    /// Switches focus to `tab_id`, moving the previously active tab to `BackgroundRunning`
    /// and automatically thawing `tab_id` if it was frozen or discarded.
    pub fn set_active_tab(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<Option<TabThawAction>, UxBridgeError> {
        if !self.lifecycles.contains_key(&tab_id) {
            return Err(UxBridgeError::TabNotTracked(tab_id));
        }

        if let Some(prev_id) = self.active_tab_id
            && prev_id != tab_id
        {
            self.transition_to_background(prev_id, now_ms, "tab_switched_away");
        }

        self.active_tab_id = Some(tab_id);
        let needs_thaw = self
            .lifecycles
            .get(&tab_id)
            .map(|lc| lc.state.is_suspended())
            .unwrap_or(false);

        let thaw_action = if needs_thaw {
            Some(self.thaw_tab(tab_id, now_ms)?)
        } else {
            None
        };

        if let Some(lc) = self.lifecycles.get_mut(&tab_id) {
            lc.last_foreground_ms = now_ms;
            lc.backgrounded_at_ms = None;
            lc.timer_interval_ms = 4;
            lc.animations_paused = false;
            lc.suspended_subsystems = SuspendedSubsystemMask::NONE;
            if lc.state != TabLifecycleState::ActiveForeground {
                lc.push_transition(TabLifecycleState::ActiveForeground, now_ms, "tab_focused");
            }
        }

        Ok(thaw_action)
    }

    /// Marks whether `tab_id` is currently playing audio.
    pub fn set_tab_audible(&mut self, tab_id: TabId, audible: bool) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.is_audible = audible;
        Ok(())
    }

    /// Marks whether `tab_id` has an active media capture (WebRTC/camera/mic) stream.
    pub fn set_tab_media_capture(
        &mut self,
        tab_id: TabId,
        active: bool,
    ) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.has_active_media_capture = active;
        Ok(())
    }

    /// Marks whether `tab_id` has an active in-progress download.
    pub fn set_tab_active_download(
        &mut self,
        tab_id: TabId,
        active: bool,
    ) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.has_active_download = active;
        Ok(())
    }

    /// Marks whether `tab_id` is pinned by the user.
    pub fn set_tab_pinned(&mut self, tab_id: TabId, pinned: bool) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.is_pinned = pinned;
        Ok(())
    }

    /// Marks whether DevTools is attached to `tab_id`.
    pub fn set_tab_devtools_attached(
        &mut self,
        tab_id: TabId,
        attached: bool,
    ) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.devtools_attached = attached;
        Ok(())
    }

    /// Sets an explicit opt-out preventing automatic `S-19` freezing for `tab_id`.
    pub fn set_tab_manual_freeze_opt_out(
        &mut self,
        tab_id: TabId,
        opt_out: bool,
    ) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.manual_freeze_opt_out = opt_out;
        Ok(())
    }

    /// Updates the estimated non-essential cache footprint for `tab_id`.
    pub fn update_tab_cache_footprint(
        &mut self,
        tab_id: TabId,
        footprint: TabCacheFootprint,
    ) -> Result<(), UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.cache_footprint = footprint;
        Ok(())
    }

    /// Records a timer callback deferred while `tab_id` is frozen.
    pub fn record_deferred_timer(&mut self, tab_id: TabId) -> Result<u64, UxBridgeError> {
        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;
        lc.deferred_timer_callbacks = lc.deferred_timer_callbacks.saturating_add(1);
        Ok(lc.deferred_timer_callbacks)
    }

    /// Checks whether `tab_id` is eligible for `S-19` freezing under the active policy.
    pub fn check_freeze_eligibility(&self, tab_id: TabId) -> Result<(), FreezeExemptionReason> {
        let Some(lc) = self.lifecycles.get(&tab_id) else {
            return Err(FreezeExemptionReason::ManualOptOut);
        };
        let policy = self.config.freeze_policy;
        if self.active_tab_id == Some(tab_id) || lc.state == TabLifecycleState::ActiveForeground {
            return Err(FreezeExemptionReason::ForegroundActive);
        }
        if policy.exempt_audible_tabs && lc.is_audible {
            return Err(FreezeExemptionReason::PlayingAudio);
        }
        if policy.exempt_media_capture_tabs && lc.has_active_media_capture {
            return Err(FreezeExemptionReason::ActiveMediaCapture);
        }
        if lc.has_active_download {
            return Err(FreezeExemptionReason::ActiveDownload);
        }
        if policy.exempt_pinned_tabs && lc.is_pinned {
            return Err(FreezeExemptionReason::PinnedTab);
        }
        if policy.exempt_devtools_tabs && lc.devtools_attached {
            return Err(FreezeExemptionReason::DevToolsAttached);
        }
        if lc.manual_freeze_opt_out {
            return Err(FreezeExemptionReason::ManualOptOut);
        }
        if policy.exempt_form_draft_tabs
            && let Some(tab) = self.process_manager.tab(tab_id)
            && !tab.form_drafts.is_empty()
        {
            return Err(FreezeExemptionReason::UnsavedFormDraft);
        }
        Ok(())
    }

    /// Freezes a background tab (`S-19`), suspending JS timers and animations, releasing
    /// non-essential caches, and returning the [`TabFreezeAction`] directive for the engine.
    pub fn freeze_tab(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<TabFreezeAction, UxBridgeError> {
        if let Err(reason) = self.check_freeze_eligibility(tab_id) {
            return Err(UxBridgeError::FreezeExempt { tab_id, reason });
        }
        self.freeze_tab_internal(tab_id, now_ms, "s19_background_freeze")
    }

    fn freeze_tab_internal(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
        reason: &str,
    ) -> Result<TabFreezeAction, UxBridgeError> {
        let process_id = self
            .process_manager
            .tab(tab_id)
            .map(|t| t.process_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;

        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;

        if lc.state == TabLifecycleState::Frozen {
            return Ok(TabFreezeAction {
                tab_id,
                process_id,
                suspended_subsystems: lc.suspended_subsystems,
                released_cache_bytes: 0,
                dispatch_page_lifecycle_freeze_event: false,
                frozen_at_ms: lc.frozen_at_ms.unwrap_or(now_ms),
            });
        }

        let released_bytes = lc.cache_footprint.total_releasable_bytes();
        lc.cache_footprint = TabCacheFootprint::default();
        lc.cumulative_reclaimed_bytes = lc
            .cumulative_reclaimed_bytes
            .saturating_add(released_bytes);
        lc.suspended_subsystems = SuspendedSubsystemMask::full_freeze();
        lc.timer_interval_ms = u64::MAX;
        lc.animations_paused = true;
        lc.frozen_at_ms = Some(now_ms);
        lc.freeze_count = lc.freeze_count.saturating_add(1);
        lc.push_transition(TabLifecycleState::Frozen, now_ms, reason);

        self.total_freezes = self.total_freezes.saturating_add(1);
        self.total_reclaimed_cache_bytes = self
            .total_reclaimed_cache_bytes
            .saturating_add(released_bytes);

        Ok(TabFreezeAction {
            tab_id,
            process_id,
            suspended_subsystems: SuspendedSubsystemMask::full_freeze(),
            released_cache_bytes: released_bytes,
            dispatch_page_lifecycle_freeze_event: true,
            frozen_at_ms: now_ms,
        })
    }

    /// Thaws a frozen or discarded tab (`S-19`), restoring timers, animations, and
    /// returning a [`TabThawAction`] directive for the engine.
    pub fn thaw_tab(&mut self, tab_id: TabId, now_ms: u64) -> Result<TabThawAction, UxBridgeError> {
        let process_id = self
            .process_manager
            .tab(tab_id)
            .map(|t| t.process_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;

        let lc = self
            .lifecycles
            .get_mut(&tab_id)
            .ok_or(UxBridgeError::TabNotTracked(tab_id))?;

        let was_discarded = lc.state == TabLifecycleState::Discarded;
        let freeze_duration_ms = lc
            .frozen_at_ms
            .map(|ts| now_ms.saturating_sub(ts))
            .unwrap_or(0);
        let deferred = lc.deferred_timer_callbacks;

        lc.deferred_timer_callbacks = 0;
        lc.suspended_subsystems = SuspendedSubsystemMask::NONE;
        lc.timer_interval_ms = 4;
        lc.animations_paused = false;
        lc.frozen_at_ms = None;
        lc.thawed_at_ms = Some(now_ms);
        lc.thaw_count = lc.thaw_count.saturating_add(1);

        let next_state = if self.active_tab_id == Some(tab_id) {
            TabLifecycleState::ActiveForeground
        } else {
            TabLifecycleState::BackgroundRunning
        };
        lc.push_transition(next_state, now_ms, "s19_thaw");

        self.total_thaws = self.total_thaws.saturating_add(1);

        Ok(TabThawAction {
            tab_id,
            process_id,
            restored_from_discard: was_discarded,
            deferred_timers_to_flush: deferred,
            dispatch_page_lifecycle_resume_event: true,
            freeze_duration_ms,
            thawed_at_ms: now_ms,
        })
    }

    /// Evaluates all background tabs against `FreezePolicyConfig`, throttling or freezing
    /// eligible tabs that have exceeded their idle background duration or LRU concurrency cap.
    pub fn evaluate_background_lifecycle(&mut self, now_ms: u64) -> LifecycleSweepReport {
        let policy = self.config.freeze_policy;
        let mut report = LifecycleSweepReport::default();

        // Collect background tabs sorted oldest-backgrounded first for LRU enforcement.
        let mut bg_tabs: Vec<(TabId, u64, TabLifecycleState)> = self
            .lifecycles
            .values()
            .filter(|lc| lc.state != TabLifecycleState::ActiveForeground)
            .map(|lc| {
                let bg_since = lc.backgrounded_at_ms.unwrap_or(lc.last_foreground_ms);
                (lc.tab_id, bg_since, lc.state)
            })
            .collect();
        bg_tabs.sort_by_key(|&(_, bg_since, _)| bg_since);

        let mut running_count = bg_tabs
            .iter()
            .filter(|&&(_, _, st)| st == TabLifecycleState::BackgroundRunning)
            .count();

        for (tab_id, bg_since, state) in bg_tabs {
            let idle_ms = now_ms.saturating_sub(bg_since);
            match state {
                TabLifecycleState::BackgroundRunning => {
                    let exceeds_lru = running_count > policy.max_background_running_tabs;
                    if idle_ms >= policy.freeze_after_ms {
                        match self.check_freeze_eligibility(tab_id) {
                            Ok(()) => {
                                if let Ok(action) =
                                    self.freeze_tab_internal(tab_id, now_ms, "idle_freeze_timeout")
                                {
                                    report.total_reclaimed_bytes = report
                                        .total_reclaimed_bytes
                                        .saturating_add(action.released_cache_bytes);
                                    report.frozen_actions.push(action);
                                    running_count = running_count.saturating_sub(1);
                                }
                            }
                            Err(reason) => {
                                report.skipped_exempt_tabs.push((tab_id, reason));
                            }
                        }
                    } else if (idle_ms >= policy.throttle_after_ms || exceeds_lru)
                        && let Some(lc) = self.lifecycles.get_mut(&tab_id) {
                            lc.timer_interval_ms = policy.throttled_timer_interval_ms;
                            lc.push_transition(
                                TabLifecycleState::BackgroundThrottled,
                                now_ms,
                                if exceeds_lru {
                                    "lru_background_throttle"
                                } else {
                                    "idle_throttle_timeout"
                                },
                            );
                            report.throttled_tabs.push(tab_id);
                            running_count = running_count.saturating_sub(1);
                        }
                }
                TabLifecycleState::BackgroundThrottled => {
                    if idle_ms >= policy.freeze_after_ms {
                        match self.check_freeze_eligibility(tab_id) {
                            Ok(()) => {
                                if let Ok(action) =
                                    self.freeze_tab_internal(tab_id, now_ms, "throttled_to_frozen")
                                {
                                    report.total_reclaimed_bytes = report
                                        .total_reclaimed_bytes
                                        .saturating_add(action.released_cache_bytes);
                                    report.frozen_actions.push(action);
                                }
                            }
                            Err(reason) => {
                                report.skipped_exempt_tabs.push((tab_id, reason));
                            }
                        }
                    }
                }
                TabLifecycleState::Frozen
                | TabLifecycleState::Discarded
                | TabLifecycleState::ActiveForeground => {}
            }
        }

        report
    }

    /// Responds to Android OS `onTrimMemory` / memory pressure callbacks by proactively
    /// freezing eligible background tabs and, under [`MemoryPressureLevel::Emergency`],
    /// discarding long-frozen tabs after capturing their session restore snapshots.
    pub fn handle_memory_pressure(
        &mut self,
        level: MemoryPressureLevel,
        now_ms: u64,
    ) -> MemoryPressureReport {
        let mut report = MemoryPressureReport {
            level,
            frozen_actions: Vec::new(),
            discarded_tabs: Vec::new(),
            total_reclaimed_bytes: 0,
        };

        if level == MemoryPressureLevel::None {
            return report;
        }

        let half_freeze_ms = self.config.freeze_policy.freeze_after_ms / 2;
        let candidates: Vec<(TabId, TabLifecycleState, u64, Option<u64>)> = self
            .lifecycles
            .values()
            .filter(|lc| lc.state != TabLifecycleState::ActiveForeground)
            .map(|lc| {
                (
                    lc.tab_id,
                    lc.state,
                    lc.backgrounded_at_ms.unwrap_or(lc.last_foreground_ms),
                    lc.frozen_at_ms,
                )
            })
            .collect();

        for (tab_id, state, bg_since, frozen_since) in candidates {
            match level {
                MemoryPressureLevel::None => {}
                MemoryPressureLevel::Moderate => {
                    if matches!(
                        state,
                        TabLifecycleState::BackgroundRunning
                            | TabLifecycleState::BackgroundThrottled
                    ) && now_ms.saturating_sub(bg_since) >= half_freeze_ms
                        && self.check_freeze_eligibility(tab_id).is_ok()
                        && let Ok(action) =
                            self.freeze_tab_internal(tab_id, now_ms, "memory_pressure_moderate")
                    {
                        report.total_reclaimed_bytes = report
                            .total_reclaimed_bytes
                            .saturating_add(action.released_cache_bytes);
                        report.frozen_actions.push(action);
                    }
                }
                MemoryPressureLevel::Critical => {
                    if matches!(
                        state,
                        TabLifecycleState::BackgroundRunning
                            | TabLifecycleState::BackgroundThrottled
                    ) && self.check_freeze_eligibility(tab_id).is_ok()
                        && let Ok(action) =
                            self.freeze_tab_internal(tab_id, now_ms, "memory_pressure_critical")
                    {
                        report.total_reclaimed_bytes = report
                            .total_reclaimed_bytes
                            .saturating_add(action.released_cache_bytes);
                        report.frozen_actions.push(action);
                    }
                }
                MemoryPressureLevel::Emergency => {
                    let is_media_exempt = self
                        .lifecycles
                        .get(&tab_id)
                        .map(|lc| lc.is_audible || lc.has_active_media_capture)
                        .unwrap_or(false);
                    if !is_media_exempt {
                        if matches!(
                            state,
                            TabLifecycleState::BackgroundRunning
                                | TabLifecycleState::BackgroundThrottled
                        ) && let Ok(action) = self.freeze_tab_internal(
                            tab_id,
                            now_ms,
                            "memory_pressure_emergency_freeze",
                        ) {
                            report.total_reclaimed_bytes = report
                                .total_reclaimed_bytes
                                .saturating_add(action.released_cache_bytes);
                            report.frozen_actions.push(action);
                        } else if state == TabLifecycleState::Frozen
                            && let Some(f_ts) = frozen_since
                            && now_ms.saturating_sub(f_ts)
                                >= self.config.freeze_policy.discard_after_frozen_ms
                        {
                            let _ = self.capture_tab_snapshot(tab_id, now_ms);
                            if let Some(lc) = self.lifecycles.get_mut(&tab_id) {
                                lc.push_transition(
                                    TabLifecycleState::Discarded,
                                    now_ms,
                                    "memory_pressure_emergency_discard",
                                );
                                report.discarded_tabs.push(tab_id);
                            }
                        }
                    }
                }
            }
        }

        report
    }

    /// Advances both the `ProcessManager` watchdog/recovery scheduler and the `S-19`
    /// background-tab lifecycle evaluator in a single periodic tick.
    pub fn tick(&mut self, now_ms: u64) -> IsolationTickOutcome {
        self.total_watchdog_ticks = self.total_watchdog_ticks.saturating_add(1);
        let watchdog = self.process_manager.tick(now_ms);

        // Capture updated session snapshots for any tabs whose process was watchdog-killed.
        let mut snapshots_updated_from_crashes = Vec::new();
        if !watchdog.watchdog_killed.is_empty() {
            let killed_set: BTreeSet<ProcessId> =
                watchdog.watchdog_killed.iter().copied().collect();
            let affected: Vec<TabId> = self
                .lifecycles
                .keys()
                .copied()
                .filter(|&tid| {
                    self.process_manager
                        .tab(tid)
                        .map(|t| killed_set.contains(&t.process_id))
                        .unwrap_or(false)
                })
                .collect();
            for tid in affected {
                if self.capture_tab_snapshot(tid, now_ms).is_ok() {
                    snapshots_updated_from_crashes.push(tid);
                }
            }
        }

        let lifecycle = self.evaluate_background_lifecycle(now_ms);
        IsolationTickOutcome {
            watchdog,
            lifecycle,
            snapshots_updated_from_crashes,
        }
    }

    /// Gracefully shuts down all isolated renderer processes after capturing final snapshots.
    pub fn shutdown_all(&mut self, now_ms: u64, reason: &str) {
        let _ = self.capture_all_snapshots(now_ms);
        self.process_manager.shutdown_all(now_ms, reason);
    }

    /// Returns aggregate isolation, watchdog, crash-recovery, and `S-19` lifecycle metrics.
    pub fn stats(&self) -> TabIsolationStats {
        let mut stats = TabIsolationStats {
            process_stats: self.process_manager.stats(),
            total_freezes: self.total_freezes,
            total_thaws: self.total_thaws,
            total_reclaimed_cache_bytes: self.total_reclaimed_cache_bytes,
            retained_session_snapshots: self.session_snapshots.len(),
            total_watchdog_ticks: self.total_watchdog_ticks,
            total_pongs_received: self.total_pongs_received,
            ..Default::default()
        };
        for lc in self.lifecycles.values() {
            match lc.state {
                TabLifecycleState::ActiveForeground => stats.active_foreground_tabs += 1,
                TabLifecycleState::BackgroundRunning => stats.background_running_tabs += 1,
                TabLifecycleState::BackgroundThrottled => stats.background_throttled_tabs += 1,
                TabLifecycleState::Frozen => stats.frozen_tabs += 1,
                TabLifecycleState::Discarded => stats.discarded_tabs += 1,
            }
        }
        stats
    }

    fn transition_to_background(&mut self, tab_id: TabId, now_ms: u64, reason: &str) {
        if let Some(lc) = self.lifecycles.get_mut(&tab_id)
            && lc.state == TabLifecycleState::ActiveForeground
        {
            lc.backgrounded_at_ms = Some(now_ms);
            lc.push_transition(TabLifecycleState::BackgroundRunning, now_ms, reason);
        }
    }
}

// ============================================================================
// SECTION 3: I-13 DownloadsReaderFindBridge
// ============================================================================

// ----------------------------------------------------------------------------
// 3A. Resumable HTTP Range Downloads Controller
// ----------------------------------------------------------------------------

/// Exponential backoff retry policy for transient download failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadRetryPolicy {
    /// Maximum automatic retry attempts per download (default: 4).
    pub max_retries: u32,
    /// Initial backoff delay in milliseconds (default: 1,500 ms).
    pub base_backoff_ms: u64,
    /// Maximum capped backoff delay in milliseconds (default: 60,000 ms).
    pub max_backoff_ms: u64,
}

impl Default for DownloadRetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 4,
            base_backoff_ms: 1_500,
            max_backoff_ms: 60_000,
        }
    }
}

impl DownloadRetryPolicy {
    /// Computes the exponential backoff delay for zero-based `attempt`.
    pub fn backoff_delay_ms(self, attempt: u32) -> u64 {
        let shift = attempt.min(16);
        let factor = 1u64 << shift;
        self.base_backoff_ms
            .saturating_mul(factor)
            .min(self.max_backoff_ms)
    }

    /// Returns `true` if `retry_count` has not yet reached `max_retries`.
    pub const fn can_retry(self, retry_count: u32) -> bool {
        retry_count < self.max_retries
    }

    /// Classifies whether an HTTP status code is transiently retryable.
    pub const fn is_retryable_http_status(status: u16) -> bool {
        matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
    }
}

/// Notification event emitted for Android download notification tray / UI observers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadNotificationKind {
    Started,
    ProgressMilestone(u8),
    Paused,
    Resumed,
    RetryScheduled { attempt: u32, retry_at_ms: u64 },
    Completed,
    Failed(String),
    Cancelled,
}

/// Timestamped download lifecycle notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadNotification {
    pub id: DownloadId,
    pub filename: String,
    pub kind: DownloadNotificationKind,
    pub timestamp_ms: u64,
}

impl DownloadNotification {
    /// Serializes this notification into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let (kind_str, detail) = match &self.kind {
            DownloadNotificationKind::Started => ("started", String::new()),
            DownloadNotificationKind::ProgressMilestone(pct) => {
                ("progress_milestone", format!("{pct}%"))
            }
            DownloadNotificationKind::Paused => ("paused", String::new()),
            DownloadNotificationKind::Resumed => ("resumed", String::new()),
            DownloadNotificationKind::RetryScheduled {
                attempt,
                retry_at_ms,
            } => (
                "retry_scheduled",
                format!("attempt={attempt},retryAtMs={retry_at_ms}"),
            ),
            DownloadNotificationKind::Completed => ("completed", String::new()),
            DownloadNotificationKind::Failed(msg) => ("failed", msg.clone()),
            DownloadNotificationKind::Cancelled => ("cancelled", String::new()),
        };
        JsonObjectBuilder::new()
            .field("downloadId", self.id.0)
            .field("filename", self.filename.as_str())
            .field("kind", kind_str)
            .field("detail", detail)
            .field("timestampMs", self.timestamp_ms)
            .build()
    }
}

/// Filter criteria for querying downloads in the Downloads UI panel.
#[derive(Debug, Clone, Default)]
pub struct DownloadFilter {
    pub query: Option<String>,
    pub active_only: bool,
    pub completed_only: bool,
    pub failed_only: bool,
    pub dangerous_only: bool,
}

impl DownloadFilter {
    /// Returns `true` if `item` satisfies all active criteria in this filter.
    pub fn matches(&self, item: &DownloadItem) -> bool {
        if self.active_only
            && !matches!(
                item.state,
                DownloadState::Queued | DownloadState::InProgress | DownloadState::Paused
            )
        {
            return false;
        }
        if self.completed_only && item.state != DownloadState::Completed {
            return false;
        }
        if self.failed_only && !matches!(item.state, DownloadState::Failed(_)) {
            return false;
        }
        if self.dangerous_only && !item.is_dangerous_type {
            return false;
        }
        if let Some(ref q) = self.query
            && !q.is_empty()
        {
            let needle = q.to_lowercase();
            let hay_name = item.filename.to_lowercase();
            let hay_url = item.url.to_lowercase();
            if !hay_name.contains(&needle) && !hay_url.contains(&needle) {
                return false;
            }
        }
        true
    }
}

/// UI-friendly progress snapshot for a single download item.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgressSnapshot {
    pub id: DownloadId,
    pub url: String,
    pub filename: String,
    pub final_path: String,
    pub mime_type: Option<String>,
    pub state_label: String,
    pub is_terminal: bool,
    pub bytes_received: u64,
    pub total_bytes: Option<u64>,
    pub progress_percent: Option<f64>,
    pub speed_bps: f64,
    pub eta_seconds: Option<f64>,
    pub can_resume: bool,
    pub retry_count: u32,
    pub next_retry_at_ms: Option<u64>,
    pub is_dangerous_type: bool,
    pub computed_sha256: Option<String>,
}

impl DownloadProgressSnapshot {
    fn from_item(item: &DownloadItem, next_retry_at_ms: Option<u64>) -> Self {
        let (state_label, is_terminal) = match &item.state {
            DownloadState::Queued => ("queued".to_string(), false),
            DownloadState::InProgress => ("in_progress".to_string(), false),
            DownloadState::Paused => ("paused".to_string(), false),
            DownloadState::Completed => ("completed".to_string(), true),
            DownloadState::Cancelled => ("cancelled".to_string(), true),
            DownloadState::Failed(msg) => (format!("failed: {msg}"), false),
        };
        Self {
            id: item.id,
            url: item.url.clone(),
            filename: item.filename.clone(),
            final_path: item.final_path.clone(),
            mime_type: item.mime_type.clone(),
            state_label,
            is_terminal,
            bytes_received: item.resume.bytes_received,
            total_bytes: item.resume.total_bytes,
            progress_percent: item.progress_percent(),
            speed_bps: item.speed_bps(),
            eta_seconds: item.eta_seconds(),
            can_resume: item.resume.can_resume(),
            retry_count: item.retry_count,
            next_retry_at_ms,
            is_dangerous_type: item.is_dangerous_type,
            computed_sha256: item.computed_sha256.clone(),
        }
    }

    /// Serializes this download progress snapshot into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut b = JsonObjectBuilder::new()
            .field("id", self.id.0)
            .field("url", self.url.as_str())
            .field("filename", self.filename.as_str())
            .field("finalPath", self.final_path.as_str())
            .field("state", self.state_label.as_str())
            .field("isTerminal", self.is_terminal)
            .field("bytesReceived", self.bytes_received)
            .field("speedBps", self.speed_bps)
            .field("canResume", self.can_resume)
            .field("retryCount", self.retry_count)
            .field("isDangerousType", self.is_dangerous_type);
        if let Some(total) = self.total_bytes {
            b = b.field("totalBytes", total);
        }
        if let Some(pct) = self.progress_percent {
            b = b.field("progressPercent", pct);
        }
        if let Some(eta) = self.eta_seconds {
            b = b.field("etaSeconds", eta);
        }
        if let Some(retry_at) = self.next_retry_at_ms {
            b = b.field("nextRetryAtMs", retry_at);
        }
        if let Some(ref sha) = self.computed_sha256 {
            b = b.field("sha256", sha.as_str());
        }
        b.build()
    }
}

/// Aggregate download telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DownloadsStats {
    pub total_downloads: usize,
    pub active_downloads: usize,
    pub queued_downloads: usize,
    pub paused_downloads: usize,
    pub completed_downloads: usize,
    pub failed_downloads: usize,
    pub cancelled_downloads: usize,
    pub pending_auto_retries: usize,
    pub total_bytes_received: u64,
    pub aggregate_speed_bps: f64,
}

impl DownloadsStats {
    /// Serializes download telemetry into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("totalDownloads", self.total_downloads)
            .field("activeDownloads", self.active_downloads)
            .field("queuedDownloads", self.queued_downloads)
            .field("pausedDownloads", self.paused_downloads)
            .field("completedDownloads", self.completed_downloads)
            .field("failedDownloads", self.failed_downloads)
            .field("cancelledDownloads", self.cancelled_downloads)
            .field("pendingAutoRetries", self.pending_auto_retries)
            .field("totalBytesReceived", self.total_bytes_received)
            .field("aggregateSpeedBps", self.aggregate_speed_bps)
            .build()
    }
}

// ----------------------------------------------------------------------------
// 3B. Readability-Style Reader Mode Preferences & Renderer
// ----------------------------------------------------------------------------

/// Color theme palette for Reader Mode rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaderTheme {
    #[default]
    Light,
    Sepia,
    Dark,
    AmoledBlack,
    HighContrast,
}

/// Concrete CSS color palette resolved from a [`ReaderTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderThemePalette {
    pub background: &'static str,
    pub foreground: &'static str,
    pub secondary_text: &'static str,
    pub link: &'static str,
    pub code_background: &'static str,
    pub border: &'static str,
}

impl ReaderTheme {
    /// Returns the CSS color palette for this Reader Mode theme.
    pub const fn palette(self) -> ReaderThemePalette {
        match self {
            Self::Light => ReaderThemePalette {
                background: "#FFFFFF",
                foreground: "#1B1E23",
                secondary_text: "#5A6270",
                link: "#0B57D0",
                code_background: "#F3F4F6",
                border: "#E2E5EA",
            },
            Self::Sepia => ReaderThemePalette {
                background: "#F6EFE2",
                foreground: "#33291F",
                secondary_text: "#6E5D4B",
                link: "#8B4513",
                code_background: "#ECE2D0",
                border: "#DCD0BC",
            },
            Self::Dark => ReaderThemePalette {
                background: "#16181D",
                foreground: "#E6E8EC",
                secondary_text: "#9AA1AE",
                link: "#7AB8FF",
                code_background: "#22262E",
                border: "#2E3440",
            },
            Self::AmoledBlack => ReaderThemePalette {
                background: "#000000",
                foreground: "#EAEAEA",
                secondary_text: "#9E9E9E",
                link: "#66B2FF",
                code_background: "#141414",
                border: "#262626",
            },
            Self::HighContrast => ReaderThemePalette {
                background: "#000000",
                foreground: "#FFFFFF",
                secondary_text: "#E0E0E0",
                link: "#FFE600",
                code_background: "#1A1A1A",
                border: "#FFFFFF",
            },
        }
    }

    /// Returns a stable lowercase identifier for serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Sepia => "sepia",
            Self::Dark => "dark",
            Self::AmoledBlack => "amoled_black",
            Self::HighContrast => "high_contrast",
        }
    }
}

/// Font family preset for Reader Mode typography.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaderFontFamily {
    #[default]
    Serif,
    SansSerif,
    Monospace,
    OpenDyslexic,
}

impl ReaderFontFamily {
    /// Returns the CSS `font-family` stack for this preset.
    pub const fn css_stack(self) -> &'static str {
        match self {
            Self::Serif => "Georgia, 'Noto Serif', 'Times New Roman', serif",
            Self::SansSerif => "system-ui, -apple-system, 'Roboto', 'Noto Sans', sans-serif",
            Self::Monospace => "'JetBrains Mono', 'Roboto Mono', ui-monospace, monospace",
            Self::OpenDyslexic => "'OpenDyslexic', 'Comic Sans MS', 'Roboto', sans-serif",
        }
    }

    /// Returns a stable lowercase identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Serif => "serif",
            Self::SansSerif => "sans_serif",
            Self::Monospace => "monospace",
            Self::OpenDyslexic => "open_dyslexic",
        }
    }
}

/// Paragraph alignment preference for Reader Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaderTextAlign {
    #[default]
    Left,
    Justify,
}

impl ReaderTextAlign {
    /// Returns the CSS `text-align` property value.
    pub const fn as_css(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Justify => "justify",
        }
    }
}

/// Complete user typography and appearance preferences for Reader Mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderPreferences {
    pub theme: ReaderTheme,
    pub font_family: ReaderFontFamily,
    /// Font size in CSS pixels (clamped to `12..=36`).
    pub font_size_px: u16,
    /// Unitless line height multiplier (clamped to `1.1..=2.5`).
    pub line_height: f32,
    /// Maximum readable measure in `ch` units (clamped to `40..=100`).
    pub max_width_ch: u16,
    /// Vertical paragraph spacing in `em` units (clamped to `0.4..=2.0`).
    pub paragraph_spacing_em: f32,
    /// Extra letter spacing in `em` units (clamped to `0.0..=0.15`).
    pub letter_spacing_em: f32,
    pub text_align: ReaderTextAlign,
    pub show_images: bool,
    pub show_byline: bool,
    pub show_reading_time: bool,
    pub hyphenate: bool,
}

impl Default for ReaderPreferences {
    fn default() -> Self {
        Self {
            theme: ReaderTheme::Light,
            font_family: ReaderFontFamily::Serif,
            font_size_px: 19,
            line_height: 1.65,
            max_width_ch: 68,
            paragraph_spacing_em: 1.1,
            letter_spacing_em: 0.0,
            text_align: ReaderTextAlign::Left,
            show_images: true,
            show_byline: true,
            show_reading_time: true,
            hyphenate: false,
        }
    }
}

impl ReaderPreferences {
    /// Returns a sanitized copy with all numeric bounds clamped to safe readable ranges.
    pub fn clamped(mut self) -> Self {
        self.font_size_px = self.font_size_px.clamp(12, 36);
        self.line_height = self.line_height.clamp(1.1, 2.5);
        self.max_width_ch = self.max_width_ch.clamp(40, 100);
        self.paragraph_spacing_em = self.paragraph_spacing_em.clamp(0.4, 2.0);
        self.letter_spacing_em = self.letter_spacing_em.clamp(0.0, 0.15);
        self
    }

    /// Generates the self-contained CSS stylesheet reflecting these preferences.
    pub fn to_css(&self) -> String {
        let p = self.clamped();
        let pal = p.theme.palette();
        let hyphens = if p.hyphenate { "auto" } else { "none" };
        let img_rule = if p.show_images {
            "max-width: 100%; height: auto; border-radius: 6px; margin: 1.2em 0; display: block;"
        } else {
            "display: none;"
        };
        format!(
            concat!(
                ":root {{ color-scheme: {scheme}; }}\n",
                "html, body {{ margin: 0; padding: 0; background: {bg}; color: {fg}; ",
                "font-family: {font}; font-size: {size}px; line-height: {lh:.2}; ",
                "letter-spacing: {ls:.3}em; text-align: {align}; hyphens: {hyphens}; }}\n",
                "main.nirvana-reader {{ max-width: {width}ch; margin: 0 auto; padding: 2rem 1.25rem 4rem; }}\n",
                "header.reader-header {{ border-bottom: 1px solid {border}; padding-bottom: 1rem; margin-bottom: 1.5rem; }}\n",
                "header.reader-header h1 {{ font-size: 1.85em; line-height: 1.25; margin: 0 0 0.5rem; }}\n",
                ".reader-meta {{ color: {muted}; font-size: 0.88em; display: flex; flex-wrap: wrap; gap: 0.75rem; }}\n",
                "article.reader-body p {{ margin: 0 0 {pspace:.2}em; }}\n",
                "article.reader-body a {{ color: {link}; text-decoration: underline; }}\n",
                "article.reader-body pre, article.reader-body code {{ background: {code_bg}; border-radius: 4px; padding: 0.15em 0.35em; }}\n",
                "article.reader-body blockquote {{ border-left: 3px solid {border}; margin: 1.2em 0; padding: 0.25em 1em; color: {muted}; }}\n",
                "article.reader-body img {{ {img_rule} }}\n",
            ),
            scheme = match p.theme {
                ReaderTheme::Light | ReaderTheme::Sepia => "light",
                ReaderTheme::Dark | ReaderTheme::AmoledBlack | ReaderTheme::HighContrast => "dark",
            },
            bg = pal.background,
            fg = pal.foreground,
            font = p.font_family.css_stack(),
            size = p.font_size_px,
            lh = p.line_height,
            ls = p.letter_spacing_em,
            align = p.text_align.as_css(),
            hyphens = hyphens,
            width = p.max_width_ch,
            border = pal.border,
            muted = pal.secondary_text,
            pspace = p.paragraph_spacing_em,
            link = pal.link,
            code_bg = pal.code_background,
            img_rule = img_rule,
        )
    }

    /// Serializes these preferences into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let p = self.clamped();
        JsonObjectBuilder::new()
            .field("theme", p.theme.as_str())
            .field("fontFamily", p.font_family.as_str())
            .field("fontSizePx", u32::from(p.font_size_px))
            .field("lineHeight", f64::from(p.line_height))
            .field("maxWidthCh", u32::from(p.max_width_ch))
            .field("paragraphSpacingEm", f64::from(p.paragraph_spacing_em))
            .field("letterSpacingEm", f64::from(p.letter_spacing_em))
            .field("textAlign", p.text_align.as_css())
            .field("showImages", p.show_images)
            .field("showByline", p.show_byline)
            .field("showReadingTime", p.show_reading_time)
            .field("hyphenate", p.hyphenate)
            .build()
    }
}

/// Extracted heading entry for a Reader Mode table-of-contents outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderHeading {
    pub level: u8,
    pub text: String,
}

/// Complete rendered Reader Mode payload ready for WebView/engine display.
#[derive(Debug, Clone)]
pub struct ReaderRenderedDocument {
    pub document: ReaderDocument,
    pub preferences: ReaderPreferences,
    pub generated_css: String,
    pub rendered_html: String,
    pub outline_headings: Vec<ReaderHeading>,
}

impl ReaderRenderedDocument {
    /// Returns the reading time estimate for this article.
    pub fn reading_time(&self) -> &ReadingTimeEstimate {
        &self.document.reading_time
    }
}

// ----------------------------------------------------------------------------
// 3C. Unicode Find-in-Page Controller with Layout Highlight Rects
// ----------------------------------------------------------------------------

/// Screen/document-space highlight rectangle for a Find-in-Page match segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FindHighlightRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub node_id: NodeId,
    pub match_index: usize,
    pub is_active: bool,
}

impl FindHighlightRect {
    /// Serializes this highlight rectangle into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("x", f64::from(self.x))
            .field("y", f64::from(self.y))
            .field("width", f64::from(self.width))
            .field("height", f64::from(self.height))
            .field("matchIndex", self.match_index)
            .field("isActive", self.is_active)
            .build()
    }
}

/// Complete Find-in-Page UI state including match counts, active index, highlight rects,
/// and normalized vertical scrollbar tick positions (`0.0..=1.0`).
#[derive(Debug, Clone)]
pub struct FindStatusView {
    pub pattern: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub wildcard: bool,
    pub total_matches: usize,
    pub active_index: Option<usize>,
    /// 1-based ordinal for UI display (`"3 / 12"`), or `0` when there are no matches.
    pub active_ordinal: usize,
    pub wrapped: bool,
    pub is_stale: bool,
    pub active_snippet: Option<String>,
    pub highlight_rects: Vec<FindHighlightRect>,
    pub scrollbar_tick_positions: Vec<f32>,
}

impl FindStatusView {
    /// Converts this status view into a wire [`FindMatchSummary`].
    pub fn to_wire_summary(&self) -> FindMatchSummary {
        FindMatchSummary {
            active_index: self.active_index.unwrap_or(0) as u32,
            total_matches: self.total_matches as u32,
            wrapped: self.wrapped,
            active_snippet: self.active_snippet.clone(),
        }
    }

    /// Serializes this Find-in-Page status into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut rects = JsonArrayBuilder::new();
        for r in &self.highlight_rects {
            rects = rects.item(r.to_json());
        }
        let mut ticks = JsonArrayBuilder::new();
        for &t in &self.scrollbar_tick_positions {
            ticks = ticks.item(f64::from(t));
        }
        let mut b = JsonObjectBuilder::new()
            .field("pattern", self.pattern.as_str())
            .field("caseSensitive", self.case_sensitive)
            .field("wholeWord", self.whole_word)
            .field("wildcard", self.wildcard)
            .field("totalMatches", self.total_matches)
            .field("activeOrdinal", self.active_ordinal)
            .field("wrapped", self.wrapped)
            .field("isStale", self.is_stale)
            .field("highlightRects", rects.build())
            .field("scrollbarTickPositions", ticks.build());
        if let Some(idx) = self.active_index {
            b = b.field("activeIndex", idx);
        }
        if let Some(ref snip) = self.active_snippet {
            b = b.field("activeSnippet", snip.as_str());
        }
        b.build()
    }
}

/// Configuration for [`DownloadsReaderFindBridge`].
#[derive(Debug, Clone)]
pub struct DownloadsReaderFindConfig {
    pub max_concurrent_downloads: usize,
    pub download_retry_policy: DownloadRetryPolicy,
    pub reader_config: ReaderConfig,
    pub reader_preferences: ReaderPreferences,
    pub max_recent_find_queries: usize,
    pub max_download_notifications: usize,
}

impl Default for DownloadsReaderFindConfig {
    fn default() -> Self {
        Self {
            max_concurrent_downloads: 4,
            download_retry_policy: DownloadRetryPolicy::default(),
            reader_config: ReaderConfig::default(),
            reader_preferences: ReaderPreferences::default(),
            max_recent_find_queries: 20,
            max_download_notifications: 128,
        }
    }
}

/// Aggregate telemetry for [`DownloadsReaderFindBridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadsReaderFindStats {
    pub downloads: DownloadsStats,
    pub reader_mode_active: bool,
    pub reader_theme: ReaderTheme,
    pub reader_font_size_px: u16,
    pub reader_extractions_succeeded: u64,
    pub reader_extractions_failed: u64,
    pub find_active: bool,
    pub find_total_matches: usize,
    pub find_active_index: Option<usize>,
    pub total_find_searches: u64,
}

impl DownloadsReaderFindStats {
    /// Serializes these UX metrics into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .field("downloads", self.downloads.to_json())
            .field("readerModeActive", self.reader_mode_active)
            .field("readerTheme", self.reader_theme.as_str())
            .field("readerFontSizePx", u32::from(self.reader_font_size_px))
            .field("readerExtractionsSucceeded", self.reader_extractions_succeeded)
            .field("readerExtractionsFailed", self.reader_extractions_failed)
            .field("findActive", self.find_active)
            .field("findTotalMatches", self.find_total_matches)
            .field("totalFindSearches", self.total_find_searches)
            .build()
    }
}

/// `I-13` Downloads, Reader Mode & Find-in-Page Bridge.
///
/// Wires [`DownloadManager`], [`ReaderModeExtractor`], and [`FindInPageEngine`]
/// into a cohesive browser UX controller with resumable Range retry backoff,
/// themed Reader Mode HTML generation, and layout-projected Find-in-Page highlight rects.
pub struct DownloadsReaderFindBridge {
    config: DownloadsReaderFindConfig,
    downloads: DownloadManager,
    scheduled_retries: BTreeMap<DownloadId, u64>,
    last_milestone_pct: BTreeMap<DownloadId, u8>,
    notifications: VecDeque<DownloadNotification>,
    reader_extractor: ReaderModeExtractor,
    reader_prefs: ReaderPreferences,
    active_reader_doc: Option<ReaderRenderedDocument>,
    reader_extractions_succeeded: u64,
    reader_extractions_failed: u64,
    find_engine: FindInPageEngine,
    find_session: Option<FindSession>,
    last_find_wrapped: bool,
    recent_find_queries: VecDeque<String>,
    total_find_searches: u64,
}

impl Default for DownloadsReaderFindBridge {
    fn default() -> Self {
        Self::new(DownloadsReaderFindConfig::default())
    }
}

impl DownloadsReaderFindBridge {
    /// Creates a new [`DownloadsReaderFindBridge`] with the specified configuration.
    pub fn new(config: DownloadsReaderFindConfig) -> Self {
        let reader_prefs = config.reader_preferences.clamped();
        let reader_extractor = ReaderModeExtractor::new(config.reader_config);
        let downloads = DownloadManager::new(config.max_concurrent_downloads);
        Self {
            config,
            downloads,
            scheduled_retries: BTreeMap::new(),
            last_milestone_pct: BTreeMap::new(),
            notifications: VecDeque::with_capacity(64),
            reader_extractor,
            reader_prefs,
            active_reader_doc: None,
            reader_extractions_succeeded: 0,
            reader_extractions_failed: 0,
            find_engine: FindInPageEngine::new(),
            find_session: None,
            last_find_wrapped: false,
            recent_find_queries: VecDeque::with_capacity(20),
            total_find_searches: 0,
        }
    }

    /// Returns an immutable reference to the underlying [`DownloadManager`].
    pub fn download_manager(&self) -> &DownloadManager {
        &self.downloads
    }

    /// Returns a mutable reference to the underlying [`DownloadManager`].
    pub fn download_manager_mut(&mut self) -> &mut DownloadManager {
        &mut self.downloads
    }

    // ------------------------------------------------------------------------
    // Downloads API (start / chunk / pause / resume / cancel / retry / progress)
    // ------------------------------------------------------------------------

    /// Starts (enqueues) a new resumable download and emits a `Started` notification.
    pub fn start_download(&mut self, req: DownloadRequest, now_ms: u64) -> DownloadId {
        let id = self.downloads.enqueue(req, now_ms);
        if let Some(item) = self.downloads.get(id) {
            let filename = item.filename.clone();
            self.push_notification(id, filename, DownloadNotificationKind::Started, now_ms);
        }
        id
    }

    /// Registers an existing filename on disk so collision deduplication avoids overwriting it.
    pub fn register_existing_download_filename(&mut self, filename: impl Into<String>) {
        self.downloads.register_existing_filename(filename);
    }

    /// Feeds a received chunk into an active download, emitting 25%/50%/75% progress milestones.
    pub fn receive_download_chunk(
        &mut self,
        id: DownloadId,
        chunk: &[u8],
        now_ms: u64,
    ) -> Result<DownloadProgressSnapshot, UxBridgeError> {
        let _ = self.downloads.receive_chunk(id, chunk, now_ms)?;
        let snapshot = self
            .download_progress(id)
            .ok_or_else(|| UxBridgeError::Download(format!("download {id} vanished")))?;

        if let Some(pct) = snapshot.progress_percent {
            let prev = self.last_milestone_pct.get(&id).copied().unwrap_or(0);
            let milestone = if pct >= 75.0 {
                75
            } else if pct >= 50.0 {
                50
            } else if pct >= 25.0 {
                25
            } else {
                0
            };
            if milestone > prev {
                self.last_milestone_pct.insert(id, milestone);
                self.push_notification(
                    id,
                    snapshot.filename.clone(),
                    DownloadNotificationKind::ProgressMilestone(milestone),
                    now_ms,
                );
            }
        }
        Ok(snapshot)
    }

    /// Pauses an active or queued download and cancels any pending auto-retry timer.
    pub fn pause_download(&mut self, id: DownloadId, now_ms: u64) -> Result<(), UxBridgeError> {
        self.downloads.pause(id, now_ms)?;
        self.scheduled_retries.remove(&id);
        if let Some(item) = self.downloads.get(id) {
            let filename = item.filename.clone();
            self.push_notification(id, filename, DownloadNotificationKind::Paused, now_ms);
        }
        Ok(())
    }

    /// Resumes a paused or failed download, returning the HTTP `Range` / `If-Range` headers.
    pub fn resume_download(
        &mut self,
        id: DownloadId,
        now_ms: u64,
    ) -> Result<Vec<(String, String)>, UxBridgeError> {
        let headers = self.downloads.resume(id, now_ms)?;
        self.scheduled_retries.remove(&id);
        if let Some(item) = self.downloads.get(id) {
            let filename = item.filename.clone();
            self.push_notification(id, filename, DownloadNotificationKind::Resumed, now_ms);
        }
        Ok(headers)
    }

    /// Applies the server's HTTP response (`206 Partial Content`, `200 OK`, or `416`) to a resumed download.
    pub fn apply_download_resume_response(
        &mut self,
        id: DownloadId,
        status_code: u16,
        content_range: Option<&str>,
        now_ms: u64,
    ) -> Result<ResumeResponseAction, UxBridgeError> {
        Ok(self
            .downloads
            .apply_resume_response(id, status_code, content_range, now_ms)?)
    }

    /// Completes an active download, verifying its SHA-256 digest if expected.
    pub fn complete_download(
        &mut self,
        id: DownloadId,
        now_ms: u64,
    ) -> Result<String, UxBridgeError> {
        let digest = self.downloads.complete(id, now_ms)?;
        self.scheduled_retries.remove(&id);
        self.last_milestone_pct.remove(&id);
        if let Some(item) = self.downloads.get(id) {
            let filename = item.filename.clone();
            self.push_notification(id, filename, DownloadNotificationKind::Completed, now_ms);
        }
        Ok(digest)
    }

    /// Marks a download as failed and optionally schedules an exponential-backoff auto-retry
    /// when `transient` is `true` and the retry budget has not been exhausted.
    ///
    /// Returns `Ok(Some(retry_at_ms))` if an automatic retry was scheduled, or `Ok(None)` otherwise.
    pub fn fail_download(
        &mut self,
        id: DownloadId,
        reason: impl Into<String>,
        transient: bool,
        now_ms: u64,
    ) -> Result<Option<u64>, UxBridgeError> {
        let reason_str = reason.into();
        self.downloads.fail(id, reason_str.clone(), now_ms)?;

        let (filename, retry_count) = match self.downloads.get(id) {
            Some(item) => (item.filename.clone(), item.retry_count),
            None => return Ok(None),
        };

        let policy = self.config.download_retry_policy;
        if transient && policy.can_retry(retry_count) {
            let delay = policy.backoff_delay_ms(retry_count);
            let retry_at = now_ms.saturating_add(delay);
            self.scheduled_retries.insert(id, retry_at);
            self.push_notification(
                id,
                filename,
                DownloadNotificationKind::RetryScheduled {
                    attempt: retry_count + 1,
                    retry_at_ms: retry_at,
                },
                now_ms,
            );
            Ok(Some(retry_at))
        } else {
            self.scheduled_retries.remove(&id);
            self.push_notification(
                id,
                filename,
                DownloadNotificationKind::Failed(reason_str),
                now_ms,
            );
            Ok(None)
        }
    }

    /// Immediately retries a failed download, returning the HTTP `Range` headers to send.
    pub fn retry_download(
        &mut self,
        id: DownloadId,
        now_ms: u64,
    ) -> Result<Vec<(String, String)>, UxBridgeError> {
        let is_failed = self
            .downloads
            .get(id)
            .map(|it| matches!(it.state, DownloadState::Failed(_)))
            .unwrap_or(false);
        if !is_failed {
            return Err(UxBridgeError::InvalidState(format!(
                "download {id} is not in Failed state"
            )));
        }
        self.resume_download(id, now_ms)
    }

    /// Evaluates scheduled auto-retries at `now_ms`, returning `(DownloadId, range_headers)` for
    /// every download promoted back into the queue.
    pub fn poll_scheduled_retries(
        &mut self,
        now_ms: u64,
    ) -> Vec<(DownloadId, Vec<(String, String)>)> {
        let due_ids: Vec<DownloadId> = self
            .scheduled_retries
            .iter()
            .filter(|&(_, &retry_at)| now_ms >= retry_at)
            .map(|(&id, _)| id)
            .collect();

        let mut resumed = Vec::new();
        for id in due_ids {
            self.scheduled_retries.remove(&id);
            if let Ok(headers) = self.resume_download(id, now_ms) {
                resumed.push((id, headers));
            }
        }
        resumed
    }

    /// Cancels a download and frees its concurrency slot.
    pub fn cancel_download(&mut self, id: DownloadId, now_ms: u64) -> Result<(), UxBridgeError> {
        self.downloads.cancel(id, now_ms)?;
        self.scheduled_retries.remove(&id);
        self.last_milestone_pct.remove(&id);
        if let Some(item) = self.downloads.get(id) {
            let filename = item.filename.clone();
            self.push_notification(id, filename, DownloadNotificationKind::Cancelled, now_ms);
        }
        Ok(())
    }

    /// Removes a download record from history.
    pub fn remove_download(&mut self, id: DownloadId) -> Result<DownloadItem, UxBridgeError> {
        self.scheduled_retries.remove(&id);
        self.last_milestone_pct.remove(&id);
        Ok(self.downloads.remove(id)?)
    }

    /// Returns a progress snapshot for `id`.
    pub fn download_progress(&self, id: DownloadId) -> Option<DownloadProgressSnapshot> {
        let item = self.downloads.get(id)?;
        let retry_at = self.scheduled_retries.get(&id).copied();
        Some(DownloadProgressSnapshot::from_item(item, retry_at))
    }

    /// Lists all downloads matching `filter` as UI-ready progress snapshots.
    pub fn list_downloads(&self, filter: &DownloadFilter) -> Vec<DownloadProgressSnapshot> {
        self.downloads
            .list_all()
            .into_iter()
            .filter(|it| filter.matches(it))
            .map(|it| {
                let retry_at = self.scheduled_retries.get(&it.id).copied();
                DownloadProgressSnapshot::from_item(it, retry_at)
            })
            .collect()
    }

    /// Drains queued download notifications in FIFO order.
    pub fn drain_download_notifications(&mut self) -> Vec<DownloadNotification> {
        self.notifications.drain(..).collect()
    }

    /// Serializes the download queue into a CRC-32 protected `NDLM` v1 binary blob.
    pub fn serialize_downloads_binary(&self) -> Vec<u8> {
        self.downloads.serialize_binary()
    }

    /// Restores the download queue from an `NDLM` v1 binary blob.
    pub fn restore_downloads_binary(&mut self, blob: &[u8]) -> Result<usize, UxBridgeError> {
        let restored = DownloadManager::deserialize_binary(blob)?;
        let count = restored.list_all().len();
        self.downloads = restored;
        self.scheduled_retries.clear();
        self.last_milestone_pct.clear();
        Ok(count)
    }

    /// Computes aggregate download queue statistics.
    pub fn downloads_stats(&self) -> DownloadsStats {
        let all = self.downloads.list_all();
        let mut stats = DownloadsStats {
            total_downloads: all.len(),
            pending_auto_retries: self.scheduled_retries.len(),
            aggregate_speed_bps: self.downloads.aggregate_speed_bps(),
            ..Default::default()
        };
        for item in all {
            stats.total_bytes_received = stats
                .total_bytes_received
                .saturating_add(item.resume.bytes_received);
            match item.state {
                DownloadState::Queued => stats.queued_downloads += 1,
                DownloadState::InProgress => stats.active_downloads += 1,
                DownloadState::Paused => stats.paused_downloads += 1,
                DownloadState::Completed => stats.completed_downloads += 1,
                DownloadState::Failed(_) => stats.failed_downloads += 1,
                DownloadState::Cancelled => stats.cancelled_downloads += 1,
            }
        }
        stats
    }

    fn push_notification(
        &mut self,
        id: DownloadId,
        filename: String,
        kind: DownloadNotificationKind,
        timestamp_ms: u64,
    ) {
        let cap = self.config.max_download_notifications.max(8);
        if self.notifications.len() >= cap {
            self.notifications.pop_front();
        }
        self.notifications.push_back(DownloadNotification {
            id,
            filename,
            kind,
            timestamp_ms,
        });
    }

    // ------------------------------------------------------------------------
    // Reader Mode API (Readability Extraction + Theme & Typography Rendering)
    // ------------------------------------------------------------------------

    /// Performs a fast heuristic check for whether `dom` contains a readerable article.
    pub fn is_probably_readerable(&self, dom: &DomTree) -> bool {
        self.reader_extractor.is_probably_readerable(dom)
    }

    /// Extracts a raw [`ReaderDocument`] from `dom` without entering Reader Mode UI state.
    pub fn extract_reader_document(&self, dom: &DomTree) -> Option<ReaderDocument> {
        self.reader_extractor.extract(dom)
    }

    /// Extracts an article from `dom`, renders it with the current [`ReaderPreferences`],
    /// and activates Reader Mode.
    pub fn enter_reader_mode(
        &mut self,
        dom: &DomTree,
    ) -> Result<&ReaderRenderedDocument, UxBridgeError> {
        let Some(doc) = self.reader_extractor.extract(dom) else {
            self.reader_extractions_failed = self.reader_extractions_failed.saturating_add(1);
            return Err(UxBridgeError::NotReaderable);
        };
        self.reader_extractions_succeeded = self.reader_extractions_succeeded.saturating_add(1);
        let rendered = build_reader_rendered_document(doc, self.reader_prefs);
        self.active_reader_doc = Some(rendered);
        Ok(self.active_reader_doc.as_ref().expect("just inserted"))
    }

    /// Exits Reader Mode and clears the cached rendered article.
    pub fn exit_reader_mode(&mut self) {
        self.active_reader_doc = None;
    }

    /// Returns `true` if Reader Mode is currently active.
    pub fn is_reader_mode_active(&self) -> bool {
        self.active_reader_doc.is_some()
    }

    /// Returns the currently active rendered Reader Mode document, if any.
    pub fn active_reader_document(&self) -> Option<&ReaderRenderedDocument> {
        self.active_reader_doc.as_ref()
    }

    /// Returns the active Reader Mode preferences.
    pub fn reader_preferences(&self) -> ReaderPreferences {
        self.reader_prefs
    }

    /// Updates Reader Mode preferences and re-renders the active article if Reader Mode is open.
    pub fn set_reader_preferences(&mut self, prefs: ReaderPreferences) {
        self.reader_prefs = prefs.clamped();
        self.rerender_active_reader_doc();
    }

    /// Adjusts Reader Mode font size by `delta_px` (clamped to `12..=36`) and re-renders.
    pub fn adjust_reader_font_size(&mut self, delta_px: i16) -> u16 {
        let next = (i32::from(self.reader_prefs.font_size_px) + i32::from(delta_px)).clamp(12, 36);
        self.reader_prefs.font_size_px = next as u16;
        self.rerender_active_reader_doc();
        self.reader_prefs.font_size_px
    }

    /// Switches the Reader Mode color theme and re-renders if active.
    pub fn set_reader_theme(&mut self, theme: ReaderTheme) {
        self.reader_prefs.theme = theme;
        self.rerender_active_reader_doc();
    }

    /// Switches the Reader Mode font family and re-renders if active.
    pub fn set_reader_font_family(&mut self, family: ReaderFontFamily) {
        self.reader_prefs.font_family = family;
        self.rerender_active_reader_doc();
    }

    fn rerender_active_reader_doc(&mut self) {
        if let Some(existing) = self.active_reader_doc.take() {
            self.active_reader_doc = Some(build_reader_rendered_document(
                existing.document,
                self.reader_prefs,
            ));
        }
    }

    // ------------------------------------------------------------------------
    // Unicode Find-in-Page API (Search, Next/Prev, Staleness & Highlight Rects)
    // ------------------------------------------------------------------------

    /// Executes a Unicode Find-in-Page search with full [`FindQuery`] options and computes
    /// highlight rectangles against `layout_root` when available.
    pub fn find_in_page(
        &mut self,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
        query: FindQuery,
    ) -> FindStatusView {
        if !query.pattern.is_empty() {
            self.record_recent_find_query(&query.pattern);
        }
        self.total_find_searches = self.total_find_searches.saturating_add(1);
        let session = self.find_engine.search(dom, query);
        self.last_find_wrapped = false;
        self.find_session = Some(session);
        self.build_find_status(Some(dom), layout_root)
    }

    /// Executes a standard case-insensitive Unicode Find-in-Page search for `pattern`.
    pub fn find_simple(
        &mut self,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
        pattern: &str,
    ) -> FindStatusView {
        self.find_in_page(dom, layout_root, FindQuery::literal(pattern))
    }

    /// Advances to the next Find-in-Page match (wrapping around if configured).
    pub fn find_next(
        &mut self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> Option<(FindStepResult, FindStatusView)> {
        let step = self.find_session.as_mut()?.find_next();
        self.last_find_wrapped = step.wrapped;
        let status = self.build_find_status(dom, layout_root);
        Some((step, status))
    }

    /// Moves to the previous Find-in-Page match (wrapping around if configured).
    pub fn find_prev(
        &mut self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> Option<(FindStepResult, FindStatusView)> {
        let step = self.find_session.as_mut()?.find_prev();
        self.last_find_wrapped = step.wrapped;
        let status = self.build_find_status(dom, layout_root);
        Some((step, status))
    }

    /// Jumps directly to match `index` (clamped to valid bounds).
    pub fn find_jump_to(
        &mut self,
        index: usize,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> Option<FindStatusView> {
        let _ = self.find_session.as_mut()?.jump_to(index);
        self.last_find_wrapped = false;
        Some(self.build_find_status(dom, layout_root))
    }

    /// Re-runs the active Find-in-Page query automatically if `dom` has been mutated since
    /// the last search, preserving the active match index when possible.
    pub fn refresh_find_if_stale(
        &mut self,
        dom: &DomTree,
        layout_root: Option<&LayoutBox>,
    ) -> Option<FindStatusView> {
        let (is_stale, prev_query, prev_idx) = {
            let sess = self.find_session.as_ref()?;
            (sess.is_stale(dom), sess.query.clone(), sess.active_index)
        };
        if is_stale {
            let mut next_sess = self.find_engine.search(dom, prev_query);
            if let Some(idx) = prev_idx
                && !next_sess.matches.is_empty()
            {
                let _ = next_sess.jump_to(idx);
            }
            self.find_session = Some(next_sess);
        }
        Some(self.build_find_status(Some(dom), layout_root))
    }

    /// Clears the active Find-in-Page session and all highlights.
    pub fn clear_find(&mut self) {
        self.find_session = None;
        self.last_find_wrapped = false;
    }

    /// Returns the current Find-in-Page status and highlight rectangles, if a session is active.
    pub fn current_find_status(
        &self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> Option<FindStatusView> {
        self.find_session.as_ref()?;
        Some(self.build_find_status(dom, layout_root))
    }

    /// Returns the primary highlight rectangle for the active match (used for scroll-into-view).
    pub fn active_find_highlight_rect(
        &self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> Option<FindHighlightRect> {
        let status = self.current_find_status(dom, layout_root)?;
        status.highlight_rects.into_iter().find(|r| r.is_active)
    }

    /// Returns the deduplicated recent Find-in-Page query history (most recent first).
    pub fn recent_find_queries(&self) -> Vec<String> {
        self.recent_find_queries.iter().cloned().collect()
    }

    /// Resets per-document UX state (Reader Mode and Find-in-Page) on top-level navigation.
    /// Active downloads are intentionally preserved across navigations.
    pub fn on_navigation_reset(&mut self) {
        self.exit_reader_mode();
        self.clear_find();
    }

    /// Returns aggregate telemetry for Downloads, Reader Mode, and Find-in-Page.
    pub fn stats(&self) -> DownloadsReaderFindStats {
        DownloadsReaderFindStats {
            downloads: self.downloads_stats(),
            reader_mode_active: self.active_reader_doc.is_some(),
            reader_theme: self.reader_prefs.theme,
            reader_font_size_px: self.reader_prefs.font_size_px,
            reader_extractions_succeeded: self.reader_extractions_succeeded,
            reader_extractions_failed: self.reader_extractions_failed,
            find_active: self.find_session.is_some(),
            find_total_matches: self
                .find_session
                .as_ref()
                .map(FindSession::total_matches)
                .unwrap_or(0),
            find_active_index: self.find_session.as_ref().and_then(|s| s.active_index),
            total_find_searches: self.total_find_searches,
        }
    }

    fn record_recent_find_query(&mut self, pattern: &str) {
        self.recent_find_queries.retain(|q| q != pattern);
        self.recent_find_queries.push_front(pattern.to_string());
        let cap = self.config.max_recent_find_queries.max(1);
        while self.recent_find_queries.len() > cap {
            self.recent_find_queries.pop_back();
        }
    }

    fn build_find_status(
        &self,
        dom: Option<&DomTree>,
        layout_root: Option<&LayoutBox>,
    ) -> FindStatusView {
        let Some(ref sess) = self.find_session else {
            return FindStatusView {
                pattern: String::new(),
                case_sensitive: false,
                whole_word: false,
                wildcard: false,
                total_matches: 0,
                active_index: None,
                active_ordinal: 0,
                wrapped: false,
                is_stale: false,
                active_snippet: None,
                highlight_rects: Vec::new(),
                scrollbar_tick_positions: Vec::new(),
            };
        };

        let is_stale = dom.map(|d| sess.is_stale(d)).unwrap_or(false);
        let (highlight_rects, scrollbar_tick_positions) = match layout_root {
            Some(root) => compute_find_highlight_rects(sess, root),
            None => (Vec::new(), Vec::new()),
        };

        let active_ordinal = match sess.active_index {
            Some(idx) if !sess.matches.is_empty() => idx + 1,
            _ => 0,
        };

        FindStatusView {
            pattern: sess.query.pattern.clone(),
            case_sensitive: sess.query.case_sensitive,
            whole_word: sess.query.whole_word,
            wildcard: sess.query.wildcard,
            total_matches: sess.total_matches(),
            active_index: sess.active_index,
            active_ordinal,
            wrapped: self.last_find_wrapped,
            is_stale,
            active_snippet: sess.active_match().map(|m| m.snippet.clone()),
            highlight_rects,
            scrollbar_tick_positions,
        }
    }
}

/// Builds a self-contained HTML5 Reader Mode document and heading outline from a [`ReaderDocument`].
fn build_reader_rendered_document(
    document: ReaderDocument,
    preferences: ReaderPreferences,
) -> ReaderRenderedDocument {
    let prefs = preferences.clamped();
    let generated_css = prefs.to_css();
    let outline_headings = extract_reader_headings(&document.content_html);

    let mut meta_parts = Vec::new();
    if prefs.show_byline
        && let Some(ref byline) = document.byline
        && !byline.trim().is_empty()
    {
        meta_parts.push(format!(
            "<span class=\"reader-byline\">{}</span>",
            escape_html(byline)
        ));
    }
    if let Some(ref site) = document.site_name
        && !site.trim().is_empty()
    {
        meta_parts.push(format!(
            "<span class=\"reader-site\">{}</span>",
            escape_html(site)
        ));
    }
    if let Some(ref published) = document.published_time
        && !published.trim().is_empty()
    {
        meta_parts.push(format!(
            "<time class=\"reader-date\">{}</time>",
            escape_html(published)
        ));
    }
    if prefs.show_reading_time {
        meta_parts.push(format!(
            "<span class=\"reader-time\">{} ({} words)</span>",
            escape_html(&document.reading_time.label),
            document.reading_time.word_count
        ));
    }

    let escaped_title = escape_html(&document.title);
    let mut rendered_html = String::with_capacity(document.content_html.len() + generated_css.len() + 512);
    let _ = write!(
        rendered_html,
        concat!(
            "<!DOCTYPE html>\n",
            "<html lang=\"en\" data-reader-theme=\"{theme}\">\n",
            "<head>\n",
            "<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<title>{title}</title>\n",
            "<style>\n{css}</style>\n",
            "</head>\n",
            "<body>\n",
            "<main class=\"nirvana-reader\">\n",
            "<header class=\"reader-header\">\n",
            "<h1>{title}</h1>\n",
            "<div class=\"reader-meta\">{meta}</div>\n",
            "</header>\n",
            "<article class=\"reader-body\">\n{body}\n</article>\n",
            "</main>\n",
            "</body>\n",
            "</html>\n",
        ),
        theme = prefs.theme.as_str(),
        title = escaped_title,
        css = generated_css,
        meta = meta_parts.join(" "),
        body = document.content_html,
    );

    ReaderRenderedDocument {
        document,
        preferences: prefs,
        generated_css,
        rendered_html,
        outline_headings,
    }
}

/// Extracts `<h1>`..`<h6>` headings from sanitized Reader Mode HTML for a table-of-contents outline.
fn extract_reader_headings(html: &str) -> Vec<ReaderHeading> {
    let mut headings = Vec::new();
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut cursor = 0usize;

    while cursor + 4 < bytes.len() {
        let Some(rel_lt) = lower[cursor..].find('<') else {
            break;
        };
        let tag_start = cursor + rel_lt;
        if tag_start + 3 >= bytes.len() {
            break;
        }
        let b1 = bytes[tag_start + 1];
        let b2 = bytes[tag_start + 2];
        if b1 == b'h' && (b'1'..=b'6').contains(&b2) {
            let level = b2 - b'0';
            let after_name = tag_start + 3;
            let valid_delim = bytes
                .get(after_name)
                .map(|&b| b == b'>' || b.is_ascii_whitespace())
                .unwrap_or(false);
            if valid_delim
                && let Some(rel_gt) = lower[after_name..].find('>')
            {
                let content_start = after_name + rel_gt + 1;
                let close_tag = format!("</h{level}>");
                if let Some(rel_close) = lower[content_start..].find(&close_tag) {
                    let raw_inner = &html[content_start..content_start + rel_close];
                    let clean = strip_inline_html_tags(raw_inner);
                    if !clean.is_empty() {
                        headings.push(ReaderHeading { level, text: clean });
                    }
                    cursor = content_start + rel_close + close_tag.len();
                    continue;
                }
            }
        }
        cursor = tag_start + 1;
    }

    headings
}

/// Strips inline HTML tags from a heading inner slice and collapses whitespace.
fn strip_inline_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut last_was_space = true;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => {
                if c.is_whitespace() {
                    if !last_was_space {
                        out.push(' ');
                        last_was_space = true;
                    }
                } else {
                    out.push(c);
                    last_was_space = false;
                }
            }
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Computes proportional layout highlight rectangles and normalized vertical scrollbar tick
/// positions for every match in `session` against `layout_root`.
fn compute_find_highlight_rects(
    session: &FindSession,
    layout_root: &LayoutBox,
) -> (Vec<FindHighlightRect>, Vec<f32>) {
    let doc_height = layout_root.dimensions.content.height().max(1.0);
    let mut rects = Vec::with_capacity(session.matches.len());
    let mut ticks = Vec::with_capacity(session.matches.len());

    for m in &session.matches {
        let is_active = session.active_index == Some(m.match_index);
        let mut pushed_for_match = false;
        for span in &m.spans {
            if let Some(lbox) = find_layout_box_for_node(layout_root, span.node_id) {
                let content = lbox.dimensions.content;
                let total_bytes = lbox
                    .text_content
                    .as_deref()
                    .map(|t| t.len())
                    .unwrap_or(0)
                    .max(span.byte_end)
                    .max(1);
                let start_ratio = (span.byte_start as f32 / total_bytes as f32).clamp(0.0, 1.0);
                let end_ratio = (span.byte_end as f32 / total_bytes as f32).clamp(start_ratio, 1.0);
                let seg_x = content.x() + content.width() * start_ratio;
                let seg_w = (content.width() * (end_ratio - start_ratio)).max(4.0);
                let seg_h = content.height().max(12.0);
                rects.push(FindHighlightRect {
                    x: seg_x,
                    y: content.y(),
                    width: seg_w,
                    height: seg_h,
                    node_id: span.node_id,
                    match_index: m.match_index,
                    is_active,
                });
                if !pushed_for_match {
                    let tick = (content.y() / doc_height).clamp(0.0, 1.0);
                    ticks.push(tick);
                    pushed_for_match = true;
                }
            }
        }
        // Fallback when text nodes are folded into a parent element layout box.
        if !pushed_for_match
            && let Some(fallback_rect) = find_text_match_fallback_box(layout_root, m, is_active) {
                let tick = (fallback_rect.y / doc_height).clamp(0.0, 1.0);
                ticks.push(tick);
                rects.push(fallback_rect);
            }
    }

    (rects, ticks)
}

/// Searches `layout_root` recursively for any box whose `text_content` contains `m.matched_text`
/// when direct `NodeId` lookup did not match an inline text layout box.
fn find_text_match_fallback_box(
    root: &LayoutBox,
    m: &FindMatch,
    is_active: bool,
) -> Option<FindHighlightRect> {
    let matches_target_or_anon = match root.box_type {
        nirvana_layout::BoxType::AnonymousBlock => true,
        nirvana_layout::BoxType::BlockNode(id) | nirvana_layout::BoxType::InlineNode(id) => {
            id == m.node_id
        }
        nirvana_layout::BoxType::PseudoElement { .. } => false,
    };
    if matches_target_or_anon
        && let Some(ref txt) = root.text_content
        && !m.matched_text.is_empty()
        && let Some(pos) = txt.find(&m.matched_text)
    {
        let total = txt.len().max(1) as f32;
        let start_ratio = (pos as f32 / total).clamp(0.0, 1.0);
        let end_ratio = ((pos + m.matched_text.len()) as f32 / total).clamp(start_ratio, 1.0);
        let c = root.dimensions.content;
        return Some(FindHighlightRect {
            x: c.x() + c.width() * start_ratio,
            y: c.y(),
            width: (c.width() * (end_ratio - start_ratio)).max(4.0),
            height: c.height().max(12.0),
            node_id: m.node_id,
            match_index: m.match_index,
            is_active,
        });
    }
    for child in &root.children {
        if let Some(found) = find_text_match_fallback_box(child, m, is_active) {
            return Some(found);
        }
    }
    None
}

// ============================================================================
// SECTION 4: Unified BrowserUxBridge Coordinator
// ============================================================================

/// Configuration for the unified [`BrowserUxBridge`] embedded in `NirvanaEngine`.
#[derive(Debug, Clone, Default)]
pub struct BrowserUxBridgeConfig {
    pub devtools: DevToolsBridgeConfig,
    pub isolation: TabIsolationConfig,
    pub ux: DownloadsReaderFindConfig,
    pub audit_ring_capacity: usize,
}

/// Complete cross-subsystem telemetry snapshot returned by [`BrowserUxBridge::snapshot_stats`].
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserUxStats {
    pub devtools: DevToolsStats,
    pub isolation: TabIsolationStats,
    pub ux: DownloadsReaderFindStats,
    pub navigation_count: u64,
    pub audit_event_count: usize,
    pub current_url: Option<String>,
    pub current_title: Option<String>,
}

impl BrowserUxStats {
    /// Serializes the full UX bridge telemetry snapshot into a [`JsonValue`].
    pub fn to_json(&self) -> JsonValue {
        let mut b = JsonObjectBuilder::new()
            .field("devtools", self.devtools.to_json())
            .field("isolation", self.isolation.to_json())
            .field("ux", self.ux.to_json())
            .field("navigationCount", self.navigation_count)
            .field("auditEventCount", self.audit_event_count);
        if let Some(ref url) = self.current_url {
            b = b.field("currentUrl", url.as_str());
        }
        if let Some(ref title) = self.current_title {
            b = b.field("currentTitle", title.as_str());
        }
        b.build()
    }
}

/// Unified Phase 5/10 Browser UX Coordinator embedded directly by `NirvanaEngine`.
///
/// Combines:
/// - `I-11` [`DevToolsBridge`] (`devtools`)
/// - `I-12` / `K-06` / `S-19` [`TabIsolationBridge`] (`isolation`)
/// - `I-13` [`DownloadsReaderFindBridge`] (`ux`)
/// - Bounded diagnostic [`UxAuditRing`] telemetry
pub struct BrowserUxBridge {
    pub devtools: DevToolsBridge,
    pub isolation: TabIsolationBridge,
    pub ux: DownloadsReaderFindBridge,
    audit_log: UxAuditRing,
    navigation_count: u64,
    current_url: Option<String>,
    current_title: Option<String>,
}

impl std::fmt::Debug for BrowserUxBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserUxBridge")
            .field("navigation_count", &self.navigation_count)
            .field("current_url", &self.current_url)
            .field("current_title", &self.current_title)
            .finish()
    }
}

impl Default for BrowserUxBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// A download to retry and the request headers to resend with it.
pub type DownloadRetry = (DownloadId, Vec<(String, String)>);

impl BrowserUxBridge {
    /// Creates a new [`BrowserUxBridge`] with default production configurations.
    pub fn new() -> Self {
        Self::with_config(BrowserUxBridgeConfig::default())
    }

    /// Creates a new [`BrowserUxBridge`] with explicit per-subsystem configurations.
    pub fn with_config(config: BrowserUxBridgeConfig) -> Self {
        let audit_cap = if config.audit_ring_capacity == 0 {
            512
        } else {
            config.audit_ring_capacity
        };
        Self {
            devtools: DevToolsBridge::new(config.devtools),
            isolation: TabIsolationBridge::new(config.isolation),
            ux: DownloadsReaderFindBridge::new(config.ux),
            audit_log: UxAuditRing::new(audit_cap),
            navigation_count: 0,
            current_url: None,
            current_title: None,
        }
    }

    /// Resets per-document state across DevTools, Reader Mode, and Find-in-Page whenever
    /// the active tab commits a new top-level navigation.
    ///
    /// Downloads and multi-process tab isolation state are preserved across navigations.
    pub fn on_navigation_reset(&mut self, new_url: &str, now_ms: u64) {
        self.navigation_count = self.navigation_count.saturating_add(1);
        self.current_url = Some(new_url.to_string());
        self.devtools.set_clock_ms(now_ms as f64);
        self.devtools.on_navigation_reset(new_url);
        self.ux.on_navigation_reset();
        self.audit_log.record(
            now_ms,
            UxAuditCategory::Navigation,
            "navigation_reset",
            format!("url={new_url}"),
        );
    }

    /// Updates the current document title across DevTools discovery and the active tab record.
    pub fn on_title_changed(&mut self, title: &str, now_ms: u64) {
        self.current_title = Some(title.to_string());
        let url = self
            .current_url
            .clone()
            .unwrap_or_else(|| "about:blank".to_string());
        self.devtools.set_page_metadata(url, title);
        if let Some(active_tab) = self.isolation.active_tab_id()
            && let Some(rec) = self.isolation.tab(active_tab)
        {
            let sx = rec.scroll_x;
            let sy = rec.scroll_y;
            let zoom = rec.zoom_level;
            let _ = self.isolation.update_tab_view_state(
                active_tab,
                Some(title.to_string()),
                sx,
                sy,
                zoom,
            );
        }
        self.audit_log.record(
            now_ms,
            UxAuditCategory::Navigation,
            "title_changed",
            title.to_string(),
        );
    }

    /// Periodic tick driving watchdog heartbeats, `S-19` background-tab freeze/thaw sweeps,
    /// and scheduled download auto-retries.
    pub fn tick(&mut self, now_ms: u64) -> (IsolationTickOutcome, Vec<DownloadRetry>) {
        self.devtools.set_clock_ms(now_ms as f64);
        let iso_outcome = self.isolation.tick(now_ms);
        for action in &iso_outcome.lifecycle.frozen_actions {
            self.audit_log.record(
                now_ms,
                UxAuditCategory::TabLifecycle,
                "s19_tab_frozen",
                format!(
                    "tab={},reclaimedBytes={}",
                    action.tab_id, action.released_cache_bytes
                ),
            );
        }
        for &killed_pid in &iso_outcome.watchdog.watchdog_killed {
            self.audit_log.record(
                now_ms,
                UxAuditCategory::CrashRecovery,
                "watchdog_killed",
                format!("process={killed_pid}"),
            );
        }
        let retried = self.ux.poll_scheduled_retries(now_ms);
        for (dl_id, _) in &retried {
            self.audit_log.record(
                now_ms,
                UxAuditCategory::Downloads,
                "auto_retry_promoted",
                format!("download={dl_id}"),
            );
        }
        (iso_outcome, retried)
    }

    /// Propagates OS memory pressure notifications to the `S-19` tab freeze/discard engine
    /// and logs the reclaimed cache footprint in the audit ring.
    pub fn handle_memory_pressure(
        &mut self,
        level: MemoryPressureLevel,
        now_ms: u64,
    ) -> MemoryPressureReport {
        let report = self.isolation.handle_memory_pressure(level, now_ms);
        self.audit_log.record(
            now_ms,
            UxAuditCategory::TabLifecycle,
            "memory_pressure",
            format!(
                "level={},frozen={},discarded={},reclaimedBytes={}",
                level.as_str(),
                report.frozen_actions.len(),
                report.discarded_tabs.len(),
                report.total_reclaimed_bytes
            ),
        );
        report
    }

    /// Returns a unified telemetry snapshot across DevTools, Tab Isolation, S-19 Lifecycle,
    /// Downloads, Reader Mode, and Find-in-Page.
    pub fn snapshot_stats(&self) -> BrowserUxStats {
        BrowserUxStats {
            devtools: self.devtools.stats(),
            isolation: self.isolation.stats(),
            ux: self.ux.stats(),
            navigation_count: self.navigation_count,
            audit_event_count: self.audit_log.len(),
            current_url: self.current_url.clone(),
            current_title: self.current_title.clone(),
        }
    }

    /// Serializes [`Self::snapshot_stats`] into a [`JsonValue`].
    pub fn snapshot_stats_json(&self) -> JsonValue {
        self.snapshot_stats().to_json()
    }

    /// Returns an immutable reference to the diagnostic [`UxAuditRing`].
    pub fn audit_log(&self) -> &UxAuditRing {
        &self.audit_log
    }

    /// Returns a mutable reference to the diagnostic [`UxAuditRing`].
    pub fn audit_log_mut(&mut self) -> &mut UxAuditRing {
        &mut self.audit_log
    }
}
