//! Multi-Process Tab Sandbox, Site Isolation & Crash Recovery Coordinator.
//!
//! This module implements the browser-side process supervision layer:
//! - **Site Isolation (`SiteOrigin` & `SiteInstance`)**: Enforces origin-to-process
//!   affinity using `nirvana_url::Url` parsing and eTLD+1 registrable domain
//!   grouping (or strict origin isolation), isolating privileged `nirvana://`
//!   internal pages and opaque origins (`data:`, `blob:`, `about:`).
//! - **Tab Process Lifecycle (`TabProcessState`)**: Tracks every renderer process
//!   through `Spawning -> Running -> Unresponsive -> Crashed -> Restarting -> Terminated`
//!   with an auditable transition log and per-process [`SandboxCapabilities`] and
//!   [`ResourceLimits`].
//! - **Watchdog Heartbeat Supervisor**: Emits `Ping` heartbeats, tracks RTT EWMA
//!   from `Pong` replies, detects hung renderers (`Unresponsive`), and escalates
//!   prolonged hangs to `Crashed(CrashSignal::WatchdogTimeout)`.
//! - **Automatic Tab Crash Recovery (`CrashSnapshot`)**: Preserves URL, full
//!   back/forward history stack, scroll offset, zoom level, and non-sensitive
//!   form input drafts across crashes, guarded by exponential-backoff
//!   crash-loop protection (`CrashLoopPolicy`) and a Sad-Tab circuit breaker.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use nirvana_url::Url;

use crate::protocol::{
    BrowserEndpoint, BrowserToRenderer, CrashDumpInfo, CrashSignal, ProcessId, RendererEndpoint,
    TabId, TileRingBuffer, TileRingConfig, create_browser_renderer_channel,
};

// ============================================================================
// Site Isolation & Origin Affinity
// ============================================================================

/// Unique identifier for a site isolation boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SiteInstanceId(pub u64);

impl fmt::Display for SiteInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SiteInstance({})", self.0)
    }
}

/// Process-isolation granularity policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsolationMode {
    /// Isolates tabs by `(scheme, eTLD+1)` site boundary (Chromium-style Site Isolation).
    #[default]
    SitePerProcess,
    /// Isolates tabs strictly by exact `(scheme, host, port)` origin.
    StrictOrigin,
    /// Consolidates non-privileged web content into a shared renderer process (low-RAM mode).
    SingleProcessFallback,
}

/// Canonicalized origin or site key derived from a URL.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SiteOrigin {
    /// Standard tuple origin: `(scheme, host, port)`.
    Tuple {
        scheme: String,
        host: String,
        port: u16,
    },
    /// Privileged internal browser UI page (e.g. `nirvana://settings`).
    Internal { page: String },
    /// Local filesystem document (`file://`).
    File,
    /// Opaque unique origin (`about:blank`, `data:`, `blob:`, or unparseable URL).
    Opaque { id: u64, scheme: String },
}

impl SiteOrigin {
    /// Parses a URL string into a canonical [`SiteOrigin`].
    ///
    /// Opaque origins receive `opaque_nonce` so two unrelated `data:` or
    /// `about:blank` documents do not inadvertently share a process.
    pub fn from_url(raw_url: &str, opaque_nonce: u64) -> Self {
        let Ok(url) = Url::parse(raw_url) else {
            return Self::Opaque {
                id: opaque_nonce,
                scheme: "invalid".to_string(),
            };
        };
        let scheme = url.scheme().to_ascii_lowercase();
        match scheme.as_str() {
            "nirvana" => {
                let page = url
                    .host()
                    .unwrap_or(url.path().trim_start_matches('/'))
                    .to_ascii_lowercase();
                Self::Internal { page }
            }
            "file" => Self::File,
            "about" | "data" | "blob" | "javascript" => Self::Opaque {
                id: opaque_nonce,
                scheme,
            },
            _ => {
                if let Some(host) = url.host() {
                    let port = url.port();
                    Self::Tuple {
                        scheme,
                        host: host.to_ascii_lowercase(),
                        port,
                    }
                } else {
                    Self::Opaque {
                        id: opaque_nonce,
                        scheme,
                    }
                }
            }
        }
    }

    /// Computes the process-affinity site key under the given [`IsolationMode`].
    pub fn site_key(&self, mode: IsolationMode) -> String {
        match self {
            Self::Internal { page } => format!("internal://{}", page),
            Self::File => "file://local".to_string(),
            Self::Opaque { id, scheme } => format!("opaque:{}:{}", scheme, id),
            Self::Tuple { scheme, host, port } => match mode {
                IsolationMode::StrictOrigin => format!("{}://{}:{}", scheme, host, port),
                IsolationMode::SitePerProcess => {
                    let reg = registrable_domain(host);
                    format!("{}://{}", scheme, reg)
                }
                IsolationMode::SingleProcessFallback => "shared-web-process".to_string(),
            },
        }
    }

    /// Returns `true` if this origin represents a privileged internal browser page.
    pub fn is_internal(&self) -> bool {
        matches!(self, Self::Internal { .. })
    }

    /// Returns `true` if this origin is opaque (unique per navigation).
    pub fn is_opaque(&self) -> bool {
        matches!(self, Self::Opaque { .. })
    }
}

impl fmt::Display for SiteOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tuple { scheme, host, port } => write!(f, "{}://{}:{}", scheme, host, port),
            Self::Internal { page } => write!(f, "nirvana://{}", page),
            Self::File => write!(f, "file://"),
            Self::Opaque { id, scheme } => write!(f, "opaque:{}:#{}", scheme, id),
        }
    }
}

/// Common multi-label public suffixes for accurate eTLD+1 extraction without
/// requiring an external Public Suffix List crate.
const MULTI_LABEL_PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk",
    "org.uk",
    "gov.uk",
    "ac.uk",
    "me.uk",
    "net.uk",
    "com.au",
    "net.au",
    "org.au",
    "edu.au",
    "gov.au",
    "co.jp",
    "ne.jp",
    "or.jp",
    "go.jp",
    "ac.jp",
    "co.in",
    "net.in",
    "org.in",
    "gov.in",
    "ac.in",
    "com.br",
    "org.br",
    "gov.br",
    "net.br",
    "com.cn",
    "net.cn",
    "org.cn",
    "gov.cn",
    "edu.cn",
    "co.nz",
    "org.nz",
    "govt.nz",
    "co.za",
    "org.za",
    "gov.za",
    "co.kr",
    "or.kr",
    "go.kr",
    "com.sg",
    "org.sg",
    "gov.sg",
    "com.mx",
    "org.mx",
    "gob.mx",
    "com.tr",
    "org.tr",
    "gov.tr",
    "co.il",
    "org.il",
    "gov.il",
    "github.io",
    "pages.dev",
    "vercel.app",
    "netlify.app",
    "herokuapp.com",
];

/// Computes the registrable eTLD+1 domain for a normalized lowercase hostname.
///
/// IP literals (IPv4 / bracketed IPv6) and `localhost` are returned unchanged.
pub fn registrable_domain(host: &str) -> String {
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty()
        || trimmed == "localhost"
        || trimmed.starts_with('[')
        || trimmed.parse::<std::net::Ipv4Addr>().is_ok()
    {
        return trimmed.to_string();
    }

    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() <= 2 {
        return trimmed.to_string();
    }

    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if MULTI_LABEL_PUBLIC_SUFFIXES.contains(&last_two.as_str()) {
        if labels.len() >= 3 {
            return format!("{}.{}", labels[labels.len() - 3], last_two);
        }
        return trimmed.to_string();
    }

    last_two
}

// ============================================================================
// Sandbox Capabilities & Resource Limits
// ============================================================================

/// Explicit sandbox capability bitmask granted to a renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SandboxCapabilities(pub u32);

impl SandboxCapabilities {
    pub const NONE: Self = Self(0);
    pub const ALLOW_NETWORK_PROXY: Self = Self(1 << 0);
    pub const ALLOW_ORIGIN_STORAGE: Self = Self(1 << 1);
    pub const ALLOW_GPU_COMPOSITOR: Self = Self(1 << 2);
    pub const ALLOW_WASM_EXEC: Self = Self(1 << 3);
    pub const ALLOW_CLIPBOARD_READ: Self = Self(1 << 4);
    pub const ALLOW_CLIPBOARD_WRITE: Self = Self(1 << 5);
    pub const ALLOW_MEDIA_PLAYBACK: Self = Self(1 << 6);
    pub const ALLOW_DOWNLOADS: Self = Self(1 << 7);
    pub const PRIVILEGED_INTERNAL: Self = Self(1 << 15);

    /// Default locked-down capability set for ordinary untrusted web origins.
    pub const fn default_web() -> Self {
        Self(
            Self::ALLOW_NETWORK_PROXY.0
                | Self::ALLOW_ORIGIN_STORAGE.0
                | Self::ALLOW_GPU_COMPOSITOR.0
                | Self::ALLOW_WASM_EXEC.0
                | Self::ALLOW_MEDIA_PLAYBACK.0
                | Self::ALLOW_DOWNLOADS.0,
        )
    }

    /// Minimal capability set for opaque (`data:`, `about:blank`) sandboxes.
    pub const fn opaque_sandbox() -> Self {
        Self(Self::ALLOW_GPU_COMPOSITOR.0)
    }

    /// Privileged capability set for trusted `nirvana://` internal pages.
    pub const fn internal_privileged() -> Self {
        Self(Self::default_web().0 | Self::PRIVILEGED_INTERNAL.0)
    }

    #[inline]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    #[inline]
    pub const fn with(self, flag: Self) -> Self {
        Self(self.0 | flag.0)
    }

    #[inline]
    pub const fn without(self, flag: Self) -> Self {
        Self(self.0 & !flag.0)
    }
}

/// Per-process resource quotas enforced by the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Soft/hard heap ceiling before OOM intervention (default 512 MiB).
    pub max_memory_bytes: u64,
    /// Maximum number of tabs that may share one renderer process (default 6).
    pub max_tabs_per_process: usize,
    /// Bounded IPC channel frame capacity (default 128).
    pub ipc_channel_capacity: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 512 * 1024 * 1024,
            max_tabs_per_process: 6,
            ipc_channel_capacity: 128,
        }
    }
}

/// Site isolation instance binding an origin/site key to a renderer process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteInstance {
    pub id: SiteInstanceId,
    pub origin: SiteOrigin,
    pub site_key: String,
    pub process_id: ProcessId,
    pub attached_tabs: BTreeSet<TabId>,
    pub cross_origin_isolated: bool,
    pub capabilities: SandboxCapabilities,
}

impl SiteInstance {
    pub fn tab_count(&self) -> usize {
        self.attached_tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.attached_tabs.is_empty()
    }
}

// ============================================================================
// Process Lifecycle State Machine & Watchdog
// ============================================================================

/// Lifecycle state of a sandboxed tab renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabProcessState {
    Spawning,
    Running,
    Unresponsive,
    Crashed,
    Restarting,
    Terminated,
}

impl TabProcessState {
    /// Returns `true` if a state transition `self -> next` is valid.
    pub const fn can_transition_to(self, next: Self) -> bool {
        match (self, next) {
            (Self::Spawning, Self::Running | Self::Crashed | Self::Terminated) => true,
            (
                Self::Running,
                Self::Unresponsive | Self::Crashed | Self::Restarting | Self::Terminated,
            ) => true,
            (
                Self::Unresponsive,
                Self::Running | Self::Crashed | Self::Restarting | Self::Terminated,
            ) => true,
            (Self::Crashed, Self::Restarting | Self::Terminated) => true,
            (Self::Restarting, Self::Spawning | Self::Running | Self::Crashed | Self::Terminated) => {
                true
            }
            (Self::Terminated, _) => false,
            _ => false,
        }
    }

    pub const fn is_alive(self) -> bool {
        matches!(self, Self::Spawning | Self::Running | Self::Unresponsive)
    }
}

/// Audit record of a process state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStateTransition {
    pub from: TabProcessState,
    pub to: TabProcessState,
    pub timestamp_ms: u64,
    pub reason: String,
}

/// Watchdog heartbeat configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchdogConfig {
    /// Interval between consecutive `Ping` heartbeats (default 2,000 ms).
    pub heartbeat_interval_ms: u64,
    /// Time without a matching `Pong` before marking `Unresponsive` (default 5,000 ms).
    pub unresponsive_threshold_ms: u64,
    /// Total elapsed silence before killing as `WatchdogTimeout` (default 15,000 ms).
    pub kill_timeout_ms: u64,
    /// Maximum time allowed in `Spawning` before startup timeout (default 10,000 ms).
    pub spawn_timeout_ms: u64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_ms: 2_000,
            unresponsive_threshold_ms: 5_000,
            kill_timeout_ms: 15_000,
            spawn_timeout_ms: 10_000,
        }
    }
}

/// Per-process heartbeat tracking state.
#[derive(Debug, Clone)]
pub struct WatchdogState {
    pub last_ping_sent_ms: Option<u64>,
    pub pending_nonce: Option<u64>,
    pub last_pong_received_ms: u64,
    pub missed_heartbeats: u32,
    pub rtt_ewma_ms: f64,
    pub total_pings: u64,
    pub total_pongs: u64,
}

impl WatchdogState {
    fn new(now_ms: u64) -> Self {
        Self {
            last_ping_sent_ms: None,
            pending_nonce: None,
            last_pong_received_ms: now_ms,
            missed_heartbeats: 0,
            rtt_ewma_ms: 0.0,
            total_pings: 0,
            total_pongs: 0,
        }
    }

    fn record_ping(&mut self, nonce: u64, now_ms: u64) {
        self.pending_nonce = Some(nonce);
        self.last_ping_sent_ms = Some(now_ms);
        self.total_pings += 1;
    }

    fn record_pong(&mut self, nonce: u64, now_ms: u64) -> bool {
        if self.pending_nonce != Some(nonce) {
            return false;
        }
        if let Some(sent_ms) = self.last_ping_sent_ms {
            let rtt = now_ms.saturating_sub(sent_ms) as f64;
            if self.total_pongs == 0 {
                self.rtt_ewma_ms = rtt;
            } else {
                self.rtt_ewma_ms = 0.25 * rtt + 0.75 * self.rtt_ewma_ms;
            }
        }
        self.pending_nonce = None;
        self.last_pong_received_ms = now_ms;
        self.missed_heartbeats = 0;
        self.total_pongs += 1;
        true
    }
}

// ============================================================================
// Crash Snapshots, Form Drafts & Crash-Loop Protection
// ============================================================================

/// A single entry in a tab's back/forward navigation history stack.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub timestamp_ms: u64,
}

/// Preserved user form input draft captured prior to a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormDraft {
    pub element_selector: String,
    pub field_name: String,
    pub value: String,
    pub redacted: bool,
}

impl FormDraft {
    /// Creates a new form draft, automatically redacting sensitive credential fields
    /// (password, CVV, credit card, SSN, token) so secrets are never cached in snapshots.
    pub fn new_sanitized(
        element_selector: impl Into<String>,
        field_name: impl Into<String>,
        value: impl Into<String>,
        is_password_input: bool,
    ) -> Self {
        let name = field_name.into();
        let lower = name.to_ascii_lowercase();
        let sensitive = is_password_input
            || lower.contains("password")
            || lower.contains("passwd")
            || lower.contains("secret")
            || lower.contains("cvv")
            || lower.contains("cvc")
            || lower.contains("ssn")
            || lower.contains("token")
            || lower.contains("cardnumber")
            || lower.contains("card_number");

        if sensitive {
            Self {
                element_selector: element_selector.into(),
                field_name: name,
                value: String::new(),
                redacted: true,
            }
        } else {
            Self {
                element_selector: element_selector.into(),
                field_name: name,
                value: value.into(),
                redacted: false,
            }
        }
    }
}

/// Full recoverable state snapshot captured when a tab's renderer crashes.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashSnapshot {
    pub tab_id: TabId,
    pub crashed_process_id: ProcessId,
    pub current_url: String,
    pub title: String,
    pub history_stack: Vec<HistoryEntry>,
    pub history_index: usize,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom_level: f32,
    pub form_drafts: Vec<FormDraft>,
    pub captured_at_ms: u64,
    pub crash_signal: CrashSignal,
    pub crash_reason: String,
}

/// Exponential-backoff crash-loop protection policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashLoopPolicy {
    /// Sliding window during which consecutive crashes are counted (default 60,000 ms).
    pub window_ms: u64,
    /// Maximum automatic restarts allowed within `window_ms` before quarantining (default 4).
    pub max_crashes_in_window: usize,
    /// Initial backoff delay on the first crash (default 500 ms).
    pub base_backoff_ms: u64,
    /// Maximum backoff cap (default 30,000 ms).
    pub max_backoff_ms: u64,
    /// Healthy uptime after which crash history is cleared (default 120,000 ms).
    pub stability_reset_ms: u64,
}

impl Default for CrashLoopPolicy {
    fn default() -> Self {
        Self {
            window_ms: 60_000,
            max_crashes_in_window: 4,
            base_backoff_ms: 500,
            max_backoff_ms: 30_000,
            stability_reset_ms: 120_000,
        }
    }
}

impl CrashLoopPolicy {
    /// Evaluates whether a tab should be automatically restarted (and after what
    /// exponential backoff delay) or quarantined into a "Sad Tab" state.
    pub fn evaluate(&self, recent_crashes: &[u64], now_ms: u64) -> RecoveryDecision {
        let cutoff = now_ms.saturating_sub(self.window_ms);
        let crashes_in_window = recent_crashes.iter().filter(|&&ts| ts >= cutoff).count();
        if crashes_in_window > self.max_crashes_in_window {
            return RecoveryDecision::SadTabQuarantine {
                crashes_in_window,
                window_ms: self.window_ms,
            };
        }
        let exp = crashes_in_window.saturating_sub(1).min(16) as u32;
        let factor = 1u64.checked_shl(exp).unwrap_or(u64::MAX);
        let delay = self
            .base_backoff_ms
            .saturating_mul(factor)
            .min(self.max_backoff_ms);
        RecoveryDecision::ScheduleRestart {
            attempt: crashes_in_window,
            backoff_ms: delay,
            restart_at_ms: now_ms.saturating_add(delay),
        }
    }
}

/// Decision returned by [`CrashLoopPolicy::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDecision {
    ScheduleRestart {
        attempt: usize,
        backoff_ms: u64,
        restart_at_ms: u64,
    },
    SadTabQuarantine {
        crashes_in_window: usize,
        window_ms: u64,
    },
}

/// Outcome produced when a crashed tab is automatically or manually recovered.
#[derive(Debug, Clone, PartialEq)]
pub struct RecoveryOutcome {
    pub tab_id: TabId,
    pub old_process_id: ProcessId,
    pub new_process_id: ProcessId,
    pub restored_snapshot: CrashSnapshot,
    pub recovered_at_ms: u64,
}

// ============================================================================
// Errors
// ============================================================================

/// Errors returned by [`ProcessManager`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsolationError {
    TabNotFound(TabId),
    ProcessNotFound(ProcessId),
    InvalidStateTransition {
        process_id: ProcessId,
        from: TabProcessState,
        to: TabProcessState,
    },
    NoHistoryAvailable {
        tab_id: TabId,
        delta: i32,
    },
    TabNotQuarantined(TabId),
    TileRingInitFailed(String),
}

impl fmt::Display for IsolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TabNotFound(id) => write!(f, "tab {} not found", id),
            Self::ProcessNotFound(id) => write!(f, "renderer process {} not found", id),
            Self::InvalidStateTransition {
                process_id,
                from,
                to,
            } => write!(
                f,
                "invalid state transition for {}: {:?} -> {:?}",
                process_id, from, to
            ),
            Self::NoHistoryAvailable { tab_id, delta } => {
                write!(f, "no history entry for {} with delta {}", tab_id, delta)
            }
            Self::TabNotQuarantined(id) => write!(f, "tab {} is not quarantined", id),
            Self::TileRingInitFailed(msg) => write!(f, "tile ring init failed: {}", msg),
        }
    }
}

impl std::error::Error for IsolationError {}

// ============================================================================
// Renderer Process & Tab Records
// ============================================================================

/// Browser-side handle and supervision record for a single sandboxed renderer process.
#[derive(Debug)]
pub struct RendererProcess {
    pub id: ProcessId,
    pub site_instance_id: SiteInstanceId,
    pub state: TabProcessState,
    pub capabilities: SandboxCapabilities,
    pub limits: ResourceLimits,
    pub watchdog: WatchdogState,
    pub browser_channel: BrowserEndpoint,
    pub tile_ring: TileRingBuffer,
    pub memory_rss_bytes: u64,
    pub spawned_at_ms: u64,
    pub ready_at_ms: Option<u64>,
    pub transitions: VecDeque<ProcessStateTransition>,
}

impl RendererProcess {
    fn transition(
        &mut self,
        next: TabProcessState,
        now_ms: u64,
        reason: impl Into<String>,
    ) -> Result<(), IsolationError> {
        if self.state == next {
            return Ok(());
        }
        if !self.state.can_transition_to(next) {
            return Err(IsolationError::InvalidStateTransition {
                process_id: self.id,
                from: self.state,
                to: next,
            });
        }
        let from = self.state;
        self.state = next;
        if next == TabProcessState::Running && self.ready_at_ms.is_none() {
            self.ready_at_ms = Some(now_ms);
        }
        if self.transitions.len() >= 64 {
            self.transitions.pop_front();
        }
        self.transitions.push_back(ProcessStateTransition {
            from,
            to: next,
            timestamp_ms: now_ms,
            reason: reason.into(),
        });
        Ok(())
    }
}

/// Browser-side state record for a single open tab.
#[derive(Debug, Clone)]
pub struct TabRecord {
    pub id: TabId,
    pub process_id: ProcessId,
    pub site_instance_id: SiteInstanceId,
    pub current_url: String,
    pub title: String,
    pub history_stack: Vec<HistoryEntry>,
    pub history_index: usize,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom_level: f32,
    pub form_drafts: BTreeMap<String, FormDraft>,
    pub total_crashes: u32,
    pub recent_crash_timestamps: Vec<u64>,
    pub last_healthy_since_ms: u64,
    pub pending_recovery_at_ms: Option<u64>,
    pub last_crash_snapshot: Option<CrashSnapshot>,
    pub is_quarantined: bool,
}

impl TabRecord {
    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history_stack.len()
    }

    fn capture_snapshot(
        &self,
        now_ms: u64,
        signal: CrashSignal,
        reason: String,
    ) -> CrashSnapshot {
        let mut history = self.history_stack.clone();
        if let Some(entry) = history.get_mut(self.history_index) {
            entry.scroll_x = self.scroll_x;
            entry.scroll_y = self.scroll_y;
            entry.title = self.title.clone();
        }
        CrashSnapshot {
            tab_id: self.id,
            crashed_process_id: self.process_id,
            current_url: self.current_url.clone(),
            title: self.title.clone(),
            history_stack: history,
            history_index: self.history_index,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            zoom_level: self.zoom_level,
            form_drafts: self.form_drafts.values().cloned().collect(),
            captured_at_ms: now_ms,
            crash_signal: signal,
            crash_reason: reason,
        }
    }
}

/// Result of opening or navigating a tab, including any newly spawned renderer endpoint.
pub struct TabAttachResult {
    pub tab_id: TabId,
    pub process_id: ProcessId,
    pub site_instance_id: SiteInstanceId,
    pub swapped_process: bool,
    /// Present whenever a brand-new renderer process was spawned for this navigation.
    pub spawned_renderer_endpoint: Option<RendererEndpoint>,
}

/// Events produced during a [`ProcessManager::tick`] cycle.
#[derive(Debug, Default)]
pub struct WatchdogTickReport {
    pub pings_sent: Vec<(ProcessId, u64)>,
    pub newly_unresponsive: Vec<ProcessId>,
    pub watchdog_killed: Vec<ProcessId>,
    pub recovered_tabs: Vec<RecoveryOutcome>,
    pub newly_quarantined_tabs: Vec<TabId>,
}

/// Aggregate telemetry for [`ProcessManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessManagerStats {
    pub active_processes: usize,
    pub total_tabs: usize,
    pub total_spawns: u64,
    pub total_cross_site_swaps: u64,
    pub total_crashes: u64,
    pub total_recoveries: u64,
    pub quarantined_tabs: usize,
    pub total_memory_rss_bytes: u64,
}

// ============================================================================
// ProcessManager Coordinator
// ============================================================================

/// Configuration for [`ProcessManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessManagerConfig {
    pub isolation_mode: IsolationMode,
    pub resource_limits: ResourceLimits,
    pub watchdog: WatchdogConfig,
    pub crash_loop_policy: CrashLoopPolicy,
    pub tile_ring_config: TileRingConfig,
}

impl Default for ProcessManagerConfig {
    fn default() -> Self {
        Self {
            isolation_mode: IsolationMode::SitePerProcess,
            resource_limits: ResourceLimits::default(),
            watchdog: WatchdogConfig::default(),
            crash_loop_policy: CrashLoopPolicy::default(),
            tile_ring_config: TileRingConfig::default(),
        }
    }
}

/// Coordinates multi-process tab sandboxing, site-isolation affinity,
/// watchdog heartbeat supervision, and automatic crash recovery.
pub struct ProcessManager {
    config: ProcessManagerConfig,
    next_tab_id: u64,
    next_process_id: u64,
    next_site_instance_id: u64,
    next_opaque_nonce: u64,
    next_ping_nonce: u64,
    processes: BTreeMap<ProcessId, RendererProcess>,
    site_instances: BTreeMap<SiteInstanceId, SiteInstance>,
    tabs: BTreeMap<TabId, TabRecord>,
    total_spawns: u64,
    total_cross_site_swaps: u64,
    total_crashes: u64,
    total_recoveries: u64,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new(ProcessManagerConfig::default())
    }
}

impl ProcessManager {
    pub fn new(config: ProcessManagerConfig) -> Self {
        Self {
            config,
            next_tab_id: 1,
            next_process_id: 1,
            next_site_instance_id: 1,
            next_opaque_nonce: 1,
            next_ping_nonce: 1,
            processes: BTreeMap::new(),
            site_instances: BTreeMap::new(),
            tabs: BTreeMap::new(),
            total_spawns: 0,
            total_cross_site_swaps: 0,
            total_crashes: 0,
            total_recoveries: 0,
        }
    }

    pub fn config(&self) -> ProcessManagerConfig {
        self.config
    }

    /// Opens a new tab navigated to `url`, assigning it to an existing compatible
    /// [`SiteInstance`] process or spawning a new isolated renderer process.
    pub fn open_tab(&mut self, url: &str, now_ms: u64) -> Result<TabAttachResult, IsolationError> {
        let tab_id = TabId(self.next_tab_id);
        self.next_tab_id += 1;

        let (site_id, proc_id, spawned_ep) = self.acquire_process_for_url(url, now_ms)?;
        if let Some(site) = self.site_instances.get_mut(&site_id) {
            site.attached_tabs.insert(tab_id);
        }

        let entry = HistoryEntry {
            url: url.to_string(),
            title: url.to_string(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            timestamp_ms: now_ms,
        };
        let record = TabRecord {
            id: tab_id,
            process_id: proc_id,
            site_instance_id: site_id,
            current_url: url.to_string(),
            title: url.to_string(),
            history_stack: vec![entry],
            history_index: 0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            zoom_level: 1.0,
            form_drafts: BTreeMap::new(),
            total_crashes: 0,
            recent_crash_timestamps: Vec::new(),
            last_healthy_since_ms: now_ms,
            pending_recovery_at_ms: None,
            last_crash_snapshot: None,
            is_quarantined: false,
        };
        self.tabs.insert(tab_id, record);

        // Send initial Navigate command over the IPC channel.
        if let Some(proc) = self.processes.get(&proc_id) {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Navigate {
                tab_id,
                url: url.to_string(),
                referrer: None,
                reload: false,
                bypass_cache: false,
            });
        }

        Ok(TabAttachResult {
            tab_id,
            process_id: proc_id,
            site_instance_id: site_id,
            swapped_process: false,
            spawned_renderer_endpoint: spawned_ep,
        })
    }

    /// Navigates an existing tab to `url`, performing a site-isolation process
    /// swap whenever the destination site key differs from the current one.
    pub fn navigate_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        now_ms: u64,
    ) -> Result<TabAttachResult, IsolationError> {
        let (old_site_id, old_proc_id, prev_url) = {
            let tab = self
                .tabs
                .get(&tab_id)
                .ok_or(IsolationError::TabNotFound(tab_id))?;
            (tab.site_instance_id, tab.process_id, tab.current_url.clone())
        };

        let target_origin = self.parse_origin(url);
        let target_key = target_origin.site_key(self.config.isolation_mode);
        let current_key = self
            .site_instances
            .get(&old_site_id)
            .map(|s| s.site_key.clone())
            .unwrap_or_default();

        let (new_site_id, new_proc_id, swapped, spawned_ep) =
            if current_key == target_key && !target_origin.is_opaque() {
                let alive = self
                    .processes
                    .get(&old_proc_id)
                    .is_some_and(|p| p.state.is_alive());
                if alive {
                    (old_site_id, old_proc_id, false, None)
                } else {
                    let (sid, pid, ep) = self.acquire_process_for_url(url, now_ms)?;
                    (sid, pid, true, ep)
                }
            } else {
                let (sid, pid, ep) = self.acquire_process_for_url(url, now_ms)?;
                (sid, pid, pid != old_proc_id, ep)
            };

        if new_site_id != old_site_id {
            self.detach_tab_from_site(tab_id, old_site_id, now_ms);
            if let Some(site) = self.site_instances.get_mut(&new_site_id) {
                site.attached_tabs.insert(tab_id);
            }
        }
        if swapped {
            self.total_cross_site_swaps += 1;
        }

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            // Save scroll offset into the outgoing history entry.
            if let Some(cur) = tab.history_stack.get_mut(tab.history_index) {
                cur.scroll_x = tab.scroll_x;
                cur.scroll_y = tab.scroll_y;
            }
            // Truncate any forward history branch.
            tab.history_stack.truncate(tab.history_index + 1);
            tab.history_stack.push(HistoryEntry {
                url: url.to_string(),
                title: url.to_string(),
                scroll_x: 0.0,
                scroll_y: 0.0,
                timestamp_ms: now_ms,
            });
            tab.history_index = tab.history_stack.len() - 1;
            tab.current_url = url.to_string();
            tab.process_id = new_proc_id;
            tab.site_instance_id = new_site_id;
            tab.scroll_x = 0.0;
            tab.scroll_y = 0.0;
            tab.form_drafts.clear();
            tab.is_quarantined = false;
            tab.pending_recovery_at_ms = None;
        }

        if let Some(proc) = self.processes.get(&new_proc_id) {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Navigate {
                tab_id,
                url: url.to_string(),
                referrer: Some(prev_url),
                reload: false,
                bypass_cache: false,
            });
        }

        Ok(TabAttachResult {
            tab_id,
            process_id: new_proc_id,
            site_instance_id: new_site_id,
            swapped_process: swapped,
            spawned_renderer_endpoint: spawned_ep,
        })
    }

    /// Traverses a tab's back/forward history by `delta` (e.g. `-1` for Back, `+1` for Forward).
    pub fn traverse_history(
        &mut self,
        tab_id: TabId,
        delta: i32,
        now_ms: u64,
    ) -> Result<TabAttachResult, IsolationError> {
        let target_idx = {
            let tab = self
                .tabs
                .get(&tab_id)
                .ok_or(IsolationError::TabNotFound(tab_id))?;
            let signed = (tab.history_index as isize) + (delta as isize);
            if signed < 0 || (signed as usize) >= tab.history_stack.len() {
                return Err(IsolationError::NoHistoryAvailable { tab_id, delta });
            }
            signed as usize
        };

        let (target_url, target_scroll_x, target_scroll_y, old_site_id, old_proc_id) = {
            let tab = &self.tabs[&tab_id];
            let entry = &tab.history_stack[target_idx];
            (
                entry.url.clone(),
                entry.scroll_x,
                entry.scroll_y,
                tab.site_instance_id,
                tab.process_id,
            )
        };

        let target_origin = self.parse_origin(&target_url);
        let target_key = target_origin.site_key(self.config.isolation_mode);
        let current_key = self
            .site_instances
            .get(&old_site_id)
            .map(|s| s.site_key.clone())
            .unwrap_or_default();

        let (new_site_id, new_proc_id, swapped, spawned_ep) =
            if current_key == target_key && !target_origin.is_opaque() {
                (old_site_id, old_proc_id, false, None)
            } else {
                let (sid, pid, ep) = self.acquire_process_for_url(&target_url, now_ms)?;
                (sid, pid, pid != old_proc_id, ep)
            };

        if new_site_id != old_site_id {
            self.detach_tab_from_site(tab_id, old_site_id, now_ms);
            if let Some(site) = self.site_instances.get_mut(&new_site_id) {
                site.attached_tabs.insert(tab_id);
            }
        }
        if swapped {
            self.total_cross_site_swaps += 1;
        }

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.history_index = target_idx;
            tab.current_url = target_url.clone();
            tab.scroll_x = target_scroll_x;
            tab.scroll_y = target_scroll_y;
            tab.process_id = new_proc_id;
            tab.site_instance_id = new_site_id;
        }

        if let Some(proc) = self.processes.get(&new_proc_id) {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Navigate {
                tab_id,
                url: target_url,
                referrer: None,
                reload: false,
                bypass_cache: false,
            });
        }

        Ok(TabAttachResult {
            tab_id,
            process_id: new_proc_id,
            site_instance_id: new_site_id,
            swapped_process: swapped,
            spawned_renderer_endpoint: spawned_ep,
        })
    }

    /// Closes a tab and terminates its renderer process if no other tabs remain in it.
    pub fn close_tab(&mut self, tab_id: TabId, now_ms: u64) -> Result<(), IsolationError> {
        let tab = self
            .tabs
            .remove(&tab_id)
            .ok_or(IsolationError::TabNotFound(tab_id))?;
        self.detach_tab_from_site(tab_id, tab.site_instance_id, now_ms);
        Ok(())
    }

    /// Updates a tab's live scroll offset, title, and zoom level so crash
    /// snapshots always reflect the latest user position.
    pub fn update_tab_view_state(
        &mut self,
        tab_id: TabId,
        title: Option<String>,
        scroll_x: f32,
        scroll_y: f32,
        zoom_level: f32,
    ) -> Result<(), IsolationError> {
        let tab = self
            .tabs
            .get_mut(&tab_id)
            .ok_or(IsolationError::TabNotFound(tab_id))?;
        if let Some(t) = title {
            tab.title = t.clone();
            if let Some(entry) = tab.history_stack.get_mut(tab.history_index) {
                entry.title = t;
            }
        }
        tab.scroll_x = scroll_x;
        tab.scroll_y = scroll_y;
        tab.zoom_level = zoom_level;
        Ok(())
    }

    /// Records a form input draft for a tab (automatically redacting sensitive fields).
    pub fn record_form_draft(
        &mut self,
        tab_id: TabId,
        element_selector: &str,
        field_name: &str,
        value: &str,
        is_password_input: bool,
    ) -> Result<(), IsolationError> {
        let tab = self
            .tabs
            .get_mut(&tab_id)
            .ok_or(IsolationError::TabNotFound(tab_id))?;
        let draft = FormDraft::new_sanitized(element_selector, field_name, value, is_password_input);
        tab.form_drafts
            .insert(draft.element_selector.clone(), draft);
        Ok(())
    }

    /// Marks a `Spawning` renderer process as `Running` after handshake completion.
    pub fn mark_process_ready(
        &mut self,
        process_id: ProcessId,
        now_ms: u64,
    ) -> Result<(), IsolationError> {
        let proc = self
            .processes
            .get_mut(&process_id)
            .ok_or(IsolationError::ProcessNotFound(process_id))?;
        proc.transition(TabProcessState::Running, now_ms, "handshake_ready")?;
        proc.watchdog.last_pong_received_ms = now_ms;
        Ok(())
    }

    /// Records a `Pong` heartbeat reply from a renderer process, updating RTT
    /// EWMA, memory RSS, and recovering `Unresponsive` processes back to `Running`.
    pub fn handle_pong(
        &mut self,
        process_id: ProcessId,
        nonce: u64,
        heap_used_bytes: u64,
        now_ms: u64,
    ) -> Result<bool, IsolationError> {
        let proc = self
            .processes
            .get_mut(&process_id)
            .ok_or(IsolationError::ProcessNotFound(process_id))?;
        proc.memory_rss_bytes = heap_used_bytes;
        let matched = proc.watchdog.record_pong(nonce, now_ms);
        if matched && proc.state == TabProcessState::Unresponsive {
            let _ = proc.transition(TabProcessState::Running, now_ms, "pong_recovered");
        }
        Ok(matched)
    }

    /// Records a renderer process crash, captures [`CrashSnapshot`]s for all
    /// affected tabs, evaluates [`CrashLoopPolicy`] for each tab, and schedules
    /// automatic restarts (or quarantines crash-looping tabs).
    pub fn record_crash(
        &mut self,
        dump: CrashDumpInfo,
        now_ms: u64,
    ) -> Result<Vec<(TabId, RecoveryDecision)>, IsolationError> {
        let pid = dump.process_id;
        let proc = self
            .processes
            .get_mut(&pid)
            .ok_or(IsolationError::ProcessNotFound(pid))?;
        if proc.state != TabProcessState::Crashed && proc.state != TabProcessState::Terminated {
            let _ = proc.transition(
                TabProcessState::Crashed,
                now_ms,
                format!("{:?}: {}", dump.signal, dump.message),
            );
        }
        proc.browser_channel.close();
        self.total_crashes += 1;

        let affected_tabs: Vec<TabId> = self
            .tabs
            .values()
            .filter(|t| t.process_id == pid)
            .map(|t| t.id)
            .collect();

        let policy = self.config.crash_loop_policy;
        let mut decisions = Vec::with_capacity(affected_tabs.len());

        for tab_id in affected_tabs {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                let snapshot = tab.capture_snapshot(now_ms, dump.signal, dump.message.clone());
                tab.total_crashes += 1;
                tab.recent_crash_timestamps.push(now_ms);
                // Prune timestamps outside the crash window.
                let cutoff = now_ms.saturating_sub(policy.window_ms);
                tab.recent_crash_timestamps.retain(|&ts| ts >= cutoff);

                let decision = policy.evaluate(&tab.recent_crash_timestamps, now_ms);
                tab.last_crash_snapshot = Some(snapshot);

                match decision {
                    RecoveryDecision::ScheduleRestart { restart_at_ms, .. } => {
                        tab.pending_recovery_at_ms = Some(restart_at_ms);
                        tab.is_quarantined = false;
                    }
                    RecoveryDecision::SadTabQuarantine { .. } => {
                        tab.pending_recovery_at_ms = None;
                        tab.is_quarantined = true;
                    }
                }
                decisions.push((tab_id, decision));
            }
        }

        Ok(decisions)
    }

    /// Advances the watchdog supervisor and automatic crash recovery scheduler.
    ///
    /// Call this periodically (e.g. every 250–1,000 ms) from the browser event loop.
    pub fn tick(&mut self, now_ms: u64) -> WatchdogTickReport {
        let mut report = WatchdogTickReport::default();
        let wd_cfg = self.config.watchdog;
        let stability_reset_ms = self.config.crash_loop_policy.stability_reset_ms;

        // 1. Clear stale crash windows for tabs that have been healthy long enough.
        for tab in self.tabs.values_mut() {
            if !tab.recent_crash_timestamps.is_empty()
                && !tab.is_quarantined
                && tab.pending_recovery_at_ms.is_none()
                && now_ms.saturating_sub(tab.last_healthy_since_ms) >= stability_reset_ms
            {
                tab.recent_crash_timestamps.clear();
            }
        }

        // 2. Inspect every alive process for heartbeat scheduling, hang detection, or timeout kill.
        let pids: Vec<ProcessId> = self.processes.keys().copied().collect();
        let mut timed_out_dumps: Vec<CrashDumpInfo> = Vec::new();

        for pid in pids {
            let Some(proc) = self.processes.get_mut(&pid) else {
                continue;
            };
            match proc.state {
                TabProcessState::Spawning => {
                    if now_ms.saturating_sub(proc.spawned_at_ms) >= wd_cfg.spawn_timeout_ms {
                        let first_tab = self
                            .tabs
                            .values()
                            .find(|t| t.process_id == pid)
                            .map(|t| (t.id, t.current_url.clone()))
                            .unwrap_or((TabId(0), String::new()));
                        timed_out_dumps.push(CrashDumpInfo {
                            process_id: pid,
                            tab_id: first_tab.0,
                            signal: CrashSignal::WatchdogTimeout,
                            message: "renderer spawn handshake timed out".to_string(),
                            url: first_tab.1,
                            backtrace: Vec::new(),
                            memory_rss_bytes: proc.memory_rss_bytes,
                            uptime_ms: now_ms.saturating_sub(proc.spawned_at_ms),
                        });
                    }
                }
                TabProcessState::Running | TabProcessState::Unresponsive => {
                    let silence_ms = now_ms.saturating_sub(proc.watchdog.last_pong_received_ms);
                    if silence_ms >= wd_cfg.kill_timeout_ms {
                        let first_tab = self
                            .tabs
                            .values()
                            .find(|t| t.process_id == pid)
                            .map(|t| (t.id, t.current_url.clone()))
                            .unwrap_or((TabId(0), String::new()));
                        timed_out_dumps.push(CrashDumpInfo {
                            process_id: pid,
                            tab_id: first_tab.0,
                            signal: CrashSignal::WatchdogTimeout,
                            message: format!(
                                "renderer unresponsive for {} ms (limit {} ms)",
                                silence_ms, wd_cfg.kill_timeout_ms
                            ),
                            url: first_tab.1,
                            backtrace: Vec::new(),
                            memory_rss_bytes: proc.memory_rss_bytes,
                            uptime_ms: now_ms.saturating_sub(proc.spawned_at_ms),
                        });
                        report.watchdog_killed.push(pid);
                        continue;
                    }

                    if silence_ms >= wd_cfg.unresponsive_threshold_ms
                        && proc.state == TabProcessState::Running
                    {
                        proc.watchdog.missed_heartbeats += 1;
                        let _ = proc.transition(
                            TabProcessState::Unresponsive,
                            now_ms,
                            format!("no pong for {} ms", silence_ms),
                        );
                        report.newly_unresponsive.push(pid);
                    }

                    let should_ping = match proc.watchdog.last_ping_sent_ms {
                        None => now_ms.saturating_sub(proc.spawned_at_ms) >= wd_cfg.heartbeat_interval_ms,
                        Some(last) => {
                            proc.watchdog.pending_nonce.is_none()
                                && now_ms.saturating_sub(last) >= wd_cfg.heartbeat_interval_ms
                        }
                    };
                    if should_ping {
                        let nonce = self.next_ping_nonce;
                        self.next_ping_nonce += 1;
                        proc.watchdog.record_ping(nonce, now_ms);
                        let _ = proc.browser_channel.try_send(BrowserToRenderer::Ping {
                            nonce,
                            sent_at_ms: now_ms,
                        });
                        report.pings_sent.push((pid, nonce));
                    }
                }
                TabProcessState::Crashed
                | TabProcessState::Restarting
                | TabProcessState::Terminated => {}
            }
        }

        // 3. Process watchdog-triggered crashes.
        for dump in timed_out_dumps {
            if let Ok(decisions) = self.record_crash(dump, now_ms) {
                for (tab_id, dec) in decisions {
                    if matches!(dec, RecoveryDecision::SadTabQuarantine { .. }) {
                        report.newly_quarantined_tabs.push(tab_id);
                    }
                }
            }
        }

        // 4. Execute any due automatic tab crash recoveries.
        let due_tabs: Vec<TabId> = self
            .tabs
            .values()
            .filter(|t| t.pending_recovery_at_ms.is_some_and(|at| now_ms >= at))
            .map(|t| t.id)
            .collect();

        for tab_id in due_tabs {
            if let Ok((outcome, _ep)) = self.execute_tab_recovery(tab_id, now_ms) {
                report.recovered_tabs.push(outcome);
            }
        }

        report
    }

    /// Manually reloads a tab that was quarantined in the "Sad Tab" state after
    /// hitting the crash-loop circuit breaker, resetting its crash window.
    pub fn manual_reload_quarantined_tab(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<(RecoveryOutcome, Option<RendererEndpoint>), IsolationError> {
        let tab = self
            .tabs
            .get_mut(&tab_id)
            .ok_or(IsolationError::TabNotFound(tab_id))?;
        if !tab.is_quarantined {
            return Err(IsolationError::TabNotQuarantined(tab_id));
        }
        tab.is_quarantined = false;
        tab.recent_crash_timestamps.clear();
        tab.pending_recovery_at_ms = Some(now_ms);
        self.execute_tab_recovery(tab_id, now_ms)
    }

    fn execute_tab_recovery(
        &mut self,
        tab_id: TabId,
        now_ms: u64,
    ) -> Result<(RecoveryOutcome, Option<RendererEndpoint>), IsolationError> {
        let (old_proc_id, old_site_id, snapshot) = {
            let tab = self
                .tabs
                .get(&tab_id)
                .ok_or(IsolationError::TabNotFound(tab_id))?;
            let snap = tab.last_crash_snapshot.clone().unwrap_or_else(|| {
                tab.capture_snapshot(now_ms, CrashSignal::Unknown(0), "manual_recovery".into())
            });
            (tab.process_id, tab.site_instance_id, snap)
        };

        if let Some(old_proc) = self.processes.get_mut(&old_proc_id) {
            let _ = old_proc.transition(TabProcessState::Restarting, now_ms, "tab_recovery");
        }

        let (new_site_id, new_proc_id, spawned_ep) =
            self.acquire_process_for_url(&snapshot.current_url, now_ms)?;

        self.detach_tab_from_site(tab_id, old_site_id, now_ms);
        if let Some(site) = self.site_instances.get_mut(&new_site_id) {
            site.attached_tabs.insert(tab_id);
        }

        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.process_id = new_proc_id;
            tab.site_instance_id = new_site_id;
            tab.current_url = snapshot.current_url.clone();
            tab.title = snapshot.title.clone();
            tab.history_stack = snapshot.history_stack.clone();
            tab.history_index = snapshot.history_index;
            tab.scroll_x = snapshot.scroll_x;
            tab.scroll_y = snapshot.scroll_y;
            tab.zoom_level = snapshot.zoom_level;
            tab.form_drafts = snapshot
                .form_drafts
                .iter()
                .map(|d| (d.element_selector.clone(), d.clone()))
                .collect();
            tab.pending_recovery_at_ms = None;
            tab.is_quarantined = false;
            tab.last_healthy_since_ms = now_ms;
        }

        if let Some(proc) = self.processes.get(&new_proc_id) {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Navigate {
                tab_id,
                url: snapshot.current_url.clone(),
                referrer: None,
                reload: true,
                bypass_cache: false,
            });
        }

        self.total_recoveries += 1;
        Ok((
            RecoveryOutcome {
                tab_id,
                old_process_id: old_proc_id,
                new_process_id: new_proc_id,
                restored_snapshot: snapshot,
                recovered_at_ms: now_ms,
            },
            spawned_ep,
        ))
    }

    /// Gracefully shuts down all active renderer processes.
    pub fn shutdown_all(&mut self, now_ms: u64, reason: &str) {
        for proc in self.processes.values_mut() {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Shutdown {
                graceful_timeout_ms: 2_000,
                reason: reason.to_string(),
            });
            proc.browser_channel.close();
            let _ = proc.transition(TabProcessState::Terminated, now_ms, reason);
        }
    }

    /// Look up a tab record by ID.
    pub fn tab(&self, tab_id: TabId) -> Option<&TabRecord> {
        self.tabs.get(&tab_id)
    }

    /// Look up a renderer process record by ID.
    pub fn process(&self, process_id: ProcessId) -> Option<&RendererProcess> {
        self.processes.get(&process_id)
    }

    /// Look up a site instance by ID.
    pub fn site_instance(&self, id: SiteInstanceId) -> Option<&SiteInstance> {
        self.site_instances.get(&id)
    }

    /// Returns aggregate process-pool telemetry.
    pub fn stats(&self) -> ProcessManagerStats {
        let active_processes = self.processes.values().filter(|p| p.state.is_alive()).count();
        let quarantined_tabs = self.tabs.values().filter(|t| t.is_quarantined).count();
        let total_memory_rss_bytes = self
            .processes
            .values()
            .filter(|p| p.state.is_alive())
            .map(|p| p.memory_rss_bytes)
            .sum();
        ProcessManagerStats {
            active_processes,
            total_tabs: self.tabs.len(),
            total_spawns: self.total_spawns,
            total_cross_site_swaps: self.total_cross_site_swaps,
            total_crashes: self.total_crashes,
            total_recoveries: self.total_recoveries,
            quarantined_tabs,
            total_memory_rss_bytes,
        }
    }

    fn parse_origin(&mut self, url: &str) -> SiteOrigin {
        let nonce = self.next_opaque_nonce;
        let origin = SiteOrigin::from_url(url, nonce);
        if origin.is_opaque() {
            self.next_opaque_nonce += 1;
        }
        origin
    }

    fn acquire_process_for_url(
        &mut self,
        url: &str,
        now_ms: u64,
    ) -> Result<(SiteInstanceId, ProcessId, Option<RendererEndpoint>), IsolationError> {
        let origin = self.parse_origin(url);
        let site_key = origin.site_key(self.config.isolation_mode);

        // Reuse an existing healthy SiteInstance process if same site key, non-opaque,
        // and under max_tabs_per_process.
        if !origin.is_opaque() {
            for site in self.site_instances.values() {
                if site.site_key == site_key
                    && site.tab_count() < self.config.resource_limits.max_tabs_per_process
                    && self
                        .processes
                        .get(&site.process_id)
                        .is_some_and(|p| p.state.is_alive())
                {
                    return Ok((site.id, site.process_id, None));
                }
            }
        }

        // Spawn a new isolated renderer process & SiteInstance.
        let pid = ProcessId(self.next_process_id);
        self.next_process_id += 1;
        let sid = SiteInstanceId(self.next_site_instance_id);
        self.next_site_instance_id += 1;

        let capabilities = if origin.is_internal() {
            SandboxCapabilities::internal_privileged()
        } else if origin.is_opaque() {
            SandboxCapabilities::opaque_sandbox()
        } else {
            SandboxCapabilities::default_web()
        };

        let (browser_ep, renderer_ep) =
            create_browser_renderer_channel(self.config.resource_limits.ipc_channel_capacity);
        let tile_ring = TileRingBuffer::new(self.config.tile_ring_config)
            .map_err(|e| IsolationError::TileRingInitFailed(e.to_string()))?;

        let proc = RendererProcess {
            id: pid,
            site_instance_id: sid,
            state: TabProcessState::Spawning,
            capabilities,
            limits: self.config.resource_limits,
            watchdog: WatchdogState::new(now_ms),
            browser_channel: browser_ep,
            tile_ring,
            memory_rss_bytes: 0,
            spawned_at_ms: now_ms,
            ready_at_ms: None,
            transitions: VecDeque::new(),
        };

        let site = SiteInstance {
            id: sid,
            origin,
            site_key,
            process_id: pid,
            attached_tabs: BTreeSet::new(),
            cross_origin_isolated: self.config.isolation_mode != IsolationMode::SingleProcessFallback,
            capabilities,
        };

        self.processes.insert(pid, proc);
        self.site_instances.insert(sid, site);
        self.total_spawns += 1;

        Ok((sid, pid, Some(renderer_ep)))
    }

    fn detach_tab_from_site(&mut self, tab_id: TabId, site_id: SiteInstanceId, now_ms: u64) {
        let should_terminate = if let Some(site) = self.site_instances.get_mut(&site_id) {
            site.attached_tabs.remove(&tab_id);
            if site.is_empty() {
                Some(site.process_id)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(pid) = should_terminate
            && let Some(proc) = self.processes.get_mut(&pid)
        {
            let _ = proc.browser_channel.try_send(BrowserToRenderer::Shutdown {
                graceful_timeout_ms: 1_000,
                reason: "site_instance_empty".to_string(),
            });
            proc.browser_channel.close();
            let _ = proc.transition(TabProcessState::Terminated, now_ms, "no_attached_tabs");
        }
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_origin_and_etld_plus_one_isolation() {
        assert_eq!(registrable_domain("docs.rust-lang.org"), "rust-lang.org");
        assert_eq!(registrable_domain("news.bbc.co.uk"), "bbc.co.uk");
        assert_eq!(registrable_domain("127.0.0.1"), "127.0.0.1");
        assert_eq!(registrable_domain("localhost"), "localhost");

        let a = SiteOrigin::from_url("https://a.example.com/page1", 1);
        let b = SiteOrigin::from_url("https://b.example.com/page2", 2);
        let c = SiteOrigin::from_url("https://other.org/", 3);

        assert_eq!(
            a.site_key(IsolationMode::SitePerProcess),
            b.site_key(IsolationMode::SitePerProcess)
        );
        assert_ne!(
            a.site_key(IsolationMode::StrictOrigin),
            b.site_key(IsolationMode::StrictOrigin)
        );
        assert_ne!(
            a.site_key(IsolationMode::SitePerProcess),
            c.site_key(IsolationMode::SitePerProcess)
        );

        let internal = SiteOrigin::from_url("nirvana://settings", 4);
        assert!(internal.is_internal());
    }

    #[test]
    fn same_site_shares_process_cross_site_swaps() {
        let mut pm = ProcessManager::default();
        let t1 = pm.open_tab("https://docs.nirvana.dev/a", 100).unwrap();
        let t2 = pm.open_tab("https://blog.nirvana.dev/b", 200).unwrap();
        assert_eq!(t1.process_id, t2.process_id);
        assert!(t1.spawned_renderer_endpoint.is_some());
        assert!(t2.spawned_renderer_endpoint.is_none());

        // Cross-site navigation swaps process.
        let nav = pm
            .navigate_tab(t2.tab_id, "https://external.example.org/home", 300)
            .unwrap();
        assert!(nav.swapped_process);
        assert_ne!(nav.process_id, t1.process_id);
        assert!(nav.spawned_renderer_endpoint.is_some());
        assert_eq!(pm.stats().total_cross_site_swaps, 1);
    }

    #[test]
    fn watchdog_detects_hang_and_recovers_with_snapshot() {
        let mut pm = ProcessManager::default();
        let attached = pm.open_tab("https://work.example.com/form", 0).unwrap();
        pm.mark_process_ready(attached.process_id, 50).unwrap();
        pm.update_tab_view_state(
            attached.tab_id,
            Some("Draft Report".to_string()),
            0.0,
            640.0,
            1.25,
        )
        .unwrap();
        pm.record_form_draft(attached.tab_id, "#notes", "notes", "Keep this text!", false)
            .unwrap();
        pm.record_form_draft(attached.tab_id, "#pw", "password", "super-secret", true)
            .unwrap();

        // Advance past unresponsive threshold (5,000 ms).
        let r1 = pm.tick(6_000);
        assert!(r1.newly_unresponsive.contains(&attached.process_id));
        assert_eq!(
            pm.process(attached.process_id).unwrap().state,
            TabProcessState::Unresponsive
        );

        // Advance past kill threshold (15,000 ms) -> watchdog kills & schedules restart at +500 ms.
        let r2 = pm.tick(16_000);
        assert!(r2.watchdog_killed.contains(&attached.process_id));

        // Advance past 500 ms backoff -> automatic recovery executes!
        let r3 = pm.tick(16_600);
        assert_eq!(r3.recovered_tabs.len(), 1);
        let outcome = &r3.recovered_tabs[0];
        assert_eq!(outcome.tab_id, attached.tab_id);
        assert_ne!(outcome.new_process_id, attached.process_id);
        assert_eq!(outcome.restored_snapshot.scroll_y, 640.0);
        assert_eq!(outcome.restored_snapshot.zoom_level, 1.25);

        let notes = outcome
            .restored_snapshot
            .form_drafts
            .iter()
            .find(|d| d.field_name == "notes")
            .unwrap();
        assert_eq!(notes.value, "Keep this text!");
        assert!(!notes.redacted);

        let pw = outcome
            .restored_snapshot
            .form_drafts
            .iter()
            .find(|d| d.field_name == "password")
            .unwrap();
        assert!(pw.redacted);
        assert!(pw.value.is_empty());
    }

    #[test]
    fn crash_loop_circuit_breaker_quarantines_and_manual_reload_resets() {
        let mut cfg = ProcessManagerConfig::default();
        cfg.crash_loop_policy.max_crashes_in_window = 2;
        cfg.crash_loop_policy.base_backoff_ms = 100;
        let mut pm = ProcessManager::new(cfg);

        let t = pm.open_tab("https://crashy.example/", 0).unwrap();
        pm.mark_process_ready(t.process_id, 10).unwrap();

        // Crash 1 -> backoff 100 ms.
        let pid1 = pm.tab(t.tab_id).unwrap().process_id;
        let d1 = pm
            .record_crash(
                CrashDumpInfo {
                    process_id: pid1,
                    tab_id: t.tab_id,
                    signal: CrashSignal::Segfault,
                    message: "crash 1".into(),
                    url: "https://crashy.example/".into(),
                    backtrace: vec![],
                    memory_rss_bytes: 0,
                    uptime_ms: 100,
                },
                1_000,
            )
            .unwrap();
        assert!(matches!(
            d1[0].1,
            RecoveryDecision::ScheduleRestart { backoff_ms: 100, .. }
        ));
        pm.tick(1_200);

        // Crash 2 -> backoff 200 ms.
        let pid2 = pm.tab(t.tab_id).unwrap().process_id;
        let d2 = pm
            .record_crash(
                CrashDumpInfo {
                    process_id: pid2,
                    tab_id: t.tab_id,
                    signal: CrashSignal::Segfault,
                    message: "crash 2".into(),
                    url: "https://crashy.example/".into(),
                    backtrace: vec![],
                    memory_rss_bytes: 0,
                    uptime_ms: 100,
                },
                2_000,
            )
            .unwrap();
        assert!(matches!(
            d2[0].1,
            RecoveryDecision::ScheduleRestart { backoff_ms: 200, .. }
        ));
        pm.tick(2_300);

        // Crash 3 -> exceeds max_crashes_in_window (2) -> SadTabQuarantine!
        let pid3 = pm.tab(t.tab_id).unwrap().process_id;
        let d3 = pm
            .record_crash(
                CrashDumpInfo {
                    process_id: pid3,
                    tab_id: t.tab_id,
                    signal: CrashSignal::Segfault,
                    message: "crash 3".into(),
                    url: "https://crashy.example/".into(),
                    backtrace: vec![],
                    memory_rss_bytes: 0,
                    uptime_ms: 100,
                },
                3_000,
            )
            .unwrap();
        assert!(matches!(d3[0].1, RecoveryDecision::SadTabQuarantine { .. }));
        assert!(pm.tab(t.tab_id).unwrap().is_quarantined);

        // Manual reload clears quarantine and restores the tab.
        let (outcome, _) = pm.manual_reload_quarantined_tab(t.tab_id, 4_000).unwrap();
        assert_ne!(outcome.new_process_id, pid3);
        assert!(!pm.tab(t.tab_id).unwrap().is_quarantined);
    }
}
