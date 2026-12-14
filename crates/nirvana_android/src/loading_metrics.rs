//! Navigation progress state machine, Core Web Vitals tracking, and host-only
//! diagnostic ring buffer for Android UI parity (`L-01`, `L-25`, `I-01`, `I-02`, `F-25`).
//!
//! This module is 100% safe Rust (`#![forbid(unsafe_code)]`) and provides four
//! cohesive subsystems:
//!
//! 1. [`NavigationProgressTracker`] (`L-01`, `I-01`): A monotonic `0.0..=1.0`
//!    progress state machine driven by real navigation phases (`Connecting`,
//!    `HeadersReceived`, `StreamingHtml`, `CssWave`, `FirstPaintReady`,
//!    `Subresources`, `Complete`, `Stopped`). It emits `should_blank_old_page`
//!    once response headers commit (`L-01`), supports `cancel()` stop-button
//!    interruption, and formats UI progress bar updates.
//! 2. [`WebVitalsTracker`] (`L-25`, `F-25`): Records `TTFB`, `FirstPaint (FP)`,
//!    `FirstContentfulPaint (FCP)`, `LargestContentfulPaint (LCP)` (tracking
//!    candidate image & text-block paint rects and selecting the largest visible
//!    viewport area before first user input), `DOMContentLoaded`, `Load`, and
//!    `CLS` (Cumulative Layout Shift impact fractions using W3C session windows).
//! 3. [`DiagRingBuffer`] (`I-02`): A 512 KiB rotating host-only diagnostic log
//!    formatter (strictly hostnames + timings; no PII, URL paths, or queries)
//!    paired with [`FrameTimingOverlay`] and [`FrameTimingTracker`] for the
//!    on-screen debug HUD.
//! 4. [`PageLoadTelemetry`]: Unified coordinator connecting navigation progress,
//!    Web Vitals, frame timings, and diagnostic logging.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::fmt;

// ============================================================================
// Constants & Thresholds
// ============================================================================

/// Default capacity of [`DiagRingBuffer`]: 512 KiB (524,288 bytes).
pub const DIAG_RING_BUFFER_CAPACITY_BYTES: usize = 512 * 1024;

/// Default frame budget for 60 Hz displays in milliseconds (`1000.0 / 60.0`).
pub const DEFAULT_FRAME_BUDGET_MS: f64 = 16.666_666_666_666_668;

/// Sliding window size (in frames) used by [`FrameTimingTracker`].
pub const DEFAULT_FRAME_WINDOW_LEN: usize = 240;

/// W3C Layout Instability API exclusion window after user input (500 ms).
pub const CLS_INPUT_EXCLUSION_WINDOW_MS: f64 = 500.0;

/// W3C CLS session window maximum gap between consecutive shifts (1,000 ms).
pub const CLS_SESSION_MAX_GAP_MS: f64 = 1_000.0;

/// W3C CLS session window maximum total duration (5,000 ms).
pub const CLS_SESSION_MAX_DURATION_MS: f64 = 5_000.0;

/// Google Core Web Vitals "Good" threshold for LCP in milliseconds.
pub const LCP_GOOD_MS: f64 = 2_500.0;

/// Google Core Web Vitals "Needs Improvement" ceiling for LCP in milliseconds.
pub const LCP_POOR_MS: f64 = 4_000.0;

/// Google Core Web Vitals "Good" threshold for FCP in milliseconds.
pub const FCP_GOOD_MS: f64 = 1_800.0;

/// Google Core Web Vitals "Needs Improvement" ceiling for FCP in milliseconds.
pub const FCP_POOR_MS: f64 = 3_000.0;

/// Google Core Web Vitals "Good" threshold for TTFB in milliseconds.
pub const TTFB_GOOD_MS: f64 = 800.0;

/// Google Core Web Vitals "Needs Improvement" ceiling for TTFB in milliseconds.
pub const TTFB_POOR_MS: f64 = 1_800.0;

/// Google Core Web Vitals "Good" threshold for CLS.
pub const CLS_GOOD_SCORE: f32 = 0.1;

/// Google Core Web Vitals "Needs Improvement" ceiling for CLS.
pub const CLS_POOR_SCORE: f32 = 0.25;

/// Chrome-style fade-out duration after progress hits 100% (in milliseconds).
pub const PROGRESS_COMPLETE_FADEOUT_MS: f64 = 250.0;

// ============================================================================
// Section 1: Navigation Progress State Machine (L-01, I-01)
// ============================================================================

/// Real navigation lifecycle phases driving [`NavigationProgressTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum NavigationPhase {
    /// No navigation is currently active.
    Idle = 0,
    /// Resolving DNS, establishing TCP/TLS, and sending the HTTP request.
    Connecting = 1,
    /// Response headers have arrived and the navigation is committed (`L-01`).
    HeadersReceived = 2,
    /// Streaming and tokenizing HTML document bytes.
    StreamingHtml = 3,
    /// Fetching/parsing render-blocking stylesheets and computing style wave.
    CssWave = 4,
    /// Initial layout & display list are ready for first paint.
    FirstPaintReady = 5,
    /// Loading deferred images, fonts, and subresources.
    Subresources = 6,
    /// Document and all subresources finished loading (`progress == 1.0`).
    Complete = 7,
    /// Navigation was interrupted via stop button, superseding load, or error.
    Stopped = 8,
}

impl NavigationPhase {
    /// Human-readable phase label for UI and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Connecting => "Connecting",
            Self::HeadersReceived => "HeadersReceived",
            Self::StreamingHtml => "StreamingHtml",
            Self::CssWave => "CssWave",
            Self::FirstPaintReady => "FirstPaintReady",
            Self::Subresources => "Subresources",
            Self::Complete => "Complete",
            Self::Stopped => "Stopped",
        }
    }

    /// Numeric ordering rank for forward phase progression checks.
    #[must_use]
    pub const fn rank(self) -> u8 {
        self as u8
    }

    /// Returns `true` if a navigation is actively in flight.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Connecting
                | Self::HeadersReceived
                | Self::StreamingHtml
                | Self::CssWave
                | Self::FirstPaintReady
                | Self::Subresources
        )
    }

    /// Returns `true` if the navigation has reached a terminal state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Stopped)
    }

    /// Returns `true` if response headers have committed (old page may be blanked).
    #[must_use]
    pub const fn did_commit(self) -> bool {
        matches!(
            self,
            Self::HeadersReceived
                | Self::StreamingHtml
                | Self::CssWave
                | Self::FirstPaintReady
                | Self::Subresources
                | Self::Complete
        )
    }

    /// Minimum monotonic progress value associated with entering this phase.
    #[must_use]
    pub const fn base_progress(self) -> f32 {
        match self {
            Self::Idle => 0.0,
            Self::Connecting => 0.05,
            Self::HeadersReceived => 0.20,
            Self::StreamingHtml => 0.22,
            Self::CssWave => 0.45,
            Self::FirstPaintReady => 0.65,
            Self::Subresources => 0.68,
            Self::Complete => 1.0,
            Self::Stopped => 0.0,
        }
    }

    /// Maximum progress value attainable within this phase before transitioning.
    #[must_use]
    pub const fn ceiling_progress(self) -> f32 {
        match self {
            Self::Idle => 0.0,
            Self::Connecting => 0.18,
            Self::HeadersReceived => 0.22,
            Self::StreamingHtml => 0.45,
            Self::CssWave => 0.62,
            Self::FirstPaintReady => 0.68,
            Self::Subresources => 0.96,
            Self::Complete => 1.0,
            Self::Stopped => 1.0,
        }
    }
}

impl fmt::Display for NavigationPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Fine-grained network sub-stages during [`NavigationPhase::Connecting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ConnectingStage {
    /// DNS hostname resolution.
    DnsLookup = 0,
    /// TCP socket connection.
    TcpConnect = 1,
    /// TLS handshake.
    TlsHandshake = 2,
    /// Sending HTTP request headers/body.
    SendingRequest = 3,
    /// Waiting for first byte of response headers.
    AwaitingHeaders = 4,
}

impl ConnectingStage {
    /// Progress value within `[0.05, 0.18]` for this sub-stage.
    #[must_use]
    pub const fn progress_value(self) -> f32 {
        match self {
            Self::DnsLookup => 0.05,
            Self::TcpConnect => 0.08,
            Self::TlsHandshake => 0.12,
            Self::SendingRequest => 0.15,
            Self::AwaitingHeaders => 0.18,
        }
    }

    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DnsLookup => "DnsLookup",
            Self::TcpConnect => "TcpConnect",
            Self::TlsHandshake => "TlsHandshake",
            Self::SendingRequest => "SendingRequest",
            Self::AwaitingHeaders => "AwaitingHeaders",
        }
    }
}

/// Reason a navigation transitioned to [`NavigationPhase::Stopped`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StopReason {
    /// User pressed the browser Stop (`X`) button (`I-01`).
    UserStopButton = 0,
    /// A newer navigation replaced this in-flight navigation.
    SupersededByNewNavigation = 1,
    /// Transport or HTTP-level network failure.
    NetworkError = 2,
    /// Navigation exceeded deadline.
    Timeout = 3,
    /// Renderer or sandbox watchdog aborted the tab.
    Crashed = 4,
    /// Too many HTTP redirects encountered.
    RedirectLoop = 5,
}

impl StopReason {
    /// Human-readable reason tag for logs and UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UserStopButton => "user_stop",
            Self::SupersededByNewNavigation => "superseded",
            Self::NetworkError => "network_error",
            Self::Timeout => "timeout",
            Self::Crashed => "crashed",
            Self::RedirectLoop => "redirect_loop",
        }
    }
}

/// Visual state of the Android top progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ProgressBarDisplayState {
    /// Progress bar is hidden (idle or stopped).
    Hidden = 0,
    /// Indeterminate spinner/shimmer before response headers commit.
    Indeterminate = 1,
    /// Determinate horizontal bar advancing monotonically in `0.0..=1.0`.
    Determinate = 2,
    /// Reached `1.0`; fading out smoothly.
    CompletingFadeOut = 3,
}

/// Formatted UI update emitted by [`NavigationProgressTracker`] for Android views.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressBarUpdate {
    /// Monotonic navigation identifier.
    pub navigation_id: u64,
    /// Current navigation phase.
    pub phase: NavigationPhase,
    /// Monotonic progress in `0.0..=1.0`.
    pub progress: f32,
    /// Integer percentage `0..=100` for `android.widget.ProgressBar.setProgress`.
    pub percent: u8,
    /// Visual display mode for the progress bar.
    pub display_state: ProgressBarDisplayState,
    /// Whether the progress bar should be visible on screen.
    pub visible: bool,
    /// Whether the progress bar should render in indeterminate mode.
    pub indeterminate: bool,
    /// `L-01`: `true` once response headers commit and the old page may be blanked.
    pub should_blank_old_page: bool,
    /// Phase label string.
    pub phase_label: &'static str,
    /// Stop reason if `phase == NavigationPhase::Stopped`.
    pub stop_reason: Option<StopReason>,
}

impl ProgressBarUpdate {
    /// Formats a fixed-width ASCII progress bar for logs, CLI tools, and debug HUDs.
    #[must_use]
    pub fn format_ascii_bar(&self, width: usize) -> String {
        let bar_width = width.clamp(4, 64);
        let filled = ((self.progress.clamp(0.0, 1.0) * bar_width as f32).round() as usize)
            .min(bar_width);
        let empty = bar_width.saturating_sub(filled);
        let mut bar = String::with_capacity(bar_width + 32);
        bar.push('[');
        for _ in 0..filled {
            bar.push('#');
        }
        for _ in 0..empty {
            bar.push('-');
        }
        bar.push_str("] ");
        bar.push_str(&self.percent.to_string());
        bar.push_str("% (");
        bar.push_str(self.phase_label);
        if let Some(reason) = self.stop_reason {
            bar.push(':');
            bar.push_str(reason.label());
        }
        bar.push(')');
        bar
    }

    /// Formats an accessibility announcement string for Android TalkBack.
    #[must_use]
    pub fn format_accessibility_label(&self) -> String {
        match self.phase {
            NavigationPhase::Idle => String::from("Page idle"),
            NavigationPhase::Connecting => String::from("Connecting to site"),
            NavigationPhase::Complete => String::from("Page loaded 100 percent"),
            NavigationPhase::Stopped => match self.stop_reason {
                Some(StopReason::UserStopButton) => String::from("Loading stopped by user"),
                Some(reason) => format!("Loading stopped: {}", reason.label()),
                None => String::from("Loading stopped"),
            },
            _ => format!("Loading {} percent", self.percent),
        }
    }

    /// Packs key UI progress fields into a single `i64` for zero-allocation JNI polling.
    ///
    /// Bit layout (LSB -> MSB):
    /// - bits `0..=7`: `percent` (`0..=100`)
    /// - bit `8`: `visible`
    /// - bit `9`: `indeterminate`
    /// - bit `10`: `should_blank_old_page`
    /// - bits `11..=15`: `phase.rank()`
    /// - bits `16..=63`: lower 48 bits of `navigation_id`
    #[must_use]
    pub const fn pack_jni_state(&self) -> i64 {
        let pct = (self.percent as i64) & 0xFF;
        let vis = if self.visible { 1_i64 << 8 } else { 0 };
        let ind = if self.indeterminate { 1_i64 << 9 } else { 0 };
        let blank = if self.should_blank_old_page {
            1_i64 << 10
        } else {
            0
        };
        let phase = ((self.phase.rank() as i64) & 0x1F) << 11;
        let nav = ((self.navigation_id as i64) & 0x0000_FFFF_FFFF_FFFF) << 16;
        pct | vis | ind | blank | phase | nav
    }

    /// Unpacks `(percent, visible, indeterminate, should_blank_old_page, phase_rank)`
    /// from [`Self::pack_jni_state`].
    #[must_use]
    pub const fn unpack_jni_state(packed: i64) -> (u8, bool, bool, bool, u8) {
        let pct = (packed & 0xFF) as u8;
        let vis = ((packed >> 8) & 1) != 0;
        let ind = ((packed >> 9) & 1) != 0;
        let blank = ((packed >> 10) & 1) != 0;
        let phase_rank = ((packed >> 11) & 0x1F) as u8;
        (pct, vis, ind, blank, phase_rank)
    }
}

/// Discrete lifecycle events emitted by [`NavigationProgressTracker`].
#[derive(Debug, Clone, PartialEq)]
pub enum NavigationProgressEvent {
    /// A new navigation started.
    NavigationStarted {
        /// Monotonic navigation id.
        navigation_id: u64,
        /// Redacted host name.
        host: String,
    },
    /// `L-01`: Response headers committed; old page should now be blanked.
    BlankOldPageCommitted {
        /// Monotonic navigation id.
        navigation_id: u64,
        /// HTTP status code (e.g., 200).
        http_status: u16,
        /// Commit timestamp in ms.
        commit_time_ms: f64,
    },
    /// Navigation phase advanced.
    PhaseChanged {
        /// Monotonic navigation id.
        navigation_id: u64,
        /// Previous phase.
        from: NavigationPhase,
        /// New phase.
        to: NavigationPhase,
        /// Monotonic progress at transition.
        progress: f32,
    },
    /// Progress bar UI update.
    ProgressUpdated(ProgressBarUpdate),
    /// Navigation was cancelled or stopped.
    NavigationStopped {
        /// Monotonic navigation id.
        navigation_id: u64,
        /// Reason for stopping.
        reason: StopReason,
        /// Progress value reached prior to stop.
        progress_at_stop: f32,
    },
    /// Navigation completed successfully.
    NavigationCompleted {
        /// Monotonic navigation id.
        navigation_id: u64,
        /// Total elapsed duration in ms.
        duration_ms: f64,
    },
}

/// Smooth visual animator for the Android progress bar that eases toward the
/// monotonic target without ever regressing or overshooting.
#[derive(Debug, Clone)]
pub struct SmoothProgressAnimator {
    displayed_progress: f32,
    target_progress: f32,
    fade_out_remaining_ms: f64,
    fade_out_total_ms: f64,
    active: bool,
}

impl Default for SmoothProgressAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothProgressAnimator {
    /// Creates a new animator in the idle state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            displayed_progress: 0.0,
            target_progress: 0.0,
            fade_out_remaining_ms: 0.0,
            fade_out_total_ms: PROGRESS_COMPLETE_FADEOUT_MS,
            active: false,
        }
    }

    /// Resets the animator for a new navigation.
    pub fn reset(&mut self) {
        self.displayed_progress = 0.0;
        self.target_progress = 0.0;
        self.fade_out_remaining_ms = 0.0;
        self.active = false;
    }

    /// Applies a [`ProgressBarUpdate`] from [`NavigationProgressTracker`].
    pub fn apply_update(&mut self, update: &ProgressBarUpdate) {
        match update.phase {
            NavigationPhase::Idle => {
                self.reset();
            }
            NavigationPhase::Stopped => {
                self.active = false;
                self.fade_out_remaining_ms = 0.0;
            }
            NavigationPhase::Complete => {
                self.active = true;
                self.target_progress = 1.0;
                if self.fade_out_remaining_ms <= 0.0 {
                    self.fade_out_remaining_ms = self.fade_out_total_ms;
                }
            }
            _ => {
                self.active = true;
                self.fade_out_remaining_ms = 0.0;
                let clamped = update.progress.clamp(0.0, 1.0);
                if clamped > self.target_progress {
                    self.target_progress = clamped;
                }
            }
        }
    }

    /// Advances the animation by `dt_ms` milliseconds and returns `(displayed_progress, opacity)`.
    pub fn tick(&mut self, dt_ms: f64) -> (f32, f32) {
        if !self.active {
            return (self.displayed_progress, 0.0);
        }
        let dt = dt_ms.max(0.0);
        if self.displayed_progress < self.target_progress {
            // Exponential ease-out toward target: ~12% per 16ms frame, snapped within 0.002.
            let alpha = (1.0 - (-dt / 85.0).exp()) as f32;
            let next = self.displayed_progress
                + (self.target_progress - self.displayed_progress) * alpha.clamp(0.0, 1.0);
            self.displayed_progress = if (self.target_progress - next).abs() < 0.002 {
                self.target_progress
            } else {
                next.clamp(self.displayed_progress, self.target_progress)
            };
        }

        if self.target_progress >= 1.0 && self.displayed_progress >= 0.999 {
            self.displayed_progress = 1.0;
            self.fade_out_remaining_ms = (self.fade_out_remaining_ms - dt).max(0.0);
            let opacity = if self.fade_out_total_ms > 0.0 {
                (self.fade_out_remaining_ms / self.fade_out_total_ms) as f32
            } else {
                0.0
            };
            if self.fade_out_remaining_ms <= 0.0 {
                self.active = false;
            }
            return (1.0, opacity.clamp(0.0, 1.0));
        }

        (self.displayed_progress, 1.0)
    }

    /// Current visually displayed progress (`0.0..=1.0`).
    #[must_use]
    pub fn displayed_progress(&self) -> f32 {
        self.displayed_progress
    }
}

/// Monotonic `0.0..=1.0` navigation progress state machine (`L-01`, `I-01`).
#[derive(Debug, Clone)]
pub struct NavigationProgressTracker {
    navigation_id: u64,
    phase: NavigationPhase,
    connecting_stage: ConnectingStage,
    progress: f32,
    should_blank_old_page: bool,
    stop_reason: Option<StopReason>,
    host: String,
    http_status: Option<u16>,
    redirect_count: u32,
    is_same_document: bool,
    start_ms: f64,
    commit_ms: Option<f64>,
    complete_ms: Option<f64>,
    html_bytes_received: u64,
    html_content_length: Option<u64>,
    css_loaded: u32,
    css_total: u32,
    subresources_loaded: u32,
    subresources_total: u32,
    pending_events: VecDeque<NavigationProgressEvent>,
}

impl Default for NavigationProgressTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl NavigationProgressTracker {
    /// Creates a new tracker in [`NavigationPhase::Idle`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            navigation_id: 0,
            phase: NavigationPhase::Idle,
            connecting_stage: ConnectingStage::DnsLookup,
            progress: 0.0,
            should_blank_old_page: false,
            stop_reason: None,
            host: String::new(),
            http_status: None,
            redirect_count: 0,
            is_same_document: false,
            start_ms: 0.0,
            commit_ms: None,
            complete_ms: None,
            html_bytes_received: 0,
            html_content_length: None,
            css_loaded: 0,
            css_total: 0,
            subresources_loaded: 0,
            subresources_total: 0,
            pending_events: VecDeque::new(),
        }
    }

    /// Starts a new cross-document navigation, superseding any active load.
    ///
    /// Resets `should_blank_old_page` to `false` until response headers commit (`L-01`).
    pub fn start_navigation(&mut self, url_or_host: &str, now_ms: f64) -> ProgressBarUpdate {
        if self.phase.is_active() {
            let prev_id = self.navigation_id;
            let prev_progress = self.progress;
            self.pending_events
                .push_back(NavigationProgressEvent::NavigationStopped {
                    navigation_id: prev_id,
                    reason: StopReason::SupersededByNewNavigation,
                    progress_at_stop: prev_progress,
                });
        }

        self.navigation_id = self.navigation_id.saturating_add(1);
        self.phase = NavigationPhase::Connecting;
        self.connecting_stage = ConnectingStage::DnsLookup;
        self.progress = NavigationPhase::Connecting.base_progress();
        self.should_blank_old_page = false;
        self.stop_reason = None;
        self.host = redact_to_host_only(url_or_host);
        self.http_status = None;
        self.redirect_count = 0;
        self.is_same_document = false;
        self.start_ms = now_ms;
        self.commit_ms = None;
        self.complete_ms = None;
        self.html_bytes_received = 0;
        self.html_content_length = None;
        self.css_loaded = 0;
        self.css_total = 0;
        self.subresources_loaded = 0;
        self.subresources_total = 0;

        self.pending_events
            .push_back(NavigationProgressEvent::NavigationStarted {
                navigation_id: self.navigation_id,
                host: self.host.clone(),
            });
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Starts a same-document navigation (e.g. `#fragment` or `history.pushState`).
    ///
    /// Same-document navigations do not blank the old page and complete immediately.
    pub fn start_same_document_navigation(
        &mut self,
        url_or_host: &str,
        now_ms: f64,
    ) -> ProgressBarUpdate {
        self.navigation_id = self.navigation_id.saturating_add(1);
        self.phase = NavigationPhase::Complete;
        self.progress = 1.0;
        self.should_blank_old_page = false;
        self.stop_reason = None;
        self.host = redact_to_host_only(url_or_host);
        self.http_status = None;
        self.redirect_count = 0;
        self.is_same_document = true;
        self.start_ms = now_ms;
        self.commit_ms = Some(now_ms);
        self.complete_ms = Some(now_ms);

        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::NavigationCompleted {
                navigation_id: self.navigation_id,
                duration_ms: 0.0,
            });
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Records an HTTP redirect while still in [`NavigationPhase::Connecting`].
    ///
    /// Old page remains visible (`should_blank_old_page == false`).
    pub fn on_redirect(&mut self, next_url_or_host: &str) -> ProgressBarUpdate {
        if self.phase != NavigationPhase::Connecting {
            return self.current_update();
        }
        self.redirect_count = self.redirect_count.saturating_add(1);
        self.host = redact_to_host_only(next_url_or_host);
        self.connecting_stage = ConnectingStage::DnsLookup;
        // Slight monotonic nudge without leaving Connecting ceiling.
        let nudge = (self.progress + 0.01).min(NavigationPhase::Connecting.ceiling_progress());
        self.advance_progress_to(nudge);
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Advances the network sub-stage during [`NavigationPhase::Connecting`].
    pub fn set_connecting_stage(&mut self, stage: ConnectingStage) -> ProgressBarUpdate {
        if self.phase != NavigationPhase::Connecting {
            return self.current_update();
        }
        self.connecting_stage = stage;
        self.advance_progress_to(stage.progress_value());
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Commits response headers (`L-01`), setting `should_blank_old_page = true`.
    pub fn on_headers_received(
        &mut self,
        http_status: u16,
        content_length: Option<u64>,
        now_ms: f64,
    ) -> ProgressBarUpdate {
        if !self.phase.is_active() || self.phase.rank() > NavigationPhase::HeadersReceived.rank() {
            return self.current_update();
        }
        let from = self.phase;
        self.phase = NavigationPhase::HeadersReceived;
        self.http_status = Some(http_status);
        self.html_content_length = content_length;
        self.should_blank_old_page = true;
        self.commit_ms = Some(now_ms);
        self.advance_progress_to(NavigationPhase::HeadersReceived.base_progress());

        self.pending_events
            .push_back(NavigationProgressEvent::BlankOldPageCommitted {
                navigation_id: self.navigation_id,
                http_status,
                commit_time_ms: now_ms,
            });
        self.emit_phase_change(from, self.phase);
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Records streamed HTML bytes and advances monotonically in `[0.22, 0.45]`.
    pub fn on_html_bytes(&mut self, total_bytes_received: u64) -> ProgressBarUpdate {
        if !self.phase.is_active() || self.phase.rank() > NavigationPhase::StreamingHtml.rank() {
            return self.current_update();
        }
        let from = self.phase;
        if from != NavigationPhase::StreamingHtml {
            self.phase = NavigationPhase::StreamingHtml;
            self.should_blank_old_page = true;
            self.emit_phase_change(from, self.phase);
        }

        self.html_bytes_received = self.html_bytes_received.max(total_bytes_received);
        let floor = NavigationPhase::StreamingHtml.base_progress();
        let ceil = NavigationPhase::StreamingHtml.ceiling_progress();
        let ratio = match self.html_content_length {
            Some(total) if total > 0 => {
                (self.html_bytes_received as f32 / total as f32).clamp(0.0, 1.0)
            }
            _ => {
                // Asymptotic curve for chunked responses (reaches ~0.95 at 192 KiB).
                let kb = self.html_bytes_received as f32 / 1024.0;
                1.0 - (-kb / 64.0).exp()
            }
        };
        let target = floor + (ceil - floor) * ratio;
        self.advance_progress_to(target);

        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Records CSS stylesheet wave progress in `[0.45, 0.62]`.
    pub fn on_css_wave(&mut self, loaded: u32, total: u32) -> ProgressBarUpdate {
        if !self.phase.is_active() || self.phase.rank() > NavigationPhase::CssWave.rank() {
            return self.current_update();
        }
        let from = self.phase;
        if from != NavigationPhase::CssWave {
            self.phase = NavigationPhase::CssWave;
            self.should_blank_old_page = true;
            self.emit_phase_change(from, self.phase);
        }

        self.css_loaded = loaded;
        self.css_total = total.max(loaded);
        let floor = NavigationPhase::CssWave.base_progress();
        let ceil = NavigationPhase::CssWave.ceiling_progress();
        let ratio = if self.css_total == 0 {
            1.0
        } else {
            (self.css_loaded as f32 / self.css_total as f32).clamp(0.0, 1.0)
        };
        let target = floor + (ceil - floor) * ratio;
        self.advance_progress_to(target);

        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Marks that initial layout & display list are ready for first paint (`0.65`).
    pub fn on_first_paint_ready(&mut self) -> ProgressBarUpdate {
        if !self.phase.is_active() || self.phase.rank() > NavigationPhase::FirstPaintReady.rank()
        {
            return self.current_update();
        }
        let from = self.phase;
        self.phase = NavigationPhase::FirstPaintReady;
        self.should_blank_old_page = true;
        self.advance_progress_to(NavigationPhase::FirstPaintReady.base_progress());

        self.emit_phase_change(from, self.phase);
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Records subresource (images, fonts, scripts) loading progress in `[0.68, 0.96]`.
    pub fn on_subresource_progress(&mut self, loaded: u32, total: u32) -> ProgressBarUpdate {
        if !self.phase.is_active() || self.phase.rank() > NavigationPhase::Subresources.rank() {
            return self.current_update();
        }
        let from = self.phase;
        if from != NavigationPhase::Subresources {
            self.phase = NavigationPhase::Subresources;
            self.should_blank_old_page = true;
            self.emit_phase_change(from, self.phase);
        }

        self.subresources_loaded = loaded;
        self.subresources_total = total.max(loaded);
        let floor = NavigationPhase::Subresources.base_progress();
        let ceil = NavigationPhase::Subresources.ceiling_progress();
        let ratio = if self.subresources_total == 0 {
            1.0
        } else {
            (self.subresources_loaded as f32 / self.subresources_total as f32).clamp(0.0, 1.0)
        };
        let target = floor + (ceil - floor) * ratio;
        self.advance_progress_to(target);

        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Marks the navigation complete (`1.0`).
    pub fn on_complete(&mut self, now_ms: f64) -> ProgressBarUpdate {
        if !self.phase.is_active() {
            return self.current_update();
        }
        let from = self.phase;
        self.phase = NavigationPhase::Complete;
        self.should_blank_old_page = true;
        self.complete_ms = Some(now_ms);
        self.advance_progress_to(1.0);

        self.emit_phase_change(from, self.phase);
        self.pending_events
            .push_back(NavigationProgressEvent::NavigationCompleted {
                navigation_id: self.navigation_id,
                duration_ms: (now_ms - self.start_ms).max(0.0),
            });
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Interrupts the active navigation (`I-01` stop button or error).
    ///
    /// Once cancelled, further phase updates for this `navigation_id` are ignored
    /// until [`Self::start_navigation`] begins a new load.
    pub fn cancel(&mut self, reason: StopReason, now_ms: f64) -> ProgressBarUpdate {
        if self.phase == NavigationPhase::Idle || self.phase.is_terminal() {
            return self.current_update();
        }
        let from = self.phase;
        self.phase = NavigationPhase::Stopped;
        self.stop_reason = Some(reason);
        self.complete_ms = Some(now_ms);

        self.emit_phase_change(from, self.phase);
        self.pending_events
            .push_back(NavigationProgressEvent::NavigationStopped {
                navigation_id: self.navigation_id,
                reason,
                progress_at_stop: self.progress,
            });
        let update = self.current_update();
        self.pending_events
            .push_back(NavigationProgressEvent::ProgressUpdated(update.clone()));
        update
    }

    /// Returns the current [`ProgressBarUpdate`] snapshot without mutating state.
    #[must_use]
    pub fn current_update(&self) -> ProgressBarUpdate {
        let display_state = match self.phase {
            NavigationPhase::Idle | NavigationPhase::Stopped => ProgressBarDisplayState::Hidden,
            NavigationPhase::Connecting => ProgressBarDisplayState::Indeterminate,
            NavigationPhase::Complete => ProgressBarDisplayState::CompletingFadeOut,
            _ => ProgressBarDisplayState::Determinate,
        };
        let visible = matches!(
            display_state,
            ProgressBarDisplayState::Indeterminate
                | ProgressBarDisplayState::Determinate
                | ProgressBarDisplayState::CompletingFadeOut
        );
        let indeterminate = display_state == ProgressBarDisplayState::Indeterminate;
        let percent = ((self.progress.clamp(0.0, 1.0) * 100.0).round() as u8).min(100);

        ProgressBarUpdate {
            navigation_id: self.navigation_id,
            phase: self.phase,
            progress: self.progress,
            percent,
            display_state,
            visible,
            indeterminate,
            should_blank_old_page: self.should_blank_old_page,
            phase_label: self.phase.label(),
            stop_reason: self.stop_reason,
        }
    }

    /// Drains all pending [`NavigationProgressEvent`]s in FIFO order.
    pub fn drain_events(&mut self) -> Vec<NavigationProgressEvent> {
        self.pending_events.drain(..).collect()
    }

    /// Returns `true` once response headers have committed (`L-01`).
    #[must_use]
    pub const fn should_blank_old_page(&self) -> bool {
        self.should_blank_old_page
    }

    /// Current monotonic progress in `0.0..=1.0`.
    #[must_use]
    pub const fn progress(&self) -> f32 {
        self.progress
    }

    /// Current navigation phase.
    #[must_use]
    pub const fn phase(&self) -> NavigationPhase {
        self.phase
    }

    /// Current connecting sub-stage.
    #[must_use]
    pub const fn connecting_stage(&self) -> ConnectingStage {
        self.connecting_stage
    }

    /// Monotonic navigation identifier.
    #[must_use]
    pub const fn navigation_id(&self) -> u64 {
        self.navigation_id
    }

    /// Redacted host of the current navigation.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// HTTP status code if headers were received.
    #[must_use]
    pub const fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// Number of HTTP redirects observed during this navigation.
    #[must_use]
    pub const fn redirect_count(&self) -> u32 {
        self.redirect_count
    }

    /// Returns `true` if the navigation is actively loading.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    /// Returns `true` if the navigation was stopped/cancelled.
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        matches!(self.phase, NavigationPhase::Stopped)
    }

    /// Returns the stop reason if stopped.
    #[must_use]
    pub const fn stop_reason(&self) -> Option<StopReason> {
        self.stop_reason
    }

    /// Returns elapsed navigation duration in milliseconds, if started.
    #[must_use]
    pub fn elapsed_ms(&self, now_ms: f64) -> f64 {
        if self.phase == NavigationPhase::Idle {
            return 0.0;
        }
        let end = self.complete_ms.unwrap_or(now_ms);
        (end - self.start_ms).max(0.0)
    }

    /// Enforces strict monotonicity (`candidate` can never decrease `self.progress`).
    fn advance_progress_to(&mut self, candidate: f32) {
        if candidate.is_nan() {
            return;
        }
        let clamped = candidate.clamp(self.progress, 1.0);
        if clamped > self.progress {
            self.progress = clamped;
        }
    }

    fn emit_phase_change(&mut self, from: NavigationPhase, to: NavigationPhase) {
        if from != to {
            self.pending_events
                .push_back(NavigationProgressEvent::PhaseChanged {
                    navigation_id: self.navigation_id,
                    from,
                    to,
                    progress: self.progress,
                });
        }
    }
}

// ============================================================================
// Section 2: Web Vitals Tracker (L-25, F-25)
// ============================================================================

/// Axis-aligned rectangle in CSS pixels for LCP visibility calculations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportRect {
    /// Left X coordinate in viewport space (CSS px).
    pub x: f32,
    /// Top Y coordinate in viewport space (CSS px).
    pub y: f32,
    /// Width in CSS px.
    pub width: f32,
    /// Height in CSS px.
    pub height: f32,
}

impl ViewportRect {
    /// Constructs a new [`ViewportRect`].
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Unclipped area (`max(0, width) * max(0, height)`).
    #[must_use]
    pub fn area(&self) -> f32 {
        if !self.width.is_finite() || !self.height.is_finite() {
            return 0.0;
        }
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Returns `true` if either dimension is zero or negative.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.area() <= 0.0
    }

    /// Clips this rectangle against `(0, 0, viewport_w, viewport_h)`.
    #[must_use]
    pub fn intersect_viewport(&self, viewport_w: f32, viewport_h: f32) -> Option<Self> {
        if self.is_empty()
            || !viewport_w.is_finite()
            || !viewport_h.is_finite()
            || viewport_w <= 0.0
            || viewport_h <= 0.0
        {
            return None;
        }
        let x0 = self.x.max(0.0);
        let y0 = self.y.max(0.0);
        let x1 = (self.x + self.width).min(viewport_w);
        let y1 = (self.y + self.height).min(viewport_h);
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            None
        } else {
            Some(Self::new(x0, y0, w, h))
        }
    }

    /// Returns the visible area in CSS px² inside `(0, 0, viewport_w, viewport_h)`.
    #[must_use]
    pub fn visible_area(&self, viewport_w: f32, viewport_h: f32) -> f32 {
        self.intersect_viewport(viewport_w, viewport_h)
            .map_or(0.0, |r| r.area())
    }
}

/// Element category for Largest Contentful Paint candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LcpCandidateKind {
    /// Block-level text node / heading / paragraph.
    TextBlock = 0,
    /// `<img>` or `<image>` inside `<svg>`.
    Image = 1,
    /// `<svg>` element with non-empty paintable geometry.
    Svg = 2,
    /// `<video poster="...">` frame.
    VideoPoster = 3,
    /// CSS `background-image: url(...)`.
    BackgroundImage = 4,
}

impl LcpCandidateKind {
    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TextBlock => "text",
            Self::Image => "image",
            Self::Svg => "svg",
            Self::VideoPoster => "video_poster",
            Self::BackgroundImage => "background_image",
        }
    }
}

/// Recorded LCP candidate element.
#[derive(Debug, Clone, PartialEq)]
pub struct LcpCandidate {
    /// Stable DOM / layout node identifier.
    pub element_id: u64,
    /// Candidate element kind.
    pub kind: LcpCandidateKind,
    /// Bounding box in viewport coordinates.
    pub rect: ViewportRect,
    /// Clipped visible area inside the viewport (CSS px²).
    pub visible_area: f32,
    /// Relative paint timestamp in ms since `navigation_start_ms`.
    pub paint_time_ms: f64,
    /// Relative resource load timestamp in ms (for images), if applicable.
    pub load_time_ms: Option<f64>,
    /// Redacted resource host (never full URL/path).
    pub url_host: Option<String>,
    /// Whether the element was later removed from the DOM before input.
    pub is_removed: bool,
}

impl LcpCandidate {
    /// Per Web Vitals spec, an image's LCP timestamp is `max(paint_time, load_time)`.
    #[must_use]
    pub fn effective_time_ms(&self) -> f64 {
        match self.load_time_ms {
            Some(load) => self.paint_time_ms.max(load),
            None => self.paint_time_ms,
        }
    }
}

/// User interaction types that finalize LCP per the Web Vitals specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UserInputKind {
    /// Touch tap or mouse click.
    Tap = 0,
    /// Touch/wheel/programmatic user scroll.
    Scroll = 1,
    /// Keyboard key press.
    KeyDown = 2,
    /// Pointer down event.
    PointerDown = 3,
}

impl UserInputKind {
    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tap => "tap",
            Self::Scroll => "scroll",
            Self::KeyDown => "keydown",
            Self::PointerDown => "pointerdown",
        }
    }
}

/// Individual layout shift entry per W3C Layout Instability API.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutShiftEntry {
    /// Relative timestamp in ms since `navigation_start_ms`.
    pub timestamp_ms: f64,
    /// Fraction of viewport impacted (`0.0..=1.0`).
    pub impact_fraction: f32,
    /// Max distance moved relative to viewport (`0.0..=1.0`).
    pub distance_fraction: f32,
    /// Whether user input occurred within 500 ms prior to this shift.
    pub had_recent_input: bool,
    /// Number of shifted layout boxes in this frame.
    pub affected_node_count: u32,
}

impl LayoutShiftEntry {
    /// Computes the layout shift score (`0.0` if `had_recent_input`).
    #[must_use]
    pub fn score(&self) -> f32 {
        if self.had_recent_input {
            0.0
        } else {
            let impact = if self.impact_fraction.is_finite() {
                self.impact_fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let dist = if self.distance_fraction.is_finite() {
                self.distance_fraction.clamp(0.0, 1.0)
            } else {
                0.0
            };
            impact * dist
        }
    }
}

/// W3C CLS session window (gap <= 1s, max duration <= 5s).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClsSessionWindow {
    /// First shift timestamp in ms.
    pub start_ms: f64,
    /// Most recent shift timestamp in ms.
    pub last_shift_ms: f64,
    /// Accumulated CLS score in this window.
    pub score: f32,
    /// Number of shifts in this window.
    pub entry_count: u32,
}

/// Core Web Vitals qualitative rating bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VitalRating {
    /// Meets Google "Good" threshold.
    Good = 0,
    /// Between "Good" and "Poor" thresholds.
    NeedsImprovement = 1,
    /// Exceeds "Poor" threshold.
    Poor = 2,
}

impl VitalRating {
    /// Human-readable rating string.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::NeedsImprovement => "needs_improvement",
            Self::Poor => "poor",
        }
    }

    /// Compact single-character badge for HUD display.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Good => "G",
            Self::NeedsImprovement => "NI",
            Self::Poor => "P",
        }
    }
}

/// Immutable snapshot of all tracked Web Vitals and navigation timings.
#[derive(Debug, Clone, PartialEq)]
pub struct WebVitalsSnapshot {
    /// Absolute navigation start timestamp in ms.
    pub navigation_start_ms: f64,
    /// Time to First Byte in ms.
    pub ttfb_ms: Option<f64>,
    /// DNS lookup duration in ms.
    pub dns_ms: Option<f64>,
    /// TCP connect duration in ms.
    pub tcp_ms: Option<f64>,
    /// TLS handshake duration in ms.
    pub tls_ms: Option<f64>,
    /// First Paint in ms.
    pub fp_ms: Option<f64>,
    /// First Contentful Paint in ms.
    pub fcp_ms: Option<f64>,
    /// Largest Contentful Paint in ms.
    pub lcp_ms: Option<f64>,
    /// Element kind of the winning LCP candidate.
    pub lcp_kind: Option<LcpCandidateKind>,
    /// Visible viewport area of the winning LCP candidate in CSS px².
    pub lcp_area: f32,
    /// Whether LCP has been finalized by user input.
    pub lcp_finalized: bool,
    /// `DOMContentLoaded` in ms.
    pub dcl_ms: Option<f64>,
    /// `window.onload` in ms.
    pub load_ms: Option<f64>,
    /// Session-windowed Cumulative Layout Shift score.
    pub cls: f32,
    /// Unwindowed sum of all non-input layout shift scores.
    pub raw_cls: f32,
    /// Relative timestamp of first user input in ms.
    pub first_input_ms: Option<f64>,
    /// First Input Delay (FID) in ms, if measured.
    pub first_input_delay_ms: Option<f64>,
}

impl WebVitalsSnapshot {
    /// Rates TTFB against Core Web Vitals thresholds.
    #[must_use]
    pub fn ttfb_rating(&self) -> Option<VitalRating> {
        self.ttfb_ms.map(|v| rate_ms(v, TTFB_GOOD_MS, TTFB_POOR_MS))
    }

    /// Rates FCP against Core Web Vitals thresholds.
    #[must_use]
    pub fn fcp_rating(&self) -> Option<VitalRating> {
        self.fcp_ms.map(|v| rate_ms(v, FCP_GOOD_MS, FCP_POOR_MS))
    }

    /// Rates LCP against Core Web Vitals thresholds.
    #[must_use]
    pub fn lcp_rating(&self) -> Option<VitalRating> {
        self.lcp_ms.map(|v| rate_ms(v, LCP_GOOD_MS, LCP_POOR_MS))
    }

    /// Rates CLS against Core Web Vitals thresholds.
    #[must_use]
    pub fn cls_rating(&self) -> VitalRating {
        if self.cls <= CLS_GOOD_SCORE {
            VitalRating::Good
        } else if self.cls <= CLS_POOR_SCORE {
            VitalRating::NeedsImprovement
        } else {
            VitalRating::Poor
        }
    }
}

#[inline]
fn rate_ms(value_ms: f64, good_max: f64, poor_min: f64) -> VitalRating {
    if value_ms <= good_max {
        VitalRating::Good
    } else if value_ms <= poor_min {
        VitalRating::NeedsImprovement
    } else {
        VitalRating::Poor
    }
}

/// Tracks Core Web Vitals and navigation timing milestones for a single page load.
#[derive(Debug, Clone)]
pub struct WebVitalsTracker {
    navigation_start_ms: f64,
    viewport_w: f32,
    viewport_h: f32,
    dns_ms: Option<f64>,
    tcp_ms: Option<f64>,
    tls_ms: Option<f64>,
    ttfb_ms: Option<f64>,
    fp_ms: Option<f64>,
    fcp_ms: Option<f64>,
    dcl_ms: Option<f64>,
    load_ms: Option<f64>,
    lcp_candidates: Vec<LcpCandidate>,
    current_lcp_index: Option<usize>,
    lcp_finalized: bool,
    first_input_ms: Option<f64>,
    first_input_kind: Option<UserInputKind>,
    first_input_delay_ms: Option<f64>,
    last_input_ms: Option<f64>,
    layout_shifts: Vec<LayoutShiftEntry>,
    cls_windows: Vec<ClsSessionWindow>,
    max_cls_window_score: f32,
    raw_cls_sum: f32,
}

impl Default for WebVitalsTracker {
    fn default() -> Self {
        Self::new(0.0, 360.0, 640.0)
    }
}

impl WebVitalsTracker {
    /// Creates a new tracker anchored at `navigation_start_ms` with viewport `(viewport_w, viewport_h)`.
    #[must_use]
    pub fn new(navigation_start_ms: f64, viewport_w: f32, viewport_h: f32) -> Self {
        Self {
            navigation_start_ms,
            viewport_w: viewport_w.max(0.0),
            viewport_h: viewport_h.max(0.0),
            dns_ms: None,
            tcp_ms: None,
            tls_ms: None,
            ttfb_ms: None,
            fp_ms: None,
            fcp_ms: None,
            dcl_ms: None,
            load_ms: None,
            lcp_candidates: Vec::new(),
            current_lcp_index: None,
            lcp_finalized: false,
            first_input_ms: None,
            first_input_kind: None,
            first_input_delay_ms: None,
            last_input_ms: None,
            layout_shifts: Vec::new(),
            cls_windows: Vec::new(),
            max_cls_window_score: 0.0,
            raw_cls_sum: 0.0,
        }
    }

    /// Resets all metrics for a new navigation.
    pub fn reset(&mut self, navigation_start_ms: f64, viewport_w: f32, viewport_h: f32) {
        *self = Self::new(navigation_start_ms, viewport_w, viewport_h);
    }

    /// Updates the viewport dimensions used to clip future LCP candidates.
    pub fn set_viewport(&mut self, viewport_w: f32, viewport_h: f32) {
        self.viewport_w = viewport_w.max(0.0);
        self.viewport_h = viewport_h.max(0.0);
    }

    /// Records DNS lookup duration in ms.
    pub fn record_dns(&mut self, duration_ms: f64) {
        if duration_ms.is_finite() && duration_ms >= 0.0 {
            self.dns_ms = Some(duration_ms);
        }
    }

    /// Records TCP connect duration in ms.
    pub fn record_tcp(&mut self, duration_ms: f64) {
        if duration_ms.is_finite() && duration_ms >= 0.0 {
            self.tcp_ms = Some(duration_ms);
        }
    }

    /// Records TLS handshake duration in ms.
    pub fn record_tls(&mut self, duration_ms: f64) {
        if duration_ms.is_finite() && duration_ms >= 0.0 {
            self.tls_ms = Some(duration_ms);
        }
    }

    /// Records Time to First Byte from an absolute timestamp in ms.
    pub fn record_ttfb(&mut self, abs_timestamp_ms: f64) {
        if self.ttfb_ms.is_none() {
            self.ttfb_ms = Some(self.relative_ms(abs_timestamp_ms));
        }
    }

    /// Records First Paint (FP) from an absolute timestamp in ms.
    pub fn record_first_paint(&mut self, abs_timestamp_ms: f64) {
        if self.fp_ms.is_none() {
            self.fp_ms = Some(self.relative_ms(abs_timestamp_ms));
        }
    }

    /// Records First Contentful Paint (FCP) from an absolute timestamp in ms.
    ///
    /// Also sets `FirstPaint` if it has not been recorded yet.
    pub fn record_first_contentful_paint(&mut self, abs_timestamp_ms: f64) {
        let rel = self.relative_ms(abs_timestamp_ms);
        if self.fp_ms.is_none() {
            self.fp_ms = Some(rel);
        }
        if self.fcp_ms.is_none() {
            self.fcp_ms = Some(rel);
        }
    }

    /// Records `DOMContentLoaded` from an absolute timestamp in ms.
    pub fn record_dom_content_loaded(&mut self, abs_timestamp_ms: f64) {
        if self.dcl_ms.is_none() {
            self.dcl_ms = Some(self.relative_ms(abs_timestamp_ms));
        }
    }

    /// Records `Load` (`window.onload`) from an absolute timestamp in ms.
    pub fn record_load(&mut self, abs_timestamp_ms: f64) {
        if self.load_ms.is_none() {
            self.load_ms = Some(self.relative_ms(abs_timestamp_ms));
        }
    }

    /// Submits a painted text block or image as an LCP candidate.
    ///
    /// Clips `rect` to the current viewport (`viewport_w x viewport_h`). If the
    /// candidate has positive visible area, LCP is not yet finalized by user input,
    /// and its visible area exceeds the current LCP candidate (or updates the same
    /// `element_id` with a larger area), it becomes the active LCP.
    ///
    /// Returns `true` if this candidate became (or updated) the winning LCP.
    pub fn record_lcp_candidate(
        &mut self,
        element_id: u64,
        kind: LcpCandidateKind,
        rect: ViewportRect,
        abs_paint_time_ms: f64,
        abs_load_time_ms: Option<f64>,
        url_or_host: Option<&str>,
    ) -> bool {
        if self.lcp_finalized {
            return false;
        }
        let visible_area = rect.visible_area(self.viewport_w, self.viewport_h);
        if visible_area <= 0.0 {
            return false;
        }

        let paint_rel = self.relative_ms(abs_paint_time_ms);
        let load_rel = abs_load_time_ms.map(|t| self.relative_ms(t));
        let host = url_or_host.map(redact_to_host_only);

        // Also ensure FCP is populated when contentful paint occurs.
        if self.fcp_ms.is_none() {
            self.record_first_contentful_paint(abs_paint_time_ms);
        }

        let candidate = LcpCandidate {
            element_id,
            kind,
            rect,
            visible_area,
            paint_time_ms: paint_rel,
            load_time_ms: load_rel,
            url_host: host,
            is_removed: false,
        };

        // Update existing candidate for the same element_id if present.
        if let Some(existing_idx) = self
            .lcp_candidates
            .iter()
            .position(|c| c.element_id == element_id && !c.is_removed)
        {
            self.lcp_candidates[existing_idx] = candidate;
            return self.recompute_largest_lcp() == Some(existing_idx);
        }

        let new_idx = self.lcp_candidates.len();
        self.lcp_candidates.push(candidate);

        let current_best_area = self
            .current_lcp_index
            .and_then(|idx| self.lcp_candidates.get(idx))
            .filter(|c| !c.is_removed)
            .map_or(0.0, |c| c.visible_area);

        if visible_area > current_best_area {
            self.current_lcp_index = Some(new_idx);
            true
        } else {
            false
        }
    }

    /// Marks an LCP candidate element as removed from the DOM before user input,
    /// falling back to the largest remaining visible candidate.
    pub fn remove_lcp_candidate(&mut self, element_id: u64) {
        if self.lcp_finalized {
            return;
        }
        let mut changed = false;
        for c in &mut self.lcp_candidates {
            if c.element_id == element_id && !c.is_removed {
                c.is_removed = true;
                changed = true;
            }
        }
        if changed {
            self.recompute_largest_lcp();
        }
    }

    /// Records user input (`Tap`, `Scroll`, `KeyDown`, `PointerDown`).
    ///
    /// Per Web Vitals spec, the first user input finalizes LCP so later paints
    /// cannot replace it, and updates the 500 ms CLS exclusion window.
    pub fn on_user_input(
        &mut self,
        kind: UserInputKind,
        abs_timestamp_ms: f64,
        processing_delay_ms: Option<f64>,
    ) {
        let rel = self.relative_ms(abs_timestamp_ms);
        self.lcp_finalized = true;
        self.last_input_ms = Some(rel);
        if self.first_input_ms.is_none() {
            self.first_input_ms = Some(rel);
            self.first_input_kind = Some(kind);
            self.first_input_delay_ms = processing_delay_ms.filter(|d| d.is_finite() && *d >= 0.0);
        }
    }

    /// Records a layout shift event and updates the W3C session-windowed CLS score.
    ///
    /// Returns the individual entry's score (`0.0` if excluded due to recent user input).
    pub fn record_layout_shift(
        &mut self,
        abs_timestamp_ms: f64,
        impact_fraction: f32,
        distance_fraction: f32,
        affected_node_count: u32,
    ) -> f32 {
        let rel = self.relative_ms(abs_timestamp_ms);
        let had_recent_input = self
            .last_input_ms
            .is_some_and(|t| rel >= t && (rel - t) <= CLS_INPUT_EXCLUSION_WINDOW_MS);

        let entry = LayoutShiftEntry {
            timestamp_ms: rel,
            impact_fraction,
            distance_fraction,
            had_recent_input,
            affected_node_count,
        };
        let score = entry.score();
        self.layout_shifts.push(entry);

        if score <= 0.0 {
            return 0.0;
        }

        self.raw_cls_sum += score;

        // Update W3C session window: gap <= 1000ms AND total duration <= 5000ms.
        let extend_existing = self.cls_windows.last().is_some_and(|w| {
            (rel - w.last_shift_ms) <= CLS_SESSION_MAX_GAP_MS
                && (rel - w.start_ms) <= CLS_SESSION_MAX_DURATION_MS
        });

        if extend_existing {
            if let Some(last) = self.cls_windows.last_mut() {
                last.last_shift_ms = rel;
                last.score += score;
                last.entry_count = last.entry_count.saturating_add(1);
                if last.score > self.max_cls_window_score {
                    self.max_cls_window_score = last.score;
                }
            }
        } else {
            let win = ClsSessionWindow {
                start_ms: rel,
                last_shift_ms: rel,
                score,
                entry_count: 1,
            };
            if win.score > self.max_cls_window_score {
                self.max_cls_window_score = win.score;
            }
            self.cls_windows.push(win);
        }

        score
    }

    /// Time to First Byte in ms relative to navigation start.
    #[must_use]
    pub const fn ttfb_ms(&self) -> Option<f64> {
        self.ttfb_ms
    }

    /// First Paint in ms relative to navigation start.
    #[must_use]
    pub const fn fp_ms(&self) -> Option<f64> {
        self.fp_ms
    }

    /// First Contentful Paint in ms relative to navigation start.
    #[must_use]
    pub const fn fcp_ms(&self) -> Option<f64> {
        self.fcp_ms
    }

    /// Largest Contentful Paint in ms relative to navigation start.
    #[must_use]
    pub fn lcp_ms(&self) -> Option<f64> {
        self.lcp_candidate().map(LcpCandidate::effective_time_ms)
    }

    /// Winning LCP candidate, if any.
    #[must_use]
    pub fn lcp_candidate(&self) -> Option<&LcpCandidate> {
        self.current_lcp_index
            .and_then(|idx| self.lcp_candidates.get(idx))
            .filter(|c| !c.is_removed)
    }

    /// All observed LCP candidates (including superseded or removed ones).
    #[must_use]
    pub fn lcp_candidates(&self) -> &[LcpCandidate] {
        &self.lcp_candidates
    }

    /// Returns `true` if user input has finalized LCP.
    #[must_use]
    pub const fn lcp_finalized(&self) -> bool {
        self.lcp_finalized
    }

    /// `DOMContentLoaded` in ms relative to navigation start.
    #[must_use]
    pub const fn dcl_ms(&self) -> Option<f64> {
        self.dcl_ms
    }

    /// `Load` in ms relative to navigation start.
    #[must_use]
    pub const fn load_ms(&self) -> Option<f64> {
        self.load_ms
    }

    /// Session-windowed Cumulative Layout Shift (CLS) score.
    #[must_use]
    pub const fn cls(&self) -> f32 {
        self.max_cls_window_score
    }

    /// Unwindowed sum of all non-input layout shift scores.
    #[must_use]
    pub const fn raw_cls(&self) -> f32 {
        self.raw_cls_sum
    }

    /// Number of recorded layout shift entries (including input-excluded ones).
    #[must_use]
    pub fn layout_shift_count(&self) -> usize {
        self.layout_shifts.len()
    }

    /// Recorded CLS session windows.
    #[must_use]
    pub fn cls_windows(&self) -> &[ClsSessionWindow] {
        &self.cls_windows
    }

    /// First user input kind, if any.
    #[must_use]
    pub const fn first_input_kind(&self) -> Option<UserInputKind> {
        self.first_input_kind
    }

    /// Produces an immutable [`WebVitalsSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> WebVitalsSnapshot {
        let lcp = self.lcp_candidate();
        WebVitalsSnapshot {
            navigation_start_ms: self.navigation_start_ms,
            ttfb_ms: self.ttfb_ms,
            dns_ms: self.dns_ms,
            tcp_ms: self.tcp_ms,
            tls_ms: self.tls_ms,
            fp_ms: self.fp_ms,
            fcp_ms: self.fcp_ms,
            lcp_ms: lcp.map(LcpCandidate::effective_time_ms),
            lcp_kind: lcp.map(|c| c.kind),
            lcp_area: lcp.map_or(0.0, |c| c.visible_area),
            lcp_finalized: self.lcp_finalized,
            dcl_ms: self.dcl_ms,
            load_ms: self.load_ms,
            cls: self.max_cls_window_score,
            raw_cls: self.raw_cls_sum,
            first_input_ms: self.first_input_ms,
            first_input_delay_ms: self.first_input_delay_ms,
        }
    }

    #[inline]
    fn relative_ms(&self, abs_timestamp_ms: f64) -> f64 {
        if !abs_timestamp_ms.is_finite() {
            return 0.0;
        }
        (abs_timestamp_ms - self.navigation_start_ms).max(0.0)
    }

    fn recompute_largest_lcp(&mut self) -> Option<usize> {
        let mut best_idx = None;
        let mut best_area = 0.0_f32;
        for (idx, c) in self.lcp_candidates.iter().enumerate() {
            if !c.is_removed && c.visible_area > best_area {
                best_area = c.visible_area;
                best_idx = Some(idx);
            }
        }
        self.current_lcp_index = best_idx;
        best_idx
    }
}

// ============================================================================
// Section 3: Privacy Redaction, 512 KiB DiagRingBuffer & FrameTimingOverlay (I-02)
// ============================================================================

/// Extracts strictly the hostname from a URL or authority string, stripping
/// scheme, userinfo (`user:pass@`), port (`:8443`), path (`/a/b`), query (`?k=v`),
/// and fragment (`#frag`).
///
/// Special schemes (`data:`, `blob:`, `file:`, `javascript:`) are replaced with
/// non-identifying tags (`[data]`, `[blob]`, `[file]`, `[script]`).
#[must_use]
pub fn redact_to_host_only(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::from("[unknown]");
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return String::from("[data]");
    }
    if lower.starts_with("blob:") {
        return String::from("[blob]");
    }
    if lower.starts_with("file:") {
        return String::from("[file]");
    }
    if lower.starts_with("javascript:") {
        return String::from("[script]");
    }
    if lower == "about:blank" || lower.starts_with("about:blank#") {
        return String::from("about:blank");
    }
    if lower.starts_with("about:") {
        return String::from("[about]");
    }

    // Strip scheme if present (e.g., "https://", "http://", "wss://").
    let after_scheme = if let Some(idx) = trimmed.find("://") {
        &trimmed[idx + 3..]
    } else if let Some(stripped) = trimmed.strip_prefix("//") {
        stripped
    } else {
        trimmed
    };

    // Cut at path, query, or fragment delimiter.
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() {
        return String::from("[unknown]");
    }

    // Strip userinfo (`user:pass@`) if present.
    let host_port = match authority.rfind('@') {
        Some(at_idx) => &authority[at_idx + 1..],
        None => authority,
    };
    if host_port.is_empty() {
        return String::from("[unknown]");
    }

    // Handle bracketed IPv6 literal (`[2001:db8::1]:8443`).
    let host = if host_port.starts_with('[') {
        if let Some(close_idx) = host_port.find(']') {
            &host_port[..=close_idx]
        } else {
            host_port
        }
    } else if let Some(colon_idx) = host_port.rfind(':') {
        // Strip port if trailing segment is numeric.
        let maybe_port = &host_port[colon_idx + 1..];
        if !maybe_port.is_empty() && maybe_port.chars().all(|c| c.is_ascii_digit()) {
            &host_port[..colon_idx]
        } else {
            host_port
        }
    } else {
        host_port
    };

    if host.is_empty() {
        String::from("[unknown]")
    } else {
        host.to_ascii_lowercase()
    }
}

/// Sanitizes a diagnostic detail string to ensure no URLs, paths, queries,
/// emails, or PII leak into [`DiagRingBuffer`].
#[must_use]
pub fn sanitize_diag_detail(detail: &str) -> String {
    let mut out = String::with_capacity(detail.len());
    for (idx, token) in detail.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if token.contains("://") || token.starts_with("data:") || token.starts_with("blob:") {
            out.push_str(&redact_to_host_only(token));
        } else if token.contains('@') && !token.starts_with('[') {
            out.push_str("[redacted-id]");
        } else if token.starts_with('/') || token.starts_with('?') || token.contains("&token=") {
            out.push_str("[redacted-path]");
        } else if let Some(q_idx) = token.find('?') {
            // Preserve prefix before `?` if it looks like `key=val`, or redact query.
            let prefix = &token[..q_idx];
            if prefix.is_empty() {
                out.push_str("[redacted-query]");
            } else {
                out.push_str(&redact_to_host_only(prefix));
            }
        } else {
            out.push_str(token);
        }
    }
    out
}

/// Severity level for [`DiagRingBuffer`] entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DiagLevel {
    /// Verbose trace timing.
    Trace = 0,
    /// Debug milestone.
    Debug = 1,
    /// Standard informational milestone.
    Info = 2,
    /// Non-fatal anomaly (e.g. jank frame, high CLS).
    Warn = 3,
    /// Failure or abort.
    Error = 4,
}

impl DiagLevel {
    /// Short uppercase tag.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

/// Subsystem category for [`DiagRingBuffer`] entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DiagCategory {
    /// Navigation commit / redirect lifecycle.
    Navigation = 0,
    /// Progress bar state transitions.
    Progress = 1,
    /// Core Web Vitals milestones (TTFB, FP, FCP, LCP, DCL, Load).
    WebVitals = 2,
    /// Layout shift / CLS events.
    LayoutShift = 3,
    /// Scroll and compositor frame timing.
    FrameTiming = 4,
    /// Network transport / DNS / TCP / TLS timings.
    Network = 5,
    /// Subresource counts & byte totals.
    Resource = 6,
    /// User stop / cancellation.
    Cancellation = 7,
    /// Sandbox budget / watchdog events.
    Budget = 8,
}

impl DiagCategory {
    /// Short category tag.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Navigation => "Nav",
            Self::Progress => "Prog",
            Self::WebVitals => "Vitals",
            Self::LayoutShift => "CLS",
            Self::FrameTiming => "Frame",
            Self::Network => "Net",
            Self::Resource => "Res",
            Self::Cancellation => "Cancel",
            Self::Budget => "Budget",
        }
    }
}

/// Single host-redacted diagnostic log record stored in [`DiagRingBuffer`].
#[derive(Debug, Clone, PartialEq)]
pub struct DiagEntry {
    /// Monotonic sequence number.
    pub seq: u64,
    /// Timestamp in milliseconds.
    pub timestamp_ms: f64,
    /// Severity level.
    pub level: DiagLevel,
    /// Subsystem category.
    pub category: DiagCategory,
    /// Strictly redacted hostname (no paths, queries, or PII).
    pub host: String,
    /// Sanitized timing/metric summary.
    pub summary: String,
    /// Pre-formatted log line ending with `\n`.
    pub formatted_line: String,
}

impl DiagEntry {
    /// Exact UTF-8 byte length of the formatted log line.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.formatted_line.len()
    }
}

/// Rotating 512 KiB host-only diagnostic ring buffer (`I-02`).
///
/// Guarantees that total retained formatted log bytes never exceed
/// `capacity_bytes` (default [`DIAG_RING_BUFFER_CAPACITY_BYTES`] = 512 KiB)
/// by evicting the oldest entries FIFO when new entries arrive.
#[derive(Debug, Clone)]
pub struct DiagRingBuffer {
    entries: VecDeque<DiagEntry>,
    capacity_bytes: usize,
    used_bytes: usize,
    next_seq: u64,
    evicted_count: u64,
    total_written: u64,
}

impl Default for DiagRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagRingBuffer {
    /// Creates a new diagnostic ring buffer with the default 512 KiB capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DIAG_RING_BUFFER_CAPACITY_BYTES)
    }

    /// Creates a diagnostic ring buffer with a custom byte capacity.
    #[must_use]
    pub fn with_capacity(capacity_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            capacity_bytes: capacity_bytes.max(128),
            used_bytes: 0,
            next_seq: 1,
            evicted_count: 0,
            total_written: 0,
        }
    }

    /// Appends a host-only diagnostic entry, evicting oldest entries as needed
    /// to stay within `capacity_bytes`.
    pub fn log(
        &mut self,
        level: DiagLevel,
        category: DiagCategory,
        url_or_host: &str,
        timestamp_ms: f64,
        detail: &str,
    ) {
        let host = redact_to_host_only(url_or_host);
        let summary = sanitize_diag_detail(detail);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.total_written = self.total_written.saturating_add(1);

        let ts = if timestamp_ms.is_finite() {
            timestamp_ms.max(0.0)
        } else {
            0.0
        };

        let mut formatted_line = format!(
            "#{seq} [{ts:.1}ms][{}][{}][{host}] {summary}\n",
            level.label(),
            category.label()
        );

        // If a single line exceeds capacity_bytes, truncate it safely on a char boundary.
        if formatted_line.len() > self.capacity_bytes {
            let max_len = self.capacity_bytes.saturating_sub(2);
            let mut cut = max_len.min(formatted_line.len());
            while cut > 0 && !formatted_line.is_char_boundary(cut) {
                cut -= 1;
            }
            formatted_line.truncate(cut);
            formatted_line.push('\n');
        }

        let needed = formatted_line.len();
        while self.used_bytes + needed > self.capacity_bytes {
            if let Some(evicted) = self.entries.pop_front() {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.byte_len());
                self.evicted_count = self.evicted_count.saturating_add(1);
            } else {
                break;
            }
        }

        self.used_bytes += needed;
        self.entries.push_back(DiagEntry {
            seq,
            timestamp_ms: ts,
            level,
            category,
            host,
            summary,
            formatted_line,
        });
    }

    /// Logs a [`NavigationPhase`] transition with progress percentage.
    pub fn log_navigation_phase(
        &mut self,
        url_or_host: &str,
        timestamp_ms: f64,
        phase: NavigationPhase,
        progress: f32,
    ) {
        let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u8;
        let detail = format!("phase={} progress={pct}%", phase.label());
        self.log(
            DiagLevel::Info,
            DiagCategory::Progress,
            url_or_host,
            timestamp_ms,
            &detail,
        );
    }

    /// Logs a [`WebVitalsSnapshot`] summary for a host.
    pub fn log_web_vitals(
        &mut self,
        url_or_host: &str,
        timestamp_ms: f64,
        snapshot: &WebVitalsSnapshot,
    ) {
        let ttfb = fmt_opt_ms(snapshot.ttfb_ms);
        let fcp = fmt_opt_ms(snapshot.fcp_ms);
        let lcp = fmt_opt_ms(snapshot.lcp_ms);
        let dcl = fmt_opt_ms(snapshot.dcl_ms);
        let load = fmt_opt_ms(snapshot.load_ms);
        let detail = format!(
            "ttfb={ttfb} fcp={fcp} lcp={lcp} dcl={dcl} load={load} cls={:.3}",
            snapshot.cls
        );
        self.log(
            DiagLevel::Info,
            DiagCategory::WebVitals,
            url_or_host,
            timestamp_ms,
            &detail,
        );
    }

    /// Logs a frame timing measurement, elevating jank frames to [`DiagLevel::Warn`].
    pub fn log_frame_timing(
        &mut self,
        url_or_host: &str,
        timestamp_ms: f64,
        frame_ms: f64,
        is_scroll: bool,
        is_jank: bool,
    ) {
        let level = if is_jank {
            DiagLevel::Warn
        } else {
            DiagLevel::Trace
        };
        let kind = if is_scroll { "scroll" } else { "paint" };
        let detail = format!("kind={kind} frame_ms={frame_ms:.2} jank={is_jank}");
        self.log(
            level,
            DiagCategory::FrameTiming,
            url_or_host,
            timestamp_ms,
            &detail,
        );
    }

    /// Current UTF-8 bytes occupied in the ring buffer (`<= capacity_bytes`).
    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Maximum byte capacity of the ring buffer.
    #[must_use]
    pub const fn capacity_bytes(&self) -> usize {
        self.capacity_bytes
    }

    /// Number of entries currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total number of old entries evicted due to rotation.
    #[must_use]
    pub const fn evicted_count(&self) -> u64 {
        self.evicted_count
    }

    /// Total number of entries ever written into this buffer.
    #[must_use]
    pub const fn total_written(&self) -> u64 {
        self.total_written
    }

    /// Read-only view of retained entries in chronological order.
    #[must_use]
    pub fn entries(&self) -> &VecDeque<DiagEntry> {
        &self.entries
    }

    /// Returns up to the most recent `count` entries in chronological order.
    #[must_use]
    pub fn recent(&self, count: usize) -> Vec<&DiagEntry> {
        let skip = self.entries.len().saturating_sub(count);
        self.entries.iter().skip(skip).collect()
    }

    /// Formats all retained entries into a single diagnostic text dump.
    #[must_use]
    pub fn format_dump(&self) -> String {
        let mut out = String::with_capacity(self.used_bytes);
        for entry in &self.entries {
            out.push_str(&entry.formatted_line);
        }
        out
    }

    /// Formats retained entries matching a specific host (redacted).
    #[must_use]
    pub fn format_dump_for_host(&self, url_or_host: &str) -> String {
        let target = redact_to_host_only(url_or_host);
        let mut out = String::new();
        for entry in &self.entries {
            if entry.host == target {
                out.push_str(&entry.formatted_line);
            }
        }
        out
    }

    /// Drains all entries and returns their formatted text dump.
    pub fn drain_text(&mut self) -> String {
        let text = self.format_dump();
        self.clear();
        text
    }

    /// Clears all retained entries without resetting monotonic sequence counters.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }
}

fn fmt_opt_ms(v: Option<f64>) -> String {
    match v {
        Some(ms) => format!("{ms:.1}ms"),
        None => String::from("n/a"),
    }
}

/// Individual frame timing sample recorded by [`FrameTimingTracker`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSample {
    /// Timestamp in milliseconds.
    pub timestamp_ms: f64,
    /// Frame duration in milliseconds.
    pub duration_ms: f64,
    /// Whether this frame occurred during scrolling.
    pub is_scroll: bool,
    /// Whether `duration_ms` exceeded the target frame budget.
    pub is_jank: bool,
}

/// Tracks frame and scroll durations to compute rolling averages, p95, and jank counts.
#[derive(Debug, Clone)]
pub struct FrameTimingTracker {
    target_frame_budget_ms: f64,
    window_len: usize,
    samples: VecDeque<FrameSample>,
    total_frame_count: u64,
    jank_frame_count: u64,
    scroll_frame_count: u64,
    scroll_jank_count: u64,
}

impl Default for FrameTimingTracker {
    fn default() -> Self {
        Self::new(DEFAULT_FRAME_BUDGET_MS, DEFAULT_FRAME_WINDOW_LEN)
    }
}

impl FrameTimingTracker {
    /// Creates a new [`FrameTimingTracker`] with the given frame budget (e.g. 16.67 ms)
    /// and sliding window length.
    #[must_use]
    pub fn new(target_frame_budget_ms: f64, window_len: usize) -> Self {
        Self {
            target_frame_budget_ms: if target_frame_budget_ms.is_finite()
                && target_frame_budget_ms > 0.0
            {
                target_frame_budget_ms
            } else {
                DEFAULT_FRAME_BUDGET_MS
            },
            window_len: window_len.max(8),
            samples: VecDeque::new(),
            total_frame_count: 0,
            jank_frame_count: 0,
            scroll_frame_count: 0,
            scroll_jank_count: 0,
        }
    }

    /// Resets all frame statistics.
    pub fn reset(&mut self) {
        self.samples.clear();
        self.total_frame_count = 0;
        self.jank_frame_count = 0;
        self.scroll_frame_count = 0;
        self.scroll_jank_count = 0;
    }

    /// Records a frame duration in milliseconds and returns `true` if it was janky.
    pub fn record_frame(&mut self, timestamp_ms: f64, duration_ms: f64, is_scroll: bool) -> bool {
        let dur = if duration_ms.is_finite() {
            duration_ms.max(0.0)
        } else {
            0.0
        };
        let is_jank = dur > self.target_frame_budget_ms;

        self.total_frame_count = self.total_frame_count.saturating_add(1);
        if is_jank {
            self.jank_frame_count = self.jank_frame_count.saturating_add(1);
        }
        if is_scroll {
            self.scroll_frame_count = self.scroll_frame_count.saturating_add(1);
            if is_jank {
                self.scroll_jank_count = self.scroll_jank_count.saturating_add(1);
            }
        }

        if self.samples.len() >= self.window_len {
            self.samples.pop_front();
        }
        self.samples.push_back(FrameSample {
            timestamp_ms,
            duration_ms: dur,
            is_scroll,
            is_jank,
        });
        is_jank
    }

    /// Rolling average scroll frame duration in ms (`0.0` if no scroll frames).
    #[must_use]
    pub fn avg_scroll_ms(&self) -> f64 {
        let mut sum = 0.0;
        let mut count = 0usize;
        for s in &self.samples {
            if s.is_scroll {
                sum += s.duration_ms;
                count += 1;
            }
        }
        if count == 0 {
            0.0
        } else {
            sum / count as f64
        }
    }

    /// 95th percentile scroll frame duration in ms (`0.0` if no scroll frames).
    #[must_use]
    pub fn p95_scroll_ms(&self) -> f64 {
        let mut durations: Vec<f64> = self
            .samples
            .iter()
            .filter(|s| s.is_scroll)
            .map(|s| s.duration_ms)
            .collect();
        if durations.is_empty() {
            return 0.0;
        }
        durations.sort_by(f64::total_cmp);
        let idx = ((durations.len() as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(durations.len() - 1);
        durations[idx]
    }

    /// Maximum scroll frame duration in the sliding window in ms.
    #[must_use]
    pub fn max_scroll_ms(&self) -> f64 {
        self.samples
            .iter()
            .filter(|s| s.is_scroll)
            .map(|s| s.duration_ms)
            .fold(0.0_f64, f64::max)
    }

    /// Rolling average across all frames (scroll + non-scroll) in ms.
    #[must_use]
    pub fn avg_frame_ms(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = self.samples.iter().map(|s| s.duration_ms).sum();
        sum / self.samples.len() as f64
    }

    /// Total janky frames recorded.
    #[must_use]
    pub const fn jank_frame_count(&self) -> u64 {
        self.jank_frame_count
    }

    /// Total frames recorded.
    #[must_use]
    pub const fn total_frame_count(&self) -> u64 {
        self.total_frame_count
    }

    /// Total scroll frames recorded.
    #[must_use]
    pub const fn scroll_frame_count(&self) -> u64 {
        self.scroll_frame_count
    }

    /// Total janky scroll frames recorded.
    #[must_use]
    pub const fn scroll_jank_count(&self) -> u64 {
        self.scroll_jank_count
    }

    /// Fraction of frames that exceeded `target_frame_budget_ms` (`0.0..=1.0`).
    #[must_use]
    pub fn jank_ratio(&self) -> f64 {
        if self.total_frame_count == 0 {
            0.0
        } else {
            self.jank_frame_count as f64 / self.total_frame_count as f64
        }
    }

    /// Builds a [`FrameTimingOverlay`] summary from Web Vitals and frame statistics.
    #[must_use]
    pub fn build_overlay(
        &self,
        vitals: &WebVitalsTracker,
        progress: Option<&NavigationProgressTracker>,
    ) -> FrameTimingOverlay {
        let snap = vitals.snapshot();
        FrameTimingOverlay {
            fcp_ms: snap.fcp_ms,
            lcp_ms: snap.lcp_ms,
            ttfb_ms: snap.ttfb_ms,
            dcl_ms: snap.dcl_ms,
            load_ms: snap.load_ms,
            cls: snap.cls,
            avg_scroll_ms: self.avg_scroll_ms(),
            p95_scroll_ms: self.p95_scroll_ms(),
            max_scroll_ms: self.max_scroll_ms(),
            jank_frame_count: self.jank_frame_count,
            total_frame_count: self.total_frame_count,
            jank_ratio: self.jank_ratio(),
            target_frame_budget_ms: self.target_frame_budget_ms,
            navigation_progress: progress.map_or(0.0, NavigationProgressTracker::progress),
            navigation_phase: progress.map_or(NavigationPhase::Idle, NavigationProgressTracker::phase),
        }
    }
}

/// Debug overlay summary struct (`I-02`): FCP, LCP, TTFB, avg scroll ms, jank frame count.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameTimingOverlay {
    /// First Contentful Paint in ms.
    pub fcp_ms: Option<f64>,
    /// Largest Contentful Paint in ms.
    pub lcp_ms: Option<f64>,
    /// Time to First Byte in ms.
    pub ttfb_ms: Option<f64>,
    /// `DOMContentLoaded` in ms.
    pub dcl_ms: Option<f64>,
    /// `Load` in ms.
    pub load_ms: Option<f64>,
    /// Cumulative Layout Shift score.
    pub cls: f32,
    /// Average scroll frame duration in ms.
    pub avg_scroll_ms: f64,
    /// 95th percentile scroll frame duration in ms.
    pub p95_scroll_ms: f64,
    /// Max scroll frame duration in ms.
    pub max_scroll_ms: f64,
    /// Total janky frames exceeding `target_frame_budget_ms`.
    pub jank_frame_count: u64,
    /// Total frames observed.
    pub total_frame_count: u64,
    /// Ratio of janky frames (`jank_frame_count / total_frame_count`).
    pub jank_ratio: f64,
    /// Target frame budget in ms (e.g., 16.67 ms at 60 Hz).
    pub target_frame_budget_ms: f64,
    /// Current navigation progress (`0.0..=1.0`).
    pub navigation_progress: f32,
    /// Current navigation phase.
    pub navigation_phase: NavigationPhase,
}

impl FrameTimingOverlay {
    /// Formats a single-line compact debug HUD string.
    #[must_use]
    pub fn format_compact_hud(&self) -> String {
        format!(
            "TTFB: {} | FCP: {} | LCP: {} | CLS: {:.3} | Scroll: {:.1}ms (p95 {:.1}ms) | Jank: {}/{}",
            fmt_opt_ms(self.ttfb_ms),
            fmt_opt_ms(self.fcp_ms),
            fmt_opt_ms(self.lcp_ms),
            self.cls,
            self.avg_scroll_ms,
            self.p95_scroll_ms,
            self.jank_frame_count,
            self.total_frame_count,
        )
    }

    /// Formats multi-line HUD lines for rendering in the Android debug overlay.
    #[must_use]
    pub fn format_hud_lines(&self) -> Vec<String> {
        vec![
            format!(
                "Nav: {} ({}%)",
                self.navigation_phase.label(),
                (self.navigation_progress.clamp(0.0, 1.0) * 100.0).round() as u8
            ),
            format!(
                "TTFB: {}  FCP: {}  LCP: {}",
                fmt_opt_ms(self.ttfb_ms),
                fmt_opt_ms(self.fcp_ms),
                fmt_opt_ms(self.lcp_ms)
            ),
            format!(
                "DCL: {}  Load: {}  CLS: {:.3}",
                fmt_opt_ms(self.dcl_ms),
                fmt_opt_ms(self.load_ms),
                self.cls
            ),
            format!(
                "Scroll avg: {:.2}ms  p95: {:.2}ms  max: {:.2}ms",
                self.avg_scroll_ms, self.p95_scroll_ms, self.max_scroll_ms
            ),
            format!(
                "Jank: {} / {} ({:.1}%, budget {:.2}ms)",
                self.jank_frame_count,
                self.total_frame_count,
                self.jank_ratio * 100.0,
                self.target_frame_budget_ms
            ),
        ]
    }

    /// Returns `true` if all recorded Core Web Vitals are in the "Good" bucket
    /// and average scroll time is within the frame budget.
    #[must_use]
    pub fn is_within_budgets(&self) -> bool {
        let ttfb_ok = self.ttfb_ms.is_none_or(|v| v <= TTFB_GOOD_MS);
        let fcp_ok = self.fcp_ms.is_none_or(|v| v <= FCP_GOOD_MS);
        let lcp_ok = self.lcp_ms.is_none_or(|v| v <= LCP_GOOD_MS);
        let cls_ok = self.cls <= CLS_GOOD_SCORE;
        let scroll_ok = self.avg_scroll_ms <= self.target_frame_budget_ms;
        ttfb_ok && fcp_ok && lcp_ok && cls_ok && scroll_ok
    }
}

// ============================================================================
// Section 4: Unified PageLoadTelemetry Coordinator
// ============================================================================

/// Unified per-tab telemetry coordinator combining [`NavigationProgressTracker`],
/// [`WebVitalsTracker`], [`FrameTimingTracker`], and [`DiagRingBuffer`].
#[derive(Debug, Clone)]
pub struct PageLoadTelemetry {
    /// Monotonic navigation progress state machine (`L-01`, `I-01`).
    pub progress: NavigationProgressTracker,
    /// Core Web Vitals tracker (`L-25`, `F-25`).
    pub vitals: WebVitalsTracker,
    /// Scroll & compositor frame timing tracker.
    pub frames: FrameTimingTracker,
    /// 512 KiB host-only diagnostic ring buffer (`I-02`).
    pub diag: DiagRingBuffer,
}

impl Default for PageLoadTelemetry {
    fn default() -> Self {
        Self::new(360.0, 640.0)
    }
}

impl PageLoadTelemetry {
    /// Creates a new [`PageLoadTelemetry`] coordinator for a viewport `(viewport_w, viewport_h)`.
    #[must_use]
    pub fn new(viewport_w: f32, viewport_h: f32) -> Self {
        Self {
            progress: NavigationProgressTracker::new(),
            vitals: WebVitalsTracker::new(0.0, viewport_w, viewport_h),
            frames: FrameTimingTracker::default(),
            diag: DiagRingBuffer::new(),
        }
    }

    /// Starts a new navigation, resetting Web Vitals & frame stats while preserving
    /// the rotating 512 KiB [`DiagRingBuffer`] across navigations.
    pub fn begin_navigation(
        &mut self,
        url_or_host: &str,
        now_ms: f64,
        viewport_w: f32,
        viewport_h: f32,
    ) -> ProgressBarUpdate {
        self.vitals.reset(now_ms, viewport_w, viewport_h);
        self.frames.reset();
        let update = self.progress.start_navigation(url_or_host, now_ms);
        self.diag.log_navigation_phase(
            url_or_host,
            now_ms,
            update.phase,
            update.progress,
        );
        update
    }

    /// Commits response headers, records TTFB, and logs the commit event.
    pub fn commit_headers(
        &mut self,
        http_status: u16,
        content_length: Option<u64>,
        now_ms: f64,
    ) -> ProgressBarUpdate {
        self.vitals.record_ttfb(now_ms);
        let update = self
            .progress
            .on_headers_received(http_status, content_length, now_ms);
        let host = self.progress.host().to_string();
        let ttfb = self.vitals.ttfb_ms().unwrap_or(0.0);
        self.diag.log(
            DiagLevel::Info,
            DiagCategory::Navigation,
            &host,
            now_ms,
            &format!("commit status={http_status} ttfb={ttfb:.1}ms blank_old=true"),
        );
        update
    }

    /// Records a frame timing sample and logs jank frames to [`DiagRingBuffer`].
    pub fn record_frame(&mut self, now_ms: f64, duration_ms: f64, is_scroll: bool) -> bool {
        let is_jank = self.frames.record_frame(now_ms, duration_ms, is_scroll);
        if is_jank {
            let host = self.progress.host().to_string();
            self.diag
                .log_frame_timing(&host, now_ms, duration_ms, is_scroll, true);
        }
        is_jank
    }

    /// Marks the navigation complete, records `Load`, and logs final Web Vitals.
    pub fn complete_navigation(&mut self, now_ms: f64) -> ProgressBarUpdate {
        self.vitals.record_load(now_ms);
        let update = self.progress.on_complete(now_ms);
        let host = self.progress.host().to_string();
        let snap = self.vitals.snapshot();
        self.diag.log_web_vitals(&host, now_ms, &snap);
        update
    }

    /// Cancels the active navigation via stop button or error and logs cancellation.
    pub fn cancel_navigation(&mut self, reason: StopReason, now_ms: f64) -> ProgressBarUpdate {
        let update = self.progress.cancel(reason, now_ms);
        let host = self.progress.host().to_string();
        self.diag.log(
            DiagLevel::Warn,
            DiagCategory::Cancellation,
            &host,
            now_ms,
            &format!(
                "stopped reason={} progress={}%",
                reason.label(),
                update.percent
            ),
        );
        update
    }

    /// Builds the current [`FrameTimingOverlay`] debug summary.
    #[must_use]
    pub fn overlay(&self) -> FrameTimingOverlay {
        self.frames.build_overlay(&self.vitals, Some(&self.progress))
    }
}
