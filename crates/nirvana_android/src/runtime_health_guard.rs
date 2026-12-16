#![forbid(unsafe_code)]

//! Unified Runtime Health, Self-Healing & Production Telemetry Hub for Nirvana Browser.
//!
//! Coordinates health signals, anomaly detection, automatic degradation/recovery policies,
//! and RFC-8259 diagnostic reporting across the four core runtime pillars:
//! 1. **Search Engine Pipeline (`SearchPipelineSupervisor`)** — provider integrity,
//!    cross-provider isolation (strictly verifying zero Google->DuckDuckGo silent
//!    crossover), SERP `100vw` viewport compliance, and wall/CAPTCHA backoff.
//! 2. **Mobile Viewport Boundary & Axis-Lock (`ViewportContainmentMonitor`)** — horizontal
//!    overflow blowout detection, bleed snapping audits, diagonal swipe rejection stats,
//!    and preserved `overflow-x: auto | scroll` carousel health.
//! 3. **Frame & Scroll Smoothness (`FrameSmoothnessGuardrail`)** — VSync budget adherence,
//!    loading-spinner restyle coalescing, `engineLock` contention monitoring, and dynamic
//!    timer-slice scaling.
//! 4. **Media & Image Stability (`MediaAndImageStabilitySupervisor`)** — MSE bounds/quota
//!    health, ABR stall hysteresis, container corruption repairs, decompression-bomb
//!    blocks, and per-tab RGBA8 memory savings.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;

use nirvana_gfx::safe_image_decode::{ImageDecodeStatsReport, MemoryPressureLevel};
use nirvana_layout::mobile_viewport::{AxisLockState, ContainedExtent, ContainmentReport};
use nirvana_media::streaming_resilience::{PlaybackErrorClass, StreamingHealthReport};
use nirvana_net::search_engine::{SearchAttemptOutcome, SearchProvider, WallReason};

use crate::smooth_scroll_sched::{
    FrameTimestampNs, JankSeverity, QualityTier, ScrollingHealthSnapshot,
    SmoothScrollCoordinator, SmoothScrollDiagnosticsJson,
};

// ============================================================================
// Constants & Shared Helpers
// ============================================================================

/// Maximum diagnostic anomalies kept in the rolling hub ring buffer.
pub const MAX_RUNTIME_ANOMALIES: usize = 256;
/// Maximum per-provider rolling samples kept for search latency & health metrics.
pub const MAX_SEARCH_HISTORY_PER_PROVIDER: usize = 64;
/// Maximum frame snapshots kept per tab for smoothness trend analysis.
pub const MAX_SMOOTHNESS_HISTORY_SAMPLES: usize = 120;
/// Maximum horizontal subpixel bleed (CSS px) tolerated before flagging overflow regression.
pub const MAX_MOBILE_BLEED_TOLERANCE_PX: f32 = 16.0;
/// Default VSync target period at 60 Hz (ms).
pub const TARGET_60HZ_FRAME_BUDGET_MS: f64 = 16.667;
/// Weight assigned to search integrity in the composite runtime health score.
pub const WEIGHT_SEARCH_INTEGRITY: f64 = 0.20;
/// Weight assigned to mobile horizontal boundary lock in composite health score.
pub const WEIGHT_VIEWPORT_CONTAINMENT: f64 = 0.30;
/// Weight assigned to scroll/animation smoothness in composite health score.
pub const WEIGHT_FRAME_SMOOTHNESS: f64 = 0.25;
/// Weight assigned to video streaming & image memory safety in composite health score.
pub const WEIGHT_MEDIA_IMAGE_STABILITY: f64 = 0.25;

#[inline]
fn sanitize_unit_f64(val: f64, fallback: f64) -> f64 {
    if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        fallback.clamp(0.0, 1.0)
    }
}

#[inline]
fn sanitize_score_100(val: f64) -> f64 {
    if val.is_finite() {
        val.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_nonneg_f64(val: f64, fallback: f64) -> f64 {
    if val.is_finite() && val >= 0.0 {
        val
    } else if fallback.is_finite() && fallback >= 0.0 {
        fallback
    } else {
        0.0
    }
}

#[inline]
fn sanitize_nonneg_f32(val: f32, fallback: f32) -> f32 {
    if val.is_finite() && val >= 0.0 {
        val
    } else if fallback.is_finite() && fallback >= 0.0 {
        fallback
    } else {
        0.0
    }
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T, cap: usize) {
    if cap == 0 {
        return;
    }
    while queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn json_escape_into(out: &mut String, raw: &str) {
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ============================================================================
// Core Health Grades, Anomaly Taxonomy & Error Types
// ============================================================================

/// Error conditions surfaced by [`UnifiedRuntimeHealthHub`] configuration or probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeHealthError {
    /// Provided tab ID (`0`) is reserved / invalid for tab registration.
    InvalidTabId,
    /// Provided viewport dimensions are non-positive or non-finite.
    InvalidViewport { width: u32, height: u32 },
    /// Subsystem threshold weights failed normalization.
    InvalidWeights,
}

impl std::fmt::Display for RuntimeHealthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTabId => write!(f, "invalid reserved tab_id 0"),
            Self::InvalidViewport { width, height } => {
                write!(f, "invalid viewport dimensions {width}x{height}")
            }
            Self::InvalidWeights => write!(f, "runtime health score weights must sum to > 0"),
        }
    }
}

impl std::error::Error for RuntimeHealthError {}

/// Coarse stability grade derived from normalized `[0.0, 100.0]` score and active alarms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StabilityGrade {
    /// All pillars healthy (`score >= 90` and zero critical incidents).
    Excellent,
    /// Minor recoverable events (`75..90`).
    Healthy,
    /// Noticeable jank, fallback pressure, or memory pressure (`50..75`).
    Degraded,
    /// Severe stall, containment leak, bomb risk, or cross-engine breach (`< 50`).
    Critical,
}

impl StabilityGrade {
    /// Maps a `[0.0, 100.0]` numeric score and active critical flag to a grade.
    #[must_use]
    pub fn from_score(score: f64, has_critical_incident: bool) -> Self {
        let s = sanitize_score_100(score);
        if has_critical_incident && s < 65.0 {
            return Self::Critical;
        }
        if has_critical_incident || s < 75.0 {
            if s < 50.0 {
                Self::Critical
            } else {
                Self::Degraded
            }
        } else if s >= 90.0 {
            Self::Excellent
        } else {
            Self::Healthy
        }
    }

    /// Stable machine-readable label for telemetry JSON and Kotlin badges.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Excellent => "excellent",
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
        }
    }
}

/// Which runtime pillar originated a [`RuntimeAnomalyEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubsystemDomain {
    SearchPipeline,
    ViewportBoundary,
    ScrollScheduler,
    MediaStreaming,
    ImageDecodeMemory,
}

impl SubsystemDomain {
    /// Returns stable snake_case identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SearchPipeline => "search_pipeline",
            Self::ViewportBoundary => "viewport_boundary",
            Self::ScrollScheduler => "scroll_scheduler",
            Self::MediaStreaming => "media_streaming",
            Self::ImageDecodeMemory => "image_decode_memory",
        }
    }
}

/// Severity of an observed runtime health anomaly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnomalySeverity {
    Info,
    Warning,
    High,
    Critical,
}

impl AnomalySeverity {
    /// Returns stable snake_case severity name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// Automated self-healing remediation recommended or triggered by [`UnifiedRuntimeHealthHub`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemediationAction {
    /// No corrective action required; all invariants hold.
    None,
    /// Re-verify provider chain and invalidate stale SERP cache entries.
    EnforceProviderIsolation,
    /// Re-run mobile viewport containment pass and snap bleed to `0.0`.
    ReclampMobileViewport,
    /// Engage axis-locked scroll filter and clear horizontal residual velocity.
    EnforceVerticalAxisLock,
    /// Shift `SmoothScrollCoordinator` into `TouchPriority` and throttle spinners.
    ThrottleAnimationsForTouch,
    /// Trim background JS timer slice and pause image prefetch batching briefly.
    ShrinkBackgroundTimerSlice,
    /// Evict offscreen LRU bitmaps & downgrade animated GIF/WebP to static frames.
    EvictImagesAndCapAnimations,
    /// Step ABR quality down and trigger container sanitizer / software codec fallback.
    DowngradeAbrAndEnableSoftwareCodec,
    /// Drop Referer header and force manifest reload on stale/blocked video segments.
    RefreshManifestDropReferer,
}

impl RemediationAction {
    /// Stable snake_case identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EnforceProviderIsolation => "enforce_provider_isolation",
            Self::ReclampMobileViewport => "reclamp_mobile_viewport",
            Self::EnforceVerticalAxisLock => "enforce_vertical_axis_lock",
            Self::ThrottleAnimationsForTouch => "throttle_animations_for_touch",
            Self::ShrinkBackgroundTimerSlice => "shrink_background_timer_slice",
            Self::EvictImagesAndCapAnimations => "evict_images_and_cap_animations",
            Self::DowngradeAbrAndEnableSoftwareCodec => "downgrade_abr_and_enable_sw_codec",
            Self::RefreshManifestDropReferer => "refresh_manifest_drop_referer",
        }
    }
}

/// Structured anomaly record stored inside the hub's bounded ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAnomalyEvent {
    pub sequence_id: u64,
    pub timestamp_ms: u64,
    pub tab_id: u64,
    pub domain: SubsystemDomain,
    pub severity: AnomalySeverity,
    pub code: &'static str,
    pub detail: String,
    pub recommended_action: RemediationAction,
}

// ============================================================================
// Section 1: Search Pipeline Integrity & Provider Isolation Supervisor
// ============================================================================

/// Canonical per-provider key used inside telemetry maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MonitoredSearchProvider {
    Google,
    Brave,
    Bing,
    DuckDuckGo,
    Ecosia,
    Startpage,
}

impl MonitoredSearchProvider {
    /// Converts from `nirvana_net::search_engine::SearchProvider`.
    #[must_use]
    pub const fn from_provider(p: SearchProvider) -> Self {
        match p {
            SearchProvider::Google => Self::Google,
            SearchProvider::Brave => Self::Brave,
            SearchProvider::Bing => Self::Bing,
            SearchProvider::DuckDuckGo => Self::DuckDuckGo,
            SearchProvider::Ecosia => Self::Ecosia,
            SearchProvider::Startpage => Self::Startpage,
        }
    }

    /// Parses provider name case-insensitively (`"GOOGLE"`, `"brave"`, etc.).
    #[must_use]
    pub fn parse_name(name: &str) -> Self {
        match name.trim().to_ascii_uppercase().as_str() {
            "GOOGLE" => Self::Google,
            "BRAVE" => Self::Brave,
            "BING" => Self::Bing,
            "ECOSIA" => Self::Ecosia,
            "STARTPAGE" => Self::Startpage,
            _ => Self::DuckDuckGo,
        }
    }

    /// Stable lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Brave => "brave",
            Self::Bing => "bing",
            Self::DuckDuckGo => "duckduckgo",
            Self::Ecosia => "ecosia",
            Self::Startpage => "startpage",
        }
    }

    /// Allowed backend host signatures for strict provider isolation verification.
    /// Critically, Google is NEVER permitted to fall back silently to DuckDuckGo.
    #[must_use]
    pub const fn permits_source_provider(self, served_by: Self) -> bool {
        match self {
            Self::Google => matches!(served_by, Self::Google | Self::Startpage),
            Self::Brave => matches!(served_by, Self::Brave),
            Self::Bing => matches!(served_by, Self::Bing),
            Self::DuckDuckGo => matches!(served_by, Self::DuckDuckGo),
            Self::Ecosia => matches!(served_by, Self::Ecosia | Self::Bing),
            Self::Startpage => matches!(served_by, Self::Startpage | Self::Google),
        }
    }
}

/// Observed outcome record for one completed search query dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchDispatchSample {
    pub requested: MonitoredSearchProvider,
    pub served_by: MonitoredSearchProvider,
    pub latency_ms: u64,
    pub result_count: usize,
    pub blocked_reason: Option<WallReason>,
    pub cache_hit: bool,
    pub mobile_viewport_bounded: bool,
    pub timestamp_ms: u64,
}

/// Aggregated statistics for a single [`MonitoredSearchProvider`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderTelemetryStats {
    pub total_queries: u64,
    pub successful_queries: u64,
    pub zero_result_queries: u64,
    pub wall_blocked_queries: u64,
    pub cache_hits: u64,
    pub cross_engine_violations: u64,
    pub viewport_overflow_violations: u64,
    pub ewma_latency_ms: f64,
    pub max_latency_ms: u64,
    pub total_results_served: u64,
    pub consecutive_failures: u32,
}

impl ProviderTelemetryStats {
    /// Success ratio in `[0.0, 1.0]` (`1.0` when no queries have run yet).
    #[must_use]
    pub fn success_rate(&self) -> f64 {
        if self.total_queries == 0 {
            1.0
        } else {
            self.successful_queries as f64 / self.total_queries as f64
        }
    }

    /// True if provider recently hit consecutive blocks/failures (`>= 3`).
    #[must_use]
    pub const fn is_circuit_stressed(&self) -> bool {
        self.consecutive_failures >= 3
    }
}

/// Audited result from inspecting generated SERP HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerpHtmlComplianceAudit {
    pub has_viewport_meta: bool,
    pub has_100vw_lock: bool,
    pub has_overflow_wrap_anywhere: bool,
    pub leaked_duckduckgo_attribution_on_non_ddg: bool,
    pub unescaped_script_tag_detected: bool,
    pub passed: bool,
}

/// Audits a rendered SERP HTML document against provider-isolation and mobile boundary rules.
#[must_use]
pub fn audit_serp_html_compliance(
    requested: MonitoredSearchProvider,
    html: &str,
) -> SerpHtmlComplianceAudit {
    let lower = html.to_ascii_lowercase();
    let has_viewport_meta = lower.contains("name=\"viewport\"") && lower.contains("width=device-width");
    let has_100vw_lock = lower.contains("max-width: 100vw") || lower.contains("max-width:100vw");
    let has_overflow_wrap_anywhere =
        lower.contains("overflow-wrap: anywhere") || lower.contains("overflow-wrap:anywhere");
    let leaked_ddg = requested != MonitoredSearchProvider::DuckDuckGo
        && (lower.contains("results from duckduckgo")
            || lower.contains("via duckduckgo")
            || lower.contains("duckduckgo.com/l/?uddg="));
    let unescaped_script_tag_detected =
        lower.contains("<script>alert(") || lower.contains("onerror=alert(");
    let passed = has_100vw_lock
        && !leaked_ddg
        && !unescaped_script_tag_detected
        && (!html.is_empty());

    SerpHtmlComplianceAudit {
        has_viewport_meta,
        has_100vw_lock,
        has_overflow_wrap_anywhere,
        leaked_duckduckgo_attribution_on_non_ddg: leaked_ddg,
        unescaped_script_tag_detected,
        passed,
    }
}

/// Monitors all search providers for availability, latency, wall frequency, and strict
/// provider-isolation guarantees (Google never hijacked by DuckDuckGo).
#[derive(Debug, Clone)]
pub struct SearchPipelineSupervisor {
    per_provider: HashMap<MonitoredSearchProvider, ProviderTelemetryStats>,
    recent_samples: HashMap<MonitoredSearchProvider, VecDeque<SearchDispatchSample>>,
    total_isolation_breaches: u64,
    total_viewport_breaches: u64,
    total_dispatches: u64,
}

impl Default for SearchPipelineSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchPipelineSupervisor {
    /// Creates an empty search pipeline supervisor covering all six providers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            per_provider: HashMap::new(),
            recent_samples: HashMap::new(),
            total_isolation_breaches: 0,
            total_viewport_breaches: 0,
            total_dispatches: 0,
        }
    }

    /// Records an outcome returned directly by `nirvana_net::search_engine::SearchDispatcher`.
    pub fn record_outcome(
        &mut self,
        requested: SearchProvider,
        outcome: &SearchAttemptOutcome,
        latency_ms: u64,
        timestamp_ms: u64,
    ) -> Option<RuntimeAnomalyEvent> {
        let req = MonitoredSearchProvider::from_provider(requested);
        let html = outcome.html();
        let audit = audit_serp_html_compliance(req, html);
        let (served, result_count, blocked_reason) = match outcome {
            SearchAttemptOutcome::Success { document, .. } => (
                MonitoredSearchProvider::from_provider(document.attribution_provider),
                document.results.len(),
                None,
            ),
            SearchAttemptOutcome::EngineUnavailable {
                requested_provider,
                attempts,
                ..
            } => {
                let served = attempts
                    .last()
                    .map_or(*requested_provider, |a| a.serving_provider);
                (
                    MonitoredSearchProvider::from_provider(served),
                    0,
                    Some(WallReason::EmptyOrNoSerpShell),
                )
            }
        };
        let sample = SearchDispatchSample {
            requested: req,
            served_by: served,
            latency_ms,
            result_count,
            blocked_reason,
            cache_hit: false,
            mobile_viewport_bounded: audit.has_100vw_lock,
            timestamp_ms,
        };
        self.record_sample_with_audit(sample, Some(&audit))
    }

    /// Records a manual or JNI-observed search dispatch sample.
    pub fn record_sample(&mut self, sample: SearchDispatchSample) -> Option<RuntimeAnomalyEvent> {
        self.record_sample_with_audit(sample, None)
    }

    fn record_sample_with_audit(
        &mut self,
        sample: SearchDispatchSample,
        audit: Option<&SerpHtmlComplianceAudit>,
    ) -> Option<RuntimeAnomalyEvent> {
        self.total_dispatches = self.total_dispatches.saturating_add(1);
        let stats = self.per_provider.entry(sample.requested).or_default();
        stats.total_queries = stats.total_queries.saturating_add(1);
        stats.max_latency_ms = stats.max_latency_ms.max(sample.latency_ms);
        stats.ewma_latency_ms = if stats.total_queries == 1 {
            sample.latency_ms as f64
        } else {
            stats.ewma_latency_ms * 0.75 + (sample.latency_ms as f64) * 0.25
        };

        if sample.cache_hit {
            stats.cache_hits = stats.cache_hits.saturating_add(1);
        }

        let isolation_ok = sample.requested.permits_source_provider(sample.served_by)
            && audit.is_none_or(|a| !a.leaked_duckduckgo_attribution_on_non_ddg);
        if !isolation_ok {
            stats.cross_engine_violations = stats.cross_engine_violations.saturating_add(1);
            self.total_isolation_breaches = self.total_isolation_breaches.saturating_add(1);
        }

        let viewport_ok = sample.mobile_viewport_bounded && audit.is_none_or(|a| a.has_100vw_lock);
        if !viewport_ok {
            stats.viewport_overflow_violations =
                stats.viewport_overflow_violations.saturating_add(1);
            self.total_viewport_breaches = self.total_viewport_breaches.saturating_add(1);
        }

        if sample.result_count > 0 && sample.blocked_reason.is_none() {
            stats.successful_queries = stats.successful_queries.saturating_add(1);
            stats.total_results_served = stats
                .total_results_served
                .saturating_add(sample.result_count as u64);
            stats.consecutive_failures = 0;
        } else if sample.blocked_reason.is_some() {
            stats.wall_blocked_queries = stats.wall_blocked_queries.saturating_add(1);
            stats.consecutive_failures = stats.consecutive_failures.saturating_add(1);
        } else {
            stats.zero_result_queries = stats.zero_result_queries.saturating_add(1);
            stats.consecutive_failures = stats.consecutive_failures.saturating_add(1);
        }

        let history = self.recent_samples.entry(sample.requested).or_default();
        push_bounded(history, sample.clone(), MAX_SEARCH_HISTORY_PER_PROVIDER);

        if !isolation_ok {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_dispatches,
                timestamp_ms: sample.timestamp_ms,
                tab_id: 0,
                domain: SubsystemDomain::SearchPipeline,
                severity: AnomalySeverity::Critical,
                code: "search_cross_engine_violation",
                detail: format!(
                    "requested {} silently served by {}",
                    sample.requested.as_str(),
                    sample.served_by.as_str()
                ),
                recommended_action: RemediationAction::EnforceProviderIsolation,
            });
        }

        if !viewport_ok {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_dispatches,
                timestamp_ms: sample.timestamp_ms,
                tab_id: 0,
                domain: SubsystemDomain::SearchPipeline,
                severity: AnomalySeverity::High,
                code: "serp_missing_100vw_lock",
                detail: format!(
                    "{} SERP HTML missing mobile 100vw boundary containment",
                    sample.requested.as_str()
                ),
                recommended_action: RemediationAction::ReclampMobileViewport,
            });
        }

        if stats.is_circuit_stressed() {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_dispatches,
                timestamp_ms: sample.timestamp_ms,
                tab_id: 0,
                domain: SubsystemDomain::SearchPipeline,
                severity: AnomalySeverity::Warning,
                code: "search_provider_wall_streak",
                detail: format!(
                    "{} hit {} consecutive blocks/empty responses",
                    sample.requested.as_str(),
                    stats.consecutive_failures
                ),
                recommended_action: RemediationAction::None,
            });
        }

        None
    }

    /// Returns telemetry for a specific search provider.
    #[must_use]
    pub fn provider_stats(&self, provider: MonitoredSearchProvider) -> ProviderTelemetryStats {
        self.per_provider.get(&provider).cloned().unwrap_or_default()
    }

    /// Computes normalized search pipeline health score in `[0.0, 100.0]`.
    #[must_use]
    pub fn health_score(&self) -> f64 {
        if self.total_dispatches == 0 {
            return 100.0;
        }
        let mut weighted_success = 0.0;
        let mut count = 0u64;
        for st in self.per_provider.values() {
            weighted_success += st.success_rate() * st.total_queries as f64;
            count += st.total_queries;
        }
        let base_pct = if count > 0 {
            (weighted_success / count as f64) * 100.0
        } else {
            100.0
        };
        let breach_penalty = (self.total_isolation_breaches as f64) * 35.0
            + (self.total_viewport_breaches as f64) * 15.0;
        sanitize_score_100(base_pct - breach_penalty)
    }

    /// Total isolation violations across all providers (`0` expected always).
    #[must_use]
    pub const fn total_isolation_breaches(&self) -> u64 {
        self.total_isolation_breaches
    }

    /// Total mobile `100vw` SERP boundary breaches (`0` expected always).
    #[must_use]
    pub const fn total_viewport_breaches(&self) -> u64 {
        self.total_viewport_breaches
    }

    /// Total dispatches monitored.
    #[must_use]
    pub const fn total_dispatches(&self) -> u64 {
        self.total_dispatches
    }
}

// ============================================================================
// Section 2: Mobile Viewport Containment & Axis-Lock Monitor
// ============================================================================

/// Snapshot captured after a mobile layout & containment pass on one tab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportAuditSample {
    pub viewport_width_px: f32,
    pub viewport_height_px: f32,
    pub desktop_mode: bool,
    pub doc_width_px: f32,
    pub doc_height_px: f32,
    pub max_scroll_x_px: f32,
    pub min_scroll_x_px: f32,
    pub max_scroll_y_px: f32,
    pub clamped_box_count: usize,
    pub preserved_inner_scroller_count: usize,
    pub snapped_bleed_px: f32,
    pub total_boxes_visited: usize,
    pub timestamp_ms: u64,
}

impl ViewportAuditSample {
    /// Constructs an audit sample directly from [`ContainmentReport`] + desktop flag.
    #[must_use]
    pub fn from_containment_report(
        viewport_width_px: f32,
        viewport_height_px: f32,
        desktop_mode: bool,
        report: &ContainmentReport,
        timestamp_ms: u64,
    ) -> Self {
        let e: ContainedExtent = report.extent;
        Self {
            viewport_width_px,
            viewport_height_px,
            desktop_mode,
            doc_width_px: e.doc_w,
            doc_height_px: e.doc_h,
            max_scroll_x_px: e.max_scroll_x,
            min_scroll_x_px: e.min_scroll_x,
            max_scroll_y_px: e.max_scroll_y,
            clamped_box_count: e.clamped_boxes,
            preserved_inner_scroller_count: report.inner_scrollers.len(),
            snapped_bleed_px: e.snapped_bleed_px,
            total_boxes_visited: report.total_boxes_visited,
            timestamp_ms,
        }
    }

    /// True if mobile containment invariant holds (`!desktop_mode => max_scroll_x == 0 && doc_w <= vp_w + 1px`).
    #[must_use]
    pub fn is_mobile_boundary_intact(&self) -> bool {
        if self.desktop_mode {
            return true;
        }
        let vp_w = sanitize_nonneg_f32(self.viewport_width_px, 360.0);
        self.max_scroll_x_px <= 0.5 && self.doc_width_px <= vp_w + 1.0
    }
}

/// Touch-scroll gesture audit entry recording diagonal wobble rejection vs leakage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GestureAxisAudit {
    pub raw_dx: f32,
    pub raw_dy: f32,
    pub applied_dx: f32,
    pub applied_dy: f32,
    pub arbiter_state: AxisLockState,
    pub on_inner_carousel: bool,
    pub timestamp_ms: u64,
}

/// Monitors horizontal viewport containment, bleed snapping, and Chrome axis locking.
#[derive(Debug, Clone)]
pub struct ViewportContainmentMonitor {
    samples: VecDeque<ViewportAuditSample>,
    gesture_audits: VecDeque<GestureAxisAudit>,
    total_layouts_audited: u64,
    total_mobile_leaks_detected: u64,
    total_boxes_clamped: u64,
    total_carousels_preserved: u64,
    total_bleed_snapped_px: f64,
    total_gestures_checked: u64,
    diagonal_wobbles_suppressed: u64,
    unwanted_horizontal_drifts: u64,
    last_sample: Option<ViewportAuditSample>,
}

impl Default for ViewportContainmentMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewportContainmentMonitor {
    /// Creates an empty mobile viewport containment monitor.
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            gesture_audits: VecDeque::new(),
            total_layouts_audited: 0,
            total_mobile_leaks_detected: 0,
            total_boxes_clamped: 0,
            total_carousels_preserved: 0,
            total_bleed_snapped_px: 0.0,
            total_gestures_checked: 0,
            diagonal_wobbles_suppressed: 0,
            unwanted_horizontal_drifts: 0,
            last_sample: None,
        }
    }

    /// Audits a completed layout/containment sample and emits an anomaly on boundary leak.
    pub fn record_layout_audit(
        &mut self,
        tab_id: u64,
        sample: ViewportAuditSample,
    ) -> Option<RuntimeAnomalyEvent> {
        self.total_layouts_audited = self.total_layouts_audited.saturating_add(1);
        self.total_boxes_clamped = self
            .total_boxes_clamped
            .saturating_add(sample.clamped_box_count as u64);
        self.total_carousels_preserved = self
            .total_carousels_preserved
            .saturating_add(sample.preserved_inner_scroller_count as u64);
        self.total_bleed_snapped_px += f64::from(sanitize_nonneg_f32(sample.snapped_bleed_px, 0.0));

        let intact = sample.is_mobile_boundary_intact();
        if !intact {
            self.total_mobile_leaks_detected =
                self.total_mobile_leaks_detected.saturating_add(1);
        }

        self.last_sample = Some(sample);
        push_bounded(&mut self.samples, sample, MAX_SMOOTHNESS_HISTORY_SAMPLES);

        if !intact {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_layouts_audited,
                timestamp_ms: sample.timestamp_ms,
                tab_id,
                domain: SubsystemDomain::ViewportBoundary,
                severity: AnomalySeverity::Critical,
                code: "mobile_horizontal_overflow_leak",
                detail: format!(
                    "doc_w={:.1} exceeded vp_w={:.1} (max_scroll_x={:.1})",
                    sample.doc_width_px, sample.viewport_width_px, sample.max_scroll_x_px
                ),
                recommended_action: RemediationAction::ReclampMobileViewport,
            });
        }
        None
    }

    /// Audits a single touch delta after passing through `AxisLockGestureArbiter`.
    pub fn record_gesture_step(
        &mut self,
        tab_id: u64,
        audit: GestureAxisAudit,
    ) -> Option<RuntimeAnomalyEvent> {
        self.total_gestures_checked = self.total_gestures_checked.saturating_add(1);
        let abs_raw_dx = sanitize_nonneg_f32(audit.raw_dx.abs(), 0.0);
        let abs_app_dx = sanitize_nonneg_f32(audit.applied_dx.abs(), 0.0);

        if abs_raw_dx > 0.5 && abs_app_dx <= 0.01 && audit.arbiter_state == AxisLockState::LockedVertical {
            self.diagonal_wobbles_suppressed = self.diagonal_wobbles_suppressed.saturating_add(1);
        }

        let unwanted_drift = !audit.on_inner_carousel
            && self
                .last_sample
                .is_some_and(|s| !s.desktop_mode && s.max_scroll_x_px <= 0.5)
            && abs_app_dx > 0.25;

        if unwanted_drift {
            self.unwanted_horizontal_drifts = self.unwanted_horizontal_drifts.saturating_add(1);
        }

        push_bounded(&mut self.gesture_audits, audit, MAX_SMOOTHNESS_HISTORY_SAMPLES);

        if unwanted_drift {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_gestures_checked,
                timestamp_ms: audit.timestamp_ms,
                tab_id,
                domain: SubsystemDomain::ViewportBoundary,
                severity: AnomalySeverity::High,
                code: "axis_lock_horizontal_drift",
                detail: format!(
                    "applied_dx={:.2} leaked despite locked horizontal mobile boundary",
                    audit.applied_dx
                ),
                recommended_action: RemediationAction::EnforceVerticalAxisLock,
            });
        }
        None
    }

    /// Returns the most recent layout containment sample, if any.
    #[must_use]
    pub const fn last_sample(&self) -> Option<ViewportAuditSample> {
        self.last_sample
    }

    /// Returns `[0.0, 100.0]` mobile viewport boundary score.
    #[must_use]
    pub fn health_score(&self) -> f64 {
        if self.total_layouts_audited == 0 {
            return 100.0;
        }
        let leak_ratio =
            self.total_mobile_leaks_detected as f64 / self.total_layouts_audited as f64;
        let drift_penalty = (self.unwanted_horizontal_drifts as f64) * 15.0;
        sanitize_score_100(100.0 * (1.0 - leak_ratio) - drift_penalty)
    }

    /// Cumulative number of overflowing boxes contained across audited renders.
    #[must_use]
    pub const fn total_boxes_clamped(&self) -> u64 {
        self.total_boxes_clamped
    }

    /// Cumulative horizontal carousels cleanly preserved (`overflow-x: auto | scroll`).
    #[must_use]
    pub const fn total_carousels_preserved(&self) -> u64 {
        self.total_carousels_preserved
    }

    /// Cumulative diagonal finger wobbles rejected during vertical reading scrolls.
    #[must_use]
    pub const fn diagonal_wobbles_suppressed(&self) -> u64 {
        self.diagonal_wobbles_suppressed
    }

    /// Number of horizontal containment leaks (`0` when healthy).
    #[must_use]
    pub const fn total_mobile_leaks_detected(&self) -> u64 {
        self.total_mobile_leaks_detected
    }

    /// Cumulative subpixel bleed snapped to `0.0` (CSS px).
    #[must_use]
    pub const fn total_bleed_snapped_px(&self) -> f64 {
        self.total_bleed_snapped_px
    }
}

// ============================================================================
// Section 3: Frame Smoothness, Loading Storm & EngineLock Contention Guardrail
// ============================================================================

/// Summary diagnostic snapshot extracted from [`ScrollingHealthSnapshot`] per window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSmoothnessSample {
    pub timestamp_ms: u64,
    pub total_frames: u64,
    pub jank_frames: u64,
    pub freeze_frames: u64,
    pub dropped_vsyncs_total: u64,
    pub p50_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub max_frame_ms: f64,
    pub lock_wait_p95_ms: f64,
    pub fast_blit_ratio_pct: f64,
    pub restyle_coalesce_savings_pct: f64,
    pub quality_tier: QualityTier,
    pub worst_jank_seen: JankSeverity,
}

impl FrameSmoothnessSample {
    /// Captures a sample directly from [`ScrollingHealthSnapshot`], [`QualityTier`], and worst severity.
    #[must_use]
    pub fn from_snapshot(
        snap: &ScrollingHealthSnapshot,
        quality_tier: QualityTier,
        worst_jank_seen: JankSeverity,
        timestamp_ms: u64,
    ) -> Self {
        Self {
            timestamp_ms,
            total_frames: snap.total_frames,
            jank_frames: snap.jank_frames,
            freeze_frames: snap.freeze_frames,
            dropped_vsyncs_total: snap.dropped_vsyncs_total,
            p50_frame_ms: sanitize_nonneg_f64(snap.p50_frame_ms, 0.0),
            p95_frame_ms: sanitize_nonneg_f64(snap.p95_frame_ms, 0.0),
            p99_frame_ms: sanitize_nonneg_f64(snap.p99_frame_ms, 0.0),
            max_frame_ms: sanitize_nonneg_f64(snap.max_frame_ms, 0.0),
            lock_wait_p95_ms: sanitize_nonneg_f64(snap.lock_wait_p95_ms, 0.0),
            fast_blit_ratio_pct: sanitize_score_100(snap.fast_blit_ratio_pct),
            restyle_coalesce_savings_pct: sanitize_score_100(snap.restyle_coalesce_savings_pct),
            quality_tier,
            worst_jank_seen,
        }
    }

    /// Percentage of rendered frames meeting the target VSync frame deadline.
    #[must_use]
    pub fn on_time_frame_pct(&self) -> f64 {
        if self.total_frames == 0 {
            return 100.0;
        }
        let clean = self.total_frames.saturating_sub(self.jank_frames);
        sanitize_score_100((clean as f64 / self.total_frames as f64) * 100.0)
    }

    /// True if `engineLock` UI-thread blocking exceeded safe 4 ms budget during touch scrolling.
    #[must_use]
    pub fn has_lock_contention(&self) -> bool {
        self.lock_wait_p95_ms > 4.0
    }
}

/// Detected cause behind a drop in scroll/render smoothness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SmoothnessBottleneck {
    None,
    EngineLockContention,
    RestyleAnimationStorm,
    SlowLayoutOrPaint,
    ScrollBlitMissBurst,
    FreezeStall,
}

impl SmoothnessBottleneck {
    /// Returns stable snake_case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::EngineLockContention => "engine_lock_contention",
            Self::RestyleAnimationStorm => "restyle_animation_storm",
            Self::SlowLayoutOrPaint => "slow_layout_or_paint",
            Self::ScrollBlitMissBurst => "scroll_blit_miss_burst",
            Self::FreezeStall => "freeze_stall",
        }
    }
}

/// Policy thresholds configuring [`FrameSmoothnessGuardrail`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothnessGuardrailConfig {
    pub target_budget_ms: f64,
    pub max_acceptable_lock_wait_p95_ms: f64,
    pub max_acceptable_p95_frame_ms: f64,
    pub freeze_alarm_threshold_ms: f64,
    pub min_expected_coalesce_pct_under_load: f64,
}

impl Default for SmoothnessGuardrailConfig {
    fn default() -> Self {
        Self {
            target_budget_ms: TARGET_60HZ_FRAME_BUDGET_MS,
            max_acceptable_lock_wait_p95_ms: 4.0,
            max_acceptable_p95_frame_ms: 20.0,
            freeze_alarm_threshold_ms: 85.0,
            min_expected_coalesce_pct_under_load: 25.0,
        }
    }
}

/// Evaluates frame cadence, animation spinner coalescing, and lock contention per tab.
#[derive(Debug, Clone)]
pub struct FrameSmoothnessGuardrail {
    config: SmoothnessGuardrailConfig,
    history: VecDeque<FrameSmoothnessSample>,
    last_sample: Option<FrameSmoothnessSample>,
    last_bottleneck: SmoothnessBottleneck,
    lock_contention_incidents: u64,
    restyle_storm_incidents: u64,
    freeze_incidents: u64,
    total_samples: u64,
    cumulative_score_ema: f64,
}

impl Default for FrameSmoothnessGuardrail {
    fn default() -> Self {
        Self::new(SmoothnessGuardrailConfig::default())
    }
}

impl FrameSmoothnessGuardrail {
    /// Constructs a new smoothness guardrail with the given thresholds.
    #[must_use]
    pub fn new(config: SmoothnessGuardrailConfig) -> Self {
        Self {
            config,
            history: VecDeque::new(),
            last_sample: None,
            last_bottleneck: SmoothnessBottleneck::None,
            lock_contention_incidents: 0,
            restyle_storm_incidents: 0,
            freeze_incidents: 0,
            total_samples: 0,
            cumulative_score_ema: 100.0,
        }
    }

    /// Computes instantaneous score `[0.0, 100.0]` for a [`FrameSmoothnessSample`] and classifies
    /// the primary bottleneck if degraded.
    #[must_use]
    pub fn evaluate_sample(&self, s: &FrameSmoothnessSample) -> (f64, SmoothnessBottleneck) {
        if s.total_frames == 0 {
            return (100.0, SmoothnessBottleneck::None);
        }

        let on_time = s.on_time_frame_pct();
        let lock_penalty = if s.lock_wait_p95_ms > self.config.max_acceptable_lock_wait_p95_ms {
            ((s.lock_wait_p95_ms - self.config.max_acceptable_lock_wait_p95_ms) * 4.5).min(30.0)
        } else {
            0.0
        };
        let p95_penalty = if s.p95_frame_ms > self.config.max_acceptable_p95_frame_ms {
            ((s.p95_frame_ms - self.config.max_acceptable_p95_frame_ms) * 1.4).min(28.0)
        } else {
            0.0
        };
        let freeze_penalty = (s.freeze_frames as f64 * 8.0).min(35.0);
        let fast_blit_bonus = (s.fast_blit_ratio_pct * 0.05).min(5.0);
        let coalesce_bonus = (s.restyle_coalesce_savings_pct * 0.04).min(4.0);

        let score = sanitize_score_100(
            on_time - lock_penalty - p95_penalty - freeze_penalty + fast_blit_bonus + coalesce_bonus,
        );

        let bottleneck = if s.freeze_frames > 0 || s.max_frame_ms >= self.config.freeze_alarm_threshold_ms
        {
            SmoothnessBottleneck::FreezeStall
        } else if s.lock_wait_p95_ms > self.config.max_acceptable_lock_wait_p95_ms {
            SmoothnessBottleneck::EngineLockContention
        } else if s.p95_frame_ms > self.config.max_acceptable_p95_frame_ms
            && s.restyle_coalesce_savings_pct < self.config.min_expected_coalesce_pct_under_load
        {
            SmoothnessBottleneck::RestyleAnimationStorm
        } else if s.p95_frame_ms > self.config.max_acceptable_p95_frame_ms {
            SmoothnessBottleneck::SlowLayoutOrPaint
        } else if s.jank_frames > 5 && s.fast_blit_ratio_pct < 20.0 {
            SmoothnessBottleneck::ScrollBlitMissBurst
        } else {
            SmoothnessBottleneck::None
        };

        (score, bottleneck)
    }

    /// Ingests a sample from `SmoothScrollCoordinator::health_snapshot()`, returning any triggered anomaly.
    pub fn record_sample(
        &mut self,
        tab_id: u64,
        sample: FrameSmoothnessSample,
    ) -> Option<RuntimeAnomalyEvent> {
        self.total_samples = self.total_samples.saturating_add(1);
        let (inst_score, bottleneck) = self.evaluate_sample(&sample);
        self.cumulative_score_ema = if self.total_samples == 1 {
            inst_score
        } else {
            self.cumulative_score_ema * 0.70 + inst_score * 0.30
        };
        self.last_bottleneck = bottleneck;
        self.last_sample = Some(sample);
        push_bounded(&mut self.history, sample, MAX_SMOOTHNESS_HISTORY_SAMPLES);

        match bottleneck {
            SmoothnessBottleneck::EngineLockContention => {
                self.lock_contention_incidents = self.lock_contention_incidents.saturating_add(1);
                Some(RuntimeAnomalyEvent {
                    sequence_id: self.total_samples,
                    timestamp_ms: sample.timestamp_ms,
                    tab_id,
                    domain: SubsystemDomain::ScrollScheduler,
                    severity: AnomalySeverity::High,
                    code: "engine_lock_scroll_contention",
                    detail: format!(
                        "engineLock p95 wait {:.2}ms (> {:.2}ms target)",
                        sample.lock_wait_p95_ms, self.config.max_acceptable_lock_wait_p95_ms
                    ),
                    recommended_action: RemediationAction::ShrinkBackgroundTimerSlice,
                })
            }
            SmoothnessBottleneck::RestyleAnimationStorm => {
                self.restyle_storm_incidents = self.restyle_storm_incidents.saturating_add(1);
                Some(RuntimeAnomalyEvent {
                    sequence_id: self.total_samples,
                    timestamp_ms: sample.timestamp_ms,
                    tab_id,
                    domain: SubsystemDomain::ScrollScheduler,
                    severity: AnomalySeverity::High,
                    code: "spinner_restyle_storm_detected",
                    detail: format!(
                        "p95 frame {:.1}ms with only {:.1}% restyle coalesce savings",
                        sample.p95_frame_ms, sample.restyle_coalesce_savings_pct
                    ),
                    recommended_action: RemediationAction::ThrottleAnimationsForTouch,
                })
            }
            SmoothnessBottleneck::FreezeStall => {
                self.freeze_incidents = self.freeze_incidents.saturating_add(1);
                Some(RuntimeAnomalyEvent {
                    sequence_id: self.total_samples,
                    timestamp_ms: sample.timestamp_ms,
                    tab_id,
                    domain: SubsystemDomain::ScrollScheduler,
                    severity: AnomalySeverity::Critical,
                    code: "scroll_frame_freeze_stall",
                    detail: format!(
                        "freeze_frames={}, max_frame={:.1}ms, worst_jank={:?}",
                        sample.freeze_frames, sample.max_frame_ms, sample.worst_jank_seen
                    ),
                    recommended_action: RemediationAction::ThrottleAnimationsForTouch,
                })
            }
            _ => None,
        }
    }

    /// Convenience helper serializing a [`SmoothScrollCoordinator`] via [`SmoothScrollDiagnosticsJson`].
    #[must_use]
    pub fn format_coordinator_json(coord: &SmoothScrollCoordinator, now_ns: u64) -> String {
        SmoothScrollDiagnosticsJson::serialize(coord, FrameTimestampNs::from_nanos(now_ns), false)
    }

    /// Normalized `[0.0, 100.0]` smoothness score.
    #[must_use]
    pub fn health_score(&self) -> f64 {
        sanitize_score_100(self.cumulative_score_ema)
    }

    /// Most recent bottleneck identified.
    #[must_use]
    pub const fn last_bottleneck(&self) -> SmoothnessBottleneck {
        self.last_bottleneck
    }

    /// Most recent sample, if any.
    #[must_use]
    pub const fn last_sample(&self) -> Option<FrameSmoothnessSample> {
        self.last_sample
    }

    /// Cumulative freeze stall incidents detected.
    #[must_use]
    pub const fn freeze_incidents(&self) -> u64 {
        self.freeze_incidents
    }

    /// Cumulative lock contention incidents detected.
    #[must_use]
    pub const fn lock_contention_incidents(&self) -> u64 {
        self.lock_contention_incidents
    }
}

// ============================================================================
// Section 4: Media Streaming Resilience & Image Memory Bomb Supervisor
// ============================================================================

/// Combined media streaming & image decode/memory health snapshot for a single tab.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaAndImageHealthSample {
    pub timestamp_ms: u64,
    pub streaming_score: u8,
    pub mse_used_bytes: usize,
    pub mse_quota_bytes: usize,
    pub mse_evicted_bytes: u64,
    pub mse_quota_rejections: u64,
    pub container_anomalies_repaired: u64,
    pub negative_cts_fixed: u64,
    pub total_rebuffer_count: u64,
    pub in_audio_only_emergency: bool,
    pub has_fatal_video_error: bool,
    pub images_sniffed: u64,
    pub bombs_blocked: u64,
    pub corrupt_images_recovered: u64,
    pub bytes_saved_total: u64,
    pub image_live_bytes: usize,
    pub image_pressure: MemoryPressureLevel,
}

impl MediaAndImageHealthSample {
    /// Builds a unified sample from [`StreamingHealthReport`] and [`ImageDecodeStatsReport`].
    #[must_use]
    pub fn from_reports(
        stream: &StreamingHealthReport,
        img: &ImageDecodeStatsReport,
        timestamp_ms: u64,
    ) -> Self {
        Self {
            timestamp_ms,
            streaming_score: stream.resilience_score,
            mse_used_bytes: stream.mse_used_bytes,
            mse_quota_bytes: stream.mse_quota_bytes,
            mse_evicted_bytes: stream.mse_evicted_bytes,
            mse_quota_rejections: stream.mse_quota_rejections,
            container_anomalies_repaired: stream.container_anomalies_detected,
            negative_cts_fixed: stream.negative_cts_fixed,
            total_rebuffer_count: stream.total_rebuffer_count,
            in_audio_only_emergency: stream.in_audio_only_emergency,
            has_fatal_video_error: stream.fatal_error_code.is_some(),
            images_sniffed: img.total_sniffed,
            bombs_blocked: img.bombs_blocked_count,
            corrupt_images_recovered: img.corrupt_recovered_count,
            bytes_saved_total: img
                .bytes_saved_by_display_downscale
                .saturating_add(img.bytes_saved_by_frame_governor),
            image_live_bytes: img.current_global_bytes,
            image_pressure: img.current_pressure,
        }
    }

    /// True when either video quota utilization (>92%) or image RAM pressure is critical/emergency.
    #[must_use]
    pub fn is_under_memory_pressure(&self) -> bool {
        let mse_pct = if self.mse_quota_bytes > 0 {
            (self.mse_used_bytes as f64 / self.mse_quota_bytes as f64) * 100.0
        } else {
            0.0
        };
        mse_pct >= 92.0
            || matches!(
                self.image_pressure,
                MemoryPressureLevel::Critical | MemoryPressureLevel::EmergencyEvict
            )
    }
}

/// Supervises video streaming resilience and image OOM/decompression-bomb protections.
#[derive(Debug, Clone)]
pub struct MediaAndImageStabilitySupervisor {
    history: VecDeque<MediaAndImageHealthSample>,
    last_sample: Option<MediaAndImageHealthSample>,
    last_playback_error: Option<PlaybackErrorClass>,
    playback_errors_recovered: u64,
    bombs_blocked_total: u64,
    critical_memory_events: u64,
    fatal_video_failures: u64,
    total_samples: u64,
}

impl Default for MediaAndImageStabilitySupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaAndImageStabilitySupervisor {
    /// Creates an empty media and image stability supervisor.
    #[must_use]
    pub fn new() -> Self {
        Self {
            history: VecDeque::new(),
            last_sample: None,
            last_playback_error: None,
            playback_errors_recovered: 0,
            bombs_blocked_total: 0,
            critical_memory_events: 0,
            fatal_video_failures: 0,
            total_samples: 0,
        }
    }

    /// Records combined streaming & image memory telemetry and emits any actionable anomaly.
    pub fn record_reports(
        &mut self,
        tab_id: u64,
        stream: &StreamingHealthReport,
        img: &ImageDecodeStatsReport,
        timestamp_ms: u64,
    ) -> Option<RuntimeAnomalyEvent> {
        let sample = MediaAndImageHealthSample::from_reports(stream, img, timestamp_ms);
        self.total_samples = self.total_samples.saturating_add(1);
        let prev_bombs = self.last_sample.as_ref().map_or(0, |p| p.bombs_blocked);
        if sample.bombs_blocked > prev_bombs {
            self.bombs_blocked_total = self
                .bombs_blocked_total
                .saturating_add(sample.bombs_blocked - prev_bombs);
        }

        let under_pressure = sample.is_under_memory_pressure();
        if under_pressure {
            self.critical_memory_events = self.critical_memory_events.saturating_add(1);
        }
        if sample.has_fatal_video_error {
            self.fatal_video_failures = self.fatal_video_failures.saturating_add(1);
        }

        self.last_sample = Some(sample.clone());
        push_bounded(&mut self.history, sample.clone(), MAX_SMOOTHNESS_HISTORY_SAMPLES);

        if sample.has_fatal_video_error {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_samples,
                timestamp_ms,
                tab_id,
                domain: SubsystemDomain::MediaStreaming,
                severity: AnomalySeverity::Critical,
                code: "video_fatal_playback_error",
                detail: format!(
                    "fatal stream error={} (decoder={:?}, abr={})",
                    stream.fatal_error_code.as_deref().unwrap_or("unknown"),
                    stream.active_decoder,
                    stream.active_abr_rung_id
                ),
                recommended_action: RemediationAction::DowngradeAbrAndEnableSoftwareCodec,
            });
        }

        if matches!(sample.image_pressure, MemoryPressureLevel::EmergencyEvict) {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_samples,
                timestamp_ms,
                tab_id,
                domain: SubsystemDomain::ImageDecodeMemory,
                severity: AnomalySeverity::High,
                code: "image_memory_emergency_pressure",
                detail: format!(
                    "live_bytes={} MiB, bombs_blocked={}, bytes_saved={} MiB",
                    sample.image_live_bytes / (1024 * 1024),
                    sample.bombs_blocked,
                    sample.bytes_saved_total / (1024 * 1024)
                ),
                recommended_action: RemediationAction::EvictImagesAndCapAnimations,
            });
        }

        if sample.in_audio_only_emergency {
            return Some(RuntimeAnomalyEvent {
                sequence_id: self.total_samples,
                timestamp_ms,
                tab_id,
                domain: SubsystemDomain::MediaStreaming,
                severity: AnomalySeverity::Warning,
                code: "video_audio_only_emergency_fallback",
                detail: format!(
                    "rebuffers={}, healthy_mirrors={}/{}",
                    sample.total_rebuffer_count, stream.healthy_mirrors, stream.total_mirrors
                ),
                recommended_action: RemediationAction::DowngradeAbrAndEnableSoftwareCodec,
            });
        }

        None
    }

    /// Classifies an ExoPlayer / MSE playback failure and maps it to a runtime remediation.
    pub fn record_playback_error(
        &mut self,
        tab_id: u64,
        err: PlaybackErrorClass,
        detail: impl Into<String>,
        timestamp_ms: u64,
    ) -> RuntimeAnomalyEvent {
        self.last_playback_error = Some(err);
        self.playback_errors_recovered = self.playback_errors_recovered.saturating_add(1);
        let (severity, action, code) = match err {
            PlaybackErrorClass::HttpRefererBlocked => (
                AnomalySeverity::Warning,
                RemediationAction::RefreshManifestDropReferer,
                "video_http_referer_403_recovery",
            ),
            PlaybackErrorClass::HlsPlaylistStale => (
                AnomalySeverity::Warning,
                RemediationAction::RefreshManifestDropReferer,
                "video_manifest_expired_stale_refresh",
            ),
            PlaybackErrorClass::MseQuotaExceeded => (
                AnomalySeverity::High,
                RemediationAction::EvictImagesAndCapAnimations,
                "video_mse_quota_eviction_triggered",
            ),
            PlaybackErrorClass::HardwareCodecInitFail
            | PlaybackErrorClass::UnsupportedProfile10Bit => (
                AnomalySeverity::High,
                RemediationAction::DowngradeAbrAndEnableSoftwareCodec,
                "video_software_codec_fallback",
            ),
            _ => (
                AnomalySeverity::Warning,
                RemediationAction::DowngradeAbrAndEnableSoftwareCodec,
                "video_stream_recovery",
            ),
        };

        RuntimeAnomalyEvent {
            sequence_id: self.playback_errors_recovered,
            timestamp_ms,
            tab_id,
            domain: SubsystemDomain::MediaStreaming,
            severity,
            code,
            detail: detail.into(),
            recommended_action: action,
        }
    }

    /// Computes `[0.0, 100.0]` combined media + image stability score.
    #[must_use]
    pub fn health_score(&self) -> f64 {
        let Some(ref last) = self.last_sample else {
            return 100.0;
        };
        let stream_part = f64::from(last.streaming_score);
        let img_part = match last.image_pressure {
            MemoryPressureLevel::Normal => 100.0,
            MemoryPressureLevel::Elevated => 85.0,
            MemoryPressureLevel::Critical => 62.0,
            MemoryPressureLevel::EmergencyEvict => 40.0,
        };
        let mut combined = stream_part * 0.50 + img_part * 0.50;
        if last.has_fatal_video_error {
            combined -= 25.0;
        } else if last.in_audio_only_emergency {
            combined -= 10.0;
        }
        sanitize_score_100(combined)
    }

    /// Total decompression bombs blocked cleanly before allocation.
    #[must_use]
    pub const fn bombs_blocked_total(&self) -> u64 {
        self.bombs_blocked_total
    }

    /// Total recovered playback errors handled cleanly.
    #[must_use]
    pub const fn playback_errors_recovered(&self) -> u64 {
        self.playback_errors_recovered
    }

    /// Last snapshot recorded.
    #[must_use]
    pub const fn last_sample(&self) -> Option<&MediaAndImageHealthSample> {
        self.last_sample.as_ref()
    }
}

// ============================================================================
// Section 5: Unified Multi-Tab Health Hub & Automated Remediation Planner
// ============================================================================

/// Customizable weights for computing composite tab health `[0.0, 100.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RuntimeHealthWeights {
    pub search_weight: f64,
    pub viewport_weight: f64,
    pub smoothness_weight: f64,
    pub media_image_weight: f64,
}

impl Default for RuntimeHealthWeights {
    fn default() -> Self {
        Self {
            search_weight: WEIGHT_SEARCH_INTEGRITY,
            viewport_weight: WEIGHT_VIEWPORT_CONTAINMENT,
            smoothness_weight: WEIGHT_FRAME_SMOOTHNESS,
            media_image_weight: WEIGHT_MEDIA_IMAGE_STABILITY,
        }
    }
}

impl RuntimeHealthWeights {
    /// Validates and normalizes custom weights so they sum to `1.0`.
    pub fn normalized(self) -> Result<Self, RuntimeHealthError> {
        let s = sanitize_nonneg_f64(self.search_weight, 0.0);
        let v = sanitize_nonneg_f64(self.viewport_weight, 0.0);
        let f = sanitize_nonneg_f64(self.smoothness_weight, 0.0);
        let m = sanitize_nonneg_f64(self.media_image_weight, 0.0);
        let total = s + v + f + m;
        if total <= 1e-9 || !total.is_finite() {
            return Err(RuntimeHealthError::InvalidWeights);
        }
        Ok(Self {
            search_weight: sanitize_unit_f64(s / total, 0.25),
            viewport_weight: sanitize_unit_f64(v / total, 0.25),
            smoothness_weight: sanitize_unit_f64(f / total, 0.25),
            media_image_weight: sanitize_unit_f64(m / total, 0.25),
        })
    }

    /// Computes weighted composite score from the four pillar scores `[0.0, 100.0]`.
    #[must_use]
    pub fn composite_score(&self, search: f64, viewport: f64, smoothness: f64, media_img: f64) -> f64 {
        let sum = self.search_weight * sanitize_score_100(search)
            + self.viewport_weight * sanitize_score_100(viewport)
            + self.smoothness_weight * sanitize_score_100(smoothness)
            + self.media_image_weight * sanitize_score_100(media_img);
        let denom =
            self.search_weight + self.viewport_weight + self.smoothness_weight + self.media_image_weight;
        if denom <= 1e-9 {
            return 0.0;
        }
        sanitize_score_100(sum / denom)
    }
}

/// Actionable remediation checklist generated for a tab or global browser session.
#[derive(Debug, Clone, PartialEq)]
pub struct RemediationPlan {
    pub tab_id: u64,
    pub grade: StabilityGrade,
    pub composite_score: f64,
    pub actions: Vec<RemediationAction>,
    pub urgent_reason: Option<String>,
}

impl RemediationPlan {
    /// Returns true if at least one active corrective intervention is recommended.
    #[must_use]
    pub fn requires_intervention(&self) -> bool {
        self.actions.iter().any(|&a| a != RemediationAction::None)
    }
}

/// Complete per-tab health context holding viewport, smoothness, and media/image monitors.
#[derive(Debug, Clone)]
pub struct TabRuntimeHealthContext {
    pub tab_id: u64,
    pub url: String,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub desktop_mode: bool,
    pub viewport_monitor: ViewportContainmentMonitor,
    pub smoothness_guardrail: FrameSmoothnessGuardrail,
    pub media_supervisor: MediaAndImageStabilitySupervisor,
    pub last_updated_ms: u64,
    pub navigation_count: u64,
}

impl TabRuntimeHealthContext {
    /// Initializes a health monitoring context for `tab_id` and viewport dimensions.
    pub fn new(tab_id: u64, viewport_width_px: u32, viewport_height_px: u32) -> Result<Self, RuntimeHealthError> {
        if tab_id == 0 {
            return Err(RuntimeHealthError::InvalidTabId);
        }
        if viewport_width_px == 0 || viewport_height_px == 0 {
            return Err(RuntimeHealthError::InvalidViewport {
                width: viewport_width_px,
                height: viewport_height_px,
            });
        }
        Ok(Self {
            tab_id,
            url: String::new(),
            viewport_width_px,
            viewport_height_px,
            desktop_mode: false,
            viewport_monitor: ViewportContainmentMonitor::new(),
            smoothness_guardrail: FrameSmoothnessGuardrail::default(),
            media_supervisor: MediaAndImageStabilitySupervisor::new(),
            last_updated_ms: 0,
            navigation_count: 0,
        })
    }

    /// Resets per-navigation transient bottleneck history cleanly when navigating to a new document.
    pub fn on_navigate(&mut self, url: impl Into<String>, timestamp_ms: u64) {
        self.url = url.into();
        self.last_updated_ms = timestamp_ms;
        self.navigation_count = self.navigation_count.saturating_add(1);
    }

    /// Evaluates composite health across viewport boundary, frame smoothness, media & search.
    #[must_use]
    pub fn compute_remediation_plan(
        &self,
        search_score: f64,
        has_search_breach: bool,
        weights: &RuntimeHealthWeights,
    ) -> RemediationPlan {
        let vp_score = self.viewport_monitor.health_score();
        let sm_score = self.smoothness_guardrail.health_score();
        let mi_score = self.media_supervisor.health_score();
        let composite = weights.composite_score(search_score, vp_score, sm_score, mi_score);

        let critical_flag = has_search_breach
            || self.viewport_monitor.total_mobile_leaks_detected() > 0
            || self.smoothness_guardrail.freeze_incidents() > 0;
        let grade = StabilityGrade::from_score(composite, critical_flag);

        let mut actions = Vec::new();
        let mut urgent_reason: Option<String> = None;

        if has_search_breach {
            actions.push(RemediationAction::EnforceProviderIsolation);
            urgent_reason = Some("search provider isolation violation".to_string());
        }
        if self.viewport_monitor.total_mobile_leaks_detected() > 0 {
            actions.push(RemediationAction::ReclampMobileViewport);
            if urgent_reason.is_none() {
                urgent_reason = Some("mobile horizontal screen overflow detected".to_string());
            }
        }
        if self.viewport_monitor.last_sample().is_some_and(|s| !s.is_mobile_boundary_intact()) {
            actions.push(RemediationAction::EnforceVerticalAxisLock);
        }
        match self.smoothness_guardrail.last_bottleneck() {
            SmoothnessBottleneck::EngineLockContention => {
                actions.push(RemediationAction::ShrinkBackgroundTimerSlice);
                if urgent_reason.is_none() {
                    urgent_reason = Some("engineLock contention slowing touch scroll".to_string());
                }
            }
            SmoothnessBottleneck::RestyleAnimationStorm | SmoothnessBottleneck::FreezeStall => {
                actions.push(RemediationAction::ThrottleAnimationsForTouch);
                if urgent_reason.is_none() {
                    urgent_reason = Some("loading/animation restyle stall detected".to_string());
                }
            }
            _ => {}
        }
        if let Some(media) = self.media_supervisor.last_sample() {
            if matches!(
                media.image_pressure,
                MemoryPressureLevel::Critical | MemoryPressureLevel::EmergencyEvict
            ) {
                actions.push(RemediationAction::EvictImagesAndCapAnimations);
                if urgent_reason.is_none() {
                    urgent_reason = Some("high image RGBA memory pressure".to_string());
                }
            }
            if media.has_fatal_video_error || media.in_audio_only_emergency {
                actions.push(RemediationAction::DowngradeAbrAndEnableSoftwareCodec);
                if urgent_reason.is_none() {
                    urgent_reason = Some("video stream stall or decoder fallback active".to_string());
                }
            }
        }
        if actions.is_empty() {
            actions.push(RemediationAction::None);
        }

        RemediationPlan {
            tab_id: self.tab_id,
            grade,
            composite_score: composite,
            actions,
            urgent_reason,
        }
    }
}

/// Global cross-tab summary produced by [`UnifiedRuntimeHealthHub::global_summary`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalRuntimeHealthSummary {
    pub active_tab_id: u64,
    pub tracked_tabs: usize,
    pub grade: StabilityGrade,
    pub overall_score: f64,
    pub search_score: f64,
    pub viewport_score: f64,
    pub smoothness_score: f64,
    pub media_image_score: f64,
    pub total_anomalies_recorded: u64,
    pub search_isolation_breaches: u64,
    pub mobile_overflow_leaks: u64,
    pub diagonal_wobbles_suppressed: u64,
    pub boxes_clamped_total: u64,
    pub carousels_preserved_total: u64,
    pub freeze_stalls_total: u64,
    pub bombs_blocked_total: u64,
    pub image_bytes_saved_total: u64,
    pub playback_errors_recovered_total: u64,
}

/// Unified production health & intervention coordinator wired into `NirvanaEngine`.
#[derive(Debug, Clone)]
pub struct UnifiedRuntimeHealthHub {
    weights: RuntimeHealthWeights,
    search_supervisor: SearchPipelineSupervisor,
    tabs: HashMap<u64, TabRuntimeHealthContext>,
    active_tab_id: u64,
    anomalies: VecDeque<RuntimeAnomalyEvent>,
    total_anomalies: u64,
    last_dedup_key: Option<(u64, &'static str, u64)>,
    mitigation_ledger: RuntimeMitigationLedger,
}

impl Default for UnifiedRuntimeHealthHub {
    fn default() -> Self {
        Self::new(RuntimeHealthWeights::default())
    }
}

impl UnifiedRuntimeHealthHub {
    /// Builds a new runtime health hub with normalized default weights.
    #[must_use]
    pub fn new(weights: RuntimeHealthWeights) -> Self {
        let norm = weights.normalized().unwrap_or_default();
        let mut tabs = HashMap::new();
        if let Ok(default_tab) = TabRuntimeHealthContext::new(1, 360, 800) {
            tabs.insert(1, default_tab);
        }
        Self {
            weights: norm,
            search_supervisor: SearchPipelineSupervisor::new(),
            tabs,
            active_tab_id: 1,
            anomalies: VecDeque::new(),
            total_anomalies: 0,
            last_dedup_key: None,
            mitigation_ledger: RuntimeMitigationLedger::new(),
        }
    }

    /// Registers or updates the active tab viewport geometry cleanly.
    pub fn ensure_tab(
        &mut self,
        tab_id: u64,
        viewport_width_px: u32,
        viewport_height_px: u32,
    ) -> Result<&mut TabRuntimeHealthContext, RuntimeHealthError> {
        if tab_id == 0 {
            return Err(RuntimeHealthError::InvalidTabId);
        }
        if viewport_width_px == 0 || viewport_height_px == 0 {
            return Err(RuntimeHealthError::InvalidViewport {
                width: viewport_width_px,
                height: viewport_height_px,
            });
        }
        self.active_tab_id = tab_id;
        let entry = self.tabs.entry(tab_id).or_insert_with(|| TabRuntimeHealthContext {
            tab_id,
            url: String::new(),
            viewport_width_px,
            viewport_height_px,
            desktop_mode: false,
            viewport_monitor: ViewportContainmentMonitor::new(),
            smoothness_guardrail: FrameSmoothnessGuardrail::default(),
            media_supervisor: MediaAndImageStabilitySupervisor::new(),
            last_updated_ms: 0,
            navigation_count: 0,
        });
        entry.viewport_width_px = viewport_width_px;
        entry.viewport_height_px = viewport_height_px;
        Ok(entry)
    }

    /// Removes a closed tab cleanly so background tab metrics never leak memory.
    pub fn close_tab(&mut self, tab_id: u64) -> bool {
        if self.tabs.len() <= 1 && self.tabs.contains_key(&tab_id) {
            return false;
        }
        let removed = self.tabs.remove(&tab_id).is_some();
        if self.active_tab_id == tab_id
            && let Some(&next_id) = self.tabs.keys().min()
        {
            self.active_tab_id = next_id;
        }
        removed
    }

    fn push_anomaly(&mut self, mut ev: RuntimeAnomalyEvent) {
        // Coalesce identical consecutive anomaly codes emitted on the same tab within 250ms.
        if let Some((prev_tab, prev_code, prev_ms)) = self.last_dedup_key
            && prev_tab == ev.tab_id
            && prev_code == ev.code
            && ev.timestamp_ms.saturating_sub(prev_ms) < 250
        {
            return;
        }
        self.total_anomalies = self.total_anomalies.saturating_add(1);
        ev.sequence_id = self.total_anomalies;
        self.last_dedup_key = Some((ev.tab_id, ev.code, ev.timestamp_ms));
        push_bounded(&mut self.anomalies, ev, MAX_RUNTIME_ANOMALIES);
    }

    /// Records a search engine dispatch outcome cleanly.
    pub fn record_search_outcome(
        &mut self,
        requested: SearchProvider,
        outcome: &SearchAttemptOutcome,
        latency_ms: u64,
        timestamp_ms: u64,
    ) {
        self.mitigation_ledger.record_search_latency(
            MonitoredSearchProvider::from_provider(requested),
            latency_ms,
            timestamp_ms,
        );
        if matches!(outcome, SearchAttemptOutcome::Success { .. }) {
            self.mitigation_ledger.note_serp_isolation_verified();
        }
        if let Some(ev) =
            self.search_supervisor
                .record_outcome(requested, outcome, latency_ms, timestamp_ms)
        {
            if matches!(ev.recommended_action, RemediationAction::EnforceProviderIsolation) {
                self.mitigation_ledger.note_search_breach_blocked();
            }
            self.push_anomaly(ev);
        }
    }

    /// Records a raw search sample cleanly.
    pub fn record_search_sample(&mut self, sample: SearchDispatchSample) {
        self.mitigation_ledger.record_search_latency(
            sample.requested,
            sample.latency_ms,
            sample.timestamp_ms,
        );
        if sample.requested == sample.served_by {
            self.mitigation_ledger.note_serp_isolation_verified();
        }
        if let Some(ev) = self.search_supervisor.record_sample(sample) {
            if matches!(ev.recommended_action, RemediationAction::EnforceProviderIsolation) {
                self.mitigation_ledger.note_search_breach_blocked();
            }
            self.push_anomaly(ev);
        }
    }

    /// Records a tab's layout containment pass (`MobileViewportGuard::enforce_and_measure`).
    pub fn record_containment_report(
        &mut self,
        tab_id: u64,
        viewport_w: u32,
        viewport_h: u32,
        desktop_mode: bool,
        report: &ContainmentReport,
        timestamp_ms: u64,
    ) {
        let sample = ViewportAuditSample::from_containment_report(
            viewport_w as f32,
            viewport_h as f32,
            desktop_mode,
            report,
            timestamp_ms,
        );
        let residual_overflow = if sample.is_mobile_boundary_intact() {
            0.0
        } else {
            sample.max_scroll_x_px.max(1.0)
        };
        self.mitigation_ledger.record_viewport_containment(
            sample.clamped_box_count as u64,
            sample.preserved_inner_scroller_count as u64,
            residual_overflow,
        );
        if let Ok(tab) = self.ensure_tab(tab_id, viewport_w.max(1), viewport_h.max(1)) {
            tab.desktop_mode = desktop_mode;
            tab.last_updated_ms = timestamp_ms;
            if let Some(ev) = tab.viewport_monitor.record_layout_audit(tab_id, sample) {
                self.push_anomaly(ev);
            }
        }
    }

    /// Records a touch scroll gesture arbitration step cleanly.
    pub fn record_gesture_audit(&mut self, tab_id: u64, audit: GestureAxisAudit) {
        let ts = audit.timestamp_ms;
        if audit.arbiter_state == AxisLockState::LockedVertical
            && audit.raw_dx.abs() >= 1.5
            && audit.applied_dx.abs() <= 0.1
        {
            self.mitigation_ledger.note_diagonal_wobble_suppressed();
        }
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_updated_ms = ts;
            if let Some(ev) = tab.viewport_monitor.record_gesture_step(tab_id, audit) {
                self.push_anomaly(ev);
            }
        }
    }

    /// Records smooth-scroll & animation frame timings from `SmoothScrollCoordinator`.
    pub fn record_smoothness_snapshot(
        &mut self,
        tab_id: u64,
        snap: &ScrollingHealthSnapshot,
        tier: QualityTier,
        worst_jank: JankSeverity,
        timestamp_ms: u64,
    ) {
        self.mitigation_ledger.record_smoothness_relief(
            snap.restyle_coalesce_savings_pct,
            snap.loading_paint_reduction_pct,
            snap.fast_blit_ratio_pct,
        );
        let sample = FrameSmoothnessSample::from_snapshot(snap, tier, worst_jank, timestamp_ms);
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_updated_ms = timestamp_ms;
            if let Some(ev) = tab.smoothness_guardrail.record_sample(tab_id, sample) {
                self.push_anomaly(ev);
            }
        }
    }

    /// Records combined video streaming & image memory telemetry.
    pub fn record_media_and_image_reports(
        &mut self,
        tab_id: u64,
        stream: &StreamingHealthReport,
        img: &ImageDecodeStatsReport,
        timestamp_ms: u64,
    ) {
        self.mitigation_ledger.record_media_image_protection(
            img.bombs_blocked_count,
            img.bytes_saved_by_display_downscale
                .saturating_add(img.bytes_saved_by_frame_governor),
            stream.total_rebuffer_count,
            stream.container_anomalies_detected,
        );
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_updated_ms = timestamp_ms;
            if let Some(ev) = tab
                .media_supervisor
                .record_reports(tab_id, stream, img, timestamp_ms)
            {
                self.push_anomaly(ev);
            }
        }
    }

    /// Records a recovered media playback error.
    pub fn record_playback_error(
        &mut self,
        tab_id: u64,
        err: PlaybackErrorClass,
        detail: impl Into<String>,
        timestamp_ms: u64,
    ) {
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_updated_ms = timestamp_ms;
            let ev = tab.media_supervisor.record_playback_error(tab_id, err, detail, timestamp_ms);
            self.push_anomaly(ev);
        }
    }

    /// Marks navigation start on `tab_id`.
    pub fn notify_navigation(&mut self, tab_id: u64, url: impl Into<String>, timestamp_ms: u64) {
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.on_navigate(url, timestamp_ms);
        }
    }

    /// Generates an actionable remediation plan for `tab_id`.
    #[must_use]
    pub fn plan_remediation(&self, tab_id: u64) -> Option<RemediationPlan> {
        let tab = self.tabs.get(&tab_id)?;
        let search_score = self.search_supervisor.health_score();
        let breach = self.search_supervisor.total_isolation_breaches() > 0;
        Some(tab.compute_remediation_plan(search_score, breach, &self.weights))
    }

    /// Aggregates overall browser stability across all tracked tabs and subsystems.
    #[must_use]
    pub fn global_summary(&self) -> GlobalRuntimeHealthSummary {
        let search_score = self.search_supervisor.health_score();
        let active_tab = self.tabs.get(&self.active_tab_id).or_else(|| self.tabs.values().next());

        let (viewport_score, smoothness_score, media_image_score) = match active_tab {
            Some(t) => (
                t.viewport_monitor.health_score(),
                t.smoothness_guardrail.health_score(),
                t.media_supervisor.health_score(),
            ),
            None => (100.0, 100.0, 100.0),
        };

        let overall = self
            .weights
            .composite_score(search_score, viewport_score, smoothness_score, media_image_score);

        let mut mobile_leaks = 0u64;
        let mut wobbles = 0u64;
        let mut clamped = 0u64;
        let mut carousels = 0u64;
        let mut freezes = 0u64;
        let mut bombs = 0u64;
        let mut bytes_saved = 0u64;
        let mut playback_recovered = 0u64;

        for tab in self.tabs.values() {
            mobile_leaks += tab.viewport_monitor.total_mobile_leaks_detected();
            wobbles += tab.viewport_monitor.diagonal_wobbles_suppressed();
            clamped += tab.viewport_monitor.total_boxes_clamped();
            carousels += tab.viewport_monitor.total_carousels_preserved();
            freezes += tab.smoothness_guardrail.freeze_incidents();
            bombs += tab.media_supervisor.bombs_blocked_total();
            if let Some(m) = tab.media_supervisor.last_sample() {
                bytes_saved = bytes_saved.saturating_add(m.bytes_saved_total);
            }
            playback_recovered += tab.media_supervisor.playback_errors_recovered();
        }

        let has_critical = self.search_supervisor.total_isolation_breaches() > 0
            || mobile_leaks > 0
            || freezes > 0;
        let grade = StabilityGrade::from_score(overall, has_critical);

        GlobalRuntimeHealthSummary {
            active_tab_id: self.active_tab_id,
            tracked_tabs: self.tabs.len(),
            grade,
            overall_score: overall,
            search_score,
            viewport_score,
            smoothness_score,
            media_image_score,
            total_anomalies_recorded: self.total_anomalies,
            search_isolation_breaches: self.search_supervisor.total_isolation_breaches(),
            mobile_overflow_leaks: mobile_leaks,
            diagonal_wobbles_suppressed: wobbles,
            boxes_clamped_total: clamped,
            carousels_preserved_total: carousels,
            freeze_stalls_total: freezes,
            bombs_blocked_total: bombs,
            image_bytes_saved_total: bytes_saved,
            playback_errors_recovered_total: playback_recovered,
        }
    }

    /// Exports global and active-tab diagnostics as clean RFC-8259 JSON.
    #[must_use]
    pub fn export_json(&self) -> String {
        let s = self.global_summary();
        let mut out = String::with_capacity(768);
        out.push('{');
        let _ = write!(out, "\"active_tab_id\":{},", s.active_tab_id);
        let _ = write!(out, "\"tracked_tabs\":{},", s.tracked_tabs);
        out.push_str("\"grade\":");
        json_escape_into(&mut out, s.grade.as_str());
        let _ = write!(out, ",\"overall_score\":{:.2},", s.overall_score);
        let _ = write!(out, "\"search_score\":{:.2},", s.search_score);
        let _ = write!(out, "\"viewport_score\":{:.2},", s.viewport_score);
        let _ = write!(out, "\"smoothness_score\":{:.2},", s.smoothness_score);
        let _ = write!(out, "\"media_image_score\":{:.2},", s.media_image_score);
        let _ = write!(out, "\"total_anomalies\":{},", s.total_anomalies_recorded);
        let _ = write!(
            out,
            "\"search_isolation_breaches\":{},",
            s.search_isolation_breaches
        );
        let _ = write!(out, "\"mobile_overflow_leaks\":{},", s.mobile_overflow_leaks);
        let _ = write!(
            out,
            "\"diagonal_wobbles_suppressed\":{},",
            s.diagonal_wobbles_suppressed
        );
        let _ = write!(out, "\"boxes_clamped\":{},", s.boxes_clamped_total);
        let _ = write!(out, "\"carousels_preserved\":{},", s.carousels_preserved_total);
        let _ = write!(out, "\"freeze_stalls\":{},", s.freeze_stalls_total);
        let _ = write!(out, "\"bombs_blocked\":{},", s.bombs_blocked_total);
        let _ = write!(out, "\"image_bytes_saved\":{},", s.image_bytes_saved_total);
        let _ = write!(
            out,
            "\"playback_errors_recovered\":{},",
            s.playback_errors_recovered_total
        );
        out.push_str("\"recent_anomalies\":[");
        let tail_start = self.anomalies.len().saturating_sub(8);
        for (idx, ev) in self.anomalies.iter().skip(tail_start).enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            let _ = write!(out, "\"seq\":{},\"ts\":{},\"tab\":{},", ev.sequence_id, ev.timestamp_ms, ev.tab_id);
            out.push_str("\"domain\":");
            json_escape_into(&mut out, ev.domain.as_str());
            out.push_str(",\"severity\":");
            json_escape_into(&mut out, ev.severity.as_str());
            out.push_str(",\"code\":");
            json_escape_into(&mut out, ev.code);
            out.push_str(",\"action\":");
            json_escape_into(&mut out, ev.recommended_action.as_str());
            out.push_str(",\"detail\":");
            json_escape_into(&mut out, &ev.detail);
            out.push('}');
        }
        out.push_str("],\"mitigations\":");
        self.mitigation_ledger.write_json_into(&mut out);
        out.push('}');
        out
    }

    /// Returns read-only slice view of recent anomalies.
    #[must_use]
    pub fn recent_anomalies(&self) -> &VecDeque<RuntimeAnomalyEvent> {
        &self.anomalies
    }

    /// Returns mutable reference to the search supervisor.
    #[must_use]
    pub fn search_supervisor(&self) -> &SearchPipelineSupervisor {
        &self.search_supervisor
    }
}

// ============================================================================
// Section 6: Adaptive Site Compatibility Policy & Runtime Invariant Advisor
// ============================================================================

/// High-level web workload class inferred from host/URL for proactive runtime tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SiteWorkloadProfile {
    VideoStreaming,
    ImageHeavyEcommerce,
    SocialInfiniteFeedSpa,
    SearchPortal,
    DocumentationOrWiki,
    GeneralWeb,
}

impl SiteWorkloadProfile {
    /// Returns stable snake_case name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VideoStreaming => "video_streaming",
            Self::ImageHeavyEcommerce => "image_heavy_ecommerce",
            Self::SocialInfiniteFeedSpa => "social_infinite_feed_spa",
            Self::SearchPortal => "search_portal",
            Self::DocumentationOrWiki => "documentation_or_wiki",
            Self::GeneralWeb => "general_web",
        }
    }
}

/// Concrete engine tuning parameters resolved for a destination site before/after commit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdaptiveSiteFixPolicy {
    pub profile: SiteWorkloadProfile,
    /// Horizontal subpixel bleed snapped cleanly to `0.0` (CSS px).
    pub mobile_bleed_tolerance_px: f32,
    /// Minimum restyle interval (ms) for spinners/skeletons while touch scrolling.
    pub spinner_scroll_coalesce_ms: u64,
    /// Max background image commits allowed per timer tick during active scroll.
    pub scroll_image_batch_cap: usize,
    /// MSE SourceBuffer RAM ceiling (bytes) tuned for this workload.
    pub mse_quota_bytes: usize,
    /// Max decoded long-side pixel cap passed to `SafeDecodeOptions` for regular photos.
    pub image_max_dimension_px: u32,
    /// Whether `ViewportContainmentMonitor` prioritizes `overflow-x: auto` carousel preservation.
    pub preserve_horizontal_carousels: bool,
    /// Whether background script timers yield earlier (< 4 ms) when finger scroll starts.
    pub strict_scroll_timer_yield: bool,
}

impl Default for AdaptiveSiteFixPolicy {
    fn default() -> Self {
        Self::for_profile(SiteWorkloadProfile::GeneralWeb)
    }
}

impl AdaptiveSiteFixPolicy {
    /// Produces the tuned parameter set for a [`SiteWorkloadProfile`].
    #[must_use]
    pub const fn for_profile(profile: SiteWorkloadProfile) -> Self {
        match profile {
            SiteWorkloadProfile::VideoStreaming => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 80,
                scroll_image_batch_cap: 3,
                mse_quota_bytes: 64 * 1024 * 1024,
                image_max_dimension_px: 1536,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: true,
            },
            SiteWorkloadProfile::ImageHeavyEcommerce => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 100,
                scroll_image_batch_cap: 2,
                mse_quota_bytes: 32 * 1024 * 1024,
                image_max_dimension_px: 1440,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: true,
            },
            SiteWorkloadProfile::SocialInfiniteFeedSpa => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 120,
                scroll_image_batch_cap: 2,
                mse_quota_bytes: 48 * 1024 * 1024,
                image_max_dimension_px: 1440,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: true,
            },
            SiteWorkloadProfile::SearchPortal => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 66,
                scroll_image_batch_cap: 4,
                mse_quota_bytes: 24 * 1024 * 1024,
                image_max_dimension_px: 1024,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: false,
            },
            SiteWorkloadProfile::DocumentationOrWiki => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 50,
                scroll_image_batch_cap: 6,
                mse_quota_bytes: 24 * 1024 * 1024,
                image_max_dimension_px: 2048,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: false,
            },
            SiteWorkloadProfile::GeneralWeb => Self {
                profile,
                mobile_bleed_tolerance_px: 16.0,
                spinner_scroll_coalesce_ms: 80,
                scroll_image_batch_cap: 4,
                mse_quota_bytes: 48 * 1024 * 1024,
                image_max_dimension_px: 1920,
                preserve_horizontal_carousels: true,
                strict_scroll_timer_yield: true,
            },
        }
    }
}

/// Resolves workload profiles and per-site bug-fix policies from any URL or hostname.
#[derive(Debug, Clone, Default)]
pub struct SitePolicyResolver {
    custom_overrides: HashMap<String, SiteWorkloadProfile>,
}

impl SitePolicyResolver {
    /// Creates a resolver with built-in classifications for popular real-world web workloads.
    #[must_use]
    pub fn new() -> Self {
        Self {
            custom_overrides: HashMap::new(),
        }
    }

    /// Registers an explicit domain-suffix override (lowercased automatically).
    pub fn register_override(&mut self, host_suffix: impl Into<String>, profile: SiteWorkloadProfile) {
        let key = host_suffix.into().trim().to_ascii_lowercase();
        if !key.is_empty() {
            self.custom_overrides.insert(key, profile);
        }
    }

    /// Extracts host portion from URL string without external allocation panics.
    #[must_use]
    pub fn extract_host(url_or_host: &str) -> &str {
        let trimmed = url_or_host.trim();
        let after_scheme = trimmed
            .split_once("://")
            .map_or(trimmed, |(_, rest)| rest);
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        let without_auth = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        without_auth.split(':').next().unwrap_or("")
    }

    /// Classifies a URL/host into its [`SiteWorkloadProfile`].
    #[must_use]
    pub fn classify_url(&self, url_or_host: &str) -> SiteWorkloadProfile {
        let host = Self::extract_host(url_or_host).to_ascii_lowercase();
        if host.is_empty() {
            return SiteWorkloadProfile::GeneralWeb;
        }
        for (suffix, &profile) in &self.custom_overrides {
            if host == *suffix || host.ends_with(&format!(".{suffix}")) {
                return profile;
            }
        }
        if matches_any_domain(
            &host,
            &[
                "youtube.com",
                "youtu.be",
                "vimeo.com",
                "twitch.tv",
                "dailymotion.com",
                "hotstar.com",
                "jiocinema.com",
                "sonyliv.com",
                "zee5.com",
                "mxplayer.in",
                "netflix.com",
                "primevideo.com",
                "bilibili.com",
                "rumble.com",
            ],
        ) {
            return SiteWorkloadProfile::VideoStreaming;
        }
        if matches_any_domain(
            &host,
            &[
                "flipkart.com",
                "amazon.com",
                "amazon.in",
                "myntra.com",
                "ajio.com",
                "meesho.com",
                "nykaa.com",
                "snapdeal.com",
                "tatacliq.com",
                "zomato.com",
                "swiggy.com",
                "pinterest.com",
                "unsplash.com",
                "pexels.com",
            ],
        ) {
            return SiteWorkloadProfile::ImageHeavyEcommerce;
        }
        if matches_any_domain(
            &host,
            &[
                "reddit.com",
                "instagram.com",
                "x.com",
                "twitter.com",
                "facebook.com",
                "threads.net",
                "linkedin.com",
                "quora.com",
                "medium.com",
            ],
        ) {
            return SiteWorkloadProfile::SocialInfiniteFeedSpa;
        }
        if matches_any_domain(
            &host,
            &[
                "google.com",
                "google.co.in",
                "google.co.uk",
                "bing.com",
                "search.brave.com",
                "duckduckgo.com",
                "ecosia.org",
                "startpage.com",
                "kagi.com",
                "yandex.com",
            ],
        ) {
            return SiteWorkloadProfile::SearchPortal;
        }
        if matches_any_domain(
            &host,
            &[
                "wikipedia.org",
                "github.com",
                "stackoverflow.com",
                "developer.mozilla.org",
                "docs.rs",
                "crates.io",
                "rust-lang.org",
                "npmjs.com",
                "pypi.org",
                "sqlite.org",
                "ndtv.com",
                "bbc.com",
                "indianexpress.com",
                "thehindu.com",
                "hindustantimes.com",
            ],
        ) {
            return SiteWorkloadProfile::DocumentationOrWiki;
        }
        SiteWorkloadProfile::GeneralWeb
    }

    /// Resolves complete [`AdaptiveSiteFixPolicy`] for `url_or_host`.
    #[must_use]
    pub fn resolve_policy(&self, url_or_host: &str) -> AdaptiveSiteFixPolicy {
        AdaptiveSiteFixPolicy::for_profile(self.classify_url(url_or_host))
    }

    /// Resolves policy alongside provenance diagnostics showing whether an explicit override or
    /// built-in workload heuristic matched.
    #[must_use]
    pub fn resolve_with_diagnostics(&self, url_or_host: &str) -> SitePolicyMatchDiagnostics {
        let host = Self::extract_host(url_or_host).to_ascii_lowercase();
        let override_matched = self.custom_overrides.contains_key(&host);
        let profile = self.classify_url(url_or_host);
        let policy = AdaptiveSiteFixPolicy::for_profile(profile);
        SitePolicyMatchDiagnostics {
            normalized_host: host,
            matched_profile: profile,
            override_matched,
            policy,
        }
    }
}

fn matches_any_domain(host: &str, patterns: &[&str]) -> bool {
    patterns
        .iter()
        .any(|p| host == *p || (host.len() > p.len() && host.ends_with(p) && host.as_bytes()[host.len() - p.len() - 1] == b'.'))
}

/// Self-check result verifying core runtime invariants across all four pillars.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeInvariantCheckResult {
    pub all_invariants_hold: bool,
    pub search_isolation_intact: bool,
    pub mobile_screen_locked: bool,
    pub zero_freeze_stalls: bool,
    pub media_oom_protected: bool,
    pub summary: GlobalRuntimeHealthSummary,
}

impl UnifiedRuntimeHealthHub {
    /// Runs a live invariant verification check across Search, Viewport, Smoothness, and Media/Image.
    #[must_use]
    pub fn verify_runtime_invariants(&self) -> RuntimeInvariantCheckResult {
        let summary = self.global_summary();
        let search_isolation_intact = summary.search_isolation_breaches == 0;
        let mobile_screen_locked = summary.mobile_overflow_leaks == 0;
        let zero_freeze_stalls = summary.freeze_stalls_total == 0;
        let media_oom_protected = summary.media_image_score >= 50.0;
        let all_invariants_hold = search_isolation_intact
            && mobile_screen_locked
            && zero_freeze_stalls
            && media_oom_protected;

        RuntimeInvariantCheckResult {
            all_invariants_hold,
            search_isolation_intact,
            mobile_screen_locked,
            zero_freeze_stalls,
            media_oom_protected,
            summary,
        }
    }

    /// Returns read-only view of the automatic runtime mitigation ledger.
    #[must_use]
    pub const fn mitigation_ledger(&self) -> &RuntimeMitigationLedger {
        &self.mitigation_ledger
    }

    /// Plans prioritized remediations across all live tracked tabs (worst-health tabs first).
    #[must_use]
    pub fn plan_all_tab_remediations(&self) -> Vec<RemediationPlan> {
        let search_score = self.search_supervisor.health_score();
        let breach = self.search_supervisor.total_isolation_breaches() > 0;
        let mut plans: Vec<RemediationPlan> = self
            .tabs
            .values()
            .map(|t| t.compute_remediation_plan(search_score, breach, &self.weights))
            .collect();
        plans.sort_by(|a, b| {
            a.composite_score
                .partial_cmp(&b.composite_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.tab_id.cmp(&b.tab_id))
        });
        plans
    }

    /// Runs a comprehensive structural & behavioral check across Search, Viewport, Smoothness,
    /// and Media/Image subsystems, returning a structured 4-pillar readiness breakdown.
    #[must_use]
    pub fn audit_all_four_bugfix_pillars(&self) -> FourPillarReadinessReport {
        let inv = self.verify_runtime_invariants();
        let ledger = &self.mitigation_ledger;
        let search_ready = inv.search_isolation_intact && ledger.search_breaches_blocked() == 0;
        let mobile_boundary_ready =
            inv.mobile_screen_locked && ledger.containment_efficiency_ratio() >= 0.99;
        let smoothness_ready = inv.zero_freeze_stalls && inv.summary.smoothness_score >= 60.0;
        let media_image_ready = inv.media_oom_protected && inv.summary.media_image_score >= 70.0;
        let overall_ready =
            search_ready && mobile_boundary_ready && smoothness_ready && media_image_ready;
        FourPillarReadinessReport {
            overall_ready,
            search_ready,
            mobile_boundary_ready,
            smoothness_ready,
            media_image_ready,
            containment_efficiency: ledger.containment_efficiency_ratio(),
            estimated_bytes_saved: ledger.peak_image_bytes_saved(),
            diagonal_wobbles_suppressed: ledger.diagonal_wobbles_suppressed(),
            overall_score: inv.summary.overall_score,
            grade: inv.summary.grade,
        }
    }

    /// Formats a compact human-readable diagnostic health summary suitable for developer UI.
    #[must_use]
    pub fn format_health_report(&self) -> String {
        let readiness = self.audit_all_four_bugfix_pillars();
        let status_label = self.overall_health_status_label();
        let mut s = String::with_capacity(512);
        let _ = writeln!(
            s,
            "Nirvana Runtime Health: grade={} ({}) score={:.1}/100 ready={}",
            readiness.grade.as_str(),
            status_label,
            readiness.overall_score,
            readiness.overall_ready
        );
        let _ = writeln!(
            s,
            "  [1] Search Isolation : ok={} verified={} blocked={}",
            readiness.search_ready,
            self.mitigation_ledger.serp_isolation_checks(),
            self.mitigation_ledger.search_breaches_blocked()
        );
        let _ = writeln!(
            s,
            "  [2] Mobile Boundary  : ok={} boxes_clamped={} carousels={} eff={:.2}% wobbles_suppressed={}",
            readiness.mobile_boundary_ready,
            self.mitigation_ledger.total_boxes_clamped(),
            self.mitigation_ledger.total_carousels_preserved(),
            readiness.containment_efficiency * 100.0,
            readiness.diagonal_wobbles_suppressed
        );
        let trend = self.active_tab_jank_trend();
        let _ = writeln!(
            s,
            "  [3] Scroll Smoothness: ok={} peak_coalesce={:.1}% peak_blit={:.1}% p95_delta={:+.2}ms",
            readiness.smoothness_ready,
            self.mitigation_ledger.peak_restyle_coalesce_pct(),
            self.mitigation_ledger.peak_fast_blit_pct(),
            trend.p95_delta_ms
        );
        let latencies = self.search_latency_summary();
        let best_provider = latencies
            .iter()
            .min_by_key(|e| e.p95_latency_ms)
            .map_or("none", |e| e.provider.as_str());
        let _ = writeln!(
            s,
            "  [4] Media & Images   : ok={} bombs_blocked={} bytes_saved={} nal_skipped={} abr_downgrades={} fastest_search={}",
            readiness.media_image_ready,
            self.mitigation_ledger.peak_bombs_blocked(),
            readiness.estimated_bytes_saved,
            self.mitigation_ledger.peak_corrupt_nals_skipped(),
            self.mitigation_ledger.peak_abr_downgrades(),
            best_provider
        );
        s
    }

    /// Computes normalized latency & reliability matrix per monitored search provider so
    /// developer diagnostics can compare Google, Brave, Bing, DuckDuckGo, Ecosia, and Startpage
    /// side-by-side without ever crossing provider pipelines.
    #[must_use]
    pub fn search_provider_latency_table(&self) -> Vec<(MonitoredSearchProvider, u64, f64, u64)> {
        self.search_latency_summary()
            .into_iter()
            .map(|e| (e.provider, e.dispatches, e.avg_latency_ms, e.p95_latency_ms))
            .collect()
    }

    /// Returns a concise human-readable operational label describing overall runtime stability
    /// across search, mobile viewport containment, smooth VSync scrolling, and media/image safety.
    #[must_use]
    pub fn overall_health_status_label(&self) -> &'static str {
        let readiness = self.audit_all_four_bugfix_pillars();
        if readiness.overall_ready && readiness.overall_score >= 90.0 {
            "Optimal Mobile Runtime"
        } else if readiness.overall_ready {
            "Healthy Guarded Runtime"
        } else if !readiness.search_ready {
            "Search Isolation Degradation"
        } else if !readiness.mobile_boundary_ready {
            "Viewport Boundary Overflow Risk"
        } else if !readiness.smoothness_ready {
            "Scroll Cadence Throttled"
        } else {
            "Media Or Image Memory Constrained"
        }
    }
}

// ============================================================================
// Section 7: Runtime Mitigation Ledger, Search Latency Matrix & Pillar Audit
// ============================================================================

/// Provenance metadata returned by [`SitePolicyResolver::resolve_with_diagnostics`].
#[derive(Debug, Clone, PartialEq)]
pub struct SitePolicyMatchDiagnostics {
    pub normalized_host: String,
    pub matched_profile: SiteWorkloadProfile,
    pub override_matched: bool,
    pub policy: AdaptiveSiteFixPolicy,
}

/// Consolidated 4-pillar readiness scorecard verifying Search, Mobile Viewport, Smoothness,
/// and Media/Image resilience together.
#[derive(Debug, Clone, PartialEq)]
pub struct FourPillarReadinessReport {
    pub overall_ready: bool,
    pub search_ready: bool,
    pub mobile_boundary_ready: bool,
    pub smoothness_ready: bool,
    pub media_image_ready: bool,
    pub containment_efficiency: f64,
    pub estimated_bytes_saved: u64,
    pub diagonal_wobbles_suppressed: u64,
    pub overall_score: f64,
    pub grade: StabilityGrade,
}

/// Sliding per-provider search engine latency accumulator (`SearchProvider` -> stats).
#[derive(Debug, Clone, Default)]
pub struct ProviderLatencyEntry {
    pub dispatches: u64,
    pub total_latency_ms: u64,
    pub max_latency_ms: u64,
    pub last_timestamp_ms: u64,
    recent_samples_ms: VecDeque<u64>,
}

impl ProviderLatencyEntry {
    fn record(&mut self, latency_ms: u64, timestamp_ms: u64) {
        self.dispatches = self.dispatches.saturating_add(1);
        self.total_latency_ms = self.total_latency_ms.saturating_add(latency_ms);
        self.max_latency_ms = self.max_latency_ms.max(latency_ms);
        self.last_timestamp_ms = timestamp_ms;
        push_bounded(&mut self.recent_samples_ms, latency_ms, 64);
    }

    /// Computes average latency in milliseconds.
    #[must_use]
    pub fn avg_latency_ms(&self) -> f64 {
        if self.dispatches == 0 {
            0.0
        } else {
            self.total_latency_ms as f64 / self.dispatches as f64
        }
    }

    /// Computes 95th-percentile latency across the sliding window of up to 64 dispatches.
    #[must_use]
    pub fn p95_latency_ms(&self) -> u64 {
        if self.recent_samples_ms.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u64> = self.recent_samples_ms.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() * 95) / 100).min(sorted.len() - 1);
        sorted[idx]
    }
}

/// Cumulative record of automatic mitigations enforced across all four user bug-fix domains.
#[derive(Debug, Clone, Default)]
pub struct RuntimeMitigationLedger {
    serp_isolation_checks: u64,
    search_breaches_blocked: u64,
    provider_latencies: HashMap<MonitoredSearchProvider, ProviderLatencyEntry>,
    layout_audits: u64,
    overflow_leaks_seen: u64,
    boxes_clamped: u64,
    carousels_preserved: u64,
    diagonal_wobbles_suppressed: u64,
    peak_restyle_coalesce_pct: f64,
    peak_loading_paint_reduction_pct: f64,
    peak_fast_blit_pct: f64,
    peak_bombs_blocked: u64,
    peak_image_bytes_saved: u64,
    peak_abr_downgrades: u64,
    peak_corrupt_nals_skipped: u64,
}

impl RuntimeMitigationLedger {
    /// Creates an empty runtime mitigation ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a search engine dispatch latency measurement for `provider`.
    pub fn record_search_latency(
        &mut self,
        key: MonitoredSearchProvider,
        latency_ms: u64,
        timestamp_ms: u64,
    ) {
        self.provider_latencies
            .entry(key)
            .or_default()
            .record(latency_ms, timestamp_ms);
    }

    /// Records a verified per-provider SERP resolution without engine fallback leakage.
    pub fn note_serp_isolation_verified(&mut self) {
        self.serp_isolation_checks = self.serp_isolation_checks.saturating_add(1);
    }

    /// Records a blocked provider isolation breach attempt.
    pub fn note_search_breach_blocked(&mut self) {
        self.search_breaches_blocked = self.search_breaches_blocked.saturating_add(1);
    }

    /// Records viewport containment work and whether residual page-level overflow leaked.
    pub fn record_viewport_containment(
        &mut self,
        clamped_boxes: u64,
        carousels_preserved: u64,
        residual_overflow_px: f32,
    ) {
        self.layout_audits = self.layout_audits.saturating_add(1);
        self.boxes_clamped = self.boxes_clamped.saturating_add(clamped_boxes);
        self.carousels_preserved = self.carousels_preserved.saturating_add(carousels_preserved);
        if residual_overflow_px > 0.5 {
            self.overflow_leaks_seen = self.overflow_leaks_seen.saturating_add(1);
        }
    }

    /// Records a suppressed horizontal wobble step during vertical scroll.
    pub fn note_diagonal_wobble_suppressed(&mut self) {
        self.diagonal_wobbles_suppressed = self.diagonal_wobbles_suppressed.saturating_add(1);
    }

    /// Records peak smoothing savings from VSync animation coalescing and scroll blitting.
    pub fn record_smoothness_relief(
        &mut self,
        restyle_coalesce_pct: f64,
        loading_paint_reduction_pct: f64,
        fast_blit_pct: f64,
    ) {
        if restyle_coalesce_pct.is_finite() {
            self.peak_restyle_coalesce_pct = self.peak_restyle_coalesce_pct.max(restyle_coalesce_pct);
        }
        if loading_paint_reduction_pct.is_finite() {
            self.peak_loading_paint_reduction_pct = self
                .peak_loading_paint_reduction_pct
                .max(loading_paint_reduction_pct);
        }
        if fast_blit_pct.is_finite() {
            self.peak_fast_blit_pct = self.peak_fast_blit_pct.max(fast_blit_pct);
        }
    }

    /// Records cumulative image decode bomb/OOM protections and media container/ABR saves.
    pub fn record_media_image_protection(
        &mut self,
        bombs_blocked: u64,
        image_bytes_saved: u64,
        abr_downgrades: u64,
        corrupt_nals_skipped: u64,
    ) {
        self.peak_bombs_blocked = self.peak_bombs_blocked.max(bombs_blocked);
        self.peak_image_bytes_saved = self.peak_image_bytes_saved.max(image_bytes_saved);
        self.peak_abr_downgrades = self.peak_abr_downgrades.max(abr_downgrades);
        self.peak_corrupt_nals_skipped = self.peak_corrupt_nals_skipped.max(corrupt_nals_skipped);
    }

    /// Fraction of audited mobile layouts that remained strictly contained (`[0.0, 1.0]`).
    #[must_use]
    pub fn containment_efficiency_ratio(&self) -> f64 {
        if self.layout_audits == 0 {
            return 1.0;
        }
        let clean = self.layout_audits.saturating_sub(self.overflow_leaks_seen);
        (clean as f64 / self.layout_audits as f64).clamp(0.0, 1.0)
    }

    /// Returns total verified SERP isolation checks.
    #[must_use]
    pub const fn serp_isolation_checks(&self) -> u64 {
        self.serp_isolation_checks
    }

    /// Returns total blocked cross-engine search breaches.
    #[must_use]
    pub const fn search_breaches_blocked(&self) -> u64 {
        self.search_breaches_blocked
    }

    /// Returns cumulative boxes clamped by mobile containment.
    #[must_use]
    pub const fn total_boxes_clamped(&self) -> u64 {
        self.boxes_clamped
    }

    /// Returns cumulative horizontal carousels explicitly preserved.
    #[must_use]
    pub const fn total_carousels_preserved(&self) -> u64 {
        self.carousels_preserved
    }

    /// Returns cumulative suppressed diagonal touch horizontal drifts.
    #[must_use]
    pub const fn diagonal_wobbles_suppressed(&self) -> u64 {
        self.diagonal_wobbles_suppressed
    }

    /// Returns peak spinner animation restyle coalescing savings percentage.
    #[must_use]
    pub const fn peak_restyle_coalesce_pct(&self) -> f64 {
        self.peak_restyle_coalesce_pct
    }

    /// Returns peak scroll fast-blit percentage.
    #[must_use]
    pub const fn peak_fast_blit_pct(&self) -> f64 {
        self.peak_fast_blit_pct
    }

    /// Returns peak blocked decompression bombs count.
    #[must_use]
    pub const fn peak_bombs_blocked(&self) -> u64 {
        self.peak_bombs_blocked
    }

    /// Returns peak bytes saved by automatic large-image downsampling.
    #[must_use]
    pub const fn peak_image_bytes_saved(&self) -> u64 {
        self.peak_image_bytes_saved
    }

    /// Returns peak ABR stall-recovery downgrades performed.
    #[must_use]
    pub const fn peak_abr_downgrades(&self) -> u64 {
        self.peak_abr_downgrades
    }

    /// Returns peak corrupt Annex-B/fMP4 NAL units skipped cleanly.
    #[must_use]
    pub const fn peak_corrupt_nals_skipped(&self) -> u64 {
        self.peak_corrupt_nals_skipped
    }

    /// Looks up latency metrics for a monitored search provider.
    #[must_use]
    pub fn provider_latency(&self, provider: MonitoredSearchProvider) -> Option<&ProviderLatencyEntry> {
        self.provider_latencies.get(&provider)
    }

    /// Appends RFC-8259 JSON summary into `out`.
    pub fn write_json_into(&self, out: &mut String) {
        out.push('{');
        let _ = write!(
            out,
            "\"serp_isolation_checks\":{},",
            self.serp_isolation_checks
        );
        let _ = write!(
            out,
            "\"search_breaches_blocked\":{},",
            self.search_breaches_blocked
        );
        let _ = write!(
            out,
            "\"containment_efficiency_pct\":{:.2},",
            self.containment_efficiency_ratio() * 100.0
        );
        let _ = write!(
            out,
            "\"diagonal_wobbles_suppressed\":{},",
            self.diagonal_wobbles_suppressed
        );
        let _ = write!(
            out,
            "\"peak_restyle_coalesce_pct\":{:.2},",
            self.peak_restyle_coalesce_pct
        );
        let _ = write!(
            out,
            "\"peak_loading_paint_reduction_pct\":{:.2},",
            self.peak_loading_paint_reduction_pct
        );
        let _ = write!(
            out,
            "\"peak_bombs_blocked\":{},",
            self.peak_bombs_blocked
        );
        let _ = write!(
            out,
            "\"peak_image_bytes_saved\":{},",
            self.peak_image_bytes_saved
        );
        let _ = write!(
            out,
            "\"peak_abr_downgrades\":{},",
            self.peak_abr_downgrades
        );
        let _ = write!(
            out,
            "\"peak_corrupt_nals_skipped\":{}",
            self.peak_corrupt_nals_skipped
        );
        out.push('}');
    }
}

/// Aggregated per-provider latency snapshot for diagnostics & UI dashboards.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchProviderLatencySnapshot {
    pub provider: MonitoredSearchProvider,
    pub dispatches: u64,
    pub avg_latency_ms: f64,
    pub p95_latency_ms: u64,
    pub max_latency_ms: u64,
}

/// Domain-level troubleshooting & optimization advisory produced by
/// [`SitePolicyResolver::domain_advisory_for_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainCompatibilityAdvisory {
    pub host: String,
    pub profile: SiteWorkloadProfile,
    pub enforces_mobile_width_lock: bool,
    pub preserves_horizontal_carousels: bool,
    pub yields_timers_during_touch_scroll: bool,
    pub enables_mse_abr_resilience: bool,
    pub max_decoded_image_dim_px: u32,
    pub recommendation_note: &'static str,
}

impl SitePolicyResolver {
    /// Produces a structured compatibility advisory summarizing which runtime mitigations are
    /// active for `url_or_host` across all four bug-fix subsystems.
    #[must_use]
    pub fn domain_advisory_for_url(&self, url_or_host: &str) -> DomainCompatibilityAdvisory {
        let diag = self.resolve_with_diagnostics(url_or_host);
        let note = match diag.matched_profile {
            SiteWorkloadProfile::VideoStreaming => {
                "Enforces strict ABR stall step-down, Annex-B/fMP4 sanitization, MSE bounds checking, and touch-scroll timer yield."
            }
            SiteWorkloadProfile::ImageHeavyEcommerce => {
                "Caps decoded product photos at 1440px, blocks decompression bombs early, and preserves product carousels while clamping page overflow."
            }
            SiteWorkloadProfile::SocialInfiniteFeedSpa => {
                "Coalesces spinner restyles, isolates touch gestures to vertical axis when dragging, and caps infinite feed viewport drift."
            }
            SiteWorkloadProfile::SearchPortal => {
                "Enforces strict provider isolation (Google/Brave/Bing/DDG/Ecosia never silently cross over) and locks SERP cards to 100vw."
            }
            SiteWorkloadProfile::DocumentationOrWiki => {
                "Prefers crisp mobile table/code-block containment with 1600px diagram decode ceiling and balanced scroll cadence."
            }
            SiteWorkloadProfile::GeneralWeb => {
                "Applies default sovereign protection: 100vw containment, axis-locked vertical scrolling, image OOM cap, and VSync frame coalescing."
            }
        };

        DomainCompatibilityAdvisory {
            host: diag.normalized_host,
            profile: diag.matched_profile,
            enforces_mobile_width_lock: diag.policy.mobile_bleed_tolerance_px > 0.0,
            preserves_horizontal_carousels: diag.policy.preserve_horizontal_carousels,
            yields_timers_during_touch_scroll: diag.policy.strict_scroll_timer_yield,
            enables_mse_abr_resilience: diag.policy.mse_quota_bytes > 0,
            max_decoded_image_dim_px: diag.policy.image_max_dimension_px,
            recommendation_note: note,
        }
    }
}

impl UnifiedRuntimeHealthHub {
    /// Returns per-provider SERP latency snapshots sorted deterministically by provider order.
    #[must_use]
    pub fn search_latency_summary(&self) -> Vec<SearchProviderLatencySnapshot> {
        let order = [
            MonitoredSearchProvider::Google,
            MonitoredSearchProvider::Brave,
            MonitoredSearchProvider::Bing,
            MonitoredSearchProvider::DuckDuckGo,
            MonitoredSearchProvider::Ecosia,
            MonitoredSearchProvider::Startpage,
        ];
        let mut out = Vec::new();
        for p in order {
            if let Some(entry) = self.mitigation_ledger.provider_latency(p)
                && entry.dispatches > 0
            {
                out.push(SearchProviderLatencySnapshot {
                    provider: p,
                    dispatches: entry.dispatches,
                    avg_latency_ms: entry.avg_latency_ms(),
                    p95_latency_ms: entry.p95_latency_ms(),
                    max_latency_ms: entry.max_latency_ms,
                });
            }
        }
        out
    }

    /// Exports an extended RFC-8259 JSON diagnostic bundle containing global metrics, per-tab
    /// remediation status, per-provider latency matrix, and 4-pillar readiness flags.
    #[must_use]
    pub fn export_diagnostic_bundle(&self) -> String {
        let base = self.export_json();
        let readiness = self.audit_all_four_bugfix_pillars();
        let plans = self.plan_all_tab_remediations();
        let latencies = self.search_latency_summary();
        let jank_trend = self.active_tab_jank_trend();

        let mut out = String::with_capacity(base.len() + 896);
        out.push_str("{\"health\":");
        out.push_str(&base);
        out.push_str(",\"readiness\":{");
        let _ = write!(out, "\"overall_ready\":{},", readiness.overall_ready);
        let _ = write!(out, "\"search_ready\":{},", readiness.search_ready);
        let _ = write!(
            out,
            "\"mobile_boundary_ready\":{},",
            readiness.mobile_boundary_ready
        );
        let _ = write!(out, "\"smoothness_ready\":{},", readiness.smoothness_ready);
        let _ = write!(out, "\"media_image_ready\":{}", readiness.media_image_ready);
        out.push_str("},\"jank_trend\":{");
        let _ = write!(out, "\"samples\":{},", jank_trend.samples_observed);
        let _ = write!(out, "\"improving\":{},", jank_trend.is_improving);
        let _ = write!(out, "\"p95_delta_ms\":{:.2},", jank_trend.p95_delta_ms);
        let _ = write!(out, "\"score_delta\":{:.2}", jank_trend.score_delta);
        out.push_str("},\"search_latencies\":[");
        for (idx, item) in latencies.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            out.push_str("\"provider\":");
            json_escape_into(&mut out, item.provider.as_str());
            let _ = write!(
                out,
                ",\"dispatches\":{},\"avg_ms\":{:.1},\"p95_ms\":{},\"max_ms\":{}",
                item.dispatches, item.avg_latency_ms, item.p95_latency_ms, item.max_latency_ms
            );
            out.push('}');
        }
        out.push_str("],\"tab_plans\":[");
        for (idx, plan) in plans.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push('{');
            let _ = write!(
                out,
                "\"tab_id\":{},\"score\":{:.1},\"actions\":{}",
                plan.tab_id,
                plan.composite_score,
                plan.actions.len()
            );
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Computes frame cadence trend across recent samples on the active tab so regression
    /// spikes vs recovery settle immediately after touch-scroll coalescing engages.
    #[must_use]
    pub fn active_tab_jank_trend(&self) -> FrameJankTrendReport {
        let Some(tab) = self.tabs.get(&self.active_tab_id).or_else(|| self.tabs.values().next()) else {
            return FrameJankTrendReport::default();
        };
        tab.smoothness_guardrail.compute_trend_report()
    }
}

/// Rolling trend comparison between the earlier half and latest half of smoothness samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameJankTrendReport {
    pub samples_observed: usize,
    pub early_avg_p95_ms: f64,
    pub recent_avg_p95_ms: f64,
    pub p95_delta_ms: f64,
    pub score_delta: f64,
    pub is_improving: bool,
}

impl Default for FrameJankTrendReport {
    fn default() -> Self {
        Self {
            samples_observed: 0,
            early_avg_p95_ms: 0.0,
            recent_avg_p95_ms: 0.0,
            p95_delta_ms: 0.0,
            score_delta: 0.0,
            is_improving: true,
        }
    }
}

impl FrameSmoothnessGuardrail {
    /// Summarizes whether frame p95 latency and smoothness score are improving or regressing
    /// across the sliding sample window.
    #[must_use]
    pub fn compute_trend_report(&self) -> FrameJankTrendReport {
        let n = self.history.len();
        if n < 2 {
            let single_p95 = self.history.back().map_or(0.0, |s| s.p95_frame_ms);
            return FrameJankTrendReport {
                samples_observed: n,
                early_avg_p95_ms: single_p95,
                recent_avg_p95_ms: single_p95,
                p95_delta_ms: 0.0,
                score_delta: 0.0,
                is_improving: true,
            };
        }

        let mid = n / 2;
        let mut early_p95 = 0.0;
        let mut early_score = 0.0;
        let mut recent_p95 = 0.0;
        let mut recent_score = 0.0;

        for (i, sample) in self.history.iter().enumerate() {
            let (sc, _) = self.evaluate_sample(sample);
            if i < mid {
                early_p95 += sample.p95_frame_ms;
                early_score += sc;
            } else {
                recent_p95 += sample.p95_frame_ms;
                recent_score += sc;
            }
        }

        let early_cnt = mid.max(1) as f64;
        let recent_cnt = (n - mid).max(1) as f64;
        let early_avg_p95 = early_p95 / early_cnt;
        let recent_avg_p95 = recent_p95 / recent_cnt;
        let early_avg_sc = early_score / early_cnt;
        let recent_avg_sc = recent_score / recent_cnt;
        let p95_delta = recent_avg_p95 - early_avg_p95;
        let score_delta = recent_avg_sc - early_avg_sc;

        FrameJankTrendReport {
            samples_observed: n,
            early_avg_p95_ms: early_avg_p95,
            recent_avg_p95_ms: recent_avg_p95,
            p95_delta_ms: p95_delta,
            score_delta,
            is_improving: p95_delta <= 1.0 && score_delta >= -2.0,
        }
    }
}
