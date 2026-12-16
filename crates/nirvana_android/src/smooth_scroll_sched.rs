//! VSync Frame-Budget Scheduler, Loading/Animation Restyle Coalescer,
//! Scroll-Blit Damage Planner, and Non-Blocking Touch-Priority Arbiter.
//!
//! This module is 100% safe Rust (`#![forbid(unsafe_code)]`) and eliminates three
//! core rendering and responsiveness bottlenecks in `nirvana_android`:
//!
//! - **(A) Redundant Animation & Spinner Restyles:** Infinite CSS `@keyframes`
//!   loading spinners, transitions, and animated GIF/APNG/WebP frames previously
//!   restyle and repaint on every loop iteration even when no frame changed or
//!   when only compositor-friendly `transform`/`opacity` properties moved.
//!   [`AnimationCoalescer`] classifies animated properties via
//!   [`AnimationPropertyClass`], tracks quantized progress and image frame swap
//!   schedules, applies adaptive backoff when restyle/relayout cost spikes, and
//!   eliminates no-op repaint loops while honoring explicit script `seek`/`pause`
//!   epoch changes immediately.
//!
//! - **(B) UI/Scroll Thread Starvation Under Heavy Page Loads:** Heavy JS timer
//!   work (`step_timers`) and bursts of decoded images contending on `engineLock`
//!   starve touch scroll responsiveness. [`TouchActivityArbiter`] models the
//!   touch/drag/fling/cooldown lifecycle, tracks lock-wait percentiles, shrinks
//!   [`TimerSliceBudget`] during active scroll windows, and enforces a strict
//!   starvation guard so background scripts and image deliveries maintain
//!   bounded forward progress without deadlocking page loads.
//!
//! - **(C) Jittery Scrolling & Unbounded Relayout Storms:**
//!   [`LoadingInvalidationCoalescer`] batches image decode arrivals, stylesheet
//!   commits, font swaps, and DOM mutation bursts into bounded progressive paints;
//!   [`ScrollBlitPlanner`] computes exact shifted copy rects, exposed vertical
//!   and horizontal strips, fixed/sticky/backdrop-filter dirty overlay bands,
//!   subpixel rounding accumulators, and fallback thresholds;
//!   [`ScrollMotionPredictor`] filters touch micro-jitter and predicts motion for
//!   60Hz/90Hz/120Hz/144Hz/VRR displays; and [`SmoothScrollCoordinator`] unifies
//!   all subsystems with rolling P50/P90/P95/P99 frame jank telemetry and an
//!   RFC-8259 safe JSON diagnostic exporter.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::error::Error;
use std::fmt::{self, Write as _};

// ============================================================================
// Constants & Tuning Thresholds
// ============================================================================

/// Nanoseconds in one millisecond.
pub const NS_PER_MS: u64 = 1_000_000;

/// Nanoseconds in one microsecond.
pub const NS_PER_US: u64 = 1_000;

/// Nanoseconds in one second.
pub const NS_PER_SEC: u64 = 1_000_000_000;

/// Nominal 60 Hz frame period in nanoseconds (`1_000_000_000 / 60` rounded).
pub const VSYNC_PERIOD_60HZ_NS: u64 = 16_666_667;

/// Nominal 90 Hz frame period in nanoseconds (`1_000_000_000 / 90` rounded).
pub const VSYNC_PERIOD_90HZ_NS: u64 = 11_111_111;

/// Nominal 120 Hz frame period in nanoseconds (`1_000_000_000 / 120` rounded).
pub const VSYNC_PERIOD_120HZ_NS: u64 = 8_333_333;

/// Nominal 144 Hz frame period in nanoseconds (`1_000_000_000 / 144` rounded).
pub const VSYNC_PERIOD_144HZ_NS: u64 = 6_944_444;

/// Minimum supported display refresh rate in Hz.
pub const MIN_REFRESH_HZ: u32 = 24;

/// Maximum supported display refresh rate in Hz.
pub const MAX_REFRESH_HZ: u32 = 240;

/// Default SurfaceFlinger / compositor presentation margin in nanoseconds (1.5 ms).
pub const DEFAULT_COMPOSITOR_MARGIN_NS: u64 = 1_500_000;

/// Default touch input sampling & dispatch reserve in nanoseconds (1.0 ms).
pub const DEFAULT_INPUT_RESERVE_NS: u64 = 1_000_000;

/// Default stack-allocated percentile window capacity for frame latencies.
pub const FRAME_PERCENTILE_WINDOW_CAP: usize = 256;

/// Default stack-allocated percentile window capacity for lock-wait latencies.
pub const LOCK_PERCENTILE_WINDOW_CAP: usize = 128;

/// Default cooldown period (ms) after touch release or fling stop before
/// background scripts and heavy layout resume full budgets.
pub const DEFAULT_TOUCH_COOLDOWN_MS: u64 = 160;

/// Maximum time (ms) background script work may be starved during continuous
/// scrolling before a guaranteed micro-slice is granted.
pub const DEFAULT_MAX_SCRIPT_STARVATION_MS: u64 = 120;

/// Maximum time (ms) decoded image commits may be starved during continuous
/// scrolling before at least one image commit is forced.
pub const DEFAULT_MAX_IMAGE_STARVATION_MS: u64 = 150;

/// Minimum guaranteed script micro-slice (ms) when the starvation guard fires.
pub const STARVATION_GUARD_SCRIPT_MS: f64 = 1.5;

/// Default lock-wait contention threshold in nanoseconds (750 us).
pub const DEFAULT_LOCK_CONTENTION_THRESHOLD_NS: u64 = 750_000;

/// Severe lock-wait contention threshold in nanoseconds (3.0 ms).
pub const SEVERE_LOCK_CONTENTION_THRESHOLD_NS: u64 = 3_000_000;

/// Default idle restyle cadence (ms) for active CSS animations (60 Hz).
pub const DEFAULT_ANIMATION_IDLE_INTERVAL_MS: u64 = 16;

/// Default scroll-throttled restyle cadence (ms) for low-priority CSS spinners.
pub const DEFAULT_ANIMATION_SCROLL_INTERVAL_MS: u64 = 48;

/// Default polling cadence (ms) for offscreen or occluded animations.
pub const DEFAULT_ANIMATION_OFFSCREEN_INTERVAL_MS: u64 = 250;

/// Maximum adaptive backoff interval (ms) when restyle cost spikes.
pub const MAX_ANIMATION_BACKOFF_INTERVAL_MS: u64 = 200;

/// Maximum coalesced damage regions before collapsing into a bounding box.
pub const MAX_DAMAGE_REGIONS: usize = 16;

/// Default maximum scroll shift / dirty coverage numerator (2/3 of viewport).
pub const DEFAULT_BLIT_COVERAGE_NUMERATOR: i64 = 2;

/// Default maximum scroll shift / dirty coverage denominator (2/3 of viewport).
pub const DEFAULT_BLIT_COVERAGE_DENOMINATOR: i64 = 3;

/// Default minimum touch displacement deadband (px) to suppress finger micro-jitter.
pub const DEFAULT_JITTER_DEADBAND_PX: f32 = 0.35;

/// Maximum number of frame records retained in detailed jank burst telemetry.
pub const DEFAULT_JANK_HISTORY_LEN: usize = 120;

// ============================================================================
// Common Error & Validation Types
// ============================================================================

/// Errors returned by configuration validation or VSync state transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    /// Display refresh rate is outside the supported `[24, 240]` Hz range.
    InvalidRefreshRate {
        /// The rejected Hz value.
        hz: u32,
    },
    /// VRR minimum refresh rate exceeds maximum refresh rate.
    InvalidVrrBounds {
        /// Minimum Hz supplied.
        min_hz: u32,
        /// Maximum Hz supplied.
        max_hz: u32,
    },
    /// Viewport dimensions must be positive.
    InvalidViewportDimensions {
        /// Supplied width in pixels.
        width_px: i64,
        /// Supplied height in pixels.
        height_px: i64,
    },
    /// Render scale or zoom factor must be finite and strictly positive.
    InvalidScaleFactor {
        /// Human-readable field label.
        label: &'static str,
    },
    /// VSync phase machine received an invalid state transition.
    InvalidVsyncTransition {
        /// Current phase label.
        from: &'static str,
        /// Attempted target phase label.
        to: &'static str,
    },
    /// A timestamp moved backwards relative to a monotonic clock requirement.
    NonMonotonicTimestamp {
        /// Previous timestamp in nanoseconds.
        previous_ns: u64,
        /// Newly observed timestamp in nanoseconds.
        observed_ns: u64,
    },
    /// Animated image track has zero frames or mismatched delay table length.
    InvalidAnimatedImageSpec {
        /// Number of frames declared.
        frame_count: usize,
        /// Number of delays supplied.
        delay_count: usize,
    },
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRefreshRate { hz } => {
                write!(
                    f,
                    "invalid display refresh rate {hz} Hz (expected {MIN_REFRESH_HZ}..={MAX_REFRESH_HZ})"
                )
            }
            Self::InvalidVrrBounds { min_hz, max_hz } => {
                write!(f, "invalid VRR bounds: min_hz ({min_hz}) > max_hz ({max_hz})")
            }
            Self::InvalidViewportDimensions { width_px, height_px } => {
                write!(
                    f,
                    "invalid viewport dimensions {width_px}x{height_px} px (must be positive)"
                )
            }
            Self::InvalidScaleFactor { label } => {
                write!(f, "invalid scale factor `{label}`: must be finite and > 0.0")
            }
            Self::InvalidVsyncTransition { from, to } => {
                write!(f, "invalid VSync phase transition from `{from}` to `{to}`")
            }
            Self::NonMonotonicTimestamp { previous_ns, observed_ns } => {
                write!(
                    f,
                    "non-monotonic timestamp: observed {observed_ns} ns < previous {previous_ns} ns"
                )
            }
            Self::InvalidAnimatedImageSpec { frame_count, delay_count } => {
                write!(
                    f,
                    "invalid animated image spec: frame_count={frame_count}, delay_count={delay_count}"
                )
            }
        }
    }
}

impl Error for SchedulerError {}

/// Sanitizes a floating-point number so it is finite and non-negative when required.
#[inline]
fn sanitize_finite_f64(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

/// Sanitizes an `f32` value, returning `fallback` for `NaN` or infinities.
#[inline]
fn sanitize_finite_f32(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

// ============================================================================
// Section 1: Display VSync & Frame Clock Domain
// ============================================================================

/// Monotonic frame clock timestamp in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FrameTimestampNs(pub u64);

impl FrameTimestampNs {
    /// Origin timestamp (`0 ns`).
    pub const ZERO: Self = Self(0);

    /// Creates a new timestamp from nanoseconds.
    #[inline]
    pub const fn from_nanos(ns: u64) -> Self {
        Self(ns)
    }

    /// Creates a new timestamp from microseconds, saturating on overflow.
    #[inline]
    pub const fn from_micros(us: u64) -> Self {
        Self(us.saturating_mul(NS_PER_US))
    }

    /// Creates a new timestamp from milliseconds, saturating on overflow.
    #[inline]
    pub const fn from_millis(ms: u64) -> Self {
        Self(ms.saturating_mul(NS_PER_MS))
    }

    /// Returns the raw nanosecond value.
    #[inline]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// Returns whole milliseconds (floor division).
    #[inline]
    pub const fn as_millis(self) -> u64 {
        self.0 / NS_PER_MS
    }

    /// Returns fractional milliseconds as `f64`.
    #[inline]
    pub fn as_millis_f64(self) -> f64 {
        self.0 as f64 / NS_PER_MS as f64
    }

    /// Saturating addition of `delta_ns`.
    #[inline]
    pub const fn saturating_add_ns(self, delta_ns: u64) -> Self {
        Self(self.0.saturating_add(delta_ns))
    }

    /// Saturating addition of `delta_ms`.
    #[inline]
    pub const fn saturating_add_ms(self, delta_ms: u64) -> Self {
        Self(self.0.saturating_add(delta_ms.saturating_mul(NS_PER_MS)))
    }

    /// Saturating subtraction returning elapsed nanoseconds since `earlier`.
    #[inline]
    pub const fn elapsed_since_ns(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }

    /// Elapsed milliseconds since `earlier` as `f64`.
    #[inline]
    pub fn elapsed_since_ms(self, earlier: Self) -> f64 {
        self.elapsed_since_ns(earlier) as f64 / NS_PER_MS as f64
    }

    /// Signed difference (`self - other`) clamped to `i64`.
    #[inline]
    pub fn signed_diff_ns(self, other: Self) -> i64 {
        if self.0 >= other.0 {
            let d = self.0 - other.0;
            if d > i64::MAX as u64 { i64::MAX } else { d as i64 }
        } else {
            let d = other.0 - self.0;
            if d > i64::MAX as u64 { i64::MIN } else { -(d as i64) }
        }
    }

    /// Aligns this timestamp forward to the next VSync boundary given a base
    /// `epoch_ns` and positive `period_ns`.
    #[inline]
    pub const fn align_to_next_vsync(self, epoch_ns: Self, period_ns: u64) -> Self {
        if period_ns == 0 {
            return self;
        }
        if self.0 <= epoch_ns.0 {
            return epoch_ns;
        }
        let offset = self.0 - epoch_ns.0;
        let rem = offset % period_ns;
        if rem == 0 {
            self
        } else {
            Self(self.0.saturating_add(period_ns - rem))
        }
    }

    /// Computes how far past the most recent VSync grid line this timestamp sits.
    #[inline]
    pub const fn vsync_phase_offset_ns(self, epoch_ns: Self, period_ns: u64) -> u64 {
        if period_ns == 0 {
            return 0;
        }
        if self.0 >= epoch_ns.0 {
            (self.0 - epoch_ns.0) % period_ns
        } else {
            let diff = epoch_ns.0 - self.0;
            let rem = diff % period_ns;
            if rem == 0 { 0 } else { period_ns - rem }
        }
    }

    /// Counts whole VSync intervals between `earlier` and `self`.
    #[inline]
    pub const fn vsync_intervals_since(self, earlier: Self, period_ns: u64) -> u64 {
        if period_ns == 0 {
            return 0;
        }
        self.elapsed_since_ns(earlier) / period_ns
    }
}

impl fmt::Display for FrameTimestampNs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3}ms", self.as_millis_f64())
    }
}

/// Supported display refresh rate specifications, including Android VRR / LTPO panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DisplayRefreshSpec {
    /// Fixed 60 Hz panel (`16.667 ms`).
    #[default]
    Hz60,
    /// Fixed 90 Hz panel (`11.111 ms`).
    Hz90,
    /// Fixed 120 Hz panel (`8.333 ms`).
    Hz120,
    /// Fixed 144 Hz panel (`6.944 ms`).
    Hz144,
    /// Fixed custom refresh rate in Hz (clamped to `[24, 240]`).
    FixedCustomHz(u32),
    /// Variable Refresh Rate (LTPO / Adaptive Sync) display.
    VariableVrr {
        /// Minimum refresh rate when idle / static content (e.g. 24 or 30 Hz).
        min_hz: u32,
        /// Peak refresh rate during touch drag or high-velocity fling (e.g. 120 Hz).
        max_hz: u32,
        /// Current dynamically chosen refresh rate in `[min_hz, max_hz]`.
        current_target_hz: u32,
    },
}

impl DisplayRefreshSpec {
    /// Creates a validated custom fixed-refresh spec.
    pub fn custom_fixed(hz: u32) -> Result<Self, SchedulerError> {
        if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&hz) {
            return Err(SchedulerError::InvalidRefreshRate { hz });
        }
        Ok(match hz {
            60 => Self::Hz60,
            90 => Self::Hz90,
            120 => Self::Hz120,
            144 => Self::Hz144,
            other => Self::FixedCustomHz(other),
        })
    }

    /// Creates a validated VRR / LTPO refresh spec.
    pub fn variable_vrr(
        min_hz: u32,
        max_hz: u32,
        initial_hz: u32,
    ) -> Result<Self, SchedulerError> {
        if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&min_hz) {
            return Err(SchedulerError::InvalidRefreshRate { hz: min_hz });
        }
        if !(MIN_REFRESH_HZ..=MAX_REFRESH_HZ).contains(&max_hz) {
            return Err(SchedulerError::InvalidRefreshRate { hz: max_hz });
        }
        if min_hz > max_hz {
            return Err(SchedulerError::InvalidVrrBounds { min_hz, max_hz });
        }
        let current_target_hz = initial_hz.clamp(min_hz, max_hz);
        Ok(Self::VariableVrr { min_hz, max_hz, current_target_hz })
    }

    /// Returns the active target refresh rate in Hz.
    #[inline]
    pub const fn active_hz(self) -> u32 {
        match self {
            Self::Hz60 => 60,
            Self::Hz90 => 90,
            Self::Hz120 => 120,
            Self::Hz144 => 144,
            Self::FixedCustomHz(hz) => hz,
            Self::VariableVrr { current_target_hz, .. } => current_target_hz,
        }
    }

    /// Returns the maximum capability Hz of the panel.
    #[inline]
    pub const fn max_hz(self) -> u32 {
        match self {
            Self::VariableVrr { max_hz, .. } => max_hz,
            other => other.active_hz(),
        }
    }

    /// Returns the minimum capability Hz of the panel.
    #[inline]
    pub const fn min_hz(self) -> u32 {
        match self {
            Self::VariableVrr { min_hz, .. } => min_hz,
            other => other.active_hz(),
        }
    }

    /// Returns the nominal VSync period in nanoseconds for the active target Hz.
    #[inline]
    pub const fn nominal_period_ns(self) -> u64 {
        match self.active_hz() {
            60 => VSYNC_PERIOD_60HZ_NS,
            90 => VSYNC_PERIOD_90HZ_NS,
            120 => VSYNC_PERIOD_120HZ_NS,
            144 => VSYNC_PERIOD_144HZ_NS,
            hz => {
                let clamped = if hz < MIN_REFRESH_HZ {
                    MIN_REFRESH_HZ
                } else if hz > MAX_REFRESH_HZ {
                    MAX_REFRESH_HZ
                } else {
                    hz
                };
                NS_PER_SEC / clamped as u64
            }
        }
    }

    /// Returns the nominal VSync period in milliseconds.
    #[inline]
    pub fn nominal_period_ms(self) -> f64 {
        self.nominal_period_ns() as f64 / NS_PER_MS as f64
    }

    /// Returns `true` if the active refresh rate exceeds 75 Hz.
    #[inline]
    pub const fn is_high_refresh(self) -> bool {
        self.active_hz() > 75
    }

    /// Returns `true` if the panel supports dynamic VRR rate switching.
    #[inline]
    pub const fn is_vrr(self) -> bool {
        matches!(self, Self::VariableVrr { .. })
    }

    /// Computes recommended compositor presentation margin in nanoseconds, scaling
    /// cleanly for 60Hz..=144Hz panels.
    #[inline]
    pub const fn compositor_margin_ns(self) -> u64 {
        let period = self.nominal_period_ns();
        // ~12% of the VSync interval, clamped to [750 us, 2.0 ms].
        let scaled = period / 8;
        if scaled < 750_000 {
            750_000
        } else if scaled > 2_000_000 {
            2_000_000
        } else {
            scaled
        }
    }

    /// Computes the usable CPU+GPU app rendering budget (period minus compositor margin).
    #[inline]
    pub const fn usable_app_budget_ns(self) -> u64 {
        self.nominal_period_ns().saturating_sub(self.compositor_margin_ns())
    }

    /// Adapts a VRR display's `current_target_hz` based on scroll velocity,
    /// active animation state, and thermal ceiling. Fixed panels are unchanged.
    pub fn adapt_vrr_target(
        self,
        scroll_velocity_px_per_sec: f32,
        has_active_motion: bool,
        thermal_cap_hz: u32,
    ) -> Self {
        match self {
            Self::VariableVrr { min_hz, max_hz, .. } => {
                let speed = sanitize_finite_f32(scroll_velocity_px_per_sec.abs(), 0.0);
                let desired = if speed >= 900.0 {
                    max_hz
                } else if speed >= 220.0 {
                    // Intermediate high-fluidity step (e.g. 90 Hz on a 120 Hz panel).
                    let mid = (min_hz + max_hz * 2) / 3;
                    mid.max(90.min(max_hz))
                } else if speed >= 30.0 || has_active_motion {
                    60.clamp(min_hz, max_hz)
                } else {
                    // Static page: drop towards min_hz (or 30 Hz floor) to save power.
                    30.clamp(min_hz, max_hz)
                };
                let capped = desired.min(thermal_cap_hz.max(min_hz)).clamp(min_hz, max_hz);
                Self::VariableVrr { min_hz, max_hz, current_target_hz: capped }
            }
            fixed => fixed,
        }
    }
}

/// Device thermal throttling headroom tier (mirroring Android PowerManager /
/// ThermalStatus APIs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum ThermalHeadroomTier {
    /// Device is cool; full refresh rate and CPU budgets available.
    #[default]
    Nominal = 0,
    /// Slight warming; keep scroll fast, slightly trim background animations.
    LightThrottling = 1,
    /// Moderate heat; cap VRR around 90 Hz and back off non-critical work.
    ModerateThrottling = 2,
    /// Severe thermal load; cap at 60 Hz and strictly bound timer/decode slices.
    SevereThrottling = 3,
    /// Critical thermal ceiling; emergency power-saving throttle.
    Critical = 4,
}

impl ThermalHeadroomTier {
    /// Returns the CPU budget multiplier `[0.35, 1.0]` for background work.
    #[inline]
    pub const fn background_budget_scale(self) -> f64 {
        match self {
            Self::Nominal => 1.0,
            Self::LightThrottling => 0.85,
            Self::ModerateThrottling => 0.65,
            Self::SevereThrottling => 0.45,
            Self::Critical => 0.30,
        }
    }

    /// Returns the recommended maximum VRR refresh rate cap for this thermal tier.
    #[inline]
    pub const fn max_recommended_hz(self) -> u32 {
        match self {
            Self::Nominal => MAX_REFRESH_HZ,
            Self::LightThrottling => 120,
            Self::ModerateThrottling => 90,
            Self::SevereThrottling => 60,
            Self::Critical => 48,
        }
    }

    /// Returns the integer animation cadence divisor (`1` = every vsync, `2` = half-rate, etc.).
    #[inline]
    pub const fn animation_rate_divisor(self) -> u64 {
        match self {
            Self::Nominal => 1,
            Self::LightThrottling => 1,
            Self::ModerateThrottling => 2,
            Self::SevereThrottling => 3,
            Self::Critical => 4,
        }
    }

    /// Human-readable static string name for diagnostics and JSON export.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::LightThrottling => "light",
            Self::ModerateThrottling => "moderate",
            Self::SevereThrottling => "severe",
            Self::Critical => "critical",
        }
    }
}

/// VSync pipeline execution phase state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VsyncPhase {
    /// No frame is currently scheduled or executing.
    #[default]
    Idle,
    /// Waiting for the next Choreographer / SurfaceFlinger VSync signal.
    AwaitingVsync {
        /// Expected VSync timestamp in nanoseconds.
        target_vsync_ns: FrameTimestampNs,
    },
    /// Processing touch events, velocity prediction, and scroll offset updates.
    InputAndScroll {
        /// VSync origin timestamp for this frame.
        vsync_ns: FrameTimestampNs,
        /// Hard frame deadline in nanoseconds.
        deadline_ns: FrameTimestampNs,
    },
    /// Sampling CSS animations and animated image tracks.
    AnimationSample {
        /// VSync origin timestamp for this frame.
        vsync_ns: FrameTimestampNs,
        /// Hard frame deadline in nanoseconds.
        deadline_ns: FrameTimestampNs,
    },
    /// Running style recalculation and layout / scroll anchoring.
    StyleAndLayout {
        /// VSync origin timestamp for this frame.
        vsync_ns: FrameTimestampNs,
        /// Hard frame deadline in nanoseconds.
        deadline_ns: FrameTimestampNs,
    },
    /// Building/shifting display list and blitting damage strips.
    PaintAndBlit {
        /// VSync origin timestamp for this frame.
        vsync_ns: FrameTimestampNs,
        /// Hard frame deadline in nanoseconds.
        deadline_ns: FrameTimestampNs,
    },
    /// Frame submitted and presented on the display surface.
    SwapPresented {
        /// VSync origin timestamp for this frame.
        vsync_ns: FrameTimestampNs,
        /// Actual submission/presentation timestamp.
        actual_present_ns: FrameTimestampNs,
    },
    /// Previous frame overran its VSync deadline; recovering pacing alignment.
    OverrunRecovery {
        /// Magnitude of the deadline miss in nanoseconds.
        overrun_ns: u64,
        /// Whole VSync intervals skipped due to the overrun.
        skipped_vsyncs: u64,
    },
}

impl VsyncPhase {
    /// Returns a compact static label for the current phase.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::AwaitingVsync { .. } => "awaiting_vsync",
            Self::InputAndScroll { .. } => "input_and_scroll",
            Self::AnimationSample { .. } => "animation_sample",
            Self::StyleAndLayout { .. } => "style_and_layout",
            Self::PaintAndBlit { .. } => "paint_and_blit",
            Self::SwapPresented { .. } => "swap_presented",
            Self::OverrunRecovery { .. } => "overrun_recovery",
        }
    }

    /// Returns `true` if a frame is actively executing on the render/UI thread.
    #[inline]
    pub const fn is_in_frame(self) -> bool {
        matches!(
            self,
            Self::InputAndScroll { .. }
                | Self::AnimationSample { .. }
                | Self::StyleAndLayout { .. }
                | Self::PaintAndBlit { .. }
        )
    }
}

/// Completed phase timing record tracked by [`VsyncPhaseMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VsyncPhaseRecord {
    /// Monotonic frame identifier.
    pub frame_id: u64,
    /// Duration of `InputAndScroll` in nanoseconds.
    pub input_ns: u64,
    /// Duration of `AnimationSample` in nanoseconds.
    pub animation_ns: u64,
    /// Duration of `StyleAndLayout` in nanoseconds.
    pub style_layout_ns: u64,
    /// Duration of `PaintAndBlit` in nanoseconds.
    pub paint_blit_ns: u64,
    /// Total frame duration from `vsync_ns` to presentation in nanoseconds.
    pub total_ns: u64,
    /// Overrun beyond `deadline_ns` (0 if on time).
    pub overrun_ns: u64,
    /// Number of VSync intervals skipped on this frame.
    pub skipped_vsyncs: u64,
}

/// Deterministic state machine tracking the current VSync frame lifecycle,
/// enforcing legal phase transitions and detecting VSync deadline overruns.
#[derive(Debug, Clone)]
pub struct VsyncPhaseMachine {
    phase: VsyncPhase,
    current_frame_id: u64,
    phase_entered_at_ns: FrameTimestampNs,
    active_record: VsyncPhaseRecord,
    last_completed_record: Option<VsyncPhaseRecord>,
    total_frames_presented: u64,
    total_missed_vsyncs: u64,
    total_overrun_frames: u64,
}

impl Default for VsyncPhaseMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl VsyncPhaseMachine {
    /// Creates a new phase machine in [`VsyncPhase::Idle`].
    pub const fn new() -> Self {
        Self {
            phase: VsyncPhase::Idle,
            current_frame_id: 0,
            phase_entered_at_ns: FrameTimestampNs::ZERO,
            active_record: VsyncPhaseRecord {
                frame_id: 0,
                input_ns: 0,
                animation_ns: 0,
                style_layout_ns: 0,
                paint_blit_ns: 0,
                total_ns: 0,
                overrun_ns: 0,
                skipped_vsyncs: 0,
            },
            last_completed_record: None,
            total_frames_presented: 0,
            total_missed_vsyncs: 0,
            total_overrun_frames: 0,
        }
    }

    /// Returns the current VSync phase.
    #[inline]
    pub const fn phase(&self) -> VsyncPhase {
        self.phase
    }

    /// Returns the active or most recently started frame identifier.
    #[inline]
    pub const fn current_frame_id(&self) -> u64 {
        self.current_frame_id
    }

    /// Returns the most recently completed frame record, if any.
    #[inline]
    pub const fn last_completed_record(&self) -> Option<VsyncPhaseRecord> {
        self.last_completed_record
    }

    /// Returns cumulative presented frame count.
    #[inline]
    pub const fn total_frames_presented(&self) -> u64 {
        self.total_frames_presented
    }

    /// Returns cumulative missed VSync intervals.
    #[inline]
    pub const fn total_missed_vsyncs(&self) -> u64 {
        self.total_missed_vsyncs
    }

    /// Returns cumulative number of frames that overran their deadline.
    #[inline]
    pub const fn total_overrun_frames(&self) -> u64 {
        self.total_overrun_frames
    }

    /// Schedules waiting for an upcoming VSync target.
    pub fn schedule_vsync(
        &mut self,
        target_vsync_ns: FrameTimestampNs,
    ) -> Result<(), SchedulerError> {
        match self.phase {
            VsyncPhase::Idle
            | VsyncPhase::SwapPresented { .. }
            | VsyncPhase::OverrunRecovery { .. }
            | VsyncPhase::AwaitingVsync { .. } => {
                self.phase = VsyncPhase::AwaitingVsync { target_vsync_ns };
                self.phase_entered_at_ns = target_vsync_ns;
                Ok(())
            }
            other => Err(SchedulerError::InvalidVsyncTransition {
                from: other.label(),
                to: "awaiting_vsync",
            }),
        }
    }

    /// Begins a new frame (`InputAndScroll`) at `vsync_ns` with `period_ns`.
    pub fn begin_frame(
        &mut self,
        vsync_ns: FrameTimestampNs,
        usable_budget_ns: u64,
    ) -> Result<u64, SchedulerError> {
        match self.phase {
            VsyncPhase::Idle
            | VsyncPhase::AwaitingVsync { .. }
            | VsyncPhase::SwapPresented { .. }
            | VsyncPhase::OverrunRecovery { .. } => {
                self.current_frame_id = self.current_frame_id.saturating_add(1);
                let deadline_ns = vsync_ns.saturating_add_ns(usable_budget_ns);
                self.phase = VsyncPhase::InputAndScroll { vsync_ns, deadline_ns };
                self.phase_entered_at_ns = vsync_ns;
                self.active_record = VsyncPhaseRecord {
                    frame_id: self.current_frame_id,
                    input_ns: 0,
                    animation_ns: 0,
                    style_layout_ns: 0,
                    paint_blit_ns: 0,
                    total_ns: 0,
                    overrun_ns: 0,
                    skipped_vsyncs: 0,
                };
                Ok(self.current_frame_id)
            }
            other => Err(SchedulerError::InvalidVsyncTransition {
                from: other.label(),
                to: "input_and_scroll",
            }),
        }
    }

    /// Advances into `AnimationSample` at `now_ns`.
    pub fn enter_animation_sample(&mut self, now_ns: FrameTimestampNs) -> Result<(), SchedulerError> {
        let (vsync_ns, deadline_ns) = match self.phase {
            VsyncPhase::InputAndScroll { vsync_ns, deadline_ns } => {
                self.active_record.input_ns = now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            other => {
                return Err(SchedulerError::InvalidVsyncTransition {
                    from: other.label(),
                    to: "animation_sample",
                });
            }
        };
        self.phase = VsyncPhase::AnimationSample { vsync_ns, deadline_ns };
        self.phase_entered_at_ns = now_ns;
        Ok(())
    }

    /// Advances into `StyleAndLayout` at `now_ns`.
    pub fn enter_style_and_layout(&mut self, now_ns: FrameTimestampNs) -> Result<(), SchedulerError> {
        let (vsync_ns, deadline_ns) = match self.phase {
            VsyncPhase::InputAndScroll { vsync_ns, deadline_ns } => {
                self.active_record.input_ns = now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::AnimationSample { vsync_ns, deadline_ns } => {
                self.active_record.animation_ns = now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            other => {
                return Err(SchedulerError::InvalidVsyncTransition {
                    from: other.label(),
                    to: "style_and_layout",
                });
            }
        };
        self.phase = VsyncPhase::StyleAndLayout { vsync_ns, deadline_ns };
        self.phase_entered_at_ns = now_ns;
        Ok(())
    }

    /// Advances into `PaintAndBlit` at `now_ns`.
    pub fn enter_paint_and_blit(&mut self, now_ns: FrameTimestampNs) -> Result<(), SchedulerError> {
        let (vsync_ns, deadline_ns) = match self.phase {
            VsyncPhase::InputAndScroll { vsync_ns, deadline_ns } => {
                self.active_record.input_ns = now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::AnimationSample { vsync_ns, deadline_ns } => {
                self.active_record.animation_ns = now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::StyleAndLayout { vsync_ns, deadline_ns } => {
                self.active_record.style_layout_ns =
                    now_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            other => {
                return Err(SchedulerError::InvalidVsyncTransition {
                    from: other.label(),
                    to: "paint_and_blit",
                });
            }
        };
        self.phase = VsyncPhase::PaintAndBlit { vsync_ns, deadline_ns };
        self.phase_entered_at_ns = now_ns;
        Ok(())
    }

    /// Completes the active frame at `present_ns`, computing any deadline overrun
    /// relative to `period_ns` and transitioning to `SwapPresented` or `OverrunRecovery`.
    pub fn finish_frame(
        &mut self,
        present_ns: FrameTimestampNs,
        period_ns: u64,
    ) -> Result<VsyncPhaseRecord, SchedulerError> {
        let (vsync_ns, deadline_ns) = match self.phase {
            VsyncPhase::InputAndScroll { vsync_ns, deadline_ns } => {
                self.active_record.input_ns = present_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::AnimationSample { vsync_ns, deadline_ns } => {
                self.active_record.animation_ns =
                    present_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::StyleAndLayout { vsync_ns, deadline_ns } => {
                self.active_record.style_layout_ns =
                    present_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            VsyncPhase::PaintAndBlit { vsync_ns, deadline_ns } => {
                self.active_record.paint_blit_ns =
                    present_ns.elapsed_since_ns(self.phase_entered_at_ns);
                (vsync_ns, deadline_ns)
            }
            other => {
                return Err(SchedulerError::InvalidVsyncTransition {
                    from: other.label(),
                    to: "swap_presented",
                });
            }
        };

        let total_ns = present_ns.elapsed_since_ns(vsync_ns);
        let overrun_ns = present_ns.elapsed_since_ns(deadline_ns);
        let safe_period = period_ns.max(1);
        let skipped_vsyncs = if overrun_ns > 0 {
            1 + (overrun_ns.saturating_sub(1) / safe_period)
        } else {
            0
        };

        self.active_record.total_ns = total_ns;
        self.active_record.overrun_ns = overrun_ns;
        self.active_record.skipped_vsyncs = skipped_vsyncs;
        self.total_frames_presented = self.total_frames_presented.saturating_add(1);

        if overrun_ns > 0 {
            self.total_overrun_frames = self.total_overrun_frames.saturating_add(1);
            self.total_missed_vsyncs = self.total_missed_vsyncs.saturating_add(skipped_vsyncs);
            self.phase = VsyncPhase::OverrunRecovery { overrun_ns, skipped_vsyncs };
        } else {
            self.phase = VsyncPhase::SwapPresented { vsync_ns, actual_present_ns: present_ns };
        }
        self.phase_entered_at_ns = present_ns;
        self.last_completed_record = Some(self.active_record);
        Ok(self.active_record)
    }

    /// Resets the phase machine back to [`VsyncPhase::Idle`] (e.g. on abort or surface pause).
    pub fn reset_to_idle(&mut self) {
        self.phase = VsyncPhase::Idle;
    }
}

/// Summary statistics computed from [`RollingPercentileRing`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PercentileSummary {
    /// Number of samples currently in the window.
    pub count: usize,
    /// Minimum observed value in nanoseconds.
    pub min_ns: u64,
    /// 50th percentile (median) in nanoseconds.
    pub p50_ns: u64,
    /// 75th percentile in nanoseconds.
    pub p75_ns: u64,
    /// 90th percentile in nanoseconds.
    pub p90_ns: u64,
    /// 95th percentile in nanoseconds.
    pub p95_ns: u64,
    /// 99th percentile in nanoseconds.
    pub p99_ns: u64,
    /// Maximum observed value in nanoseconds.
    pub max_ns: u64,
    /// Arithmetic mean in nanoseconds.
    pub mean_ns: f64,
    /// Population standard deviation in nanoseconds.
    pub stddev_ns: f64,
}

impl PercentileSummary {
    /// Returns the P50 latency in milliseconds.
    #[inline]
    pub fn p50_ms(self) -> f64 {
        self.p50_ns as f64 / NS_PER_MS as f64
    }

    /// Returns the P90 latency in milliseconds.
    #[inline]
    pub fn p90_ms(self) -> f64 {
        self.p90_ns as f64 / NS_PER_MS as f64
    }

    /// Returns the P95 latency in milliseconds.
    #[inline]
    pub fn p95_ms(self) -> f64 {
        self.p95_ns as f64 / NS_PER_MS as f64
    }

    /// Returns the P99 latency in milliseconds.
    #[inline]
    pub fn p99_ms(self) -> f64 {
        self.p99_ns as f64 / NS_PER_MS as f64
    }

    /// Returns the max latency in milliseconds.
    #[inline]
    pub fn max_ms(self) -> f64 {
        self.max_ns as f64 / NS_PER_MS as f64
    }

    /// Returns the mean latency in milliseconds.
    #[inline]
    pub fn mean_ms(self) -> f64 {
        self.mean_ns / NS_PER_MS as f64
    }
}

/// Fixed-capacity stack-allocated ring buffer computing exact order-statistic
/// percentiles (`P50`/`P75`/`P90`/`P95`/`P99`) without heap allocations.
#[derive(Debug, Clone)]
pub struct RollingPercentileRing<const N: usize> {
    samples: [u64; N],
    head: usize,
    len: usize,
    total_pushed: u64,
}

impl<const N: usize> Default for RollingPercentileRing<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> RollingPercentileRing<N> {
    /// Creates an empty stack-allocated ring buffer.
    pub const fn new() -> Self {
        Self { samples: [0u64; N], head: 0, len: 0, total_pushed: 0 }
    }

    /// Returns the ring capacity `N`.
    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Returns the current number of stored samples (`<= N`).
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` when no samples have been recorded yet.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the total lifetime sample count pushed into the ring.
    #[inline]
    pub const fn total_pushed(&self) -> u64 {
        self.total_pushed
    }

    /// Pushes a new nanosecond latency sample, evicting the oldest if full.
    pub fn push(&mut self, value_ns: u64) {
        if N == 0 {
            return;
        }
        self.samples[self.head] = value_ns;
        self.head = (self.head + 1) % N;
        if self.len < N {
            self.len += 1;
        }
        self.total_pushed = self.total_pushed.saturating_add(1);
    }

    /// Clears all samples in the window.
    pub fn clear(&mut self) {
        self.samples = [0u64; N];
        self.head = 0;
        self.len = 0;
    }

    /// Returns the most recently pushed value, if any.
    pub fn latest(&self) -> Option<u64> {
        if self.len == 0 || N == 0 {
            return None;
        }
        let idx = if self.head == 0 { N - 1 } else { self.head - 1 };
        Some(self.samples[idx])
    }

    /// Computes exact percentiles and dispersion statistics using a stack scratch array.
    pub fn summary(&self) -> PercentileSummary {
        if self.len == 0 || N == 0 {
            return PercentileSummary::default();
        }
        let count = self.len;
        let mut scratch = [0u64; N];
        let mut sum: u128 = 0;
        for (dst, &src) in scratch[..count].iter_mut().zip(self.samples[..count].iter()) {
            *dst = src;
            sum += src as u128;
        }
        scratch[..count].sort_unstable();

        let mean_ns = sum as f64 / count as f64;
        let mut sq_diff_sum: f64 = 0.0;
        for &v in &scratch[..count] {
            let d = v as f64 - mean_ns;
            sq_diff_sum += d * d;
        }
        let stddev_ns = (sq_diff_sum / count as f64).sqrt();

        PercentileSummary {
            count,
            min_ns: scratch[0],
            p50_ns: Self::nearest_rank(&scratch[..count], 50),
            p75_ns: Self::nearest_rank(&scratch[..count], 75),
            p90_ns: Self::nearest_rank(&scratch[..count], 90),
            p95_ns: Self::nearest_rank(&scratch[..count], 95),
            p99_ns: Self::nearest_rank(&scratch[..count], 99),
            max_ns: scratch[count - 1],
            mean_ns,
            stddev_ns,
        }
    }

    /// Queries an arbitrary integer percentile `[0, 100]` over the active window.
    pub fn percentile(&self, pct: u8) -> u64 {
        if self.len == 0 || N == 0 {
            return 0;
        }
        let count = self.len;
        let mut scratch = [0u64; N];
        scratch[..count].copy_from_slice(&self.samples[..count]);
        scratch[..count].sort_unstable();
        Self::nearest_rank(&scratch[..count], pct.min(100))
    }

    /// Nearest-rank index helper over a pre-sorted non-empty slice.
    #[inline]
    fn nearest_rank(sorted: &[u64], pct: u8) -> u64 {
        let len = sorted.len();
        if len == 0 {
            return 0;
        }
        if pct == 0 {
            return sorted[0];
        }
        // ceil(pct / 100 * len) - 1
        let numer = (pct as usize) * len;
        let rank = numer.div_ceil(100);
        let idx = rank.saturating_sub(1).min(len - 1);
        sorted[idx]
    }
}

/// Default 256-frame rolling percentile window alias.
pub type RollingPercentileWindow = RollingPercentileRing<FRAME_PERCENTILE_WINDOW_CAP>;

/// Exponentially Weighted Moving Average estimator with asymmetric attack/decay
/// and robust outlier clamping so a single GC pause does not poison budgets.
#[derive(Debug, Clone)]
pub struct EwmaEstimator {
    ewma_ns: f64,
    variance_ns2: f64,
    alpha_attack: f64,
    alpha_decay: f64,
    outlier_clamp_factor: f64,
    min_outlier_floor_ns: f64,
    sample_count: u64,
    rejected_outliers: u64,
    peak_raw_ns: u64,
}

impl Default for EwmaEstimator {
    fn default() -> Self {
        Self::new(0.35, 0.12, 3.0, 2_000_000.0)
    }
}

impl EwmaEstimator {
    /// Creates an asymmetric EWMA estimator.
    ///
    /// - `alpha_attack`: smoothing factor when `sample > ewma` (fast reaction to cost spikes).
    /// - `alpha_decay`: smoothing factor when `sample <= ewma` (conservative recovery).
    /// - `outlier_clamp_factor`: samples exceeding `max(ewma * factor, floor)` are clamped
    ///   for EWMA updates and counted as rejected outliers.
    pub fn new(
        alpha_attack: f64,
        alpha_decay: f64,
        outlier_clamp_factor: f64,
        min_outlier_floor_ns: f64,
    ) -> Self {
        Self {
            ewma_ns: 0.0,
            variance_ns2: 0.0,
            alpha_attack: sanitize_finite_f64(alpha_attack, 0.35).clamp(0.01, 1.0),
            alpha_decay: sanitize_finite_f64(alpha_decay, 0.12).clamp(0.01, 1.0),
            outlier_clamp_factor: sanitize_finite_f64(outlier_clamp_factor, 3.0).clamp(1.2, 20.0),
            min_outlier_floor_ns: sanitize_finite_f64(min_outlier_floor_ns, 2_000_000.0).max(1.0),
            sample_count: 0,
            rejected_outliers: 0,
            peak_raw_ns: 0,
        }
    }

    /// Seeds the EWMA directly with a baseline estimate (without counting an outlier).
    pub fn seed_ns(&mut self, baseline_ns: f64) {
        let safe = sanitize_finite_f64(baseline_ns, 0.0).max(0.0);
        self.ewma_ns = safe;
        self.variance_ns2 = 0.0;
        self.sample_count = self.sample_count.max(1);
    }

    /// Records a raw duration sample in nanoseconds, clamping extreme outliers.
    /// Returns `true` if the sample was treated as an outlier and clamped.
    pub fn update_ns(&mut self, raw_ns: u64) -> bool {
        self.peak_raw_ns = self.peak_raw_ns.max(raw_ns);
        let raw_f = raw_ns as f64;
        if self.sample_count == 0 {
            self.ewma_ns = raw_f;
            self.variance_ns2 = 0.0;
            self.sample_count = 1;
            return false;
        }

        // Compute dynamic clamp ceiling after warm-up (>= 4 samples).
        let mut is_outlier = false;
        let effective = if self.sample_count >= 4 {
            let ceiling = (self.ewma_ns * self.outlier_clamp_factor).max(self.min_outlier_floor_ns);
            if raw_f > ceiling {
                is_outlier = true;
                self.rejected_outliers = self.rejected_outliers.saturating_add(1);
                ceiling
            } else {
                raw_f
            }
        } else {
            raw_f
        };

        let alpha = if effective > self.ewma_ns { self.alpha_attack } else { self.alpha_decay };
        let diff = effective - self.ewma_ns;
        self.ewma_ns += alpha * diff;
        self.variance_ns2 = (1.0 - alpha) * (self.variance_ns2 + alpha * diff * diff);
        self.sample_count = self.sample_count.saturating_add(1);
        is_outlier
    }

    /// Returns the current smoothed estimate in nanoseconds.
    #[inline]
    pub fn estimate_ns(&self) -> u64 {
        sanitize_finite_f64(self.ewma_ns, 0.0).max(0.0).round() as u64
    }

    /// Returns the current smoothed estimate in milliseconds.
    #[inline]
    pub fn estimate_ms(&self) -> f64 {
        self.ewma_ns / NS_PER_MS as f64
    }

    /// Returns a conservative upper estimate (`ewma + 1.0 * stddev`) in nanoseconds.
    #[inline]
    pub fn conservative_estimate_ns(&self) -> u64 {
        let std = self.variance_ns2.max(0.0).sqrt();
        (self.ewma_ns + std).max(0.0).round() as u64
    }

    /// Returns the sample standard deviation estimate in nanoseconds.
    #[inline]
    pub fn stddev_ns(&self) -> f64 {
        self.variance_ns2.max(0.0).sqrt()
    }

    /// Returns the total number of samples observed.
    #[inline]
    pub const fn sample_count(&self) -> u64 {
        self.sample_count
    }

    /// Returns the number of samples clamped as outliers.
    #[inline]
    pub const fn rejected_outliers(&self) -> u64 {
        self.rejected_outliers
    }

    /// Returns the raw maximum sample ever observed (unclamped).
    #[inline]
    pub const fn peak_raw_ns(&self) -> u64 {
        self.peak_raw_ns
    }

    /// Resets the estimator back to uninitialized state.
    pub fn reset(&mut self) {
        self.ewma_ns = 0.0;
        self.variance_ns2 = 0.0;
        self.sample_count = 0;
        self.rejected_outliers = 0;
        self.peak_raw_ns = 0;
    }
}

/// Phase-partitioned budget allocation for a single VSync frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDeadlineBudget {
    /// Monotonic frame identifier.
    pub frame_id: u64,
    /// VSync start timestamp.
    pub vsync_start_ns: FrameTimestampNs,
    /// Nominal hardware VSync deadline (`vsync_start_ns + period_ns`).
    pub hard_deadline_ns: FrameTimestampNs,
    /// App CPU+GPU completion deadline (`hard_deadline_ns - compositor_margin_ns`).
    pub soft_deadline_ns: FrameTimestampNs,
    /// Reserved margin for SurfaceFlinger / GPU presentation.
    pub compositor_margin_ns: u64,
    /// Reserved slice for touch/input handling and scroll offset updates.
    pub input_reserve_ns: u64,
    /// Slice available for JS timers, microtasks, and image commits.
    pub script_and_timer_slice_ns: u64,
    /// Slice available for CSS/image animation sampling.
    pub animation_slice_ns: u64,
    /// Slice available for style recalculation and layout.
    pub restyle_relayout_slice_ns: u64,
    /// Slice available for display list paint and scroll-blit.
    pub paint_blit_slice_ns: u64,
    /// Remaining app budget in nanoseconds as phases complete.
    pub remaining_ns: u64,
    /// Overrun past `soft_deadline_ns` in nanoseconds.
    pub overrun_ns: u64,
}

impl FrameDeadlineBudget {
    /// Computes a phase-partitioned frame budget for the current frame.
    pub fn compute(
        frame_id: u64,
        vsync_start_ns: FrameTimestampNs,
        refresh: DisplayRefreshSpec,
        thermal: ThermalHeadroomTier,
        scroll_critical: bool,
        predicted_paint_ns: u64,
    ) -> Self {
        let period_ns = refresh.nominal_period_ns();
        let compositor_margin_ns = refresh.compositor_margin_ns();
        let hard_deadline_ns = vsync_start_ns.saturating_add_ns(period_ns);
        let soft_deadline_ns = vsync_start_ns.saturating_add_ns(
            period_ns.saturating_sub(compositor_margin_ns),
        );
        let app_total = soft_deadline_ns.elapsed_since_ns(vsync_start_ns);
        let thermal_scale = thermal.background_budget_scale();

        let input_reserve_ns = DEFAULT_INPUT_RESERVE_NS.min(app_total / 5);
        let after_input = app_total.saturating_sub(input_reserve_ns);

        // During scroll-critical frames, protect paint/blit and touch input; shrink timers.
        let (script_pct, anim_pct, layout_pct) = if scroll_critical {
            (0.10 * thermal_scale, 0.12 * thermal_scale, 0.25)
        } else {
            (0.30 * thermal_scale, 0.16 * thermal_scale, 0.27)
        };

        let mut script_and_timer_slice_ns = ((after_input as f64) * script_pct).round() as u64;
        let animation_slice_ns = ((after_input as f64) * anim_pct).round() as u64;
        let restyle_relayout_slice_ns = ((after_input as f64) * layout_pct).round() as u64;

        // Ensure paint/blit always receives at least the predicted paint cost (up to 65% of remaining).
        let min_paint_floor = predicted_paint_ns.min((after_input * 65) / 100);
        let allocated_before_paint = script_and_timer_slice_ns
            .saturating_add(animation_slice_ns)
            .saturating_add(restyle_relayout_slice_ns);
        let mut paint_blit_slice_ns = after_input.saturating_sub(allocated_before_paint);
        if paint_blit_slice_ns < min_paint_floor {
            let deficit = min_paint_floor - paint_blit_slice_ns;
            let trim_script = deficit.min(script_and_timer_slice_ns / 2);
            script_and_timer_slice_ns -= trim_script;
            paint_blit_slice_ns += trim_script;
        }

        Self {
            frame_id,
            vsync_start_ns,
            hard_deadline_ns,
            soft_deadline_ns,
            compositor_margin_ns,
            input_reserve_ns,
            script_and_timer_slice_ns,
            animation_slice_ns,
            restyle_relayout_slice_ns,
            paint_blit_slice_ns,
            remaining_ns: app_total,
            overrun_ns: 0,
        }
    }

    /// Consumes `elapsed_ns` from the remaining frame budget, updating `overrun_ns`.
    pub fn consume_ns(&mut self, elapsed_ns: u64) {
        if elapsed_ns <= self.remaining_ns {
            self.remaining_ns -= elapsed_ns;
        } else {
            let extra = elapsed_ns - self.remaining_ns;
            self.remaining_ns = 0;
            self.overrun_ns = self.overrun_ns.saturating_add(extra);
        }
    }

    /// Updates `remaining_ns` and `overrun_ns` directly from a monotonic clock reading.
    pub fn sync_to_clock(&mut self, now_ns: FrameTimestampNs) {
        if now_ns <= self.soft_deadline_ns {
            self.remaining_ns = self.soft_deadline_ns.elapsed_since_ns(now_ns);
            self.overrun_ns = 0;
        } else {
            self.remaining_ns = 0;
            self.overrun_ns = now_ns.elapsed_since_ns(self.soft_deadline_ns);
        }
    }

    /// Returns remaining milliseconds before the soft deadline.
    #[inline]
    pub fn remaining_ms(&self) -> f64 {
        self.remaining_ns as f64 / NS_PER_MS as f64
    }

    /// Returns `true` if `estimated_ns` fits inside `remaining_ns` with a safety margin.
    #[inline]
    pub const fn can_fit_work(&self, estimated_ns: u64, safety_margin_ns: u64) -> bool {
        self.remaining_ns >= estimated_ns.saturating_add(safety_margin_ns)
    }

    /// Returns `[0.0, 1.0+]` fraction of the soft budget already consumed.
    #[inline]
    pub fn consumed_ratio(&self) -> f64 {
        let total = self.soft_deadline_ns.elapsed_since_ns(self.vsync_start_ns).max(1);
        let used = total.saturating_sub(self.remaining_ns).saturating_add(self.overrun_ns);
        used as f64 / total as f64
    }

    /// Returns `true` if less than 20% of the soft budget remains or an overrun occurred.
    #[inline]
    pub fn is_deadline_imperiled(&self) -> bool {
        self.overrun_ns > 0 || self.consumed_ratio() >= 0.80
    }
}

/// Detected VSync cadence pattern over recent frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CadencePattern {
    /// Insufficient frames (< 4) to classify cadence.
    #[default]
    WarmingUp,
    /// Steady 1:1 cadence matching display refresh rate.
    SteadyFullRate,
    /// Steady 2:1 half-rate cadence (e.g. 60fps on 120Hz or 30fps on 60Hz).
    SteadyHalfRate,
    /// Alternating 3:2 pulldown / uneven cadence.
    AlternatingPulldown,
    /// Irregular frame spacing with high jitter.
    ErraticJitter,
}

impl CadencePattern {
    /// Returns static string representation for telemetry JSON.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WarmingUp => "warming_up",
            Self::SteadyFullRate => "steady_full_rate",
            Self::SteadyHalfRate => "steady_half_rate",
            Self::AlternatingPulldown => "alternating_pulldown",
            Self::ErraticJitter => "erratic_jitter",
        }
    }
}

/// Analyzes inter-frame presentation intervals to detect 1:1 / 2:1 / 3:2 pulldown
/// cadence and compute a cadence stability score (`0..=100`).
#[derive(Debug, Clone)]
pub struct FrameCadenceAnalyzer {
    last_present_ns: Option<FrameTimestampNs>,
    intervals_ring: RollingPercentileRing<64>,
    cadence_pattern: CadencePattern,
    stability_score: u8,
}

impl Default for FrameCadenceAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameCadenceAnalyzer {
    /// Creates an empty cadence analyzer.
    pub const fn new() -> Self {
        Self {
            last_present_ns: None,
            intervals_ring: RollingPercentileRing::new(),
            cadence_pattern: CadencePattern::WarmingUp,
            stability_score: 100,
        }
    }

    /// Records a frame presentation timestamp and updates cadence classification.
    pub fn record_present(
        &mut self,
        present_ns: FrameTimestampNs,
        nominal_period_ns: u64,
    ) -> CadencePattern {
        if let Some(prev) = self.last_present_ns {
            let delta = present_ns.elapsed_since_ns(prev);
            // Ignore idle pauses > 5x period so tab backgrounding doesn't corrupt cadence.
            if delta > 0 && delta <= nominal_period_ns.saturating_mul(5) {
                self.intervals_ring.push(delta);
                self.reclassify(nominal_period_ns);
            }
        }
        self.last_present_ns = Some(present_ns);
        self.cadence_pattern
    }

    /// Returns the detected cadence pattern.
    #[inline]
    pub const fn pattern(&self) -> CadencePattern {
        self.cadence_pattern
    }

    /// Returns the cadence stability score (`0..=100`, 100 = rock-steady).
    #[inline]
    pub const fn stability_score(&self) -> u8 {
        self.stability_score
    }

    /// Returns the inter-frame presentation interval percentiles.
    pub fn interval_summary(&self) -> PercentileSummary {
        self.intervals_ring.summary()
    }

    /// Clears stored intervals (e.g. after navigation or screen off).
    pub fn reset(&mut self) {
        self.last_present_ns = None;
        self.intervals_ring.clear();
        self.cadence_pattern = CadencePattern::WarmingUp;
        self.stability_score = 100;
    }

    fn reclassify(&mut self, nominal_period_ns: u64) {
        let sum = self.intervals_ring.summary();
        if sum.count < 4 {
            self.cadence_pattern = CadencePattern::WarmingUp;
            self.stability_score = 100;
            return;
        }

        let period_f = nominal_period_ns.max(1) as f64;
        let cv = if sum.mean_ns > 1.0 { sum.stddev_ns / sum.mean_ns } else { 0.0 };
        let mean_ratio = sum.mean_ns / period_f;
        let p95_ratio = sum.p95_ns as f64 / period_f;

        if cv <= 0.12 && mean_ratio <= 1.15 && p95_ratio <= 1.25 {
            self.cadence_pattern = CadencePattern::SteadyFullRate;
            self.stability_score = (100.0 - cv * 150.0).clamp(75.0, 100.0).round() as u8;
        } else if cv <= 0.15 && (1.80..=2.20).contains(&mean_ratio) {
            self.cadence_pattern = CadencePattern::SteadyHalfRate;
            self.stability_score = (85.0 - cv * 120.0).clamp(60.0, 88.0).round() as u8;
        } else if cv <= 0.35 && (1.20..=1.80).contains(&mean_ratio) {
            self.cadence_pattern = CadencePattern::AlternatingPulldown;
            self.stability_score = (72.0 - cv * 90.0).clamp(35.0, 75.0).round() as u8;
        } else {
            self.cadence_pattern = CadencePattern::ErraticJitter;
            self.stability_score = (55.0 - cv * 80.0).clamp(0.0, 55.0).round() as u8;
        }
    }
}

/// Unified VSync frame clock domain combining [`DisplayRefreshSpec`],
/// [`VsyncPhaseMachine`], [`RollingPercentileWindow`], [`EwmaEstimator`],
/// [`ThermalHeadroomTier`], and [`FrameCadenceAnalyzer`].
#[derive(Debug, Clone)]
pub struct FramePacingClock {
    refresh_spec: DisplayRefreshSpec,
    thermal_tier: ThermalHeadroomTier,
    vsync_epoch_ns: FrameTimestampNs,
    phase_machine: VsyncPhaseMachine,
    frame_latencies: RollingPercentileWindow,
    render_cost_ewma: EwmaEstimator,
    cadence_analyzer: FrameCadenceAnalyzer,
    last_observed_ns: FrameTimestampNs,
}

impl Default for FramePacingClock {
    fn default() -> Self {
        Self::new(DisplayRefreshSpec::Hz60)
    }
}

impl FramePacingClock {
    /// Creates a new frame pacing clock for the specified display refresh spec.
    pub fn new(refresh_spec: DisplayRefreshSpec) -> Self {
        Self {
            refresh_spec,
            thermal_tier: ThermalHeadroomTier::Nominal,
            vsync_epoch_ns: FrameTimestampNs::ZERO,
            phase_machine: VsyncPhaseMachine::new(),
            frame_latencies: RollingPercentileWindow::new(),
            render_cost_ewma: EwmaEstimator::default(),
            cadence_analyzer: FrameCadenceAnalyzer::new(),
            last_observed_ns: FrameTimestampNs::ZERO,
        }
    }

    /// Updates the display refresh specification.
    pub fn set_refresh_spec(&mut self, spec: DisplayRefreshSpec) {
        self.refresh_spec = spec;
    }

    /// Returns the active display refresh specification.
    #[inline]
    pub const fn refresh_spec(&self) -> DisplayRefreshSpec {
        self.refresh_spec
    }

    /// Sets the current thermal throttling tier.
    pub fn set_thermal_tier(&mut self, tier: ThermalHeadroomTier) {
        self.thermal_tier = tier;
        self.refresh_spec = self.refresh_spec.adapt_vrr_target(
            0.0,
            false,
            tier.max_recommended_hz(),
        );
    }

    /// Returns the current thermal throttling tier.
    #[inline]
    pub const fn thermal_tier(&self) -> ThermalHeadroomTier {
        self.thermal_tier
    }

    /// Anchors the VSync hardware phase grid to a known Choreographer vsync timestamp.
    pub fn calibrate_vsync_epoch(&mut self, epoch_ns: FrameTimestampNs) {
        self.vsync_epoch_ns = epoch_ns;
    }

    /// Adapts a VRR display target given instantaneous motion and animation state.
    pub fn adapt_vrr_for_motion(&mut self, scroll_velocity_px_per_sec: f32, has_active_motion: bool) {
        self.refresh_spec = self.refresh_spec.adapt_vrr_target(
            scroll_velocity_px_per_sec,
            has_active_motion,
            self.thermal_tier.max_recommended_hz(),
        );
    }

    /// Computes the next VSync target timestamp >= `now_ns`.
    #[inline]
    pub fn next_vsync_at_or_after(&self, now_ns: FrameTimestampNs) -> FrameTimestampNs {
        now_ns.align_to_next_vsync(self.vsync_epoch_ns, self.refresh_spec.nominal_period_ns())
    }

    /// Begins a frame and returns its computed [`FrameDeadlineBudget`].
    pub fn start_frame_budget(
        &mut self,
        now_ns: FrameTimestampNs,
        scroll_critical: bool,
    ) -> FrameDeadlineBudget {
        if now_ns > self.last_observed_ns {
            self.last_observed_ns = now_ns;
        }
        if self.phase_machine.phase().is_in_frame() {
            self.phase_machine.reset_to_idle();
        }
        let usable_ns = self.refresh_spec.usable_app_budget_ns();
        let frame_id = self
            .phase_machine
            .begin_frame(now_ns, usable_ns)
            .unwrap_or_else(|_| self.phase_machine.current_frame_id().saturating_add(1));

        FrameDeadlineBudget::compute(
            frame_id,
            now_ns,
            self.refresh_spec,
            self.thermal_tier,
            scroll_critical,
            self.render_cost_ewma.conservative_estimate_ns(),
        )
    }

    /// Records a completed frame duration and presentation timestamp into rolling
    /// latency statistics, EWMA predictor, and cadence analyzer.
    pub fn record_frame_completion(
        &mut self,
        present_ns: FrameTimestampNs,
        total_cpu_gpu_ns: u64,
    ) {
        let period_ns = self.refresh_spec.nominal_period_ns();
        if self.phase_machine.phase().is_in_frame() {
            let _ = self.phase_machine.finish_frame(present_ns, period_ns);
        }
        self.frame_latencies.push(total_cpu_gpu_ns);
        self.render_cost_ewma.update_ns(total_cpu_gpu_ns);
        self.cadence_analyzer.record_present(present_ns, period_ns);
        if present_ns > self.last_observed_ns {
            self.last_observed_ns = present_ns;
        }
    }

    /// Returns a mutable reference to the underlying [`VsyncPhaseMachine`].
    #[inline]
    pub fn phase_machine_mut(&mut self) -> &mut VsyncPhaseMachine {
        &mut self.phase_machine
    }

    /// Returns an immutable reference to the underlying [`VsyncPhaseMachine`].
    #[inline]
    pub const fn phase_machine(&self) -> &VsyncPhaseMachine {
        &self.phase_machine
    }

    /// Returns rolling percentile statistics over the recent frame window.
    pub fn latency_summary(&self) -> PercentileSummary {
        self.frame_latencies.summary()
    }

    /// Returns the smoothed EWMA frame cost estimate in milliseconds.
    #[inline]
    pub fn estimated_frame_cost_ms(&self) -> f64 {
        self.render_cost_ewma.estimate_ms()
    }

    /// Returns the detected cadence pattern.
    #[inline]
    pub const fn cadence_pattern(&self) -> CadencePattern {
        self.cadence_analyzer.pattern()
    }

    /// Returns the cadence stability score (`0..=100`).
    #[inline]
    pub const fn cadence_stability_score(&self) -> u8 {
        self.cadence_analyzer.stability_score()
    }

    /// Resets transient frame statistics (preserving display & thermal settings).
    pub fn reset_statistics(&mut self) {
        self.phase_machine.reset_to_idle();
        self.frame_latencies.clear();
        self.render_cost_ewma.reset();
        self.cadence_analyzer.reset();
    }
}

// ============================================================================
// Section 2: Touch Activity & Engine-Lock Contention Arbiter
// ============================================================================

/// High-level touch/scroll interaction phase used to arbitrate UI responsiveness
/// against background JS timer execution and image decode commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum TouchScrollPhase {
    /// No active gesture and cooldown window has expired.
    #[default]
    Idle = 0,
    /// Finger just touched the glass; drag threshold not yet crossed.
    TouchDown = 1,
    /// Finger is actively dragging the viewport or an inner scroll container.
    ActiveDrag = 2,
    /// Finger lifted with velocity; ballistic/viscous inertial fling running.
    InertialFling = 3,
    /// Drag or fling finished recently; holding back heavy work briefly in case
    /// the user initiates another swipe immediately.
    Cooldown = 4,
}

impl TouchScrollPhase {
    /// Returns static snake_case string name for diagnostics and JSON output.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::TouchDown => "touch_down",
            Self::ActiveDrag => "active_drag",
            Self::InertialFling => "inertial_fling",
            Self::Cooldown => "cooldown",
        }
    }

    /// Returns `true` when any touch, drag, or fling motion is actively occurring.
    #[inline]
    pub const fn is_active_scroll_or_touch(self) -> bool {
        !matches!(self, Self::Idle | Self::Cooldown)
    }

    /// Returns `true` when heavy script or relayout spikes must be suppressed to
    /// prevent dropped VSyncs on the UI thread.
    #[inline]
    pub const fn requires_scroll_protection(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Severity of `engineLock` mutex contention observed between UI/scroll calls
/// and background timer/network/decode threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum ContentionSeverity {
    /// No significant lock wait observed.
    #[default]
    None = 0,
    /// Occasional waits under 1.5 ms.
    Mild = 1,
    /// Repeated waits >= 1.5 ms or P95 above contention threshold.
    Elevated = 2,
    /// Critical contention risking multi-frame UI freezes (>= 3.0 ms waits).
    Severe = 3,
}

impl ContentionSeverity {
    /// Static string label for diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Mild => "mild",
            Self::Elevated => "elevated",
            Self::Severe => "severe",
        }
    }

    /// Multiplier `[0.25, 1.0]` applied to background `step_timers` slices.
    #[inline]
    pub const fn script_budget_scale(self) -> f64 {
        match self {
            Self::None => 1.0,
            Self::Mild => 0.75,
            Self::Elevated => 0.45,
            Self::Severe => 0.25,
        }
    }
}

/// Reason explaining how [`TimerSliceBudget`] was derived on a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SliceBudgetReason {
    /// Normal idle page budget.
    #[default]
    IdleFullBudget,
    /// Finger is touching down; preemptively trimming script slice for drag start.
    TouchDownPreempt,
    /// Finger actively dragging; UI scroll priority active.
    ActiveDragProtected,
    /// High-speed inertial fling; UI scroll priority active.
    InertialFlingProtected,
    /// Post-gesture cooldown grace window.
    CooldownGraceWindow,
    /// `engineLock` contention elevated; shrinking hold times.
    LockContentionBackoff,
    /// Starvation guard forced bounded forward progress despite continuous scroll.
    StarvationGuardProgress,
    /// Thermal ceiling reduced background execution allowance.
    ThermalCeilingClamp,
}

impl SliceBudgetReason {
    /// Static string identifier for telemetry.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleFullBudget => "idle_full_budget",
            Self::TouchDownPreempt => "touch_down_preempt",
            Self::ActiveDragProtected => "active_drag_protected",
            Self::InertialFlingProtected => "inertial_fling_protected",
            Self::CooldownGraceWindow => "cooldown_grace_window",
            Self::LockContentionBackoff => "lock_contention_backoff",
            Self::StarvationGuardProgress => "starvation_guard_progress",
            Self::ThermalCeilingClamp => "thermal_ceiling_clamp",
        }
    }
}

/// Snapshot of the current touch/scroll interaction state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchActivityState {
    /// Current scroll interaction phase.
    pub phase: TouchScrollPhase,
    /// Active touch pointer count (0 during fling/cooldown/idle).
    pub active_pointers: u32,
    /// Instantaneous horizontal scroll velocity in px/sec.
    pub velocity_x_px_per_sec: f32,
    /// Instantaneous vertical scroll velocity in px/sec.
    pub velocity_y_px_per_sec: f32,
    /// Euclidean velocity magnitude in px/sec.
    pub speed_px_per_sec: f32,
    /// Cumulative drag distance in current gesture (px).
    pub gesture_distance_px: f32,
    /// Milliseconds elapsed in current phase.
    pub time_in_phase_ms: u64,
    /// Remaining cooldown duration in milliseconds (`0` unless in `Cooldown`).
    pub cooldown_remaining_ms: u64,
    /// Current `engineLock` contention severity.
    pub contention: ContentionSeverity,
    /// Whether the starvation guard is currently forcing a micro-slice.
    pub starvation_guard_triggered: bool,
}

impl Default for TouchActivityState {
    fn default() -> Self {
        Self {
            phase: TouchScrollPhase::Idle,
            active_pointers: 0,
            velocity_x_px_per_sec: 0.0,
            velocity_y_px_per_sec: 0.0,
            speed_px_per_sec: 0.0,
            gesture_distance_px: 0.0,
            time_in_phase_ms: 0,
            cooldown_remaining_ms: 0,
            contention: ContentionSeverity::None,
            starvation_guard_triggered: false,
        }
    }
}

/// Exponential viscous deceleration model for inertial touch fling gestures.
///
/// Models velocity decay as `v(t) = v0 * exp(-decay_rate * t)` with exact
/// analytical displacement integration:
/// `delta_x(t0, t1) = (v0 / decay_rate) * (exp(-decay_rate * t0) - exp(-decay_rate * t1))`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlingPhysicsModel {
    /// Initial horizontal velocity at fling start (px/s).
    pub initial_vx_px_per_sec: f32,
    /// Initial vertical velocity at fling start (px/s).
    pub initial_vy_px_per_sec: f32,
    /// Exponential decay coefficient (`1/s`). Typical Android scroll friction ~`2.2..=3.2`.
    pub decay_rate_per_sec: f64,
    /// Speed threshold (px/s) below which the fling snaps to rest.
    pub stop_speed_threshold_px_per_sec: f32,
    /// Maximum fling velocity magnitude (px/s) to clamp noisy Android VelocityTracker spikes.
    pub max_velocity_px_per_sec: f32,
    /// Timestamp when fling started.
    pub start_ns: FrameTimestampNs,
    /// Last sampled timestamp during the fling.
    pub last_step_ns: FrameTimestampNs,
    /// Whether the fling is currently active.
    pub active: bool,
}

impl Default for FlingPhysicsModel {
    fn default() -> Self {
        Self {
            initial_vx_px_per_sec: 0.0,
            initial_vy_px_per_sec: 0.0,
            decay_rate_per_sec: 2.6,
            stop_speed_threshold_px_per_sec: 28.0,
            max_velocity_px_per_sec: 18_000.0,
            start_ns: FrameTimestampNs::ZERO,
            last_step_ns: FrameTimestampNs::ZERO,
            active: false,
        }
    }
}

impl FlingPhysicsModel {
    /// Starts a new fling gesture at `now_ns` with velocity `(vx, vy)` in px/s.
    pub fn start(&mut self, now_ns: FrameTimestampNs, vx: f32, vy: f32) {
        let mut sx = sanitize_finite_f32(vx, 0.0);
        let mut sy = sanitize_finite_f32(vy, 0.0);
        let speed = (sx * sx + sy * sy).sqrt();
        if speed > self.max_velocity_px_per_sec && speed > 0.0 {
            let scale = self.max_velocity_px_per_sec / speed;
            sx *= scale;
            sy *= scale;
        }
        if (sx * sx + sy * sy).sqrt() < self.stop_speed_threshold_px_per_sec {
            self.stop();
            return;
        }
        self.initial_vx_px_per_sec = sx;
        self.initial_vy_px_per_sec = sy;
        self.start_ns = now_ns;
        self.last_step_ns = now_ns;
        self.active = true;
    }

    /// Stops the fling immediately.
    pub fn stop(&mut self) {
        self.initial_vx_px_per_sec = 0.0;
        self.initial_vy_px_per_sec = 0.0;
        self.active = false;
    }

    /// Returns instantaneous velocity `(vx, vy)` at `now_ns`.
    pub fn velocity_at(&self, now_ns: FrameTimestampNs) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }
        let elapsed_sec = now_ns.elapsed_since_ns(self.start_ns) as f64 / NS_PER_SEC as f64;
        let factor = (-self.decay_rate_per_sec.max(0.1) * elapsed_sec).exp();
        let vx = (self.initial_vx_px_per_sec as f64 * factor) as f32;
        let vy = (self.initial_vy_px_per_sec as f64 * factor) as f32;
        (vx, vy)
    }

    /// Steps the fling forward to `now_ns`, returning `(dx_px, dy_px, still_active)`.
    pub fn step(&mut self, now_ns: FrameTimestampNs) -> (f32, f32, bool) {
        if !self.active {
            return (0.0, 0.0, false);
        }
        let clamped_now = if now_ns < self.last_step_ns { self.last_step_ns } else { now_ns };
        let t0 = self.last_step_ns.elapsed_since_ns(self.start_ns) as f64 / NS_PER_SEC as f64;
        let t1 = clamped_now.elapsed_since_ns(self.start_ns) as f64 / NS_PER_SEC as f64;
        let k = self.decay_rate_per_sec.max(0.1);

        let e0 = (-k * t0).exp();
        let e1 = (-k * t1).exp();
        let integral_factor = (e0 - e1) / k;

        let dx = (self.initial_vx_px_per_sec as f64 * integral_factor) as f32;
        let dy = (self.initial_vy_px_per_sec as f64 * integral_factor) as f32;

        self.last_step_ns = clamped_now;

        let vx1 = self.initial_vx_px_per_sec as f64 * e1;
        let vy1 = self.initial_vy_px_per_sec as f64 * e1;
        let speed1 = (vx1 * vx1 + vy1 * vy1).sqrt() as f32;
        if speed1 < self.stop_speed_threshold_px_per_sec {
            self.active = false;
            return (dx, dy, false);
        }
        (dx, dy, true)
    }

    /// Estimates remaining total displacement `(rem_dx, rem_dy)` until rest.
    pub fn remaining_distance_px(&self, now_ns: FrameTimestampNs) -> (f32, f32) {
        if !self.active {
            return (0.0, 0.0);
        }
        let k = self.decay_rate_per_sec.max(0.1);
        let (vx, vy) = self.velocity_at(now_ns);
        ((vx as f64 / k) as f32, (vy as f64 / k) as f32)
    }

    /// Estimates remaining time (ms) until fling speed drops below stop threshold.
    pub fn remaining_duration_ms(&self, now_ns: FrameTimestampNs) -> u64 {
        if !self.active {
            return 0;
        }
        let (vx, vy) = self.velocity_at(now_ns);
        let speed = (vx * vx + vy * vy).sqrt();
        if speed <= self.stop_speed_threshold_px_per_sec {
            return 0;
        }
        let k = self.decay_rate_per_sec.max(0.1);
        let rem_sec = (speed as f64 / self.stop_speed_threshold_px_per_sec as f64).ln() / k;
        (rem_sec.max(0.0) * 1000.0).ceil() as u64
    }
}

/// Recorded `engineLock` contention observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockContentionSample {
    /// Timestamp when the lock acquisition completed.
    pub timestamp_ns: FrameTimestampNs,
    /// Time spent blocked waiting to acquire `engineLock` in nanoseconds.
    pub acquire_wait_ns: u64,
    /// Time the caller held `engineLock` in nanoseconds.
    pub hold_duration_ns: u64,
    /// Whether this observation came from the UI/touch thread (`true`) or background (`false`).
    pub is_ui_thread: bool,
}

/// Tracks `engineLock` acquisition delays and hold durations to detect when
/// background JS timers or decoding are starving the UI/touch thread.
#[derive(Debug, Clone)]
pub struct LockContentionTracker {
    ui_wait_ring: RollingPercentileRing<LOCK_PERCENTILE_WINDOW_CAP>,
    background_hold_ring: RollingPercentileRing<LOCK_PERCENTILE_WINDOW_CAP>,
    wait_ewma: EwmaEstimator,
    threshold_ns: u64,
    severe_threshold_ns: u64,
    total_lock_samples: u64,
    contention_events: u64,
    severe_contention_events: u64,
    consecutive_contended_waits: u32,
    last_contention_ns: FrameTimestampNs,
}

impl Default for LockContentionTracker {
    fn default() -> Self {
        Self::new(
            DEFAULT_LOCK_CONTENTION_THRESHOLD_NS,
            SEVERE_LOCK_CONTENTION_THRESHOLD_NS,
        )
    }
}

impl LockContentionTracker {
    /// Creates a new tracker with explicit contention thresholds in nanoseconds.
    pub fn new(threshold_ns: u64, severe_threshold_ns: u64) -> Self {
        let thresh = threshold_ns.max(50_000);
        let severe = severe_threshold_ns.max(thresh);
        Self {
            ui_wait_ring: RollingPercentileRing::new(),
            background_hold_ring: RollingPercentileRing::new(),
            wait_ewma: EwmaEstimator::new(0.40, 0.15, 4.0, thresh as f64),
            threshold_ns: thresh,
            severe_threshold_ns: severe,
            total_lock_samples: 0,
            contention_events: 0,
            severe_contention_events: 0,
            consecutive_contended_waits: 0,
            last_contention_ns: FrameTimestampNs::ZERO,
        }
    }

    /// Records a lock wait/hold observation and returns the updated [`ContentionSeverity`].
    pub fn record(&mut self, sample: LockContentionSample) -> ContentionSeverity {
        self.total_lock_samples = self.total_lock_samples.saturating_add(1);
        if sample.is_ui_thread {
            self.ui_wait_ring.push(sample.acquire_wait_ns);
            self.wait_ewma.update_ns(sample.acquire_wait_ns);
            if sample.acquire_wait_ns >= self.threshold_ns {
                self.contention_events = self.contention_events.saturating_add(1);
                self.consecutive_contended_waits =
                    self.consecutive_contended_waits.saturating_add(1);
                self.last_contention_ns = sample.timestamp_ns;
                if sample.acquire_wait_ns >= self.severe_threshold_ns {
                    self.severe_contention_events = self.severe_contention_events.saturating_add(1);
                }
            } else {
                self.consecutive_contended_waits = 0;
            }
        } else {
            self.background_hold_ring.push(sample.hold_duration_ns);
        }
        self.severity(sample.timestamp_ns)
    }

    /// Evaluates current contention severity at `now_ns` (decays back to `None`
    /// once recent waits are clean for > 600 ms).
    pub fn severity(&self, now_ns: FrameTimestampNs) -> ContentionSeverity {
        if self.total_lock_samples == 0 {
            return ContentionSeverity::None;
        }
        let since_last_ms = now_ns.elapsed_since_ns(self.last_contention_ns) / NS_PER_MS;
        if self.contention_events > 0 && since_last_ms > 600 && self.consecutive_contended_waits == 0
        {
            return ContentionSeverity::None;
        }

        let summary = self.ui_wait_ring.summary();
        let ewma_ns = self.wait_ewma.estimate_ns();
        if self.consecutive_contended_waits >= 3
            || summary.p95_ns >= self.severe_threshold_ns
            || ewma_ns >= self.severe_threshold_ns
        {
            ContentionSeverity::Severe
        } else if self.consecutive_contended_waits >= 1
            || summary.p95_ns >= self.threshold_ns
            || ewma_ns >= self.threshold_ns
        {
            ContentionSeverity::Elevated
        } else if summary.p90_ns >= self.threshold_ns / 2 {
            ContentionSeverity::Mild
        } else {
            ContentionSeverity::None
        }
    }

    /// Returns UI lock-wait percentile summary.
    pub fn ui_wait_summary(&self) -> PercentileSummary {
        self.ui_wait_ring.summary()
    }

    /// Returns background lock-hold percentile summary.
    pub fn background_hold_summary(&self) -> PercentileSummary {
        self.background_hold_ring.summary()
    }

    /// Returns total recorded contention events.
    #[inline]
    pub const fn contention_events(&self) -> u64 {
        self.contention_events
    }

    /// Returns total recorded severe contention events.
    #[inline]
    pub const fn severe_contention_events(&self) -> u64 {
        self.severe_contention_events
    }

    /// Clears recorded lock history.
    pub fn reset(&mut self) {
        self.ui_wait_ring.clear();
        self.background_hold_ring.clear();
        self.wait_ewma.reset();
        self.total_lock_samples = 0;
        self.contention_events = 0;
        self.severe_contention_events = 0;
        self.consecutive_contended_waits = 0;
        self.last_contention_ns = FrameTimestampNs::ZERO;
    }
}

/// Configuration for [`StarvationGuardState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarvationGuardConfig {
    /// Maximum ms without JS timer forward progress before granting a micro-slice.
    pub max_script_starvation_ms: u64,
    /// Maximum ms without decoded image commits before granting 1-image progress.
    pub max_image_starvation_ms: u64,
    /// Maximum consecutive zero-script ticks allowed during active scroll.
    pub max_consecutive_script_deferrals: u32,
    /// Guaranteed micro-slice (ms) when script starvation triggers.
    pub guaranteed_script_slice_ms: f64,
    /// Guaranteed images per tick when image starvation triggers.
    pub guaranteed_images_per_tick: usize,
}

impl Default for StarvationGuardConfig {
    fn default() -> Self {
        Self {
            max_script_starvation_ms: DEFAULT_MAX_SCRIPT_STARVATION_MS,
            max_image_starvation_ms: DEFAULT_MAX_IMAGE_STARVATION_MS,
            max_consecutive_script_deferrals: 8,
            guaranteed_script_slice_ms: STARVATION_GUARD_SCRIPT_MS,
            guaranteed_images_per_tick: 1,
        }
    }
}

/// Tracks starvation durations so continuous finger dragging or infinite flings
/// cannot permanently deadlock JS timers or progressive image loading.
#[derive(Debug, Clone)]
pub struct StarvationGuardState {
    config: StarvationGuardConfig,
    last_script_progress_ns: FrameTimestampNs,
    last_image_progress_ns: FrameTimestampNs,
    consecutive_script_deferrals: u32,
    consecutive_image_deferrals: u32,
    total_starvation_overrides: u64,
    initialized: bool,
}

impl Default for StarvationGuardState {
    fn default() -> Self {
        Self::new(StarvationGuardConfig::default())
    }
}

impl StarvationGuardState {
    /// Creates a new starvation guard with the provided configuration.
    pub const fn new(config: StarvationGuardConfig) -> Self {
        Self {
            config,
            last_script_progress_ns: FrameTimestampNs::ZERO,
            last_image_progress_ns: FrameTimestampNs::ZERO,
            consecutive_script_deferrals: 0,
            consecutive_image_deferrals: 0,
            total_starvation_overrides: 0,
            initialized: false,
        }
    }

    /// Ensures origin timestamps are seeded on the first observed tick.
    fn ensure_seeded(&mut self, now_ns: FrameTimestampNs) {
        if !self.initialized {
            self.last_script_progress_ns = now_ns;
            self.last_image_progress_ns = now_ns;
            self.initialized = true;
        }
    }

    /// Records forward progress in JS timer execution.
    pub fn record_script_progress(&mut self, now_ns: FrameTimestampNs) {
        self.ensure_seeded(now_ns);
        self.last_script_progress_ns = now_ns;
        self.consecutive_script_deferrals = 0;
    }

    /// Records forward progress in decoded image commits.
    pub fn record_image_progress(&mut self, now_ns: FrameTimestampNs) {
        self.ensure_seeded(now_ns);
        self.last_image_progress_ns = now_ns;
        self.consecutive_image_deferrals = 0;
    }

    /// Records that a tick deferred script or image work.
    pub fn record_deferral(&mut self, now_ns: FrameTimestampNs, deferred_script: bool, deferred_images: bool) {
        self.ensure_seeded(now_ns);
        if deferred_script {
            self.consecutive_script_deferrals = self.consecutive_script_deferrals.saturating_add(1);
        }
        if deferred_images {
            self.consecutive_image_deferrals = self.consecutive_image_deferrals.saturating_add(1);
        }
    }

    /// Returns `(need_script_rescue, need_image_rescue)` at `now_ns`.
    pub fn check_starvation(&mut self, now_ns: FrameTimestampNs) -> (bool, bool) {
        self.ensure_seeded(now_ns);
        let script_elapsed_ms = now_ns.elapsed_since_ns(self.last_script_progress_ns) / NS_PER_MS;
        let image_elapsed_ms = now_ns.elapsed_since_ns(self.last_image_progress_ns) / NS_PER_MS;

        let script_starved = script_elapsed_ms >= self.config.max_script_starvation_ms
            || self.consecutive_script_deferrals >= self.config.max_consecutive_script_deferrals;
        let image_starved = image_elapsed_ms >= self.config.max_image_starvation_ms
            || self.consecutive_image_deferrals >= self.config.max_consecutive_script_deferrals;

        if script_starved || image_starved {
            self.total_starvation_overrides = self.total_starvation_overrides.saturating_add(1);
        }
        (script_starved, image_starved)
    }

    /// Returns cumulative number of starvation guard overrides triggered.
    #[inline]
    pub const fn total_starvation_overrides(&self) -> u64 {
        self.total_starvation_overrides
    }

    /// Returns consecutive deferred script ticks.
    #[inline]
    pub const fn consecutive_script_deferrals(&self) -> u32 {
        self.consecutive_script_deferrals
    }

    /// Resets starvation counters (e.g. on page navigation).
    pub fn reset(&mut self) {
        self.last_script_progress_ns = FrameTimestampNs::ZERO;
        self.last_image_progress_ns = FrameTimestampNs::ZERO;
        self.consecutive_script_deferrals = 0;
        self.consecutive_image_deferrals = 0;
        self.initialized = false;
    }
}

/// Prescribed execution budget for a single `step_timers` / background tick,
/// balancing smooth UI scrolling with non-deadlocking page-load progress.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimerSliceBudget {
    /// Maximum wall-clock milliseconds allowed for JS timers & microtasks this tick.
    pub max_script_budget_ms: f64,
    /// Maximum number of decoded images from `image_inbox` to commit this tick.
    pub max_images_per_tick: usize,
    /// Whether heavy non-urgent layout/reflow should be deferred past the current scroll frame.
    pub defer_heavy_layout: bool,
    /// Remaining milliseconds in the post-gesture cooldown window (`0` when idle).
    pub cooldown_remaining_ms: u64,
    /// Whether general `setTimeout`/`setInterval` callbacks should run this tick.
    pub allow_js_timers: bool,
    /// Whether microtask checkpoint draining is permitted.
    pub allow_microtasks: bool,
    /// Whether `requestAnimationFrame` callbacks are permitted this tick.
    pub allow_raf_callbacks: bool,
    /// Whether incremental GC sweeps are permitted this tick.
    pub allow_gc_incremental: bool,
    /// Maximum aggregate decoded RGBA byte budget to upload/commit this tick.
    pub max_image_decode_bytes: usize,
    /// Recommended sleep/poll interval (ms) until the next background timer tick.
    pub recommended_yield_interval_ms: u64,
    /// Whether the starvation guard overrode active scroll suppression.
    pub starvation_override_active: bool,
    /// Lock-hold microsecond budget after which background workers should yield `engineLock`.
    pub lock_yield_threshold_us: u64,
    /// Primary policy reason driving this budget.
    pub slice_reason: SliceBudgetReason,
}

impl Default for TimerSliceBudget {
    fn default() -> Self {
        Self {
            max_script_budget_ms: 8.0,
            max_images_per_tick: 8,
            defer_heavy_layout: false,
            cooldown_remaining_ms: 0,
            allow_js_timers: true,
            allow_microtasks: true,
            allow_raf_callbacks: true,
            allow_gc_incremental: true,
            max_image_decode_bytes: 16 * 1024 * 1024,
            recommended_yield_interval_ms: 16,
            starvation_override_active: false,
            lock_yield_threshold_us: 1_500,
            slice_reason: SliceBudgetReason::IdleFullBudget,
        }
    }
}

/// Configuration parameters for [`TouchActivityArbiter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchArbiterConfig {
    /// Post-drag / post-fling cooldown duration in milliseconds.
    pub cooldown_ms: u64,
    /// Touch movement distance (px) required to transition `TouchDown` -> `ActiveDrag`.
    pub touch_slop_px: f32,
    /// Idle script budget (ms) on 60 Hz panels (automatically scaled on 90/120/144 Hz).
    pub idle_script_budget_ms: f64,
    /// Active drag script budget cap (ms) before starvation rescue.
    pub active_drag_script_budget_ms: f64,
    /// Inertial fling script budget cap (ms) before starvation rescue.
    pub fling_script_budget_ms: f64,
    /// Cooldown script budget cap (ms).
    pub cooldown_script_budget_ms: f64,
    /// Idle maximum images committed per tick.
    pub idle_max_images_per_tick: usize,
    /// Active scroll maximum images committed per tick (0 when deferring, >=1 on rescue).
    pub scroll_max_images_per_tick: usize,
    /// Exponential velocity smoothing alpha `[0.1, 1.0]` during active touch dragging.
    pub drag_velocity_alpha: f32,
    /// Starvation guard configuration.
    pub starvation: StarvationGuardConfig,
}

impl Default for TouchArbiterConfig {
    fn default() -> Self {
        Self {
            cooldown_ms: DEFAULT_TOUCH_COOLDOWN_MS,
            touch_slop_px: 4.0,
            idle_script_budget_ms: 8.5,
            active_drag_script_budget_ms: 0.35,
            fling_script_budget_ms: 1.25,
            cooldown_script_budget_ms: 3.5,
            idle_max_images_per_tick: 8,
            scroll_max_images_per_tick: 1,
            drag_velocity_alpha: 0.45,
            starvation: StarvationGuardConfig::default(),
        }
    }
}

/// Arbitrates UI touch/scroll priority against background script execution,
/// `engineLock` contention, and progressive image commits.
#[derive(Debug, Clone)]
pub struct TouchActivityArbiter {
    config: TouchArbiterConfig,
    phase: TouchScrollPhase,
    phase_entered_ns: FrameTimestampNs,
    last_event_ns: FrameTimestampNs,
    active_pointers: u32,
    down_x_px: f32,
    down_y_px: f32,
    last_x_px: f32,
    last_y_px: f32,
    gesture_distance_px: f32,
    drag_vx_px_per_sec: f32,
    drag_vy_px_per_sec: f32,
    fling: FlingPhysicsModel,
    lock_tracker: LockContentionTracker,
    starvation: StarvationGuardState,
    total_gestures: u64,
    total_flings: u64,
}

impl Default for TouchActivityArbiter {
    fn default() -> Self {
        Self::new(TouchArbiterConfig::default())
    }
}

impl TouchActivityArbiter {
    /// Creates a new arbiter with the specified configuration.
    pub fn new(config: TouchArbiterConfig) -> Self {
        Self {
            config,
            phase: TouchScrollPhase::Idle,
            phase_entered_ns: FrameTimestampNs::ZERO,
            last_event_ns: FrameTimestampNs::ZERO,
            active_pointers: 0,
            down_x_px: 0.0,
            down_y_px: 0.0,
            last_x_px: 0.0,
            last_y_px: 0.0,
            gesture_distance_px: 0.0,
            drag_vx_px_per_sec: 0.0,
            drag_vy_px_per_sec: 0.0,
            fling: FlingPhysicsModel::default(),
            lock_tracker: LockContentionTracker::default(),
            starvation: StarvationGuardState::new(config.starvation),
            total_gestures: 0,
            total_flings: 0,
        }
    }

    /// Handles a touch-down event, cancelling any running fling and entering `TouchDown`.
    pub fn on_touch_down(&mut self, now_ns: FrameTimestampNs, x_px: f32, y_px: f32) {
        let sx = sanitize_finite_f32(x_px, 0.0);
        let sy = sanitize_finite_f32(y_px, 0.0);
        self.fling.stop();
        self.active_pointers = self.active_pointers.saturating_add(1);
        if self.active_pointers == 1 {
            self.down_x_px = sx;
            self.down_y_px = sy;
            self.last_x_px = sx;
            self.last_y_px = sy;
            self.gesture_distance_px = 0.0;
            self.drag_vx_px_per_sec = 0.0;
            self.drag_vy_px_per_sec = 0.0;
            self.phase = TouchScrollPhase::TouchDown;
            self.phase_entered_ns = now_ns;
            self.total_gestures = self.total_gestures.saturating_add(1);
        }
        self.last_event_ns = now_ns;
    }

    /// Handles a touch-move delta or absolute pointer position update.
    pub fn on_touch_move_delta(&mut self, now_ns: FrameTimestampNs, dx_px: f32, dy_px: f32) {
        let sdx = sanitize_finite_f32(dx_px, 0.0);
        let sdy = sanitize_finite_f32(dy_px, 0.0);
        let dt_ns = now_ns.elapsed_since_ns(self.last_event_ns);
        self.last_x_px += sdx;
        self.last_y_px += sdy;
        let step_dist = (sdx * sdx + sdy * sdy).sqrt();
        self.gesture_distance_px += step_dist;

        if dt_ns > 0 {
            let dt_sec = (dt_ns as f64 / NS_PER_SEC as f64).max(0.000_5);
            let inst_vx = (sdx as f64 / dt_sec) as f32;
            let inst_vy = (sdy as f64 / dt_sec) as f32;
            let alpha = self.config.drag_velocity_alpha.clamp(0.05, 1.0);
            self.drag_vx_px_per_sec += alpha * (inst_vx - self.drag_vx_px_per_sec);
            self.drag_vy_px_per_sec += alpha * (inst_vy - self.drag_vy_px_per_sec);
        }

        if self.phase == TouchScrollPhase::TouchDown
            && self.gesture_distance_px >= self.config.touch_slop_px
        {
            self.phase = TouchScrollPhase::ActiveDrag;
            self.phase_entered_ns = now_ns;
        } else if matches!(self.phase, TouchScrollPhase::Idle | TouchScrollPhase::Cooldown)
            && step_dist > 0.0
        {
            // Support direct `scroll_by` deltas even without an explicit `on_touch_down`.
            self.phase = TouchScrollPhase::ActiveDrag;
            self.phase_entered_ns = now_ns;
        }
        self.last_event_ns = now_ns;
    }

    /// Handles pointer lift without an explicit fling velocity (enters `Cooldown`).
    pub fn on_touch_up(&mut self, now_ns: FrameTimestampNs) {
        self.active_pointers = self.active_pointers.saturating_sub(1);
        if self.active_pointers == 0 {
            self.drag_vx_px_per_sec = 0.0;
            self.drag_vy_px_per_sec = 0.0;
            self.phase = TouchScrollPhase::Cooldown;
            self.phase_entered_ns = now_ns;
        }
        self.last_event_ns = now_ns;
    }

    /// Cancels all active touch pointers and transitions to `Cooldown` (or `Idle`).
    pub fn on_touch_cancel(&mut self, now_ns: FrameTimestampNs) {
        self.active_pointers = 0;
        self.fling.stop();
        self.drag_vx_px_per_sec = 0.0;
        self.drag_vy_px_per_sec = 0.0;
        if self.phase != TouchScrollPhase::Idle {
            self.phase = TouchScrollPhase::Cooldown;
            self.phase_entered_ns = now_ns;
        }
        self.last_event_ns = now_ns;
    }

    /// Starts an inertial fling with velocity `(vx_px_per_sec, vy_px_per_sec)`.
    pub fn on_fling_start(
        &mut self,
        now_ns: FrameTimestampNs,
        vx_px_per_sec: f32,
        vy_px_per_sec: f32,
    ) {
        self.active_pointers = 0;
        self.drag_vx_px_per_sec = 0.0;
        self.drag_vy_px_per_sec = 0.0;
        self.fling.start(now_ns, vx_px_per_sec, vy_px_per_sec);
        if self.fling.active {
            self.phase = TouchScrollPhase::InertialFling;
            self.phase_entered_ns = now_ns;
            self.total_flings = self.total_flings.saturating_add(1);
        } else {
            self.phase = TouchScrollPhase::Cooldown;
            self.phase_entered_ns = now_ns;
        }
        self.last_event_ns = now_ns;
    }

    /// Steps an active fling to `now_ns`, returning `(dx_px, dy_px)` and updating
    /// phase to `Cooldown` once the fling comes to rest.
    pub fn step_fling(&mut self, now_ns: FrameTimestampNs) -> (f32, f32) {
        if self.phase != TouchScrollPhase::InertialFling {
            return (0.0, 0.0);
        }
        let (dx, dy, active) = self.fling.step(now_ns);
        self.last_event_ns = now_ns;
        if !active {
            self.phase = TouchScrollPhase::Cooldown;
            self.phase_entered_ns = now_ns;
        }
        (dx, dy)
    }

    /// Advances the internal clock, decaying `Cooldown` -> `Idle` or ending
    /// stale `ActiveDrag` if no move events arrived for an extended interval.
    pub fn advance_clock(&mut self, now_ns: FrameTimestampNs) {
        match self.phase {
            TouchScrollPhase::InertialFling => {
                let (_, _, active) = self.fling.step(now_ns);
                if !active {
                    self.phase = TouchScrollPhase::Cooldown;
                    self.phase_entered_ns = now_ns;
                }
            }
            TouchScrollPhase::Cooldown => {
                let elapsed_ms = now_ns.elapsed_since_ns(self.phase_entered_ns) / NS_PER_MS;
                if elapsed_ms >= self.config.cooldown_ms {
                    self.phase = TouchScrollPhase::Idle;
                    self.phase_entered_ns = now_ns;
                }
            }
            TouchScrollPhase::ActiveDrag if self.active_pointers == 0 => {
                // Implicit scroll_by stream without touch_up: auto-enter cooldown after 80 ms.
                let silent_ms = now_ns.elapsed_since_ns(self.last_event_ns) / NS_PER_MS;
                if silent_ms >= 80 {
                    self.drag_vx_px_per_sec = 0.0;
                    self.drag_vy_px_per_sec = 0.0;
                    self.phase = TouchScrollPhase::Cooldown;
                    self.phase_entered_ns = now_ns;
                }
            }
            _ => {}
        }
    }

    /// Records an `engineLock` contention sample.
    pub fn record_lock_wait(&mut self, sample: LockContentionSample) -> ContentionSeverity {
        self.lock_tracker.record(sample)
    }

    /// Records that background JS timers executed meaningfully this tick.
    pub fn record_script_progress(&mut self, now_ns: FrameTimestampNs) {
        self.starvation.record_script_progress(now_ns);
    }

    /// Records that at least one decoded image was committed to page textures.
    pub fn record_image_progress(&mut self, now_ns: FrameTimestampNs) {
        self.starvation.record_image_progress(now_ns);
    }

    /// Returns the current [`TouchScrollPhase`].
    #[inline]
    pub const fn current_phase(&self) -> TouchScrollPhase {
        self.phase
    }

    /// Returns `true` if scroll responsiveness is currently latency-critical.
    #[inline]
    pub const fn is_scroll_critical(&self) -> bool {
        self.phase.is_active_scroll_or_touch()
    }

    /// Returns a snapshot of current touch activity and instantaneous velocity.
    pub fn activity_state(&self, now_ns: FrameTimestampNs) -> TouchActivityState {
        let (vx, vy) = match self.phase {
            TouchScrollPhase::ActiveDrag => (self.drag_vx_px_per_sec, self.drag_vy_px_per_sec),
            TouchScrollPhase::InertialFling => self.fling.velocity_at(now_ns),
            _ => (0.0, 0.0),
        };
        let speed = (vx * vx + vy * vy).sqrt();
        let time_in_phase_ms = now_ns.elapsed_since_ns(self.phase_entered_ns) / NS_PER_MS;
        let cooldown_remaining_ms = if self.phase == TouchScrollPhase::Cooldown {
            self.config.cooldown_ms.saturating_sub(time_in_phase_ms)
        } else {
            0
        };

        TouchActivityState {
            phase: self.phase,
            active_pointers: self.active_pointers,
            velocity_x_px_per_sec: vx,
            velocity_y_px_per_sec: vy,
            speed_px_per_sec: speed,
            gesture_distance_px: self.gesture_distance_px,
            time_in_phase_ms,
            cooldown_remaining_ms,
            contention: self.lock_tracker.severity(now_ns),
            starvation_guard_triggered: self.starvation.consecutive_script_deferrals()
                >= self.config.starvation.max_consecutive_script_deferrals,
        }
    }

    /// Computes the adaptive [`TimerSliceBudget`] for `step_timers` and image
    /// ingestion given the current touch state, lock contention, display period,
    /// and thermal tier.
    pub fn compute_timer_slice_budget(
        &mut self,
        now_ns: FrameTimestampNs,
        refresh: DisplayRefreshSpec,
        thermal: ThermalHeadroomTier,
    ) -> TimerSliceBudget {
        self.advance_clock(now_ns);
        let contention = self.lock_tracker.severity(now_ns);
        let thermal_scale = thermal.background_budget_scale();
        let contention_scale = contention.script_budget_scale();

        // Scale idle budget to fit comfortably inside the active refresh interval.
        let frame_ms = refresh.nominal_period_ms();
        let refresh_ratio = (frame_ms / 16.666_666_666_666_668).clamp(0.45, 1.15);

        let cooldown_remaining_ms = if self.phase == TouchScrollPhase::Cooldown {
            let elapsed = now_ns.elapsed_since_ns(self.phase_entered_ns) / NS_PER_MS;
            self.config.cooldown_ms.saturating_sub(elapsed)
        } else {
            0
        };

        let (mut script_ms, mut max_images, mut defer_layout, mut reason) = match self.phase {
            TouchScrollPhase::Idle => (
                self.config.idle_script_budget_ms * refresh_ratio * thermal_scale * contention_scale,
                self.config.idle_max_images_per_tick,
                false,
                if thermal >= ThermalHeadroomTier::ModerateThrottling {
                    SliceBudgetReason::ThermalCeilingClamp
                } else if contention >= ContentionSeverity::Elevated {
                    SliceBudgetReason::LockContentionBackoff
                } else {
                    SliceBudgetReason::IdleFullBudget
                },
            ),
            TouchScrollPhase::TouchDown => (
                (self.config.active_drag_script_budget_ms * 0.75 * contention_scale).max(0.0),
                0,
                true,
                SliceBudgetReason::TouchDownPreempt,
            ),
            TouchScrollPhase::ActiveDrag => (
                (self.config.active_drag_script_budget_ms * thermal_scale * contention_scale)
                    .min(1.5),
                0,
                true,
                SliceBudgetReason::ActiveDragProtected,
            ),
            TouchScrollPhase::InertialFling => (
                (self.config.fling_script_budget_ms * thermal_scale * contention_scale).min(2.0),
                self.config.scroll_max_images_per_tick.min(1),
                true,
                SliceBudgetReason::InertialFlingProtected,
            ),
            TouchScrollPhase::Cooldown => (
                self.config.cooldown_script_budget_ms * refresh_ratio * thermal_scale * contention_scale,
                2.min(self.config.idle_max_images_per_tick),
                true,
                SliceBudgetReason::CooldownGraceWindow,
            ),
        };

        if contention == ContentionSeverity::Severe {
            script_ms = script_ms.min(1.0);
            max_images = max_images.min(1);
            defer_layout = true;
            if self.phase == TouchScrollPhase::Idle {
                reason = SliceBudgetReason::LockContentionBackoff;
            }
        }

        // Check starvation guard so continuous drags/flings never deadlock loading.
        let mut starvation_override_active = false;
        if self.phase != TouchScrollPhase::Idle {
            let (script_starved, image_starved) = self.starvation.check_starvation(now_ns);
            if script_starved && script_ms < self.config.starvation.guaranteed_script_slice_ms {
                script_ms = self.config.starvation.guaranteed_script_slice_ms;
                starvation_override_active = true;
                reason = SliceBudgetReason::StarvationGuardProgress;
            }
            if image_starved && max_images < self.config.starvation.guaranteed_images_per_tick {
                max_images = self.config.starvation.guaranteed_images_per_tick;
                starvation_override_active = true;
                reason = SliceBudgetReason::StarvationGuardProgress;
            }
        }

        let allow_js_timers = script_ms >= 0.4;
        let allow_raf_callbacks = !matches!(self.phase, TouchScrollPhase::TouchDown);
        let allow_gc_incremental = self.phase == TouchScrollPhase::Idle
            && contention <= ContentionSeverity::Mild
            && thermal <= ThermalHeadroomTier::LightThrottling;

        if !allow_js_timers || max_images == 0 {
            self.starvation
                .record_deferral(now_ns, !allow_js_timers, max_images == 0);
        }

        let max_image_decode_bytes = match max_images {
            0 => 0,
            1 => 2 * 1024 * 1024,
            2..=3 => 6 * 1024 * 1024,
            _ => 16 * 1024 * 1024,
        };

        let lock_yield_threshold_us = match (self.phase, contention) {
            (TouchScrollPhase::ActiveDrag | TouchScrollPhase::TouchDown, _) => 400,
            (_, ContentionSeverity::Severe) => 350,
            (TouchScrollPhase::InertialFling, _) => 650,
            (TouchScrollPhase::Cooldown, _) => 1_000,
            (TouchScrollPhase::Idle, _) => 2_500,
        };

        let recommended_yield_interval_ms = match self.phase {
            TouchScrollPhase::TouchDown | TouchScrollPhase::ActiveDrag => {
                frame_ms.ceil().max(8.0) as u64
            }
            TouchScrollPhase::InertialFling => frame_ms.ceil().max(8.0) as u64,
            TouchScrollPhase::Cooldown => 20,
            TouchScrollPhase::Idle => 16,
        };

        TimerSliceBudget {
            max_script_budget_ms: sanitize_finite_f64(script_ms, 0.0).max(0.0),
            max_images_per_tick: max_images,
            defer_heavy_layout: defer_layout,
            cooldown_remaining_ms,
            allow_js_timers,
            allow_microtasks: true,
            allow_raf_callbacks,
            allow_gc_incremental,
            max_image_decode_bytes,
            recommended_yield_interval_ms,
            starvation_override_active,
            lock_yield_threshold_us,
            slice_reason: reason,
        }
    }

    /// Returns a reference to the underlying [`LockContentionTracker`].
    #[inline]
    pub const fn lock_tracker(&self) -> &LockContentionTracker {
        &self.lock_tracker
    }

    /// Returns a reference to the underlying [`StarvationGuardState`].
    #[inline]
    pub const fn starvation_guard(&self) -> &StarvationGuardState {
        &self.starvation
    }

    /// Returns cumulative gesture and fling counters `(gestures, flings)`.
    #[inline]
    pub const fn gesture_counters(&self) -> (u64, u64) {
        (self.total_gestures, self.total_flings)
    }

    /// Resets transient touch/fling/starvation state (e.g. on page navigation).
    pub fn reset(&mut self) {
        self.phase = TouchScrollPhase::Idle;
        self.active_pointers = 0;
        self.gesture_distance_px = 0.0;
        self.drag_vx_px_per_sec = 0.0;
        self.drag_vy_px_per_sec = 0.0;
        self.fling.stop();
        self.starvation.reset();
    }
}

// ============================================================================
// Section 3: CSS & Image Animation Restyle Coalescer
// ============================================================================

/// Bitmask of animated CSS properties on a track, used to separate
/// compositor-only properties (`transform`, `opacity`) from paint-only
/// properties (`color`, `box-shadow`) and layout-triggering geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AnimationPropertyMask(pub u32);

impl AnimationPropertyMask {
    /// No animated properties.
    pub const NONE: Self = Self(0);
    /// `transform`, `translate`, `rotate`, `scale`.
    pub const TRANSFORM: Self = Self(1 << 0);
    /// `opacity`.
    pub const OPACITY: Self = Self(1 << 1);
    /// `color`.
    pub const COLOR: Self = Self(1 << 2);
    /// `background-color`, `background-position`, `background-size`.
    pub const BACKGROUND: Self = Self(1 << 3);
    /// `border-color`, `outline-color`.
    pub const BORDER_COLOR: Self = Self(1 << 4);
    /// `box-shadow`, `text-shadow`.
    pub const SHADOW: Self = Self(1 << 5);
    /// `filter`, `backdrop-filter`.
    pub const FILTER: Self = Self(1 << 6);
    /// `clip-path`, `mask`.
    pub const CLIP_PATH: Self = Self(1 << 7);
    /// Layout geometry (`width`, `height`, `margin`, `padding`, `top`, `left`, `font-size`, etc.).
    pub const LAYOUT_GEOMETRY: Self = Self(1 << 8);
    /// SVG presentation attributes (`stroke-dashoffset`, `fill`, `d`).
    pub const SVG_ATTR: Self = Self(1 << 9);
    /// Scroll-linked timeline (`animation-timeline: scroll()` / `view()`).
    pub const SCROLL_LINKED: Self = Self(1 << 10);

    /// Combined mask of pure compositor properties.
    pub const COMPOSITOR_ONLY_BITS: u32 = Self::TRANSFORM.0 | Self::OPACITY.0;

    /// Combined mask of paint-only properties that do not alter box layout.
    pub const PAINT_ONLY_BITS: u32 = Self::COLOR.0
        | Self::BACKGROUND.0
        | Self::BORDER_COLOR.0
        | Self::SHADOW.0
        | Self::FILTER.0
        | Self::CLIP_PATH.0
        | Self::SVG_ATTR.0;

    /// Returns the bitwise union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` if `self` contains all bits in `other`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is present in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Classifies the highest-cost pipeline stage required by this property set.
    #[inline]
    pub const fn classify(self) -> AnimationPropertyClass {
        if (self.0 & Self::LAYOUT_GEOMETRY.0) != 0 {
            AnimationPropertyClass::LayoutGeometry
        } else if (self.0 & Self::PAINT_ONLY_BITS) != 0 {
            AnimationPropertyClass::PaintVisualOnly
        } else {
            AnimationPropertyClass::CompositorTransformOpacity
        }
    }
}

/// Pipeline cost class of an animated CSS property set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum AnimationPropertyClass {
    /// Only `transform` and/or `opacity` animate; layout tree is invariant and
    /// compositor-backed updates can skip full style/layout passes.
    #[default]
    CompositorTransformOpacity = 0,
    /// Visual-only paint properties (`color`, `background-color`, `box-shadow`,
    /// `filter`, SVG `stroke-dashoffset`); needs restyle + repaint, NOT relayout.
    PaintVisualOnly = 1,
    /// Geometry properties (`width`, `height`, `margin`, `top`, `left`, `font-size`);
    /// requires style + layout + repaint.
    LayoutGeometry = 2,
}

impl AnimationPropertyClass {
    /// Static string label for telemetry and diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompositorTransformOpacity => "compositor_transform_opacity",
            Self::PaintVisualOnly => "paint_visual_only",
            Self::LayoutGeometry => "layout_geometry",
        }
    }

    /// Returns `true` when updating this animation class requires layout.
    #[inline]
    pub const fn requires_relayout(self) -> bool {
        matches!(self, Self::LayoutGeometry)
    }

    /// Returns `true` when the animation is compositor-friendly.
    #[inline]
    pub const fn is_compositor_friendly(self) -> bool {
        matches!(self, Self::CompositorTransformOpacity)
    }
}

/// Snapshot of a CSS `@keyframes` animation or `transition` track tracked by
/// [`AnimationCoalescer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssAnimationTrackSnapshot {
    /// Unique track identifier within the document.
    pub track_id: u64,
    /// Target DOM node identifier.
    pub node_id: u64,
    /// Hash of the `@keyframes` or transition property name.
    pub name_hash: u64,
    /// Highest-cost property class animated by this track.
    pub property_class: AnimationPropertyClass,
    /// Exact bitmask of animated properties.
    pub property_mask: AnimationPropertyMask,
    /// Single-iteration duration in milliseconds (`0.0` for discrete/instant).
    pub duration_ms: f64,
    /// Start delay in milliseconds.
    pub delay_ms: f64,
    /// Iteration count (`f64::INFINITY` when `infinite` is true).
    pub iteration_count: f64,
    /// Whether this animation repeats infinitely (e.g. a loading spinner).
    pub infinite: bool,
    /// Current logical timeline position in milliseconds.
    pub current_time_ms: f64,
    /// Playback rate multiplier (`1.0` normal, negative for reverse).
    pub playback_rate: f64,
    /// Whether paused via CSS `animation-play-state: paused` or Web Animations `.pause()`.
    pub paused: bool,
    /// Whether finite iterations have finished.
    pub finished: bool,
    /// Whether the animated element is outside the viewport or occluded.
    pub offscreen_or_occluded: bool,
    /// Heuristic flag indicating an infinite loading spinner / throbber / skeleton pulse.
    pub is_loading_spinner: bool,
    /// Painted bounding box area in CSS px^2 (used to quantize sub-pixel motion).
    pub bounding_area_px: f32,
    /// Script mutation epoch (`currentTime = ...`, `pause()`, `play()`) when last updated.
    pub script_epoch: u64,
    /// Wall-clock animation sample timestamp (ms) when this track last rendered.
    pub last_sampled_ms: u64,
    /// Quantized visual step at `last_sampled_ms` to suppress no-op visual restyles.
    pub last_visual_quantized_step: i64,
}

impl CssAnimationTrackSnapshot {
    /// Creates a new active CSS animation track with sensible defaults.
    pub fn new(
        track_id: u64,
        node_id: u64,
        property_mask: AnimationPropertyMask,
        duration_ms: f64,
        infinite: bool,
    ) -> Self {
        let dur = sanitize_finite_f64(duration_ms, 0.0).max(0.0);
        let property_class = property_mask.classify();
        Self {
            track_id,
            node_id,
            name_hash: track_id ^ 0x9E37_79B9_7F4A_7C15,
            property_class,
            property_mask,
            duration_ms: dur,
            delay_ms: 0.0,
            iteration_count: if infinite { f64::INFINITY } else { 1.0 },
            infinite,
            current_time_ms: 0.0,
            playback_rate: 1.0,
            paused: false,
            finished: false,
            offscreen_or_occluded: false,
            is_loading_spinner: infinite && dur > 0.0 && dur <= 3_000.0,
            bounding_area_px: 2_304.0, // 48x48 default spinner box
            script_epoch: 0,
            last_sampled_ms: 0,
            last_visual_quantized_step: -1,
        }
    }

    /// Returns `true` if this track can still produce visual changes over time.
    #[inline]
    pub const fn is_active(&self) -> bool {
        !self.paused && !self.finished && self.duration_ms > 0.0
    }

    /// Computes normalized iteration progress `[0.0, 1.0]` at logical `sample_ms`.
    pub fn progress_at(&self, sample_ms: u64) -> f64 {
        if self.duration_ms <= 0.0 {
            return if self.finished { 1.0 } else { 0.0 };
        }
        let elapsed = (sample_ms as f64) * sanitize_finite_f64(self.playback_rate, 1.0)
            + sanitize_finite_f64(self.current_time_ms, 0.0)
            - sanitize_finite_f64(self.delay_ms, 0.0);
        if elapsed <= 0.0 {
            return 0.0;
        }
        if !self.infinite {
            let total = self.duration_ms * sanitize_finite_f64(self.iteration_count, 1.0).max(0.0);
            if elapsed >= total {
                return 1.0;
            }
        }
        (elapsed % self.duration_ms) / self.duration_ms
    }

    /// Quantizes visual animation progress into discrete visual steps so
    /// sub-pixel or invisible delta ticks (e.g. 0.1 ms apart) do not trigger
    /// redundant style/paint passes.
    pub fn quantized_visual_step(&self, sample_ms: u64, max_steps_per_cycle: u32) -> i64 {
        if self.finished {
            return i64::MAX;
        }
        let prog = self.progress_at(sample_ms);
        // Scale step resolution by visual footprint: tiny 24x24 spinners need fewer
        // discrete angular steps than a 400px hero transition.
        let area_factor = (sanitize_finite_f32(self.bounding_area_px, 2_304.0).sqrt() / 16.0)
            .clamp(1.0, 16.0);
        let steps = ((max_steps_per_cycle.max(8) as f64) * (area_factor as f64 / 4.0))
            .clamp(16.0, max_steps_per_cycle.max(16) as f64);
        (prog * steps).floor() as i64
    }
}

/// Animated image (`GIF`, `APNG`, `WebP`) playback state tracked for frame
/// coalescing without spinning the restyle loop between frame swaps.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimatedImageTrack {
    /// Unique image identifier in `NirvanaEngine::images`.
    pub image_id: u64,
    /// Key hash for diagnostics.
    pub key_hash: u64,
    /// Frame delays in milliseconds (clamped to >= 10 ms to match browser clamps).
    frame_delays_ms: Vec<u32>,
    /// Current displayed frame index (`0..frame_delays_ms.len()`).
    pub current_frame_idx: usize,
    /// Configured loop count (`0` = infinite, matching `AnimatedImage`).
    pub loop_count: u16,
    /// Completed loop count.
    pub loops_done: u32,
    /// Monotonic animation clock timestamp (ms) when the next frame swap is due.
    pub next_swap_ms: u64,
    /// Whether finite loop playback has finished.
    pub finished: bool,
    /// Whether the image is currently visible within or near the viewport.
    pub visible_in_viewport: bool,
    /// Rendered area in CSS px^2.
    pub pixel_area: f32,
    /// Last wall-clock timestamp (ms) when a frame was actually swapped.
    pub last_swapped_ms: u64,
}

impl AnimatedImageTrack {
    /// Creates a validated animated image track.
    pub fn new(
        image_id: u64,
        frame_delays_ms: Vec<u32>,
        loop_count: u16,
        start_ms: u64,
        visible_in_viewport: bool,
    ) -> Result<Self, SchedulerError> {
        if frame_delays_ms.is_empty() {
            return Err(SchedulerError::InvalidAnimatedImageSpec {
                frame_count: 0,
                delay_count: 0,
            });
        }
        // Standard browser clamp: < 10 ms delays (e.g. malformed 0 ms GIFs) clamp to 100 ms
        // per HTML/Chromium convention, avoiding 1000fps busy loops.
        let normalized: Vec<u32> = frame_delays_ms
            .into_iter()
            .map(|d| if d < 10 { 100 } else { d })
            .collect();
        let first_delay = u64::from(normalized[0]);
        Ok(Self {
            image_id,
            key_hash: image_id.wrapping_mul(0x517C_C1B7_2722_0A95),
            frame_delays_ms: normalized,
            current_frame_idx: 0,
            loop_count,
            loops_done: 0,
            next_swap_ms: start_ms.saturating_add(first_delay),
            finished: false,
            visible_in_viewport,
            pixel_area: 10_000.0,
            last_swapped_ms: start_ms,
        })
    }

    /// Returns total number of decoded frames in this animated image.
    #[inline]
    pub fn frame_count(&self) -> usize {
        self.frame_delays_ms.len()
    }

    /// Returns the delay (ms) of the currently displayed frame.
    #[inline]
    pub fn current_frame_delay_ms(&self) -> u32 {
        self.frame_delays_ms
            .get(self.current_frame_idx)
            .copied()
            .unwrap_or(100)
    }

    /// Returns the total duration of one full animation loop in milliseconds.
    pub fn total_cycle_duration_ms(&self) -> u64 {
        self.frame_delays_ms.iter().map(|&d| u64::from(d)).sum()
    }

    /// Advances the image frame schedule to `now_ms`, coalescing any intermediate
    /// frames skipped during a lag spike or offscreen suspension.
    ///
    /// Returns `(swapped, skipped_intermediate_frames)`.
    pub fn advance_to(&mut self, now_ms: u64) -> (bool, u64) {
        if self.finished || self.frame_delays_ms.len() <= 1 || now_ms < self.next_swap_ms {
            return (false, 0);
        }

        let cycle_ms = self.total_cycle_duration_ms().max(1);
        let mut steps_taken: u64 = 0;

        // If the tab resumed after a long idle (e.g., > 2 full cycles behind), fast-forward
        // whole cycles analytically instead of spinning in a loop!
        let behind_ms = now_ms.saturating_sub(self.next_swap_ms);
        if behind_ms > cycle_ms.saturating_mul(2) {
            let full_cycles = behind_ms / cycle_ms;
            if self.loop_count != 0 {
                let remaining_loops = u64::from(self.loop_count).saturating_sub(u64::from(self.loops_done));
                if full_cycles >= remaining_loops {
                    self.loops_done = u32::from(self.loop_count);
                    self.current_frame_idx = self.frame_delays_ms.len() - 1;
                    self.finished = true;
                    self.last_swapped_ms = now_ms;
                    return (true, full_cycles * (self.frame_delays_ms.len() as u64));
                }
            }
            self.loops_done = self.loops_done.saturating_add(full_cycles.min(u32::MAX as u64) as u32);
            self.next_swap_ms = self.next_swap_ms.saturating_add(full_cycles.saturating_mul(cycle_ms));
            steps_taken = steps_taken.saturating_add(
                full_cycles.saturating_mul(self.frame_delays_ms.len() as u64),
            );
        }

        let start_idx = self.current_frame_idx;
        let mut local_advances: u64 = 0;
        while !self.finished && now_ms >= self.next_swap_ms {
            let next_idx = self.current_frame_idx + 1;
            if next_idx >= self.frame_delays_ms.len() {
                if self.loop_count != 0 && self.loops_done + 1 >= u32::from(self.loop_count) {
                    self.finished = true;
                    break;
                }
                self.loops_done = self.loops_done.saturating_add(1);
                self.current_frame_idx = 0;
            } else {
                self.current_frame_idx = next_idx;
            }
            let delay = u64::from(self.frame_delays_ms[self.current_frame_idx]);
            self.next_swap_ms = self.next_swap_ms.saturating_add(delay);
            local_advances = local_advances.saturating_add(1);
            // Safety guard against pathological specs.
            if local_advances > 10_000 {
                break;
            }
        }

        let swapped = self.current_frame_idx != start_idx || self.finished || local_advances > 0;
        if swapped {
            self.last_swapped_ms = now_ms;
        }
        let coalesced = steps_taken.saturating_add(local_advances.saturating_sub(1));
        (swapped, coalesced)
    }
}

/// Policy knobs controlling how aggressively [`AnimationCoalescer`] throttles
/// and coalesces CSS animations, loading spinners, and animated images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimationCoalescePolicy {
    /// Minimum restyle interval (ms) during idle foreground playback (e.g. 16 ms).
    pub min_restyle_interval_idle_ms: u64,
    /// Minimum restyle interval (ms) during active scroll/fling for non-scroll-linked tracks.
    pub min_restyle_interval_scroll_ms: u64,
    /// Minimum restyle interval (ms) for infinite loading spinners under load/scroll.
    pub spinner_throttle_interval_ms: u64,
    /// Polling interval (ms) when all active animations are offscreen/occluded.
    pub offscreen_poll_interval_ms: u64,
    /// Restyle+relayout cost (ms) above which adaptive exponential backoff activates.
    pub heavy_restyle_backoff_threshold_ms: f64,
    /// Maximum adaptive restyle backoff interval (ms).
    pub max_backoff_interval_ms: u64,
    /// Maximum discrete visual quantization steps per cycle for CSS tracks.
    pub visual_quantization_steps: u32,
    /// Whether offscreen animations can be sampled logically without repainting.
    pub suppress_offscreen_repaints: bool,
    /// Whether script epoch changes (`seek`/`pause`) force an immediate tick.
    pub respect_script_epoch_immediately: bool,
}

impl Default for AnimationCoalescePolicy {
    fn default() -> Self {
        Self {
            min_restyle_interval_idle_ms: DEFAULT_ANIMATION_IDLE_INTERVAL_MS,
            min_restyle_interval_scroll_ms: DEFAULT_ANIMATION_SCROLL_INTERVAL_MS,
            spinner_throttle_interval_ms: 48,
            offscreen_poll_interval_ms: DEFAULT_ANIMATION_OFFSCREEN_INTERVAL_MS,
            heavy_restyle_backoff_threshold_ms: 5.5,
            max_backoff_interval_ms: MAX_ANIMATION_BACKOFF_INTERVAL_MS,
            visual_quantization_steps: 120,
            suppress_offscreen_repaints: true,
            respect_script_epoch_immediately: true,
        }
    }
}

/// Adaptive backoff controller reacting to expensive restyle/relayout passes.
#[derive(Debug, Clone)]
pub struct AnimationBackoffController {
    restyle_cost_ewma_ms: f64,
    relayout_cost_ewma_ms: f64,
    backoff_level: u8,
    consecutive_heavy_passes: u32,
    consecutive_fast_passes: u32,
    threshold_ms: f64,
    max_interval_ms: u64,
}

impl Default for AnimationBackoffController {
    fn default() -> Self {
        Self::new(5.5, MAX_ANIMATION_BACKOFF_INTERVAL_MS)
    }
}

impl AnimationBackoffController {
    /// Creates a new backoff controller with a restyle+relayout threshold (ms).
    pub fn new(threshold_ms: f64, max_interval_ms: u64) -> Self {
        Self {
            restyle_cost_ewma_ms: 0.0,
            relayout_cost_ewma_ms: 0.0,
            backoff_level: 0,
            consecutive_heavy_passes: 0,
            consecutive_fast_passes: 0,
            threshold_ms: sanitize_finite_f64(threshold_ms, 5.5).max(0.5),
            max_interval_ms: max_interval_ms.max(16),
        }
    }

    /// Updates smoothed restyle and relayout cost estimates and adjusts backoff level.
    pub fn record_pass_cost(&mut self, restyle_ms: f64, relayout_ms: f64) {
        let r_style = sanitize_finite_f64(restyle_ms, 0.0).max(0.0);
        let r_layout = sanitize_finite_f64(relayout_ms, 0.0).max(0.0);
        let total = r_style + r_layout;

        if self.restyle_cost_ewma_ms == 0.0 && self.relayout_cost_ewma_ms == 0.0 {
            self.restyle_cost_ewma_ms = r_style;
            self.relayout_cost_ewma_ms = r_layout;
        } else {
            let alpha = if total > (self.restyle_cost_ewma_ms + self.relayout_cost_ewma_ms) {
                0.45
            } else {
                0.15
            };
            self.restyle_cost_ewma_ms += alpha * (r_style - self.restyle_cost_ewma_ms);
            self.relayout_cost_ewma_ms += alpha * (r_layout - self.relayout_cost_ewma_ms);
        }

        let smoothed_total = self.restyle_cost_ewma_ms + self.relayout_cost_ewma_ms;
        if total >= self.threshold_ms || smoothed_total >= self.threshold_ms {
            self.consecutive_heavy_passes = self.consecutive_heavy_passes.saturating_add(1);
            self.consecutive_fast_passes = 0;
            if self.consecutive_heavy_passes >= 2 && self.backoff_level < 4 {
                self.backoff_level += 1;
                self.consecutive_heavy_passes = 0;
            }
        } else if smoothed_total <= self.threshold_ms * 0.65 {
            self.consecutive_fast_passes = self.consecutive_fast_passes.saturating_add(1);
            self.consecutive_heavy_passes = 0;
            if self.consecutive_fast_passes >= 4 && self.backoff_level > 0 {
                self.backoff_level -= 1;
                self.consecutive_fast_passes = 0;
            }
        }
    }

    /// Returns the current backoff level (`0` = no backoff, `4` = max backoff).
    #[inline]
    pub const fn backoff_level(&self) -> u8 {
        self.backoff_level
    }

    /// Computes effective restyle interval (ms) starting from `base_interval_ms`.
    pub fn effective_interval_ms(&self, base_interval_ms: u64) -> u64 {
        let base = base_interval_ms.max(8);
        let mult = 1u64 << (self.backoff_level.min(4) as u32);
        base.saturating_mul(mult).min(self.max_interval_ms.max(base))
    }

    /// Returns `(restyle_ewma_ms, relayout_ewma_ms)`.
    #[inline]
    pub const fn smoothed_costs_ms(&self) -> (f64, f64) {
        (self.restyle_cost_ewma_ms, self.relayout_cost_ewma_ms)
    }

    /// Resets backoff state (e.g. on navigation).
    pub fn reset(&mut self) {
        self.restyle_cost_ewma_ms = 0.0;
        self.relayout_cost_ewma_ms = 0.0;
        self.backoff_level = 0;
        self.consecutive_heavy_passes = 0;
        self.consecutive_fast_passes = 0;
    }
}

/// Primary reason explaining an [`AnimationTickDecision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AnimationTickReason {
    /// No active CSS or image animations exist on the page.
    #[default]
    NoActiveAnimations,
    /// Coalesced tick: elapsed interval too short or no quantized visual change.
    CoalescedNoVisualDelta,
    /// All active animations are offscreen/occluded; repaint suppressed.
    OffscreenSuppressed,
    /// Script modified an animation (`currentTime = ...` / `pause()`), forcing immediate sync.
    ScriptEpochInvalidated,
    /// Only compositor-friendly `transform`/`opacity` tracks advanced.
    CompositorTrackAdvanced,
    /// Paint-visual or layout CSS track crossed visual threshold.
    CssRestyleDue,
    /// One or more animated images crossed frame swap timestamp.
    AnimatedImageSwapped,
    /// Both CSS restyle and animated image swap occurred on this tick.
    CssAndImageDue,
}

impl AnimationTickReason {
    /// Static string label for JSON telemetry.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoActiveAnimations => "no_active_animations",
            Self::CoalescedNoVisualDelta => "coalesced_no_visual_delta",
            Self::OffscreenSuppressed => "offscreen_suppressed",
            Self::ScriptEpochInvalidated => "script_epoch_invalidated",
            Self::CompositorTrackAdvanced => "compositor_track_advanced",
            Self::CssRestyleDue => "css_restyle_due",
            Self::AnimatedImageSwapped => "animated_image_swapped",
            Self::CssAndImageDue => "css_and_image_due",
        }
    }
}

/// Complete scheduling decision returned by [`AnimationCoalescer::plan_animation_tick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationTickDecision {
    /// Logical animation timeline clock (ms) to advance/sample up to.
    pub advance_sample_to_ms: u64,
    /// Whether `NirvanaEngine` must execute a CSS style recalculation pass.
    pub needs_restyle: bool,
    /// Whether the page framebuffer needs repainting (image swap, paint delta, or restyle).
    pub needs_repaint: bool,
    /// Number of animated image frames swapped during this tick.
    pub images_swapped: usize,
    /// Cumulative number of intermediate ticks/frames coalesced so far.
    pub coalesced_skipped_ticks: u64,
    /// Recommended delay (ms) until the next animation poll is needed.
    pub recommended_next_poll_ms: u64,
    /// Whether layout geometry properties changed and relayout is needed.
    pub needs_relayout: bool,
    /// `true` when all due CSS tracks are pure `transform`/`opacity` compositor tracks.
    pub compositor_only_update: bool,
    /// Track IDs of CSS animations due for sampling on this tick.
    pub due_css_track_ids: Vec<u64>,
    /// Image IDs of animated images that swapped frames on this tick.
    pub due_image_ids: Vec<u64>,
    /// Effective restyle interval (ms) after scroll/spinner/thermal/backoff adjustments.
    pub effective_restyle_interval_ms: u64,
    /// Current adaptive backoff level (`0..=4`).
    pub backoff_level: u8,
    /// Whether an explicit script epoch bump forced immediate restyle.
    pub script_epoch_forced: bool,
    /// Primary decision reason.
    pub reason: AnimationTickReason,
}

impl Default for AnimationTickDecision {
    fn default() -> Self {
        Self {
            advance_sample_to_ms: 0,
            needs_restyle: false,
            needs_repaint: false,
            images_swapped: 0,
            coalesced_skipped_ticks: 0,
            recommended_next_poll_ms: 1_000,
            needs_relayout: false,
            compositor_only_update: false,
            due_css_track_ids: Vec::new(),
            due_image_ids: Vec::new(),
            effective_restyle_interval_ms: DEFAULT_ANIMATION_IDLE_INTERVAL_MS,
            backoff_level: 0,
            script_epoch_forced: false,
            reason: AnimationTickReason::NoActiveAnimations,
        }
    }
}

/// Coalesces CSS `@keyframes`/transition restyles and animated image frame swaps,
/// eliminating redundant per-frame restyle storms from loading spinners while
/// keeping script `seek`/`pause` epochs and compositor-only animations crisp.
#[derive(Debug, Clone)]
pub struct AnimationCoalescer {
    policy: AnimationCoalescePolicy,
    css_tracks: BTreeMap<u64, CssAnimationTrackSnapshot>,
    image_tracks: BTreeMap<u64, AnimatedImageTrack>,
    backoff: AnimationBackoffController,
    current_script_epoch: u64,
    last_observed_script_epoch: u64,
    last_restyle_ms: u64,
    last_repaint_ms: u64,
    has_ever_restyled: bool,
    total_ticks_evaluated: u64,
    total_restyles_dispatched: u64,
    total_restyles_avoided: u64,
    total_repaints_dispatched: u64,
    total_repaints_avoided: u64,
    total_coalesced_skipped_ticks: u64,
}

impl Default for AnimationCoalescer {
    fn default() -> Self {
        Self::new(AnimationCoalescePolicy::default())
    }
}

impl AnimationCoalescer {
    /// Creates a new coalescer with the given [`AnimationCoalescePolicy`].
    pub fn new(policy: AnimationCoalescePolicy) -> Self {
        let backoff = AnimationBackoffController::new(
            policy.heavy_restyle_backoff_threshold_ms,
            policy.max_backoff_interval_ms,
        );
        Self {
            policy,
            css_tracks: BTreeMap::new(),
            image_tracks: BTreeMap::new(),
            backoff,
            current_script_epoch: 0,
            last_observed_script_epoch: 0,
            last_restyle_ms: 0,
            last_repaint_ms: 0,
            has_ever_restyled: false,
            total_ticks_evaluated: 0,
            total_restyles_dispatched: 0,
            total_restyles_avoided: 0,
            total_repaints_dispatched: 0,
            total_repaints_avoided: 0,
            total_coalesced_skipped_ticks: 0,
        }
    }

    /// Registers or updates a CSS animation/transition track.
    pub fn upsert_css_track(&mut self, track: CssAnimationTrackSnapshot) {
        self.css_tracks.insert(track.track_id, track);
    }

    /// Removes a CSS animation track (e.g. DOM node removed or animation cancelled).
    pub fn remove_css_track(&mut self, track_id: u64) -> bool {
        self.css_tracks.remove(&track_id).is_some()
    }

    /// Registers or updates an animated image track.
    pub fn upsert_image_track(&mut self, track: AnimatedImageTrack) {
        self.image_tracks.insert(track.image_id, track);
    }

    /// Removes an animated image track.
    pub fn remove_image_track(&mut self, image_id: u64) -> bool {
        self.image_tracks.remove(&image_id).is_some()
    }

    /// Marks script mutation epoch bumped (e.g. `animation.currentTime = ...` or `pause()`),
    /// ensuring the very next tick restyles immediately so `getAnimations()` sees fresh values.
    pub fn notify_script_epoch_bump(&mut self, new_epoch: u64) {
        if new_epoch > self.current_script_epoch {
            self.current_script_epoch = new_epoch;
        } else {
            self.current_script_epoch = self.current_script_epoch.saturating_add(1);
        }
    }

    /// Records the observed restyle and relayout duration (ms) to drive adaptive backoff.
    pub fn record_restyle_relayout_cost(&mut self, restyle_ms: f64, relayout_ms: f64) {
        self.backoff.record_pass_cost(restyle_ms, relayout_ms);
    }

    /// Returns `true` if any CSS or animated image track is currently active.
    pub fn has_active_animations(&self) -> bool {
        self.css_tracks.values().any(CssAnimationTrackSnapshot::is_active)
            || self.image_tracks.values().any(|img| !img.finished && img.frame_count() > 1)
    }

    /// Computes the target restyle interval (ms) given current scroll phase,
    /// refresh rate, thermal headroom, active track classes, and cost backoff.
    pub fn plan_restyle_interval_ms(
        &self,
        scroll_phase: TouchScrollPhase,
        refresh: DisplayRefreshSpec,
        thermal: ThermalHeadroomTier,
    ) -> u64 {
        let active_tracks: Vec<&CssAnimationTrackSnapshot> = self
            .css_tracks
            .values()
            .filter(|t| t.is_active())
            .collect();
        if active_tracks.is_empty() {
            return self.policy.offscreen_poll_interval_ms;
        }

        let all_offscreen = active_tracks.iter().all(|t| t.offscreen_or_occluded);
        if all_offscreen && self.policy.suppress_offscreen_repaints {
            return self.policy.offscreen_poll_interval_ms;
        }

        let all_spinners = active_tracks.iter().all(|t| t.is_loading_spinner);
        let has_scroll_linked = active_tracks
            .iter()
            .any(|t| t.property_mask.intersects(AnimationPropertyMask::SCROLL_LINKED));

        let display_base_ms = refresh.nominal_period_ms().round().max(7.0) as u64;
        let mut base = self.policy.min_restyle_interval_idle_ms.max(display_base_ms);

        if scroll_phase.is_active_scroll_or_touch() && !has_scroll_linked {
            base = base.max(self.policy.min_restyle_interval_scroll_ms);
        } else if all_spinners && (scroll_phase.requires_scroll_protection() || self.backoff.backoff_level() > 0) {
            base = base.max(self.policy.spinner_throttle_interval_ms);
        }

        base = base.saturating_mul(thermal.animation_rate_divisor());
        self.backoff.effective_interval_ms(base)
    }

    /// Lightweight predicate answering whether `advance_animations` / restyle
    /// actually needs to repaint at `now_ms` (without mutating counters beyond
    /// evaluating track readiness).
    pub fn should_repaint_animation_tick(
        &self,
        now_ms: u64,
        scroll_phase: TouchScrollPhase,
        refresh: DisplayRefreshSpec,
        thermal: ThermalHeadroomTier,
    ) -> bool {
        if self.policy.respect_script_epoch_immediately
            && self.current_script_epoch != self.last_observed_script_epoch
        {
            return true;
        }

        let any_image_due = self.image_tracks.values().any(|img| {
            !img.finished
                && img.frame_count() > 1
                && now_ms >= img.next_swap_ms
                && (img.visible_in_viewport || !self.policy.suppress_offscreen_repaints)
        });
        if any_image_due {
            return true;
        }

        let interval = self.plan_restyle_interval_ms(scroll_phase, refresh, thermal);
        if self.has_ever_restyled && now_ms.saturating_sub(self.last_restyle_ms) < interval {
            return false;
        }

        self.css_tracks.values().any(|track| {
            if !track.is_active() {
                return false;
            }
            if track.offscreen_or_occluded && self.policy.suppress_offscreen_repaints {
                return false;
            }
            let q_step = track.quantized_visual_step(now_ms, self.policy.visual_quantization_steps);
            q_step != track.last_visual_quantized_step
        })
    }

    /// Evaluates all CSS and animated image tracks at `now_ms`, advancing image
    /// frame schedules and deciding precisely whether restyle, relayout, and/or
    /// repaint are required.
    pub fn plan_animation_tick(
        &mut self,
        now_ms: u64,
        scroll_phase: TouchScrollPhase,
        refresh: DisplayRefreshSpec,
        thermal: ThermalHeadroomTier,
    ) -> AnimationTickDecision {
        self.total_ticks_evaluated = self.total_ticks_evaluated.saturating_add(1);

        let script_epoch_forced = self.policy.respect_script_epoch_immediately
            && self.current_script_epoch != self.last_observed_script_epoch;
        let effective_interval = self.plan_restyle_interval_ms(scroll_phase, refresh, thermal);

        // 1. Evaluate animated image tracks first (advance logical schedule cleanly).
        let mut images_swapped: usize = 0;
        let mut due_image_ids: Vec<u64> = Vec::new();
        let mut image_repaint_needed = false;
        let mut next_image_poll_ms: Option<u64> = None;

        for img in self.image_tracks.values_mut() {
            if img.finished || img.frame_count() <= 1 {
                continue;
            }
            if !img.visible_in_viewport && self.policy.suppress_offscreen_repaints {
                // Coalesce offscreen image swaps without forcing a viewport repaint.
                if now_ms >= img.next_swap_ms {
                    let (_, skipped) = img.advance_to(now_ms);
                    self.total_coalesced_skipped_ticks =
                        self.total_coalesced_skipped_ticks.saturating_add(skipped + 1);
                }
                continue;
            }
            let (swapped, skipped) = img.advance_to(now_ms);
            self.total_coalesced_skipped_ticks =
                self.total_coalesced_skipped_ticks.saturating_add(skipped);
            if swapped {
                images_swapped += 1;
                due_image_ids.push(img.image_id);
                image_repaint_needed = true;
            }
            if !img.finished {
                let wait = img.next_swap_ms.saturating_sub(now_ms).max(4);
                next_image_poll_ms = Some(next_image_poll_ms.map_or(wait, |cur| cur.min(wait)));
            }
        }

        // 2. Evaluate CSS tracks against effective restyle interval and quantized visual delta.
        let active_css_count = self.css_tracks.values().filter(|t| t.is_active()).count();
        let interval_elapsed =
            !self.has_ever_restyled || now_ms.saturating_sub(self.last_restyle_ms) >= effective_interval;

        let mut due_css_track_ids: Vec<u64> = Vec::new();
        let mut any_visible_css_active = false;
        let mut any_layout_dirty = false;
        let mut any_paint_dirty = false;
        let mut any_compositor_due = false;

        if script_epoch_forced || interval_elapsed {
            for track in self.css_tracks.values_mut() {
                if !track.is_active() {
                    continue;
                }
                if track.offscreen_or_occluded && self.policy.suppress_offscreen_repaints {
                    track.last_sampled_ms = now_ms;
                    continue;
                }
                any_visible_css_active = true;
                let q_step = track.quantized_visual_step(now_ms, self.policy.visual_quantization_steps);
                let visual_changed = script_epoch_forced || q_step != track.last_visual_quantized_step;
                if visual_changed {
                    track.last_sampled_ms = now_ms;
                    track.last_visual_quantized_step = q_step;
                    due_css_track_ids.push(track.track_id);
                    match track.property_class {
                        AnimationPropertyClass::LayoutGeometry => any_layout_dirty = true,
                        AnimationPropertyClass::PaintVisualOnly => any_paint_dirty = true,
                        AnimationPropertyClass::CompositorTransformOpacity => {
                            any_compositor_due = true;
                        }
                    }
                }
            }
        } else {
            any_visible_css_active = self
                .css_tracks
                .values()
                .any(|t| t.is_active() && !(t.offscreen_or_occluded && self.policy.suppress_offscreen_repaints));
        }

        let css_due = !due_css_track_ids.is_empty();
        // Compositor-only animations (`transform`/`opacity`) can skip full DOM restyle
        // when no paint/layout track or script epoch forced it.
        let needs_restyle =
            script_epoch_forced || (css_due && (any_layout_dirty || any_paint_dirty || !self.has_ever_restyled));
        let compositor_only_update = css_due && !any_layout_dirty && !any_paint_dirty && any_compositor_due;
        let needs_relayout = any_layout_dirty;
        let needs_repaint = image_repaint_needed || needs_restyle || compositor_only_update;

        if needs_restyle {
            self.last_restyle_ms = now_ms;
            self.has_ever_restyled = true;
            self.total_restyles_dispatched = self.total_restyles_dispatched.saturating_add(1);
        } else if active_css_count > 0 {
            self.total_restyles_avoided = self.total_restyles_avoided.saturating_add(1);
            if !css_due && !image_repaint_needed {
                self.total_coalesced_skipped_ticks = self.total_coalesced_skipped_ticks.saturating_add(1);
            }
        }

        if needs_repaint {
            self.last_repaint_ms = now_ms;
            self.total_repaints_dispatched = self.total_repaints_dispatched.saturating_add(1);
        } else if self.has_active_animations() {
            self.total_repaints_avoided = self.total_repaints_avoided.saturating_add(1);
        }

        if script_epoch_forced {
            self.last_observed_script_epoch = self.current_script_epoch;
        }

        let reason = if !self.has_active_animations() && !needs_repaint {
            AnimationTickReason::NoActiveAnimations
        } else if script_epoch_forced {
            AnimationTickReason::ScriptEpochInvalidated
        } else if css_due && image_repaint_needed {
            AnimationTickReason::CssAndImageDue
        } else if image_repaint_needed {
            AnimationTickReason::AnimatedImageSwapped
        } else if compositor_only_update && !needs_restyle {
            AnimationTickReason::CompositorTrackAdvanced
        } else if needs_restyle {
            AnimationTickReason::CssRestyleDue
        } else if active_css_count > 0 && !any_visible_css_active {
            AnimationTickReason::OffscreenSuppressed
        } else {
            AnimationTickReason::CoalescedNoVisualDelta
        };

        let css_poll_ms = if any_visible_css_active {
            let elapsed_since_restyle = now_ms.saturating_sub(self.last_restyle_ms);
            if needs_restyle || compositor_only_update {
                effective_interval
            } else {
                effective_interval.saturating_sub(elapsed_since_restyle).max(4)
            }
        } else if active_css_count > 0 {
            self.policy.offscreen_poll_interval_ms
        } else {
            1_000
        };

        let recommended_next_poll_ms = match next_image_poll_ms {
            Some(img_wait) => css_poll_ms.min(img_wait),
            None => css_poll_ms,
        };

        AnimationTickDecision {
            advance_sample_to_ms: now_ms,
            needs_restyle,
            needs_repaint,
            images_swapped,
            coalesced_skipped_ticks: self.total_coalesced_skipped_ticks,
            recommended_next_poll_ms,
            needs_relayout,
            compositor_only_update,
            due_css_track_ids,
            due_image_ids,
            effective_restyle_interval_ms: effective_interval,
            backoff_level: self.backoff.backoff_level(),
            script_epoch_forced,
            reason,
        }
    }

    /// Returns `(restyles_dispatched, restyles_avoided, repaints_dispatched, repaints_avoided)`.
    #[inline]
    pub const fn savings_counters(&self) -> (u64, u64, u64, u64) {
        (
            self.total_restyles_dispatched,
            self.total_restyles_avoided,
            self.total_repaints_dispatched,
            self.total_repaints_avoided,
        )
    }

    /// Returns restyle savings ratio in `[0.0, 100.0]` percent.
    pub fn restyle_savings_pct(&self) -> f64 {
        let total = self.total_restyles_dispatched.saturating_add(self.total_restyles_avoided);
        if total == 0 {
            0.0
        } else {
            (self.total_restyles_avoided as f64 / total as f64) * 100.0
        }
    }

    /// Returns repaint savings ratio in `[0.0, 100.0]` percent.
    pub fn repaint_savings_pct(&self) -> f64 {
        let total = self.total_repaints_dispatched.saturating_add(self.total_repaints_avoided);
        if total == 0 {
            0.0
        } else {
            (self.total_repaints_avoided as f64 / total as f64) * 100.0
        }
    }

    /// Returns active CSS track count and animated image track count.
    #[inline]
    pub fn track_counts(&self) -> (usize, usize) {
        (self.css_tracks.len(), self.image_tracks.len())
    }

    /// Returns the current backoff level (`0..=4`).
    #[inline]
    pub const fn backoff_level(&self) -> u8 {
        self.backoff.backoff_level()
    }

    /// Clears all tracks and resets statistics (e.g. on page navigation).
    pub fn reset(&mut self) {
        self.css_tracks.clear();
        self.image_tracks.clear();
        self.backoff.reset();
        self.current_script_epoch = 0;
        self.last_observed_script_epoch = 0;
        self.last_restyle_ms = 0;
        self.last_repaint_ms = 0;
        self.has_ever_restyled = false;
    }
}

// ============================================================================
// Section 4: Loading Burst & Progressive Paint Coalescer
// ============================================================================

/// Progressive document load lifecycle stage driving invalidation batching
/// and coalesce window sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum LoadBurstStage {
    /// Navigation headers committed; waiting for initial HTML/CSS bytes.
    #[default]
    NavigationCommit = 0,
    /// Render-blocking stylesheets are arriving/parsing.
    CriticalCss = 1,
    /// Initial DOM + critical CSS ready; flush first contentful paint promptly.
    InitialDomPaint = 2,
    /// Draining deferred/async scripts and initial hydration mutations.
    ScriptDrain = 3,
    /// Late webfont files arriving (`font-display: swap` / fallback swaps).
    LateFonts = 4,
    /// Lazy/below-the-fold images streaming in over hundreds of milliseconds.
    LazyImages = 5,
    /// Page load settled; steady-state interactive browsing.
    Settled = 6,
}

impl LoadBurstStage {
    /// Static string identifier for diagnostics and JSON output.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NavigationCommit => "navigation_commit",
            Self::CriticalCss => "critical_css",
            Self::InitialDomPaint => "initial_dom_paint",
            Self::ScriptDrain => "script_drain",
            Self::LateFonts => "late_fonts",
            Self::LazyImages => "lazy_images",
            Self::Settled => "settled",
        }
    }

    /// Returns `true` when first paint latency is critical and small batches
    /// should flush quickly rather than waiting for large coalesce windows.
    #[inline]
    pub const fn is_critical_paint_stage(self) -> bool {
        matches!(self, Self::InitialDomPaint | Self::CriticalCss)
    }

    /// Returns `true` when aggressive batching is safe and avoids relayout storms.
    #[inline]
    pub const fn allows_aggressive_coalescing(self) -> bool {
        matches!(self, Self::ScriptDrain | Self::LateFonts | Self::LazyImages)
    }

    /// Default coalesce window (ms) for this load stage when idle.
    #[inline]
    pub const fn default_coalesce_window_ms(self) -> u64 {
        match self {
            Self::NavigationCommit => 16,
            Self::CriticalCss => 24,
            Self::InitialDomPaint => 16,
            Self::ScriptDrain => 48,
            Self::LateFonts => 56,
            Self::LazyImages => 64,
            Self::Settled => 16,
        }
    }

    /// Maximum time (ms) a pending visible invalidation may be deferred before
    /// progressive paint forces a flush.
    #[inline]
    pub const fn max_defer_ceiling_ms(self) -> u64 {
        match self {
            Self::NavigationCommit | Self::InitialDomPaint => 32,
            Self::CriticalCss => 48,
            Self::ScriptDrain => 110,
            Self::LateFonts => 120,
            Self::LazyImages => 140,
            Self::Settled => 64,
        }
    }

    /// Returns the typical next stage in a normal page load progression.
    #[inline]
    pub const fn next_expected_stage(self) -> Self {
        match self {
            Self::NavigationCommit => Self::CriticalCss,
            Self::CriticalCss => Self::InitialDomPaint,
            Self::InitialDomPaint => Self::ScriptDrain,
            Self::ScriptDrain => Self::LateFonts,
            Self::LateFonts => Self::LazyImages,
            Self::LazyImages | Self::Settled => Self::Settled,
        }
    }
}

/// Priority tier of an incoming loading invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum LoadingInvalidationPriority {
    /// Background/offscreen lazy resource.
    LowLazy = 0,
    /// Standard subresource or DOM mutation.
    #[default]
    Normal = 1,
    /// Above-the-fold hero image, critical CSS, or visible webfont swap.
    CriticalAboveFold = 2,
}

/// Specific invalidation event generated by background fetch/decode/DOM work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoadingInvalidationKind {
    /// A decoded image arrived from the worker pool (`image_inbox`).
    ImageDecoded {
        /// Unique image identifier.
        image_id: u64,
        /// Decoded RGBA byte size.
        decoded_bytes: usize,
        /// Whether the image box intersects the current viewport.
        above_the_fold: bool,
        /// Whether intrinsic dimensions changed (requiring layout).
        intrinsic_size_changed: bool,
    },
    /// A stylesheet finished parsing and attached to the cascade.
    StylesheetApplied {
        /// Stylesheet identifier.
        sheet_id: u64,
        /// Number of CSS rules in the sheet.
        rule_count: usize,
        /// Whether rules match elements in the viewport.
        affects_above_fold: bool,
    },
    /// A batch of DOM mutations accumulated from parser or JS.
    DomMutationBurst {
        /// Number of mutated nodes.
        node_count: usize,
        /// Whether layout geometry may be affected.
        affects_layout: bool,
    },
    /// A `@font-face` webfont finished decoding and swapped in.
    WebFontLoaded {
        /// Font family hash.
        family_hash: u64,
        /// Whether visible text nodes use this font.
        visible_text_affected: bool,
    },
    /// JS mutated inline styles or classes on nodes.
    ScriptStyleDirty {
        /// Dirty node count.
        dirty_nodes: usize,
        /// Whether layout geometry properties were touched.
        affects_layout: bool,
    },
}

impl LoadingInvalidationKind {
    /// Infers default priority from the invalidation payload.
    pub const fn default_priority(&self) -> LoadingInvalidationPriority {
        match *self {
            Self::ImageDecoded { above_the_fold, .. } => {
                if above_the_fold {
                    LoadingInvalidationPriority::CriticalAboveFold
                } else {
                    LoadingInvalidationPriority::LowLazy
                }
            }
            Self::StylesheetApplied { affects_above_fold, .. } => {
                if affects_above_fold {
                    LoadingInvalidationPriority::CriticalAboveFold
                } else {
                    LoadingInvalidationPriority::Normal
                }
            }
            Self::WebFontLoaded { visible_text_affected, .. } => {
                if visible_text_affected {
                    LoadingInvalidationPriority::CriticalAboveFold
                } else {
                    LoadingInvalidationPriority::LowLazy
                }
            }
            Self::DomMutationBurst { affects_layout, .. } => {
                if affects_layout {
                    LoadingInvalidationPriority::Normal
                } else {
                    LoadingInvalidationPriority::LowLazy
                }
            }
            Self::ScriptStyleDirty { .. } => LoadingInvalidationPriority::Normal,
        }
    }

    /// Returns `true` if committing this invalidation requires style recalculation.
    #[inline]
    pub const fn requires_restyle(&self) -> bool {
        !matches!(self, Self::ImageDecoded { .. })
    }

    /// Returns `true` if committing this invalidation requires layout recalculation.
    #[inline]
    pub const fn requires_relayout(&self) -> bool {
        match *self {
            Self::ImageDecoded { intrinsic_size_changed, .. } => intrinsic_size_changed,
            Self::StylesheetApplied { .. } | Self::WebFontLoaded { .. } => true,
            Self::DomMutationBurst { affects_layout, .. }
            | Self::ScriptStyleDirty { affects_layout, .. } => affects_layout,
        }
    }
}

/// Queued invalidation event with monotonic timestamp and priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadingInvalidationEvent {
    /// Timestamp when the event was enqueued.
    pub timestamp_ns: FrameTimestampNs,
    /// Kind and metadata of the invalidation.
    pub kind: LoadingInvalidationKind,
    /// Scheduling priority.
    pub priority: LoadingInvalidationPriority,
}

impl LoadingInvalidationEvent {
    /// Creates an event using the kind's inferred priority.
    pub const fn new(timestamp_ns: FrameTimestampNs, kind: LoadingInvalidationKind) -> Self {
        Self { timestamp_ns, kind, priority: kind.default_priority() }
    }
}

/// Reason describing why [`LoadingInvalidationCoalescer`] chose to flush or defer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BurstFlushReason {
    /// No pending invalidations in the queue.
    #[default]
    NothingPending,
    /// Critical above-the-fold stylesheet/first-paint event flushed immediately.
    CriticalPaintImmediate,
    /// Coalesce time window elapsed; flushing accumulated batch.
    CoalesceWindowExpired,
    /// Adaptive batch size threshold reached; flushing bounded progressive paint.
    BatchLimitReached,
    /// Maximum defer ceiling hit; flushing to guarantee progressive visual progress.
    MaxStarvationDeferReached,
    /// Load stage transitioned (e.g. `CriticalCss` -> `InitialDomPaint`).
    StageTransitionFlush,
    /// Active touch drag / fast fling deferred non-critical loading work.
    DeferredForActiveScroll,
    /// Remaining VSync frame budget too tight; partial or deferred flush.
    FrameDeadlineCutoff,
}

impl BurstFlushReason {
    /// Static string label for telemetry and JSON output.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NothingPending => "nothing_pending",
            Self::CriticalPaintImmediate => "critical_paint_immediate",
            Self::CoalesceWindowExpired => "coalesce_window_expired",
            Self::BatchLimitReached => "batch_limit_reached",
            Self::MaxStarvationDeferReached => "max_starvation_defer_reached",
            Self::StageTransitionFlush => "stage_transition_flush",
            Self::DeferredForActiveScroll => "deferred_for_active_scroll",
            Self::FrameDeadlineCutoff => "frame_deadline_cutoff",
        }
    }
}

/// Batch plan emitted by [`LoadingInvalidationCoalescer::plan_flush`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProgressivePaintBatchPlan {
    /// Whether the engine should commit this batch and paint now.
    pub should_flush_paint: bool,
    /// Primary policy reason for flushing or deferring.
    pub flush_reason: BurstFlushReason,
    /// Number of distinct image decodes included in this flush batch.
    pub batched_images_count: usize,
    /// Number of stylesheets included in this flush batch.
    pub batched_stylesheets_count: usize,
    /// Number of DOM mutation / style dirty bursts included in this flush batch.
    pub batched_mutations_count: usize,
    /// Number of webfont loads included in this flush batch.
    pub batched_fonts_count: usize,
    /// Whether CSS restyle must run for this flushed batch.
    pub needs_restyle: bool,
    /// Whether layout must run for this flushed batch.
    pub needs_relayout: bool,
    /// Whether display-list paint/blit must run for this flushed batch.
    pub needs_repaint: bool,
    /// Number of queued invalidation items still deferred for later batches.
    pub deferred_remaining_count: usize,
    /// Computed adaptive batch limit for this tick.
    pub adaptive_batch_limit: usize,
    /// Recommended wait (ms) before polling for the next progressive paint flush.
    pub recommended_wait_ms: u64,
    /// Whether flushing stopped early due to VSync frame deadline pressure.
    pub deadline_cutoff_hit: bool,
    /// Distinct image IDs selected for commit in this batch.
    pub flushed_image_ids: Vec<u64>,
    /// Distinct stylesheet IDs selected for commit in this batch.
    pub flushed_stylesheet_ids: Vec<u64>,
}

/// Policy configuration for [`LoadingInvalidationCoalescer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadingBurstPolicy {
    /// Minimum batch limit even under tight frame pressure.
    pub min_batch_limit: usize,
    /// Maximum items committed in a single progressive paint batch when idle.
    pub max_batch_limit: usize,
    /// Maximum RGBA decode bytes committed in a single progressive paint batch.
    pub max_batch_image_bytes: usize,
    /// Minimum remaining VSync budget (ns) required to start a relayout+paint flush.
    pub min_budget_for_relayout_ns: u64,
    /// Minimum remaining VSync budget (ns) required for a paint-only image swap flush.
    pub min_budget_for_image_paint_ns: u64,
    /// Maximum pending queue length before low-priority items are folded.
    pub max_pending_queue_len: usize,
}

impl Default for LoadingBurstPolicy {
    fn default() -> Self {
        Self {
            min_batch_limit: 2,
            max_batch_limit: 16,
            max_batch_image_bytes: 12 * 1024 * 1024,
            min_budget_for_relayout_ns: 3_500_000,
            min_budget_for_image_paint_ns: 1_500_000,
            max_pending_queue_len: 512,
        }
    }
}

/// Coalesces bursts of image decodes, stylesheet applications, webfont loads,
/// and DOM mutations into bounded progressive paints so slow/heavy network loads
/// do not trigger dozens of consecutive full relayout storms.
#[derive(Debug, Clone)]
pub struct LoadingInvalidationCoalescer {
    policy: LoadingBurstPolicy,
    stage: LoadBurstStage,
    pending: VecDeque<LoadingInvalidationEvent>,
    stage_changed_pending_flush: bool,
    oldest_pending_ns: Option<FrameTimestampNs>,
    last_flush_ns: FrameTimestampNs,
    relayout_paint_cost_ewma: EwmaEstimator,
    total_events_ingested: u64,
    total_events_deduplicated: u64,
    total_paints_flushed: u64,
    total_events_flushed: u64,
    total_deadline_cutoffs: u64,
    total_scroll_deferrals: u64,
}

impl Default for LoadingInvalidationCoalescer {
    fn default() -> Self {
        Self::new(LoadingBurstPolicy::default())
    }
}

impl LoadingInvalidationCoalescer {
    /// Creates a new loading burst coalescer with the given policy.
    pub fn new(policy: LoadingBurstPolicy) -> Self {
        let mut ewma = EwmaEstimator::new(0.35, 0.15, 3.5, 2_000_000.0);
        ewma.seed_ns(2_500_000.0);
        Self {
            policy,
            stage: LoadBurstStage::NavigationCommit,
            pending: VecDeque::with_capacity(64),
            stage_changed_pending_flush: false,
            oldest_pending_ns: None,
            last_flush_ns: FrameTimestampNs::ZERO,
            relayout_paint_cost_ewma: ewma,
            total_events_ingested: 0,
            total_events_deduplicated: 0,
            total_paints_flushed: 0,
            total_events_flushed: 0,
            total_deadline_cutoffs: 0,
            total_scroll_deferrals: 0,
        }
    }

    /// Updates the current [`LoadBurstStage`], flagging an immediate flush if
    /// transitioning into [`LoadBurstStage::InitialDomPaint`] or [`LoadBurstStage::Settled`].
    pub fn set_stage(&mut self, new_stage: LoadBurstStage) {
        if new_stage != self.stage {
            if matches!(
                new_stage,
                LoadBurstStage::InitialDomPaint | LoadBurstStage::Settled
            ) && !self.pending.is_empty()
            {
                self.stage_changed_pending_flush = true;
            }
            self.stage = new_stage;
        }
    }

    /// Returns the current [`LoadBurstStage`].
    #[inline]
    pub const fn stage(&self) -> LoadBurstStage {
        self.stage
    }

    /// Records observed relayout+paint duration (ns) for adaptive batch sizing.
    pub fn record_flush_cost_ns(&mut self, duration_ns: u64) {
        self.relayout_paint_cost_ewma.update_ns(duration_ns);
    }

    /// Enqueues a loading invalidation event, deduplicating repeated image IDs
    /// or stylesheet IDs and folding excessive DOM mutation bursts.
    pub fn enqueue(&mut self, event: LoadingInvalidationEvent) {
        self.total_events_ingested = self.total_events_ingested.saturating_add(1);
        if self.oldest_pending_ns.is_none() {
            self.oldest_pending_ns = Some(event.timestamp_ns);
        }

        // Deduplicate same image_id or sheet_id, or merge consecutive DomMutationBurst.
        match event.kind {
            LoadingInvalidationKind::ImageDecoded { image_id, .. } => {
                if let Some(existing) = self.pending.iter_mut().find(|e| {
                    matches!(e.kind, LoadingInvalidationKind::ImageDecoded { image_id: id, .. } if id == image_id)
                }) {
                    existing.priority = existing.priority.max(event.priority);
                    existing.kind = event.kind;
                    self.total_events_deduplicated =
                        self.total_events_deduplicated.saturating_add(1);
                    return;
                }
            }
            LoadingInvalidationKind::StylesheetApplied { sheet_id, .. } => {
                if let Some(existing) = self.pending.iter_mut().find(|e| {
                    matches!(e.kind, LoadingInvalidationKind::StylesheetApplied { sheet_id: id, .. } if id == sheet_id)
                }) {
                    existing.priority = existing.priority.max(event.priority);
                    existing.kind = event.kind;
                    self.total_events_deduplicated =
                        self.total_events_deduplicated.saturating_add(1);
                    return;
                }
            }
            LoadingInvalidationKind::DomMutationBurst { node_count, affects_layout } => {
                if let Some(existing) = self.pending.iter_mut().rev().take(4).find(|e| {
                    matches!(e.kind, LoadingInvalidationKind::DomMutationBurst { .. })
                }) && let LoadingInvalidationKind::DomMutationBurst {
                    node_count: ref mut c,
                    affects_layout: ref mut l,
                } = existing.kind
                {
                    *c = c.saturating_add(node_count);
                    *l |= affects_layout;
                    existing.priority = existing.priority.max(event.priority);
                    self.total_events_deduplicated =
                        self.total_events_deduplicated.saturating_add(1);
                    return;
                }
            }
            LoadingInvalidationKind::ScriptStyleDirty { dirty_nodes, affects_layout } => {
                if let Some(existing) = self.pending.iter_mut().rev().take(4).find(|e| {
                    matches!(e.kind, LoadingInvalidationKind::ScriptStyleDirty { .. })
                }) && let LoadingInvalidationKind::ScriptStyleDirty {
                    dirty_nodes: ref mut c,
                    affects_layout: ref mut l,
                } = existing.kind
                {
                    *c = c.saturating_add(dirty_nodes);
                    *l |= affects_layout;
                    existing.priority = existing.priority.max(event.priority);
                    self.total_events_deduplicated =
                        self.total_events_deduplicated.saturating_add(1);
                    return;
                }
            }
            LoadingInvalidationKind::WebFontLoaded { .. } => {}
        }

        if self.pending.len() >= self.policy.max_pending_queue_len {
            // Evict the oldest low-priority entry if queue is saturated.
            if let Some(pos) = self
                .pending
                .iter()
                .position(|e| e.priority == LoadingInvalidationPriority::LowLazy)
            {
                self.pending.remove(pos);
            } else {
                self.pending.pop_front();
            }
        }

        self.pending.push_back(event);
    }

    /// Computes adaptive progressive batch limit from remaining frame budget,
    /// scroll phase, and smoothed relayout/paint cost.
    pub fn compute_adaptive_batch_limit(
        &self,
        budget: Option<&FrameDeadlineBudget>,
        scroll_phase: TouchScrollPhase,
    ) -> usize {
        let mut limit = self.policy.max_batch_limit;
        let cost_ms = self.relayout_paint_cost_ewma.estimate_ms();
        if cost_ms > 6.0 {
            limit = limit.min(6);
        } else if cost_ms > 3.5 {
            limit = limit.min(10);
        }

        if scroll_phase.is_active_scroll_or_touch() {
            limit = limit.min(3);
        } else if scroll_phase == TouchScrollPhase::Cooldown {
            limit = limit.min(6);
        }

        if let Some(b) = budget {
            let rem_ms = b.remaining_ms();
            if rem_ms < 2.0 {
                limit = self.policy.min_batch_limit;
            } else if rem_ms < 4.5 {
                limit = limit.min(4);
            }
        }
        limit.max(self.policy.min_batch_limit)
    }

    /// Evaluates pending invalidations at `now_ns` and either flushes a bounded
    /// progressive paint batch or defers to coalesce additional arrivals.
    pub fn plan_flush(
        &mut self,
        now_ns: FrameTimestampNs,
        scroll_phase: TouchScrollPhase,
        budget: Option<&FrameDeadlineBudget>,
    ) -> ProgressivePaintBatchPlan {
        if self.pending.is_empty() {
            self.oldest_pending_ns = None;
            self.stage_changed_pending_flush = false;
            return ProgressivePaintBatchPlan {
                should_flush_paint: false,
                flush_reason: BurstFlushReason::NothingPending,
                adaptive_batch_limit: self.compute_adaptive_batch_limit(budget, scroll_phase),
                ..ProgressivePaintBatchPlan::default()
            };
        }

        let oldest_ns = self.oldest_pending_ns.unwrap_or(now_ns);
        let wait_ms = now_ns.elapsed_since_ns(oldest_ns) / NS_PER_MS;
        let has_critical = self
            .pending
            .iter()
            .any(|e| e.priority == LoadingInvalidationPriority::CriticalAboveFold);
        let any_relayout = self.pending.iter().any(|e| e.kind.requires_relayout());
        let batch_limit = self.compute_adaptive_batch_limit(budget, scroll_phase);

        let coalesce_window_ms = if scroll_phase.is_active_scroll_or_touch() {
            self.stage.default_coalesce_window_ms().max(80)
        } else {
            self.stage.default_coalesce_window_ms()
        };
        let max_defer_ms = self.stage.max_defer_ceiling_ms();

        // Check VSync frame deadline cutoff first.
        if let Some(b) = budget {
            let min_needed = if any_relayout {
                self.policy.min_budget_for_relayout_ns
            } else {
                self.policy.min_budget_for_image_paint_ns
            };
            if b.remaining_ns < min_needed && wait_ms < max_defer_ms {
                self.total_deadline_cutoffs = self.total_deadline_cutoffs.saturating_add(1);
                return ProgressivePaintBatchPlan {
                    should_flush_paint: false,
                    flush_reason: BurstFlushReason::FrameDeadlineCutoff,
                    deferred_remaining_count: self.pending.len(),
                    adaptive_batch_limit: batch_limit,
                    recommended_wait_ms: 8,
                    deadline_cutoff_hit: true,
                    ..ProgressivePaintBatchPlan::default()
                };
            }
        }

        // During active touch drag / fast fling, defer non-critical lazy bursts
        // until max_defer_ms ceiling hits so scrolling stays lock-free and jank-free.
        if scroll_phase.is_active_scroll_or_touch() && !has_critical && wait_ms < max_defer_ms {
            self.total_scroll_deferrals = self.total_scroll_deferrals.saturating_add(1);
            return ProgressivePaintBatchPlan {
                should_flush_paint: false,
                flush_reason: BurstFlushReason::DeferredForActiveScroll,
                deferred_remaining_count: self.pending.len(),
                adaptive_batch_limit: batch_limit,
                recommended_wait_ms: max_defer_ms.saturating_sub(wait_ms).clamp(8, 50),
                ..ProgressivePaintBatchPlan::default()
            };
        }

        // Decide whether to flush now or keep coalescing.
        let trigger_reason = if self.stage_changed_pending_flush {
            Some(BurstFlushReason::StageTransitionFlush)
        } else if has_critical && (self.stage.is_critical_paint_stage() || wait_ms >= 8) {
            Some(BurstFlushReason::CriticalPaintImmediate)
        } else if wait_ms >= max_defer_ms {
            Some(BurstFlushReason::MaxStarvationDeferReached)
        } else if self.pending.len() >= batch_limit {
            Some(BurstFlushReason::BatchLimitReached)
        } else if wait_ms >= coalesce_window_ms {
            Some(BurstFlushReason::CoalesceWindowExpired)
        } else {
            None
        };

        let Some(flush_reason) = trigger_reason else {
            return ProgressivePaintBatchPlan {
                should_flush_paint: false,
                flush_reason: BurstFlushReason::NothingPending,
                deferred_remaining_count: self.pending.len(),
                adaptive_batch_limit: batch_limit,
                recommended_wait_ms: coalesce_window_ms.saturating_sub(wait_ms).clamp(4, 48),
                ..ProgressivePaintBatchPlan::default()
            };
        };

        // Drain up to `batch_limit` items and `max_batch_image_bytes`, prioritizing
        // CriticalAboveFold items first while preserving FIFO fairness for equal tiers.
        let mut selected: Vec<LoadingInvalidationEvent> = Vec::with_capacity(batch_limit.min(self.pending.len()));
        let mut remaining: VecDeque<LoadingInvalidationEvent> = VecDeque::with_capacity(self.pending.len());
        let mut accumulated_bytes: usize = 0;
        let mut deadline_cutoff_hit = false;

        // Pass 1: pull CriticalAboveFold and Normal before LowLazy when capped.
        let mut temp_all: Vec<LoadingInvalidationEvent> = self.pending.drain(..).collect();
        // Stable sort descending by priority so CriticalAboveFold drains first.
        temp_all.sort_by_key(|a| std::cmp::Reverse(a.priority));

        for ev in temp_all {
            let would_exceed_items = selected.len() >= batch_limit;
            let ev_bytes = match ev.kind {
                LoadingInvalidationKind::ImageDecoded { decoded_bytes, .. } => decoded_bytes,
                _ => 0,
            };
            let would_exceed_bytes = !selected.is_empty()
                && accumulated_bytes.saturating_add(ev_bytes) > self.policy.max_batch_image_bytes;

            if would_exceed_items || would_exceed_bytes {
                deadline_cutoff_hit = true;
                remaining.push_back(ev);
            } else {
                accumulated_bytes = accumulated_bytes.saturating_add(ev_bytes);
                selected.push(ev);
            }
        }

        self.pending = remaining;
        self.oldest_pending_ns = self.pending.iter().map(|e| e.timestamp_ns).min();
        self.stage_changed_pending_flush = false;
        self.last_flush_ns = now_ns;
        self.total_paints_flushed = self.total_paints_flushed.saturating_add(1);
        self.total_events_flushed = self.total_events_flushed.saturating_add(selected.len() as u64);

        let mut plan = ProgressivePaintBatchPlan {
            should_flush_paint: !selected.is_empty(),
            flush_reason,
            deferred_remaining_count: self.pending.len(),
            adaptive_batch_limit: batch_limit,
            recommended_wait_ms: if self.pending.is_empty() { 0 } else { 16 },
            deadline_cutoff_hit,
            ..ProgressivePaintBatchPlan::default()
        };

        for ev in selected {
            plan.needs_restyle |= ev.kind.requires_restyle();
            plan.needs_relayout |= ev.kind.requires_relayout();
            plan.needs_repaint = true;
            match ev.kind {
                LoadingInvalidationKind::ImageDecoded { image_id, .. } => {
                    plan.batched_images_count += 1;
                    plan.flushed_image_ids.push(image_id);
                }
                LoadingInvalidationKind::StylesheetApplied { sheet_id, .. } => {
                    plan.batched_stylesheets_count += 1;
                    plan.flushed_stylesheet_ids.push(sheet_id);
                }
                LoadingInvalidationKind::DomMutationBurst { .. }
                | LoadingInvalidationKind::ScriptStyleDirty { .. } => {
                    plan.batched_mutations_count += 1;
                }
                LoadingInvalidationKind::WebFontLoaded { .. } => {
                    plan.batched_fonts_count += 1;
                }
            }
        }

        plan
    }

    /// Returns number of currently queued pending invalidations.
    #[inline]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Returns `(total_events_ingested, total_paints_flushed, total_events_deduplicated)`.
    #[inline]
    pub const fn counters(&self) -> (u64, u64, u64) {
        (
            self.total_events_ingested,
            self.total_paints_flushed,
            self.total_events_deduplicated,
        )
    }

    /// Returns the percentage reduction in paint/relayout passes achieved by
    /// coalescing (`(ingested - flushed_paints) / ingested * 100.0`).
    pub fn paint_storm_reduction_pct(&self) -> f64 {
        if self.total_events_ingested <= 1 || self.total_paints_flushed >= self.total_events_ingested
        {
            return 0.0;
        }
        let saved = self.total_events_ingested - self.total_paints_flushed;
        (saved as f64 / self.total_events_ingested as f64) * 100.0
    }

    /// Resets queued invalidations and counters on navigation commit.
    pub fn reset_for_navigation(&mut self) {
        self.stage = LoadBurstStage::NavigationCommit;
        self.pending.clear();
        self.stage_changed_pending_flush = false;
        self.oldest_pending_ns = None;
        self.last_flush_ns = FrameTimestampNs::ZERO;
    }
}

// ============================================================================
// Section 5: Incremental Scroll-Blit & Damage Region Planner
// ============================================================================

/// Integer pixel rectangle used by [`DamageRegionList`] and [`ScrollBlitPlanner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RectPx {
    /// Left X coordinate in device pixels.
    pub x: i64,
    /// Top Y coordinate in device pixels.
    pub y: i64,
    /// Width in device pixels (clamped to `>= 0` on construction).
    pub width: i64,
    /// Height in device pixels (clamped to `>= 0` on construction).
    pub height: i64,
}

impl RectPx {
    /// Empty zero-sized rectangle at origin.
    pub const EMPTY: Self = Self { x: 0, y: 0, width: 0, height: 0 };

    /// Constructs a rectangle from origin `(x, y)` and `(width, height)`.
    #[inline]
    pub const fn from_xywh(x: i64, y: i64, width: i64, height: i64) -> Self {
        Self {
            x,
            y,
            width: if width < 0 { 0 } else { width },
            height: if height < 0 { 0 } else { height },
        }
    }

    /// Constructs a rectangle from `(left, top, right, bottom)`.
    #[inline]
    pub const fn from_ltrb(left: i64, top: i64, right: i64, bottom: i64) -> Self {
        let w = right.saturating_sub(left);
        let h = bottom.saturating_sub(top);
        Self::from_xywh(left, top, w, h)
    }

    /// Right edge X (`x + width`).
    #[inline]
    pub const fn right(self) -> i64 {
        self.x.saturating_add(self.width)
    }

    /// Bottom edge Y (`y + height`).
    #[inline]
    pub const fn bottom(self) -> i64 {
        self.y.saturating_add(self.height)
    }

    /// Returns `true` if width or height is zero.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    /// Area in square pixels (`u64`).
    #[inline]
    pub const fn area(self) -> u64 {
        if self.is_empty() {
            0
        } else {
            (self.width as u64).saturating_mul(self.height as u64)
        }
    }

    /// Returns `true` if `self` and `other` have non-empty overlap.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Returns `true` if `self` and `other` overlap or share an edge (`<= 0` gap).
    #[inline]
    pub const fn touches_or_overlaps(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }

    /// Returns `true` if `self` completely contains `other`.
    #[inline]
    pub const fn contains_rect(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// Computes intersection with `other` (or [`Self::EMPTY`]).
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        if !self.intersects(other) {
            return Self::EMPTY;
        }
        let l = if self.x > other.x { self.x } else { other.x };
        let t = if self.y > other.y { self.y } else { other.y };
        let r = if self.right() < other.right() { self.right() } else { other.right() };
        let b = if self.bottom() < other.bottom() { self.bottom() } else { other.bottom() };
        Self::from_ltrb(l, t, r, b)
    }

    /// Computes tight bounding union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let l = if self.x < other.x { self.x } else { other.x };
        let t = if self.y < other.y { self.y } else { other.y };
        let r = if self.right() > other.right() { self.right() } else { other.right() };
        let b = if self.bottom() > other.bottom() { self.bottom() } else { other.bottom() };
        Self::from_ltrb(l, t, r, b)
    }

    /// Translates the rectangle by `(dx, dy)`.
    #[inline]
    pub const fn translate(self, dx: i64, dy: i64) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        Self::from_xywh(
            self.x.saturating_add(dx),
            self.y.saturating_add(dy),
            self.width,
            self.height,
        )
    }

    /// Expands all four edges outward by `margin_px` (clamping empty rects to empty).
    #[inline]
    pub const fn inflate(self, margin_px: i64) -> Self {
        if self.is_empty() {
            return Self::EMPTY;
        }
        Self::from_ltrb(
            self.x.saturating_sub(margin_px),
            self.y.saturating_sub(margin_px),
            self.right().saturating_add(margin_px),
            self.bottom().saturating_add(margin_px),
        )
    }

    /// Clips `self` to `bounds`.
    #[inline]
    pub const fn clamp_to(self, bounds: Self) -> Self {
        self.intersection(bounds)
    }
}

/// Coalescing list of pixel damage rectangles with bounded region count,
/// overlap merging, and exact sweep-line union area calculation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageRegionList {
    regions: Vec<RectPx>,
    max_regions: usize,
    merge_waste_slack_px: u64,
}

impl Default for DamageRegionList {
    fn default() -> Self {
        Self::new(MAX_DAMAGE_REGIONS, 2_048)
    }
}

impl DamageRegionList {
    /// Creates an empty damage region list with region cap and merge waste tolerance.
    pub fn new(max_regions: usize, merge_waste_slack_px: u64) -> Self {
        Self {
            regions: Vec::new(),
            max_regions: max_regions.max(1),
            merge_waste_slack_px,
        }
    }

    /// Returns the coalesced damage rectangles.
    #[inline]
    pub fn regions(&self) -> &[RectPx] {
        &self.regions
    }

    /// Returns the number of stored rectangles.
    #[inline]
    pub fn len(&self) -> usize {
        self.regions.len()
    }

    /// Returns `true` when there is zero damage.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }

    /// Clears all damage regions.
    pub fn clear(&mut self) {
        self.regions.clear();
    }

    /// Adds a rectangle clipped to `viewport` and coalesces overlaps/adjacent edges.
    pub fn push_clipped(&mut self, rect: RectPx, viewport: RectPx) {
        let clipped = rect.clamp_to(viewport);
        if clipped.is_empty() {
            return;
        }
        self.push_unclipped(clipped);
    }

    /// Adds an already-clipped non-empty rectangle, merging where beneficial.
    pub fn push_unclipped(&mut self, mut candidate: RectPx) {
        if candidate.is_empty() {
            return;
        }

        // Iteratively merge any existing region that is contained, overlaps, touches
        // with zero waste (aligned strip/column), or merges within `merge_waste_slack_px`.
        let mut merged_any = true;
        while merged_any {
            merged_any = false;
            let mut idx = 0;
            while idx < self.regions.len() {
                let cur = self.regions[idx];
                if cur.contains_rect(candidate) {
                    return;
                }
                if candidate.contains_rect(cur) {
                    self.regions.swap_remove(idx);
                    merged_any = true;
                    continue;
                }

                let union_rect = cur.union(candidate);
                let union_area = union_rect.area();
                let inter_area = cur.intersection(candidate).area();
                let sum_area = cur.area().saturating_add(candidate.area()).saturating_sub(inter_area);
                let waste = union_area.saturating_sub(sum_area);

                let aligned_touch = cur.touches_or_overlaps(candidate)
                    && ((cur.x == candidate.x && cur.width == candidate.width)
                        || (cur.y == candidate.y && cur.height == candidate.height));

                if aligned_touch || (cur.intersects(candidate) && waste <= self.merge_waste_slack_px)
                {
                    self.regions.swap_remove(idx);
                    candidate = union_rect;
                    merged_any = true;
                    continue;
                }
                idx += 1;
            }
        }

        self.regions.push(candidate);
        self.enforce_region_cap();
        self.sort_canonically();
    }

    /// Merges all regions from `other` into `self`, clipped to `viewport`.
    pub fn extend_clipped(&mut self, other: &Self, viewport: RectPx) {
        for &r in &other.regions {
            self.push_clipped(r, viewport);
        }
    }

    /// Computes exact union area (in px^2) across all regions using a vertical
    /// Y-band sweep so overlapping regions are never double-counted.
    pub fn exact_covered_area_px(&self) -> u64 {
        if self.regions.is_empty() {
            return 0;
        }
        if self.regions.len() == 1 {
            return self.regions[0].area();
        }

        let mut ys: Vec<i64> = Vec::with_capacity(self.regions.len() * 2);
        for &r in &self.regions {
            if !r.is_empty() {
                ys.push(r.y);
                ys.push(r.bottom());
            }
        }
        ys.sort_unstable();
        ys.dedup();
        if ys.len() < 2 {
            return 0;
        }

        let mut total_area: u64 = 0;
        let mut active_x: Vec<(i64, i64)> = Vec::with_capacity(self.regions.len());

        for win in ys.windows(2) {
            let y0 = win[0];
            let y1 = win[1];
            let band_h = y1.saturating_sub(y0);
            if band_h <= 0 {
                continue;
            }
            active_x.clear();
            for &r in &self.regions {
                if !r.is_empty() && r.y <= y0 && r.bottom() >= y1 {
                    active_x.push((r.x, r.right()));
                }
            }
            if active_x.is_empty() {
                continue;
            }
            active_x.sort_unstable();
            let mut covered_w: i64 = 0;
            let mut cur_l = active_x[0].0;
            let mut cur_r = active_x[0].1;
            for &(l, r) in active_x.iter().skip(1) {
                if l <= cur_r {
                    if r > cur_r {
                        cur_r = r;
                    }
                } else {
                    covered_w = covered_w.saturating_add(cur_r.saturating_sub(cur_l));
                    cur_l = l;
                    cur_r = r;
                }
            }
            covered_w = covered_w.saturating_add(cur_r.saturating_sub(cur_l));
            total_area = total_area.saturating_add((covered_w as u64).saturating_mul(band_h as u64));
        }

        total_area
    }

    /// Computes bounding box enclosing all regions.
    pub fn bounding_box(&self) -> RectPx {
        let mut acc = RectPx::EMPTY;
        for &r in &self.regions {
            acc = acc.union(r);
        }
        acc
    }

    fn enforce_region_cap(&mut self) {
        while self.regions.len() > self.max_regions {
            let mut best_pair: Option<(usize, usize, u64)> = None;
            for i in 0..self.regions.len() {
                for j in (i + 1)..self.regions.len() {
                    let u = self.regions[i].union(self.regions[j]);
                    let waste = u.area().saturating_sub(
                        self.regions[i]
                            .area()
                            .saturating_add(self.regions[j].area())
                            .saturating_sub(self.regions[i].intersection(self.regions[j]).area()),
                    );
                    if best_pair.is_none_or(|(_, _, bw)| waste < bw) {
                        best_pair = Some((i, j, waste));
                    }
                }
            }
            if let Some((i, j, _)) = best_pair {
                let merged = self.regions[i].union(self.regions[j]);
                self.regions.remove(j);
                self.regions[i] = merged;
            } else {
                break;
            }
        }
    }

    fn sort_canonically(&mut self) {
        self.regions.sort_by_key(|r| (r.y, r.x, r.height, r.width));
    }
}

/// Kind of viewport-anchored overlay band that stays stationary during scrolling
/// and therefore dirties both its pre-scroll and post-scroll screen rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum OverlayBandKind {
    /// `position: fixed` top navigation / app header bar.
    FixedHeader = 0,
    /// `position: fixed` bottom navigation / tab bar.
    FixedFooter = 1,
    /// `position: sticky` banner or table header clamped inside scroll container.
    StickyBanner = 2,
    /// `backdrop-filter: blur(...)` translucent overlay sampling underlying scroll content.
    BackdropFilter = 3,
}

impl OverlayBandKind {
    /// Static string label for telemetry and diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FixedHeader => "fixed_header",
            Self::FixedFooter => "fixed_footer",
            Self::StickyBanner => "sticky_banner",
            Self::BackdropFilter => "backdrop_filter",
        }
    }
}

/// Overlay band specification passed into [`ScrollBlitPlanner::plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OverlayBandSpec {
    /// Overlay semantic category.
    pub kind: OverlayBandKind,
    /// Screen-space bounding box in device pixels.
    pub rect_px: RectPx,
    /// Stacking order (`z-index` normalized).
    pub z_order: i32,
    /// Blur kernel radius in device pixels (`> 0` for `BackdropFilter`).
    pub blur_radius_px: u32,
    /// Whether the overlay completely occludes underlying pixels.
    pub opaque: bool,
}

impl OverlayBandSpec {
    /// Creates an opaque fixed/sticky overlay band.
    pub const fn opaque(kind: OverlayBandKind, rect_px: RectPx, z_order: i32) -> Self {
        Self { kind, rect_px, z_order, blur_radius_px: 0, opaque: true }
    }

    /// Creates a `BackdropFilter` overlay band with explicit blur kernel radius.
    pub const fn backdrop_blur(rect_px: RectPx, blur_radius_px: u32, z_order: i32) -> Self {
        Self {
            kind: OverlayBandKind::BackdropFilter,
            rect_px,
            z_order,
            blur_radius_px,
            opaque: false,
        }
    }

    /// Returns the effective dirty pixel rectangle (dilating `BackdropFilter`
    /// by its blur kernel radius so edge sampling stays artifact-free).
    #[inline]
    pub const fn effective_dirty_rect(self) -> RectPx {
        if matches!(self.kind, OverlayBandKind::BackdropFilter) && self.blur_radius_px > 0 {
            self.rect_px.inflate(self.blur_radius_px as i64)
        } else {
            self.rect_px
        }
    }
}

/// Reason explaining why [`ScrollBlitPlanner`] fell back to a full viewport repaint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FullRepaintReason {
    /// No valid previous blit scroll anchor exists yet (first painted frame).
    FirstFrame,
    /// Underlying DOM/style/image framebuffer was invalidated since last blit.
    FramebufferDirty,
    /// Viewport dimensions are zero or invalid.
    ViewportInvalid,
    /// Viewport resized since the previous frame.
    ViewportResized,
    /// Render scale or pinch-zoom factor changed since the previous frame.
    ZoomChanged,
    /// Single-step scroll shift exceeded `max_shift_fraction` of the viewport.
    ShiftExceedsThreshold,
    /// Total dirty area (exposed strips + overlays) exceeded `max_repaint_coverage_fraction`.
    RepaintAreaExceedsThreshold,
    /// Both `dx_px` and `dy_px` are non-zero while 2D diagonal blit is disabled.
    DiagonalScrollUnsupported,
    /// Backdrop-filter blur overlay spans too much of the viewport for cheap blit.
    BackdropFilterCrossesViewport,
    /// Incremental scroll blitting is explicitly disabled by planner policy.
    BlitDisabledByPolicy,
}

impl FullRepaintReason {
    /// Static string identifier for telemetry and JSON diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirstFrame => "first_frame",
            Self::FramebufferDirty => "framebuffer_dirty",
            Self::ViewportInvalid => "viewport_invalid",
            Self::ViewportResized => "viewport_resized",
            Self::ZoomChanged => "zoom_changed",
            Self::ShiftExceedsThreshold => "shift_exceeds_threshold",
            Self::RepaintAreaExceedsThreshold => "repaint_area_exceeds_threshold",
            Self::DiagonalScrollUnsupported => "diagonal_scroll_unsupported",
            Self::BackdropFilterCrossesViewport => "backdrop_filter_crosses_viewport",
            Self::BlitDisabledByPolicy => "blit_disabled_by_policy",
        }
    }
}

/// Decision returned by incremental scroll-blit planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrollBlitDecision {
    /// Shift existing framebuffer pixels by `(-dx_px, -dy_px)` inside `shift_copy_rect`,
    /// then repaint only `exposed_strips` and `overlay_repaints`.
    FastBlitShift {
        /// Horizontal scroll delta in device pixels (`new_x - old_x`).
        dx_px: i64,
        /// Vertical scroll delta in device pixels (`new_y - old_y`).
        dy_px: i64,
        /// Source/destination copy region of preserved pixels in the viewport.
        shift_copy_rect: RectPx,
        /// Newly exposed scroll strips requiring display-list rendering.
        exposed_strips: DamageRegionList,
        /// Stationary/moving overlay bands requiring repaint.
        overlay_repaints: DamageRegionList,
    },
    /// Full display-list viewport repaint required.
    FullRepaint {
        /// Reason incremental blit could not be used.
        reason: FullRepaintReason,
    },
}

impl ScrollBlitDecision {
    /// Returns `true` if incremental pixel shifting can be used.
    #[inline]
    pub const fn is_fast_blit(&self) -> bool {
        matches!(self, Self::FastBlitShift { .. })
    }

    /// Returns `true` if a full repaint is required.
    #[inline]
    pub const fn is_full_repaint(&self) -> bool {
        matches!(self, Self::FullRepaint { .. })
    }

    /// Returns `true` if scroll changed by zero integer pixels and no damage occurred.
    pub fn is_no_op(&self) -> bool {
        match self {
            Self::FastBlitShift {
                dx_px,
                dy_px,
                exposed_strips,
                overlay_repaints,
                ..
            } => *dx_px == 0 && *dy_px == 0 && exposed_strips.is_empty() && overlay_repaints.is_empty(),
            Self::FullRepaint { .. } => false,
        }
    }

    /// Combines `exposed_strips` and `overlay_repaints` into a single deduplicated
    /// [`DamageRegionList`] clipped to `viewport`.
    pub fn combined_damage(&self, viewport: RectPx) -> DamageRegionList {
        let mut combined = DamageRegionList::default();
        match self {
            Self::FastBlitShift { exposed_strips, overlay_repaints, .. } => {
                combined.extend_clipped(exposed_strips, viewport);
                combined.extend_clipped(overlay_repaints, viewport);
            }
            Self::FullRepaint { .. } => {
                combined.push_unclipped(viewport);
            }
        }
        combined
    }
}

/// Complete scroll-blit plan including snapped logical scroll coordinates and
/// subpixel residual tracking to eliminate rounding drift across frames.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrollBlitPlan {
    /// Fast-blit vs full-repaint decision.
    pub decision: ScrollBlitDecision,
    /// Logical horizontal scroll coordinate aligned to snapped integer pixels.
    pub snapped_scroll_x: f32,
    /// Logical vertical scroll coordinate aligned to snapped integer pixels.
    pub snapped_scroll_y: f32,
    /// Residual subpixel X error carried forward (`[-0.5, 0.5)` device px).
    pub subpixel_residual_x: f32,
    /// Residual subpixel Y error carried forward (`[-0.5, 0.5)` device px).
    pub subpixel_residual_y: f32,
    /// Total non-overlapping pixel area requiring repaint (`px^2`).
    pub total_repaint_area_px: u64,
    /// Fraction `[0.0, 1.0]` of viewport requiring repaint.
    pub viewport_coverage_ratio: f64,
    /// `true` when integer pixel delta was `(0, 0)` and framebuffer was clean.
    pub is_no_op_delta: bool,
}

/// Tracks subpixel-to-integer-pixel scroll snapping without cumulative drift
/// across fractional `render_scale` / `zoom_factor` values.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SubpixelScrollAccumulator {
    residual_x_px: f32,
    residual_y_px: f32,
}

impl SubpixelScrollAccumulator {
    /// Creates a zeroed accumulator.
    pub const fn new() -> Self {
        Self { residual_x_px: 0.0, residual_y_px: 0.0 }
    }

    /// Quantizes logical `(scroll_x, scroll_y)` at `combined_scale` into integer
    /// device pixels `(px_x, px_y)` and snapped logical coordinates `(snapped_x, snapped_y)`.
    pub fn snap(&mut self, scroll_x: f32, scroll_y: f32, combined_scale: f32) -> (i64, i64, f32, f32) {
        let scale = sanitize_finite_f32(combined_scale, 1.0).max(0.01);
        let sx = sanitize_finite_f32(scroll_x, 0.0);
        let sy = sanitize_finite_f32(scroll_y, 0.0);

        let exact_x = sx * scale;
        let exact_y = sy * scale;
        let px_x = exact_x.round() as i64;
        let px_y = exact_y.round() as i64;

        self.residual_x_px = exact_x - (px_x as f32);
        self.residual_y_px = exact_y - (px_y as f32);

        let snapped_x = (px_x as f32) / scale;
        let snapped_y = (px_y as f32) / scale;
        (px_x, px_y, snapped_x, snapped_y)
    }

    /// Returns current residuals `(residual_x_px, residual_y_px)`.
    #[inline]
    pub const fn residuals(&self) -> (f32, f32) {
        (self.residual_x_px, self.residual_y_px)
    }

    /// Resets residuals to zero.
    pub fn reset(&mut self) {
        self.residual_x_px = 0.0;
        self.residual_y_px = 0.0;
    }
}

/// Configuration for [`ScrollBlitPlanner`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollBlitPolicy {
    /// Whether incremental scroll blitting is enabled.
    pub enabled: bool,
    /// Whether horizontal-only (`dx != 0, dy == 0`) fast-blit is allowed.
    pub allow_horizontal_blit: bool,
    /// Whether 2D diagonal (`dx != 0 && dy != 0`) L-strip fast-blit is allowed.
    pub allow_diagonal_2d_blit: bool,
    /// Maximum single-axis shift as a fraction of viewport dimension (default `2/3`).
    pub max_shift_fraction: f64,
    /// Maximum repainted dirty coverage fraction before falling back to full repaint (default `2/3`).
    pub max_repaint_coverage_fraction: f64,
    /// Backdrop-filter coverage threshold above which full repaint is cheaper.
    pub max_backdrop_coverage_fraction: f64,
}

impl Default for ScrollBlitPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_horizontal_blit: true,
            allow_diagonal_2d_blit: true,
            max_shift_fraction: DEFAULT_BLIT_COVERAGE_NUMERATOR as f64
                / DEFAULT_BLIT_COVERAGE_DENOMINATOR as f64,
            max_repaint_coverage_fraction: DEFAULT_BLIT_COVERAGE_NUMERATOR as f64
                / DEFAULT_BLIT_COVERAGE_DENOMINATOR as f64,
            max_backdrop_coverage_fraction: 0.45,
        }
    }
}

/// Plans incremental framebuffer shift-blit vs full repaint for 60/90/120/144Hz
/// smooth scrolling, accounting for exposed strips, fixed/sticky/backdrop-filter
/// overlays, subpixel snapping, and zoom/resize invalidations.
#[derive(Debug, Clone)]
pub struct ScrollBlitPlanner {
    policy: ScrollBlitPolicy,
    viewport_width_px: i64,
    viewport_height_px: i64,
    render_scale: f32,
    zoom_factor: f32,
    last_blit_scroll_px: Option<(i64, i64)>,
    last_scale_product: Option<f32>,
    framebuffer_dirty: bool,
    viewport_resized_pending: bool,
    subpixel: SubpixelScrollAccumulator,
    shifted_frames_count: u64,
    full_repaint_count: u64,
    noop_frames_count: u64,
    saved_pixels_total: u128,
}

impl ScrollBlitPlanner {
    /// Creates a new scroll-blit planner for a viewport in device pixels.
    pub fn new(
        viewport_width_px: i64,
        viewport_height_px: i64,
        render_scale: f32,
    ) -> Result<Self, SchedulerError> {
        if viewport_width_px <= 0 || viewport_height_px <= 0 {
            return Err(SchedulerError::InvalidViewportDimensions {
                width_px: viewport_width_px,
                height_px: viewport_height_px,
            });
        }
        if !render_scale.is_finite() || render_scale <= 0.0 {
            return Err(SchedulerError::InvalidScaleFactor { label: "render_scale" });
        }
        Ok(Self {
            policy: ScrollBlitPolicy::default(),
            viewport_width_px,
            viewport_height_px,
            render_scale,
            zoom_factor: 1.0,
            last_blit_scroll_px: None,
            last_scale_product: None,
            framebuffer_dirty: true,
            viewport_resized_pending: false,
            subpixel: SubpixelScrollAccumulator::new(),
            shifted_frames_count: 0,
            full_repaint_count: 0,
            noop_frames_count: 0,
            saved_pixels_total: 0,
        })
    }

    /// Updates planner policy.
    pub fn set_policy(&mut self, policy: ScrollBlitPolicy) {
        self.policy = policy;
    }

    /// Marks the current framebuffer dirty (e.g. DOM/style/image change), forcing
    /// the next frame to perform a full repaint before fast-blits resume.
    pub fn mark_framebuffer_dirty(&mut self) {
        self.framebuffer_dirty = true;
    }

    /// Notifies the planner of a viewport size change.
    pub fn set_viewport_size(
        &mut self,
        width_px: i64,
        height_px: i64,
    ) -> Result<(), SchedulerError> {
        if width_px <= 0 || height_px <= 0 {
            return Err(SchedulerError::InvalidViewportDimensions {
                width_px,
                height_px,
            });
        }
        if width_px != self.viewport_width_px || height_px != self.viewport_height_px {
            self.viewport_width_px = width_px;
            self.viewport_height_px = height_px;
            self.viewport_resized_pending = true;
            self.last_blit_scroll_px = None;
        }
        Ok(())
    }

    /// Updates `render_scale` and/or pinch `zoom_factor`.
    pub fn set_scale_and_zoom(
        &mut self,
        render_scale: f32,
        zoom_factor: f32,
    ) -> Result<(), SchedulerError> {
        if !render_scale.is_finite() || render_scale <= 0.0 {
            return Err(SchedulerError::InvalidScaleFactor { label: "render_scale" });
        }
        if !zoom_factor.is_finite() || zoom_factor <= 0.0 {
            return Err(SchedulerError::InvalidScaleFactor { label: "zoom_factor" });
        }
        self.render_scale = render_scale;
        self.zoom_factor = zoom_factor;
        Ok(())
    }

    /// Seeds the blit scroll anchor after an explicit full repaint.
    pub fn commit_full_paint_anchor(&mut self, scroll_x: f32, scroll_y: f32) {
        let combined = self.render_scale * self.zoom_factor;
        let (px_x, px_y, _, _) = self.subpixel.snap(scroll_x, scroll_y, combined);
        self.last_blit_scroll_px = Some((px_x, px_y));
        self.last_scale_product = Some(combined);
        self.framebuffer_dirty = false;
        self.viewport_resized_pending = false;
    }

    /// Plans incremental scroll-blit vs full repaint for logical `(scroll_x, scroll_y)`
    /// given pre-scroll and post-scroll fixed/sticky/backdrop overlay bands.
    pub fn plan(
        &mut self,
        scroll_x: f32,
        scroll_y: f32,
        overlays_before: &[OverlayBandSpec],
        overlays_after: &[OverlayBandSpec],
    ) -> ScrollBlitPlan {
        let w = self.viewport_width_px;
        let h = self.viewport_height_px;
        let viewport = RectPx::from_xywh(0, 0, w, h);
        let viewport_area = viewport.area().max(1);
        let combined_scale = self.render_scale * self.zoom_factor;
        let (new_px_x, new_px_y, snapped_x, snapped_y) =
            self.subpixel.snap(scroll_x, scroll_y, combined_scale);
        let (res_x, res_y) = self.subpixel.residuals();

        let fallback = |planner: &mut Self, reason: FullRepaintReason| -> ScrollBlitPlan {
            planner.full_repaint_count = planner.full_repaint_count.saturating_add(1);
            planner.last_blit_scroll_px = Some((new_px_x, new_px_y));
            planner.last_scale_product = Some(combined_scale);
            planner.framebuffer_dirty = false;
            planner.viewport_resized_pending = false;
            ScrollBlitPlan {
                decision: ScrollBlitDecision::FullRepaint { reason },
                snapped_scroll_x: snapped_x,
                snapped_scroll_y: snapped_y,
                subpixel_residual_x: res_x,
                subpixel_residual_y: res_y,
                total_repaint_area_px: viewport_area,
                viewport_coverage_ratio: 1.0,
                is_no_op_delta: false,
            }
        };

        if w <= 0 || h <= 0 {
            return fallback(self, FullRepaintReason::ViewportInvalid);
        }
        if !self.policy.enabled {
            return fallback(self, FullRepaintReason::BlitDisabledByPolicy);
        }
        if self.viewport_resized_pending {
            return fallback(self, FullRepaintReason::ViewportResized);
        }
        if let Some(prev_scale) = self.last_scale_product
            && (prev_scale - combined_scale).abs() > 1e-4
        {
            return fallback(self, FullRepaintReason::ZoomChanged);
        }
        let Some((old_px_x, old_px_y)) = self.last_blit_scroll_px else {
            return fallback(self, FullRepaintReason::FirstFrame);
        };
        if self.framebuffer_dirty {
            return fallback(self, FullRepaintReason::FramebufferDirty);
        }

        let dx_px = new_px_x - old_px_x;
        let dy_px = new_px_y - old_px_y;

        if dx_px == 0 && dy_px == 0 {
            self.noop_frames_count = self.noop_frames_count.saturating_add(1);
            return ScrollBlitPlan {
                decision: ScrollBlitDecision::FastBlitShift {
                    dx_px: 0,
                    dy_px: 0,
                    shift_copy_rect: viewport,
                    exposed_strips: DamageRegionList::default(),
                    overlay_repaints: DamageRegionList::default(),
                },
                snapped_scroll_x: snapped_x,
                snapped_scroll_y: snapped_y,
                subpixel_residual_x: res_x,
                subpixel_residual_y: res_y,
                total_repaint_area_px: 0,
                viewport_coverage_ratio: 0.0,
                is_no_op_delta: true,
            };
        }

        if dx_px != 0 && dy_px == 0 && !self.policy.allow_horizontal_blit {
            return fallback(self, FullRepaintReason::DiagonalScrollUnsupported);
        }
        if dx_px != 0 && dy_px != 0 && !self.policy.allow_diagonal_2d_blit {
            return fallback(self, FullRepaintReason::DiagonalScrollUnsupported);
        }

        let max_shift_x = ((w as f64) * self.policy.max_shift_fraction.clamp(0.1, 0.95)).floor() as i64;
        let max_shift_y = ((h as f64) * self.policy.max_shift_fraction.clamp(0.1, 0.95)).floor() as i64;
        if dx_px.abs() >= max_shift_x.max(1) || dy_px.abs() >= max_shift_y.max(1) {
            return fallback(self, FullRepaintReason::ShiftExceedsThreshold);
        }

        // Compute preserved copy region (in destination viewport coordinates).
        let copy_left = if dx_px < 0 { -dx_px } else { 0 };
        let copy_top = if dy_px < 0 { -dy_px } else { 0 };
        let copy_right = if dx_px > 0 { w - dx_px } else { w };
        let copy_bottom = if dy_px > 0 { h - dy_px } else { h };
        let shift_copy_rect = RectPx::from_ltrb(copy_left, copy_top, copy_right, copy_bottom);

        // Compute non-overlapping exposed strips.
        let mut exposed_strips = DamageRegionList::default();
        if dy_px > 0 {
            exposed_strips.push_clipped(RectPx::from_ltrb(0, h - dy_px, w, h), viewport);
        } else if dy_px < 0 {
            exposed_strips.push_clipped(RectPx::from_ltrb(0, 0, w, -dy_px), viewport);
        }
        if dx_px > 0 {
            // Exclude rows already covered by the vertical strip so L-shape doesn't overlap.
            let y_top = if dy_px < 0 { -dy_px } else { 0 };
            let y_bot = if dy_px > 0 { h - dy_px } else { h };
            exposed_strips.push_clipped(RectPx::from_ltrb(w - dx_px, y_top, w, y_bot), viewport);
        } else if dx_px < 0 {
            let y_top = if dy_px < 0 { -dy_px } else { 0 };
            let y_bot = if dy_px > 0 { h - dy_px } else { h };
            exposed_strips.push_clipped(RectPx::from_ltrb(0, y_top, -dx_px, y_bot), viewport);
        }

        // Compute dirty overlay repaints: pre-scroll overlay shifted by (-dx, -dy)
        // plus post-scroll overlay rects (dilated for backdrop blur kernels).
        let mut overlay_repaints = DamageRegionList::default();
        let mut backdrop_area: u64 = 0;

        for band in overlays_before {
            let dirty = band.effective_dirty_rect().translate(-dx_px, -dy_px);
            overlay_repaints.push_clipped(dirty, viewport);
        }
        for band in overlays_after {
            let dirty = band.effective_dirty_rect();
            if matches!(band.kind, OverlayBandKind::BackdropFilter) {
                backdrop_area = backdrop_area.saturating_add(dirty.clamp_to(viewport).area());
            }
            overlay_repaints.push_clipped(dirty, viewport);
        }

        let backdrop_cov = backdrop_area as f64 / viewport_area as f64;
        if backdrop_cov > self.policy.max_backdrop_coverage_fraction {
            return fallback(self, FullRepaintReason::BackdropFilterCrossesViewport);
        }

        let mut combined = DamageRegionList::default();
        combined.extend_clipped(&exposed_strips, viewport);
        combined.extend_clipped(&overlay_repaints, viewport);
        let total_repaint_area_px = combined.exact_covered_area_px();
        let coverage_ratio = total_repaint_area_px as f64 / viewport_area as f64;

        if coverage_ratio >= self.policy.max_repaint_coverage_fraction {
            return fallback(self, FullRepaintReason::RepaintAreaExceedsThreshold);
        }

        self.last_blit_scroll_px = Some((new_px_x, new_px_y));
        self.last_scale_product = Some(combined_scale);
        self.framebuffer_dirty = false;
        self.viewport_resized_pending = false;
        self.shifted_frames_count = self.shifted_frames_count.saturating_add(1);
        self.saved_pixels_total = self
            .saved_pixels_total
            .saturating_add((viewport_area.saturating_sub(total_repaint_area_px)) as u128);

        ScrollBlitPlan {
            decision: ScrollBlitDecision::FastBlitShift {
                dx_px,
                dy_px,
                shift_copy_rect,
                exposed_strips,
                overlay_repaints,
            },
            snapped_scroll_x: snapped_x,
            snapped_scroll_y: snapped_y,
            subpixel_residual_x: res_x,
            subpixel_residual_y: res_y,
            total_repaint_area_px,
            viewport_coverage_ratio: coverage_ratio,
            is_no_op_delta: false,
        }
    }

    /// Returns `(shifted_frames_count, full_repaint_count, noop_frames_count)`.
    #[inline]
    pub const fn counters(&self) -> (u64, u64, u64) {
        (
            self.shifted_frames_count,
            self.full_repaint_count,
            self.noop_frames_count,
        )
    }

    /// Returns percentage of non-noop scroll frames handled via fast pixel shift.
    pub fn fast_blit_ratio_pct(&self) -> f64 {
        let total = self.shifted_frames_count.saturating_add(self.full_repaint_count);
        if total == 0 {
            0.0
        } else {
            (self.shifted_frames_count as f64 / total as f64) * 100.0
        }
    }

    /// Returns cumulative pixels saved from rasterization via incremental blits.
    #[inline]
    pub const fn saved_pixels_total(&self) -> u128 {
        self.saved_pixels_total
    }

    /// Resets blit anchor state (e.g. on page navigation).
    pub fn reset(&mut self) {
        self.last_blit_scroll_px = None;
        self.last_scale_product = None;
        self.framebuffer_dirty = true;
        self.viewport_resized_pending = false;
        self.subpixel.reset();
    }
}

/// Configuration for [`ScrollMotionPredictor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionPredictorConfig {
    /// Minimum cumulative displacement (px) required to break micro-jitter deadband.
    pub jitter_deadband_px: f32,
    /// Holt exponential smoothing level factor `alpha` `[0.1, 1.0]`.
    pub holt_alpha: f64,
    /// Holt exponential smoothing trend factor `beta` `[0.05, 0.8]`.
    pub holt_beta: f64,
    /// Maximum lookahead prediction horizon (ms) to avoid overshoot.
    pub max_prediction_horizon_ms: f64,
    /// Maximum time gap (ms) before predictor state decays to zero.
    pub stale_reset_gap_ms: u64,
}

impl Default for MotionPredictorConfig {
    fn default() -> Self {
        Self {
            jitter_deadband_px: DEFAULT_JITTER_DEADBAND_PX,
            holt_alpha: 0.65,
            holt_beta: 0.28,
            max_prediction_horizon_ms: 14.0,
            stale_reset_gap_ms: 80,
        }
    }
}

/// Filters touch micro-jitter and applies Holt double-exponential velocity
/// smoothing + lookahead prediction for 60/90/120/144Hz touch-to-display sync.
#[derive(Debug, Clone)]
pub struct ScrollMotionPredictor {
    config: MotionPredictorConfig,
    last_sample_ns: Option<FrameTimestampNs>,
    pending_jitter_x: f32,
    pending_jitter_y: f32,
    velocity_x_px_per_sec: f64,
    velocity_y_px_per_sec: f64,
    accel_x_px_per_sec2: f64,
    accel_y_px_per_sec2: f64,
    filtered_samples: u64,
    suppressed_jitter_events: u64,
}

impl Default for ScrollMotionPredictor {
    fn default() -> Self {
        Self::new(MotionPredictorConfig::default())
    }
}

impl ScrollMotionPredictor {
    /// Creates a new scroll motion predictor.
    pub const fn new(config: MotionPredictorConfig) -> Self {
        Self {
            config,
            last_sample_ns: None,
            pending_jitter_x: 0.0,
            pending_jitter_y: 0.0,
            velocity_x_px_per_sec: 0.0,
            velocity_y_px_per_sec: 0.0,
            accel_x_px_per_sec2: 0.0,
            accel_y_px_per_sec2: 0.0,
            filtered_samples: 0,
            suppressed_jitter_events: 0,
        }
    }

    /// Ingests a raw input displacement `(raw_dx_px, raw_dy_px)` at `now_ns`,
    /// returning the jitter-filtered displacement `(clean_dx_px, clean_dy_px)`.
    pub fn filter_input_delta(
        &mut self,
        now_ns: FrameTimestampNs,
        raw_dx_px: f32,
        raw_dy_px: f32,
    ) -> (f32, f32) {
        let dx = sanitize_finite_f32(raw_dx_px, 0.0);
        let dy = sanitize_finite_f32(raw_dy_px, 0.0);

        if let Some(prev) = self.last_sample_ns {
            let gap_ms = now_ns.elapsed_since_ns(prev) / NS_PER_MS;
            if gap_ms >= self.config.stale_reset_gap_ms {
                self.reset_motion();
            }
        }

        // Accumulate tiny touch jitter until total magnitude breaks deadband.
        self.pending_jitter_x += dx;
        self.pending_jitter_y += dy;
        let mag = (self.pending_jitter_x * self.pending_jitter_x
            + self.pending_jitter_y * self.pending_jitter_y)
            .sqrt();
        if mag < self.config.jitter_deadband_px {
            self.suppressed_jitter_events = self.suppressed_jitter_events.saturating_add(1);
            self.last_sample_ns = Some(now_ns);
            return (0.0, 0.0);
        }

        let clean_dx = self.pending_jitter_x;
        let clean_dy = self.pending_jitter_y;
        self.pending_jitter_x = 0.0;
        self.pending_jitter_y = 0.0;

        let dt_sec = match self.last_sample_ns {
            Some(prev) => {
                let ns = now_ns.elapsed_since_ns(prev).max(500_000);
                ns as f64 / NS_PER_SEC as f64
            }
            None => 1.0 / 60.0,
        };
        let inst_vx = clean_dx as f64 / dt_sec;
        let inst_vy = clean_dy as f64 / dt_sec;

        // Reset trend on sharp directional reversal to avoid overshoot!
        if (inst_vx * self.velocity_x_px_per_sec) < 0.0 && inst_vx.abs() > 40.0 {
            self.velocity_x_px_per_sec = inst_vx;
            self.accel_x_px_per_sec2 = 0.0;
        }
        if (inst_vy * self.velocity_y_px_per_sec) < 0.0 && inst_vy.abs() > 40.0 {
            self.velocity_y_px_per_sec = inst_vy;
            self.accel_y_px_per_sec2 = 0.0;
        }

        let alpha = self.config.holt_alpha.clamp(0.05, 1.0);
        let beta = self.config.holt_beta.clamp(0.01, 1.0);

        if self.filtered_samples == 0 {
            self.velocity_x_px_per_sec = inst_vx;
            self.velocity_y_px_per_sec = inst_vy;
            self.accel_x_px_per_sec2 = 0.0;
            self.accel_y_px_per_sec2 = 0.0;
        } else {
            let prev_vx = self.velocity_x_px_per_sec;
            let prev_vy = self.velocity_y_px_per_sec;
            let expected_vx = prev_vx + self.accel_x_px_per_sec2 * dt_sec;
            let expected_vy = prev_vy + self.accel_y_px_per_sec2 * dt_sec;

            self.velocity_x_px_per_sec = alpha * inst_vx + (1.0 - alpha) * expected_vx;
            self.velocity_y_px_per_sec = alpha * inst_vy + (1.0 - alpha) * expected_vy;

            let dvx = (self.velocity_x_px_per_sec - prev_vx) / dt_sec;
            let dvy = (self.velocity_y_px_per_sec - prev_vy) / dt_sec;
            self.accel_x_px_per_sec2 = beta * dvx + (1.0 - beta) * self.accel_x_px_per_sec2;
            self.accel_y_px_per_sec2 = beta * dvy + (1.0 - beta) * self.accel_y_px_per_sec2;
        }

        self.filtered_samples = self.filtered_samples.saturating_add(1);
        self.last_sample_ns = Some(now_ns);
        (clean_dx, clean_dy)
    }

    /// Predicts displacement `(pred_dx_px, pred_dy_px)` over `horizon_ms` using
    /// damped second-order kinematics (clamped to `max_prediction_horizon_ms`).
    pub fn predict_delta_ahead_ms(&self, horizon_ms: f64) -> (f32, f32) {
        if self.filtered_samples < 2 {
            return (0.0, 0.0);
        }
        let h_ms = sanitize_finite_f64(horizon_ms, 0.0)
            .clamp(0.0, self.config.max_prediction_horizon_ms);
        if h_ms <= 0.0 {
            return (0.0, 0.0);
        }
        let t = h_ms / 1000.0;
        // Damp acceleration term by 0.5x to guarantee zero overshoot at fling release.
        let pred_dx = self.velocity_x_px_per_sec * t + 0.25 * self.accel_x_px_per_sec2 * t * t;
        let pred_dy = self.velocity_y_px_per_sec * t + 0.25 * self.accel_y_px_per_sec2 * t * t;
        (
            sanitize_finite_f64(pred_dx, 0.0) as f32,
            sanitize_finite_f64(pred_dy, 0.0) as f32,
        )
    }

    /// Returns smoothed instantaneous velocity `(vx, vy)` in px/sec.
    #[inline]
    pub fn smoothed_velocity_px_per_sec(&self) -> (f32, f32) {
        (self.velocity_x_px_per_sec as f32, self.velocity_y_px_per_sec as f32)
    }

    /// Returns number of raw input samples suppressed by the micro-jitter filter.
    #[inline]
    pub const fn suppressed_jitter_events(&self) -> u64 {
        self.suppressed_jitter_events
    }

    /// Resets transient velocity/acceleration state.
    pub fn reset_motion(&mut self) {
        self.last_sample_ns = None;
        self.pending_jitter_x = 0.0;
        self.pending_jitter_y = 0.0;
        self.velocity_x_px_per_sec = 0.0;
        self.velocity_y_px_per_sec = 0.0;
        self.accel_x_px_per_sec2 = 0.0;
        self.accel_y_px_per_sec2 = 0.0;
        self.filtered_samples = 0;
    }
}

// ============================================================================
// Section 6: Pipeline Jank Telemetry, Quality Adaptation & Unified Coordinator
// ============================================================================

/// Dominant pipeline stage responsible for frame time consumption or jank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FrameBottleneckPhase {
    /// No single stage dominated (balanced well within budget).
    #[default]
    Balanced = 0,
    /// Touch input dispatch and motion prediction.
    TouchInput = 1,
    /// Waiting on `engineLock` mutex contention.
    EngineLockContention = 2,
    /// Background JS timers and microtasks (`step_timers`).
    ScriptTimers = 3,
    /// CSS and animated image sampling (`advance_animations`).
    AnimationSampling = 4,
    /// CSS cascade and style recalculation.
    StyleRecalc = 5,
    /// Box tree layout and scroll anchoring.
    LayoutReflow = 6,
    /// Display list painting and scroll-blit rasterization.
    PaintAndBlit = 7,
    /// GPU command submission / surface swap wait.
    GpuSubmission = 8,
}

impl FrameBottleneckPhase {
    /// Static snake_case string label for diagnostics and JSON export.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::TouchInput => "touch_input",
            Self::EngineLockContention => "engine_lock_contention",
            Self::ScriptTimers => "script_timers",
            Self::AnimationSampling => "animation_sampling",
            Self::StyleRecalc => "style_recalc",
            Self::LayoutReflow => "layout_reflow",
            Self::PaintAndBlit => "paint_and_blit",
            Self::GpuSubmission => "gpu_submission",
        }
    }
}

/// Detailed per-phase nanosecond timing breakdown for a completed frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FramePhaseTimings {
    /// Monotonic frame sequence identifier.
    pub frame_id: u64,
    /// Hardware or Choreographer VSync timestamp in nanoseconds.
    pub vsync_timestamp_ns: FrameTimestampNs,
    /// Touch event processing and scroll offset update duration (ns).
    pub touch_input_ns: u64,
    /// Time spent waiting to acquire `engineLock` on the UI/render path (ns).
    pub lock_wait_ns: u64,
    /// JS `step_timers` / microtask slice duration executed in this frame (ns).
    pub script_timers_ns: u64,
    /// CSS and image animation sampling duration (ns).
    pub animation_sample_ns: u64,
    /// CSS style recalculation duration (ns).
    pub style_restyle_ns: u64,
    /// Layout / reflow / scroll anchoring duration (ns).
    pub layout_ns: u64,
    /// Display-list rasterization and scroll-blit shift duration (ns).
    pub paint_blit_ns: u64,
    /// GPU submission / eglSwapBuffers / surface commit duration (ns).
    pub gpu_submit_ns: u64,
    /// Observed total end-to-end frame duration in nanoseconds (`0` => auto-sum phases).
    pub total_frame_ns: u64,
    /// Target VSync budget in nanoseconds (`0` => use coordinator's active spec).
    pub vsync_budget_ns: u64,
    /// Whether this frame used incremental fast-blit scrolling.
    pub was_fast_blit: bool,
    /// Number of animation ticks/swaps coalesced during this frame.
    pub animations_coalesced: u64,
    /// Number of loading invalidations coalesced during this frame.
    pub loading_events_coalesced: u64,
}

impl FramePhaseTimings {
    /// Sum of all eight explicit phase durations in nanoseconds.
    #[inline]
    pub const fn sum_phases_ns(&self) -> u64 {
        self.touch_input_ns
            .saturating_add(self.lock_wait_ns)
            .saturating_add(self.script_timers_ns)
            .saturating_add(self.animation_sample_ns)
            .saturating_add(self.style_restyle_ns)
            .saturating_add(self.layout_ns)
            .saturating_add(self.paint_blit_ns)
            .saturating_add(self.gpu_submit_ns)
    }

    /// Effective total frame duration in nanoseconds (`max(total_frame_ns, sum_phases_ns)`
    /// when `total_frame_ns > 0`, otherwise `sum_phases_ns`).
    #[inline]
    pub const fn effective_total_ns(&self) -> u64 {
        let sum = self.sum_phases_ns();
        if self.total_frame_ns >= sum {
            self.total_frame_ns
        } else {
            sum
        }
    }

    /// Unaccounted frame overhead outside explicitly instrumented phases (ns).
    #[inline]
    pub const fn unaccounted_overhead_ns(&self) -> u64 {
        self.effective_total_ns().saturating_sub(self.sum_phases_ns())
    }

    /// Identifies the single phase consuming the largest share of frame time
    /// (requires >= 28% of effective total to avoid false attribution on fast frames).
    pub fn dominant_bottleneck(&self) -> FrameBottleneckPhase {
        let total = self.effective_total_ns();
        if total == 0 {
            return FrameBottleneckPhase::Balanced;
        }
        let candidates = [
            (self.touch_input_ns, FrameBottleneckPhase::TouchInput),
            (self.lock_wait_ns, FrameBottleneckPhase::EngineLockContention),
            (self.script_timers_ns, FrameBottleneckPhase::ScriptTimers),
            (self.animation_sample_ns, FrameBottleneckPhase::AnimationSampling),
            (self.style_restyle_ns, FrameBottleneckPhase::StyleRecalc),
            (self.layout_ns, FrameBottleneckPhase::LayoutReflow),
            (self.paint_blit_ns, FrameBottleneckPhase::PaintAndBlit),
            (self.gpu_submit_ns, FrameBottleneckPhase::GpuSubmission),
        ];
        let mut best_ns: u64 = 0;
        let mut best_phase = FrameBottleneckPhase::Balanced;
        for (ns, phase) in candidates {
            if ns > best_ns {
                best_ns = ns;
                best_phase = phase;
            }
        }
        if best_ns.saturating_mul(100) >= total.saturating_mul(28) {
            best_phase
        } else {
            FrameBottleneckPhase::Balanced
        }
    }

    /// Returns budget utilization ratio (`effective_total_ns / budget_ns`).
    #[inline]
    pub fn budget_utilization(&self, fallback_budget_ns: u64) -> f64 {
        let budget = if self.vsync_budget_ns > 0 {
            self.vsync_budget_ns
        } else {
            fallback_budget_ns
        }
        .max(1);
        self.effective_total_ns() as f64 / budget as f64
    }
}

/// Frame jank severity classification relative to the active VSync interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum JankSeverity {
    /// Completed comfortably within the VSync period (`<= 1.0x`).
    #[default]
    None = 0,
    /// Slightly exceeded VSync (`1.0x ..= 1.5x` period); 0-1 missed refreshes.
    Minor = 1,
    /// Noticeable stutter (`1.5x ..= 2.25x` period); 1-2 missed refreshes.
    Moderate = 2,
    /// Severe hitch (`2.25x ..= 4.5x` period); multiple dropped frames.
    Major = 3,
    /// Multi-frame UI freeze (`> 4.5x` period or `>= 100 ms`).
    Freeze = 4,
}

impl JankSeverity {
    /// Classifies frame jank severity from `frame_ns` and `vsync_period_ns`.
    pub fn classify(frame_ns: u64, vsync_period_ns: u64) -> Self {
        let period = vsync_period_ns.max(1_000_000);
        if frame_ns >= 100 * NS_PER_MS {
            return Self::Freeze;
        }
        let ratio = frame_ns as f64 / period as f64;
        if ratio <= 1.02 {
            Self::None
        } else if ratio <= 1.50 {
            Self::Minor
        } else if ratio <= 2.25 {
            Self::Moderate
        } else if ratio <= 4.50 {
            Self::Major
        } else {
            Self::Freeze
        }
    }

    /// Returns static string label for telemetry and JSON output.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minor => "minor",
            Self::Moderate => "moderate",
            Self::Major => "major",
            Self::Freeze => "freeze",
        }
    }

    /// Returns `true` if any deadline miss / jank occurred (`>= Minor`).
    #[inline]
    pub const fn is_jank(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Estimates whole VSync intervals dropped due to this frame duration.
    #[inline]
    pub const fn estimated_dropped_vsyncs(frame_ns: u64, vsync_period_ns: u64) -> u64 {
        let period = if vsync_period_ns == 0 { 1 } else { vsync_period_ns };
        if frame_ns <= period {
            0
        } else {
            frame_ns.saturating_sub(1) / period
        }
    }
}

/// Number of fixed latency histogram buckets in [`FrameLatencyHistogram`].
pub const LATENCY_HISTOGRAM_BUCKET_COUNT: usize = 13;

/// Upper bounds in microseconds for the 12 finite buckets (`13th` is `>= 500 ms`).
const LATENCY_BUCKET_UPPER_US: [u64; LATENCY_HISTOGRAM_BUCKET_COUNT - 1] = [
    2_000,   // < 2 ms
    4_000,   // 2..4 ms
    6_000,   // 4..6 ms
    8_334,   // 6..8.33 ms (120Hz budget)
    11_112,  // 8.33..11.11 ms (90Hz budget)
    16_667,  // 11.11..16.67 ms (60Hz budget)
    25_000,  // 16.67..25 ms
    33_334,  // 25..33.33 ms (2x 60Hz)
    50_000,  // 33.33..50 ms
    100_000, // 50..100 ms
    250_000, // 100..250 ms
    500_000, // 250..500 ms
];

/// Static labels corresponding to each bucket of [`FrameLatencyHistogram`].
pub const LATENCY_BUCKET_LABELS: [&str; LATENCY_HISTOGRAM_BUCKET_COUNT] = [
    "<2ms",
    "2-4ms",
    "4-6ms",
    "6-8.3ms",
    "8.3-11.1ms",
    "11.1-16.7ms",
    "16.7-25ms",
    "25-33.3ms",
    "33.3-50ms",
    "50-100ms",
    "100-250ms",
    "250-500ms",
    ">=500ms",
];

/// Fixed-bucket frame duration histogram aligned to 120Hz/90Hz/60Hz VSync thresholds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameLatencyHistogram {
    buckets: [u64; LATENCY_HISTOGRAM_BUCKET_COUNT],
    total_samples: u64,
}

impl Default for FrameLatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameLatencyHistogram {
    /// Creates an empty histogram.
    pub const fn new() -> Self {
        Self { buckets: [0u64; LATENCY_HISTOGRAM_BUCKET_COUNT], total_samples: 0 }
    }

    /// Records a frame duration in nanoseconds into the matching bucket.
    pub fn record_ns(&mut self, duration_ns: u64) {
        let us = duration_ns / NS_PER_US;
        let mut idx = LATENCY_HISTOGRAM_BUCKET_COUNT - 1;
        for (i, &upper_us) in LATENCY_BUCKET_UPPER_US.iter().enumerate() {
            if us < upper_us {
                idx = i;
                break;
            }
        }
        self.buckets[idx] = self.buckets[idx].saturating_add(1);
        self.total_samples = self.total_samples.saturating_add(1);
    }

    /// Returns raw counts across all 13 buckets.
    #[inline]
    pub const fn counts(&self) -> &[u64; LATENCY_HISTOGRAM_BUCKET_COUNT] {
        &self.buckets
    }

    /// Returns total recorded samples.
    #[inline]
    pub const fn total_samples(&self) -> u64 {
        self.total_samples
    }

    /// Returns percentage `[0.0, 100.0]` of frames that finished `<= max_ms`.
    pub fn fraction_within_ms(&self, max_ms: f64) -> f64 {
        if self.total_samples == 0 {
            return 100.0;
        }
        let target_us = (sanitize_finite_f64(max_ms, 16.667).max(0.0) * 1000.0).round() as u64;
        let mut count: u64 = 0;
        for (i, &upper_us) in LATENCY_BUCKET_UPPER_US.iter().enumerate() {
            if upper_us <= target_us {
                count = count.saturating_add(self.buckets[i]);
            }
        }
        (count as f64 / self.total_samples as f64) * 100.0
    }

    /// Clears all histogram buckets.
    pub fn clear(&mut self) {
        self.buckets = [0u64; LATENCY_HISTOGRAM_BUCKET_COUNT];
        self.total_samples = 0;
    }
}

/// Recorded jank incident retained in [`JankBurstDetector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JankIncidentRecord {
    /// Frame identifier.
    pub frame_id: u64,
    /// VSync timestamp when the frame started.
    pub timestamp_ns: FrameTimestampNs,
    /// Total frame duration in nanoseconds.
    pub frame_ns: u64,
    /// Classified jank severity.
    pub severity: JankSeverity,
    /// Dominant pipeline bottleneck phase.
    pub bottleneck: FrameBottleneckPhase,
    /// Estimated dropped VSync count.
    pub dropped_vsyncs: u64,
}

/// Tracks jank bursts, consecutive clean-frame streaks, and bottleneck attribution.
#[derive(Debug, Clone)]
pub struct JankBurstDetector {
    recent_incidents: VecDeque<JankIncidentRecord>,
    max_history: usize,
    consecutive_jank_frames: u32,
    consecutive_clean_frames: u32,
    longest_jank_streak: u32,
    total_frames: u64,
    jank_frames: u64,
    minor_jank_frames: u64,
    moderate_jank_frames: u64,
    major_jank_frames: u64,
    freeze_frames: u64,
    dropped_vsyncs_total: u64,
    bottleneck_counts: [u64; 9],
}

impl Default for JankBurstDetector {
    fn default() -> Self {
        Self::new(DEFAULT_JANK_HISTORY_LEN)
    }
}

impl JankBurstDetector {
    /// Creates a detector retaining up to `max_history` recent jank incidents.
    pub fn new(max_history: usize) -> Self {
        let cap = max_history.max(8);
        Self {
            recent_incidents: VecDeque::with_capacity(cap),
            max_history: cap,
            consecutive_jank_frames: 0,
            consecutive_clean_frames: 0,
            longest_jank_streak: 0,
            total_frames: 0,
            jank_frames: 0,
            minor_jank_frames: 0,
            moderate_jank_frames: 0,
            major_jank_frames: 0,
            freeze_frames: 0,
            dropped_vsyncs_total: 0,
            bottleneck_counts: [0u64; 9],
        }
    }

    /// Evaluates a completed frame and updates jank streaks and bottleneck counts.
    pub fn observe(&mut self, timings: &FramePhaseTimings, vsync_period_ns: u64) -> JankSeverity {
        let effective_ns = timings.effective_total_ns();
        let severity = JankSeverity::classify(effective_ns, vsync_period_ns);
        let dropped = JankSeverity::estimated_dropped_vsyncs(effective_ns, vsync_period_ns);
        let bottleneck = timings.dominant_bottleneck();

        self.total_frames = self.total_frames.saturating_add(1);
        self.dropped_vsyncs_total = self.dropped_vsyncs_total.saturating_add(dropped);

        if severity.is_jank() {
            self.jank_frames = self.jank_frames.saturating_add(1);
            self.consecutive_jank_frames = self.consecutive_jank_frames.saturating_add(1);
            self.consecutive_clean_frames = 0;
            self.longest_jank_streak = self.longest_jank_streak.max(self.consecutive_jank_frames);

            match severity {
                JankSeverity::Minor => self.minor_jank_frames += 1,
                JankSeverity::Moderate => self.moderate_jank_frames += 1,
                JankSeverity::Major => self.major_jank_frames += 1,
                JankSeverity::Freeze => self.freeze_frames += 1,
                JankSeverity::None => {}
            }

            let b_idx = (bottleneck as usize).min(self.bottleneck_counts.len() - 1);
            self.bottleneck_counts[b_idx] = self.bottleneck_counts[b_idx].saturating_add(1);

            if self.recent_incidents.len() >= self.max_history {
                self.recent_incidents.pop_front();
            }
            self.recent_incidents.push_back(JankIncidentRecord {
                frame_id: timings.frame_id,
                timestamp_ns: timings.vsync_timestamp_ns,
                frame_ns: effective_ns,
                severity,
                bottleneck,
                dropped_vsyncs: dropped,
            });
        } else {
            self.consecutive_jank_frames = 0;
            self.consecutive_clean_frames = self.consecutive_clean_frames.saturating_add(1);
        }

        severity
    }

    /// Returns the most frequent bottleneck phase across jank frames.
    pub fn primary_bottleneck(&self) -> FrameBottleneckPhase {
        let phases = [
            FrameBottleneckPhase::Balanced,
            FrameBottleneckPhase::TouchInput,
            FrameBottleneckPhase::EngineLockContention,
            FrameBottleneckPhase::ScriptTimers,
            FrameBottleneckPhase::AnimationSampling,
            FrameBottleneckPhase::StyleRecalc,
            FrameBottleneckPhase::LayoutReflow,
            FrameBottleneckPhase::PaintAndBlit,
            FrameBottleneckPhase::GpuSubmission,
        ];
        let mut best_count = 0u64;
        let mut best = FrameBottleneckPhase::Balanced;
        for (i, &cnt) in self.bottleneck_counts.iter().enumerate() {
            if i > 0 && cnt > best_count {
                best_count = cnt;
                best = phases[i];
            }
        }
        best
    }

    /// Returns jank rate as a percentage `[0.0, 100.0]`.
    #[inline]
    pub fn jank_rate_pct(&self) -> f64 {
        if self.total_frames == 0 {
            0.0
        } else {
            (self.jank_frames as f64 / self.total_frames as f64) * 100.0
        }
    }

    /// Returns recent jank incident records.
    #[inline]
    pub fn recent_incidents(&self) -> &VecDeque<JankIncidentRecord> {
        &self.recent_incidents
    }

    /// Resets jank counters and incident history.
    pub fn reset(&mut self) {
        self.recent_incidents.clear();
        self.consecutive_jank_frames = 0;
        self.consecutive_clean_frames = 0;
        self.longest_jank_streak = 0;
        self.total_frames = 0;
        self.jank_frames = 0;
        self.minor_jank_frames = 0;
        self.moderate_jank_frames = 0;
        self.major_jank_frames = 0;
        self.freeze_frames = 0;
        self.dropped_vsyncs_total = 0;
        self.bottleneck_counts = [0u64; 9];
    }
}

/// Adaptive rendering quality tier dynamically tuned by frame pacing and thermal state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum QualityTier {
    /// Full 120/144 Hz cadence, full animation rate, backdrop blur & prediction enabled.
    Ultra = 0,
    /// High fidelity (up to 120 Hz), slight background throttling under load.
    #[default]
    High = 1,
    /// Balanced 60-90 Hz profile with spinner throttling and moderate image batching.
    Balanced = 2,
    /// Constrained mode under sustained frame pressure or moderate thermal load.
    Constrained = 3,
    /// Emergency fluidity protection: aggressive animation backoff, blur bypass, strict timer caps.
    Emergency = 4,
}

impl QualityTier {
    /// Static string label for telemetry and JSON output.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ultra => "ultra",
            Self::High => "high",
            Self::Balanced => "balanced",
            Self::Constrained => "constrained",
            Self::Emergency => "emergency",
        }
    }

    /// Returns the concrete operational profile for this tier.
    pub const fn profile(self) -> QualityTierProfile {
        match self {
            Self::Ultra => QualityTierProfile {
                tier: Self::Ultra,
                allow_backdrop_blur: true,
                enable_motion_prediction: true,
                animation_interval_floor_ms: 8,
                max_loading_batch_size: 16,
                background_script_scale: 1.0,
            },
            Self::High => QualityTierProfile {
                tier: Self::High,
                allow_backdrop_blur: true,
                enable_motion_prediction: true,
                animation_interval_floor_ms: 16,
                max_loading_batch_size: 12,
                background_script_scale: 0.90,
            },
            Self::Balanced => QualityTierProfile {
                tier: Self::Balanced,
                allow_backdrop_blur: true,
                enable_motion_prediction: true,
                animation_interval_floor_ms: 24,
                max_loading_batch_size: 8,
                background_script_scale: 0.70,
            },
            Self::Constrained => QualityTierProfile {
                tier: Self::Constrained,
                allow_backdrop_blur: false,
                enable_motion_prediction: true,
                animation_interval_floor_ms: 40,
                max_loading_batch_size: 4,
                background_script_scale: 0.50,
            },
            Self::Emergency => QualityTierProfile {
                tier: Self::Emergency,
                allow_backdrop_blur: false,
                enable_motion_prediction: false,
                animation_interval_floor_ms: 66,
                max_loading_batch_size: 2,
                background_script_scale: 0.30,
            },
        }
    }

    /// Steps one tier tighter toward `Emergency`.
    #[inline]
    pub const fn degrade_one(self) -> Self {
        match self {
            Self::Ultra => Self::High,
            Self::High => Self::Balanced,
            Self::Balanced => Self::Constrained,
            Self::Constrained | Self::Emergency => Self::Emergency,
        }
    }

    /// Steps one tier higher toward `Ultra`.
    #[inline]
    pub const fn upgrade_one(self) -> Self {
        match self {
            Self::Ultra | Self::High => Self::Ultra,
            Self::Balanced => Self::High,
            Self::Constrained => Self::Balanced,
            Self::Emergency => Self::Constrained,
        }
    }
}

/// Concrete scheduling parameters derived from [`QualityTier`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityTierProfile {
    /// Active quality tier.
    pub tier: QualityTier,
    /// Whether expensive `backdrop-filter` blur effects should be rendered at full resolution.
    pub allow_backdrop_blur: bool,
    /// Whether lookahead scroll motion prediction is active.
    pub enable_motion_prediction: bool,
    /// Floor interval (ms) for non-scroll-linked CSS animations.
    pub animation_interval_floor_ms: u64,
    /// Maximum progressive paint batch items per flush.
    pub max_loading_batch_size: usize,
    /// Multiplier applied to idle background JS timer slices.
    pub background_script_scale: f64,
}

/// Hysteresis-guarded controller that adjusts [`QualityTier`] smoothly without
/// rapid oscillation when frame times hover near a VSync boundary.
#[derive(Debug, Clone)]
pub struct QualityTierController {
    current_tier: QualityTier,
    last_transition_ns: FrameTimestampNs,
    min_dwell_upgrade_ns: u64,
    min_dwell_downgrade_ns: u64,
    transition_count: u64,
}

impl Default for QualityTierController {
    fn default() -> Self {
        Self::new(QualityTier::High)
    }
}

impl QualityTierController {
    /// Creates a controller starting at `initial_tier`.
    pub const fn new(initial_tier: QualityTier) -> Self {
        Self {
            current_tier: initial_tier,
            last_transition_ns: FrameTimestampNs::ZERO,
            min_dwell_upgrade_ns: 1_200 * NS_PER_MS,
            min_dwell_downgrade_ns: 200 * NS_PER_MS,
            transition_count: 0,
        }
    }

    /// Returns the active [`QualityTier`].
    #[inline]
    pub const fn tier(&self) -> QualityTier {
        self.current_tier
    }

    /// Returns the total number of tier transitions performed.
    #[inline]
    pub const fn transition_count(&self) -> u64 {
        self.transition_count
    }

    /// Evaluates current frame jank streaks, P95 latency, and thermal tier to
    /// decide whether to step quality down (fast) or up (conservative).
    pub fn evaluate(
        &mut self,
        now_ns: FrameTimestampNs,
        burst: &JankBurstDetector,
        latency: &PercentileSummary,
        vsync_period_ns: u64,
        thermal: ThermalHeadroomTier,
    ) -> QualityTier {
        let elapsed = now_ns.elapsed_since_ns(self.last_transition_ns);
        let period = vsync_period_ns.max(1) as f64;
        let p95_ratio = if latency.count >= 8 {
            latency.p95_ns as f64 / period
        } else {
            0.75
        };

        let thermal_floor = match thermal {
            ThermalHeadroomTier::Nominal => QualityTier::Ultra,
            ThermalHeadroomTier::LightThrottling => QualityTier::High,
            ThermalHeadroomTier::ModerateThrottling => QualityTier::Balanced,
            ThermalHeadroomTier::SevereThrottling => QualityTier::Constrained,
            ThermalHeadroomTier::Critical => QualityTier::Emergency,
        };

        let mut next = self.current_tier;
        if next < thermal_floor {
            next = thermal_floor;
        } else if (burst.consecutive_jank_frames >= 3
            || (burst.consecutive_jank_frames >= 1 && p95_ratio > 1.35))
            && (self.transition_count == 0 || elapsed >= self.min_dwell_downgrade_ns)
        {
            next = self.current_tier.degrade_one().max(thermal_floor);
        } else if burst.consecutive_clean_frames >= 36
            && p95_ratio < 0.85
            && self.current_tier > thermal_floor
            && elapsed >= self.min_dwell_upgrade_ns
        {
            next = self.current_tier.upgrade_one().max(thermal_floor);
        }

        if next != self.current_tier {
            self.current_tier = next;
            self.last_transition_ns = now_ns;
            self.transition_count = self.transition_count.saturating_add(1);
        }
        self.current_tier
    }

    /// Resets tier state back to default.
    pub fn reset(&mut self, tier: QualityTier) {
        self.current_tier = tier;
        self.last_transition_ns = FrameTimestampNs::ZERO;
    }
}

/// Raw pointer/touch sample ingested from Android `MotionEvent` batching.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawTouchSample {
    /// Event timestamp in nanoseconds.
    pub timestamp_ns: FrameTimestampNs,
    /// Horizontal position in device pixels.
    pub x_px: f32,
    /// Vertical position in device pixels.
    pub y_px: f32,
}

/// Resampled touch delta aligned to a hardware VSync sample time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResampledTouchFrame {
    /// Target VSync timestamp.
    pub vsync_ns: FrameTimestampNs,
    /// Resampled horizontal displacement (px).
    pub dx_px: f32,
    /// Resampled vertical displacement (px).
    pub dy_px: f32,
    /// Number of raw `MotionEvent` samples consumed.
    pub coalesced_raw_count: usize,
    /// Whether linear interpolation between bracketing samples was used.
    pub interpolated: bool,
    /// Lookahead prediction horizon applied (ms), if any.
    pub predicted_horizon_ms: f64,
}

/// Resamples asynchronous Android touch-input streams (often 60Hz/120Hz/240Hz
/// non-aligned) onto exact Choreographer VSync frame times to prevent
/// beat-frequency scroll stutter.
#[derive(Debug, Clone)]
pub struct TouchInputResampler {
    samples: VecDeque<RawTouchSample>,
    last_consumed_pos: Option<(f32, f32)>,
    sample_offset_ns: u64,
    max_buffer_len: usize,
}

impl Default for TouchInputResampler {
    fn default() -> Self {
        Self::new(4_000_000)
    }
}

impl TouchInputResampler {
    /// Creates a resampler looking `sample_offset_ns` behind VSync for interpolation.
    pub fn new(sample_offset_ns: u64) -> Self {
        Self {
            samples: VecDeque::with_capacity(32),
            last_consumed_pos: None,
            sample_offset_ns: sample_offset_ns.min(12_000_000),
            max_buffer_len: 64,
        }
    }

    /// Records a raw touch coordinate sample.
    pub fn push_sample(&mut self, sample: RawTouchSample) {
        let clean = RawTouchSample {
            timestamp_ns: sample.timestamp_ns,
            x_px: sanitize_finite_f32(sample.x_px, 0.0),
            y_px: sanitize_finite_f32(sample.y_px, 0.0),
        };
        if self.samples.len() >= self.max_buffer_len {
            self.samples.pop_front();
        }
        if self.last_consumed_pos.is_none() {
            self.last_consumed_pos = Some((clean.x_px, clean.y_px));
        }
        self.samples.push_back(clean);
    }

    /// Resamples buffered raw samples at `vsync_ns - sample_offset_ns`, applying
    /// `predictor` lookahead when the latest raw sample trails the target sample time.
    pub fn resample_for_vsync(
        &mut self,
        vsync_ns: FrameTimestampNs,
        predictor: &ScrollMotionPredictor,
        enable_prediction: bool,
    ) -> ResampledTouchFrame {
        if self.samples.is_empty() {
            return ResampledTouchFrame {
                vsync_ns,
                dx_px: 0.0,
                dy_px: 0.0,
                coalesced_raw_count: 0,
                interpolated: false,
                predicted_horizon_ms: 0.0,
            };
        }

        let target_ns = FrameTimestampNs(vsync_ns.0.saturating_sub(self.sample_offset_ns));
        let count = self.samples.len();

        // Find bracketing pair (prev <= target < next) for linear interpolation.
        let mut prev_pos = self.last_consumed_pos.unwrap_or((self.samples[0].x_px, self.samples[0].y_px));
        let mut interpolated = false;
        let mut predicted_horizon_ms = 0.0;
        let mut target_pos = self.samples.back().map_or(prev_pos, |s| (s.x_px, s.y_px));

        let mut bracket_idx: Option<usize> = None;
        for i in 0..count.saturating_sub(1) {
            if self.samples[i].timestamp_ns <= target_ns && self.samples[i + 1].timestamp_ns >= target_ns {
                bracket_idx = Some(i);
                break;
            }
        }

        if let Some(i) = bracket_idx {
            let a = self.samples[i];
            let b = self.samples[i + 1];
            let span = b.timestamp_ns.elapsed_since_ns(a.timestamp_ns);
            if span > 0 {
                let frac = target_ns.elapsed_since_ns(a.timestamp_ns) as f32 / span as f32;
                target_pos = (
                    a.x_px + (b.x_px - a.x_px) * frac,
                    a.y_px + (b.y_px - a.y_px) * frac,
                );
                interpolated = true;
            }
            // Drop samples strictly older than `a` to keep buffer bounded.
            for _ in 0..i {
                self.samples.pop_front();
            }
        } else if let Some(last) = self.samples.back().copied() {
            target_pos = (last.x_px, last.y_px);
            if enable_prediction && target_ns > last.timestamp_ns {
                let gap_ms = (target_ns.elapsed_since_ns(last.timestamp_ns) as f64 / NS_PER_MS as f64)
                    .min(8.0);
                let (pred_dx, pred_dy) = predictor.predict_delta_ahead_ms(gap_ms);
                target_pos.0 += pred_dx;
                target_pos.1 += pred_dy;
                predicted_horizon_ms = gap_ms;
            }
            // Keep only the latest sample as anchor.
            while self.samples.len() > 1 {
                self.samples.pop_front();
            }
        }

        let dx = target_pos.0 - prev_pos.0;
        let dy = target_pos.1 - prev_pos.1;
        prev_pos = target_pos;
        self.last_consumed_pos = Some(prev_pos);

        ResampledTouchFrame {
            vsync_ns,
            dx_px: dx,
            dy_px: dy,
            coalesced_raw_count: count,
            interpolated,
            predicted_horizon_ms,
        }
    }

    /// Clears buffered samples on touch up/cancel.
    pub fn reset(&mut self) {
        self.samples.clear();
        self.last_consumed_pos = None;
    }
}

/// Identifies either the root document viewport or an inner `overflow` scroll container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ScrollTargetId {
    /// Root document viewport scroller.
    #[default]
    RootViewport,
    /// Inner element scroll container keyed by DOM `NodeId`.
    ElementScroller(u64),
}

/// Scroll offset and bounds state for a single scroller, supporting exact
/// clamping and scroll-chaining residual propagation to parent scrollers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollContainerState {
    /// Target identifier.
    pub target: ScrollTargetId,
    /// Current horizontal scroll offset in CSS pixels.
    pub scroll_x: f32,
    /// Current vertical scroll offset in CSS pixels.
    pub scroll_y: f32,
    /// Maximum scrollable X offset (`content_width - viewport_width`, `>= 0`).
    pub max_scroll_x: f32,
    /// Maximum scrollable Y offset (`content_height - viewport_height`, `>= 0`).
    pub max_scroll_y: f32,
}

impl ScrollContainerState {
    /// Creates a new clamped scroll container state.
    pub fn new(target: ScrollTargetId, max_scroll_x: f32, max_scroll_y: f32) -> Self {
        Self {
            target,
            scroll_x: 0.0,
            scroll_y: 0.0,
            max_scroll_x: sanitize_finite_f32(max_scroll_x, 0.0).max(0.0),
            max_scroll_y: sanitize_finite_f32(max_scroll_y, 0.0).max(0.0),
        }
    }

    /// Applies `(dx, dy)` clamped to `[0..max_scroll_x, 0..max_scroll_y]` and
    /// returns `((applied_dx, applied_dy), (unconsumed_dx, unconsumed_dy))` for
    /// CSS scroll-chaining (`overscroll-behavior`).
    pub fn apply_delta(&mut self, dx: f32, dy: f32) -> ((f32, f32), (f32, f32)) {
        let sdx = sanitize_finite_f32(dx, 0.0);
        let sdy = sanitize_finite_f32(dy, 0.0);
        let old_x = self.scroll_x;
        let old_y = self.scroll_y;
        let new_x = (old_x + sdx).clamp(0.0, self.max_scroll_x);
        let new_y = (old_y + sdy).clamp(0.0, self.max_scroll_y);
        self.scroll_x = new_x;
        self.scroll_y = new_y;

        let applied_x = new_x - old_x;
        let applied_y = new_y - old_y;
        ((applied_x, applied_y), (sdx - applied_x, sdy - applied_y))
    }
}

/// Manages root viewport + active inner element scroll containers with gesture
/// latching and scroll-chaining fallback to the root viewport.
#[derive(Debug, Clone)]
pub struct MultiScrollerArbiter {
    root: ScrollContainerState,
    elements: HashMap<u64, ScrollContainerState>,
    latched_target: ScrollTargetId,
}

impl Default for MultiScrollerArbiter {
    fn default() -> Self {
        Self::new(0.0, 0.0)
    }
}

impl MultiScrollerArbiter {
    /// Creates an arbiter with root viewport scroll bounds.
    pub fn new(max_root_x: f32, max_root_y: f32) -> Self {
        Self {
            root: ScrollContainerState::new(ScrollTargetId::RootViewport, max_root_x, max_root_y),
            elements: HashMap::new(),
            latched_target: ScrollTargetId::RootViewport,
        }
    }

    /// Updates root scroll bounds and clamps current offset.
    pub fn set_root_bounds(&mut self, max_x: f32, max_y: f32) {
        self.root.max_scroll_x = sanitize_finite_f32(max_x, 0.0).max(0.0);
        self.root.max_scroll_y = sanitize_finite_f32(max_y, 0.0).max(0.0);
        self.root.scroll_x = self.root.scroll_x.clamp(0.0, self.root.max_scroll_x);
        self.root.scroll_y = self.root.scroll_y.clamp(0.0, self.root.max_scroll_y);
    }

    /// Registers or updates an element scroller's bounds.
    pub fn upsert_element_scroller(&mut self, node_id: u64, max_x: f32, max_y: f32) {
        let entry = self
            .elements
            .entry(node_id)
            .or_insert_with(|| ScrollContainerState::new(ScrollTargetId::ElementScroller(node_id), max_x, max_y));
        entry.max_scroll_x = sanitize_finite_f32(max_x, 0.0).max(0.0);
        entry.max_scroll_y = sanitize_finite_f32(max_y, 0.0).max(0.0);
        entry.scroll_x = entry.scroll_x.clamp(0.0, entry.max_scroll_x);
        entry.scroll_y = entry.scroll_y.clamp(0.0, entry.max_scroll_y);
    }

    /// Latches the current gesture onto `target`.
    pub fn latch_target(&mut self, target: ScrollTargetId) {
        self.latched_target = target;
    }

    /// Routes `(dx, dy)` to the latched scroller and chains any unconsumed
    /// overflow delta to the root viewport when `allow_chaining` is true.
    pub fn route_delta(
        &mut self,
        dx: f32,
        dy: f32,
        allow_chaining: bool,
    ) -> (ScrollTargetId, (f32, f32), (f32, f32)) {
        match self.latched_target {
            ScrollTargetId::RootViewport => {
                let (applied, _) = self.root.apply_delta(dx, dy);
                (ScrollTargetId::RootViewport, applied, (0.0, 0.0))
            }
            ScrollTargetId::ElementScroller(node_id) => {
                if let Some(elem) = self.elements.get_mut(&node_id) {
                    let (elem_applied, rem) = elem.apply_delta(dx, dy);
                    let root_applied = if allow_chaining && (rem.0.abs() > 0.0 || rem.1.abs() > 0.0)
                    {
                        self.root.apply_delta(rem.0, rem.1).0
                    } else {
                        (0.0, 0.0)
                    };
                    (ScrollTargetId::ElementScroller(node_id), elem_applied, root_applied)
                } else {
                    let (applied, _) = self.root.apply_delta(dx, dy);
                    (ScrollTargetId::RootViewport, applied, (0.0, 0.0))
                }
            }
        }
    }

    /// Returns current root scroll coordinates `(scroll_x, scroll_y)`.
    #[inline]
    pub const fn root_scroll(&self) -> (f32, f32) {
        (self.root.scroll_x, self.root.scroll_y)
    }

    /// Sets root scroll coordinates explicitly (clamped to bounds).
    pub fn set_root_scroll(&mut self, scroll_x: f32, scroll_y: f32) {
        self.root.scroll_x = sanitize_finite_f32(scroll_x, 0.0).clamp(0.0, self.root.max_scroll_x);
        self.root.scroll_y = sanitize_finite_f32(scroll_y, 0.0).clamp(0.0, self.root.max_scroll_y);
    }

    /// Returns an element scroller's current offset, if registered.
    pub fn element_scroll(&self, node_id: u64) -> Option<(f32, f32)> {
        self.elements.get(&node_id).map(|s| (s.scroll_x, s.scroll_y))
    }

    /// Resets scrollers on navigation.
    pub fn reset(&mut self) {
        self.root.scroll_x = 0.0;
        self.root.scroll_y = 0.0;
        self.root.max_scroll_x = 0.0;
        self.root.max_scroll_y = 0.0;
        self.elements.clear();
        self.latched_target = ScrollTargetId::RootViewport;
    }
}

/// Comprehensive health & smoothness readout across all scheduler subsystems.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollingHealthSnapshot {
    /// Total frames recorded.
    pub total_frames: u64,
    /// Total frames exceeding VSync budget (`>= Minor`).
    pub jank_frames: u64,
    /// Minor jank frame count.
    pub minor_jank_frames: u64,
    /// Moderate jank frame count.
    pub moderate_jank_frames: u64,
    /// Major jank frame count.
    pub major_jank_frames: u64,
    /// Freeze frame count (`> 4.5x` VSync or `>= 100 ms`).
    pub freeze_frames: u64,
    /// Jank rate percentage (`0.0..=100.0`).
    pub jank_rate_pct: f64,
    /// Cumulative estimated dropped VSync refreshes.
    pub dropped_vsyncs_total: u64,
    /// P50 frame duration in milliseconds.
    pub p50_frame_ms: f64,
    /// P90 frame duration in milliseconds.
    pub p90_frame_ms: f64,
    /// P95 frame duration in milliseconds.
    pub p95_frame_ms: f64,
    /// P99 frame duration in milliseconds.
    pub p99_frame_ms: f64,
    /// Maximum frame duration in the rolling window (ms).
    pub max_frame_ms: f64,
    /// P95 UI `engineLock` acquisition wait duration (ms).
    pub lock_wait_p95_ms: f64,
    /// Percentage of scroll frames satisfied via incremental pixel-shift blit.
    pub fast_blit_ratio_pct: f64,
    /// Percentage of animation ticks where DOM restyle was avoided.
    pub restyle_coalesce_savings_pct: f64,
    /// Percentage of animation ticks where framebuffer repaint was avoided.
    pub repaint_coalesce_savings_pct: f64,
    /// Percentage reduction in relayout/paint passes during loading bursts.
    pub loading_paint_reduction_pct: f64,
    /// Active refresh rate in Hz.
    pub active_refresh_hz: u32,
    /// Cadence stability score (`0..=100`).
    pub cadence_stability_score: u8,
    /// Active adaptive quality tier.
    pub quality_tier: QualityTier,
    /// Active touch/scroll phase.
    pub current_touch_phase: TouchScrollPhase,
    /// Active page load burst stage.
    pub current_load_stage: LoadBurstStage,
    /// Active thermal throttling tier.
    pub thermal_tier: ThermalHeadroomTier,
    /// Primary bottleneck phase across jank frames.
    pub primary_bottleneck: FrameBottleneckPhase,
    /// Composite scrolling smoothness score (`0..=100`).
    pub smoothness_score_0_to_100: f64,
}

/// Weighted sub-scores explaining [`ScrollingHealthSnapshot::smoothness_score_0_to_100`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SmoothnessScoreBreakdown {
    /// VSync deadline adherence sub-score (`0..=100`, weight 35%).
    pub frame_pacing_score: f64,
    /// Absence of severe/major jank spikes (`0..=100`, weight 25%).
    pub jank_freedom_score: f64,
    /// UI thread freedom from `engineLock` waits (`0..=100`, weight 15%).
    pub lock_freedom_score: f64,
    /// Scroll-blit rasterization efficiency (`0..=100`, weight 15%).
    pub fast_blit_efficiency_score: f64,
    /// Animation & loading burst coalescing efficiency (`0..=100`, weight 10%).
    pub coalesce_efficiency_score: f64,
    /// Composite weighted smoothness score (`0..=100`).
    pub total_score: f64,
}

/// Health classification for an individual scheduler subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SubsystemStatusKind {
    /// Subsystem operating smoothly within target budgets.
    #[default]
    Healthy,
    /// Subsystem experiencing moderate pressure or throttling.
    Degraded,
    /// Subsystem experiencing severe contention, freezes, or fallback churn.
    Critical,
}

impl SubsystemStatusKind {
    /// Static string label for JSON serialization.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
        }
    }
}

/// Diagnostic health entry for one subsystem of [`SmoothScrollCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemHealthReport {
    /// Subsystem name.
    pub subsystem: &'static str,
    /// Operational health state.
    pub status: SubsystemStatusKind,
    /// Concise diagnostic summary string.
    pub summary: String,
}

/// Quantitative delta between two [`ScrollingHealthSnapshot`] measurements
/// (for A/B scroll regressions and phase-by-phase verification).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollTelemetryDiff {
    /// Change in frames recorded (`after - before`).
    pub frames_delta: i64,
    /// Change in jank rate percentage points (`after - before`; negative = better).
    pub jank_rate_delta_pct: f64,
    /// Change in P95 frame time (ms; negative = faster).
    pub p95_frame_delta_ms: f64,
    /// Change in P99 frame time (ms; negative = faster).
    pub p99_frame_delta_ms: f64,
    /// Change in fast-blit ratio percentage points (positive = better).
    pub fast_blit_delta_pct: f64,
    /// Change in composite smoothness score (positive = smoother).
    pub smoothness_score_delta: f64,
}

impl ScrollTelemetryDiff {
    /// Computes the signed delta `after - before`.
    pub fn between(before: &ScrollingHealthSnapshot, after: &ScrollingHealthSnapshot) -> Self {
        Self {
            frames_delta: (after.total_frames as i128 - before.total_frames as i128)
                .clamp(i64::MIN as i128, i64::MAX as i128) as i64,
            jank_rate_delta_pct: after.jank_rate_pct - before.jank_rate_pct,
            p95_frame_delta_ms: after.p95_frame_ms - before.p95_frame_ms,
            p99_frame_delta_ms: after.p99_frame_ms - before.p99_frame_ms,
            fast_blit_delta_pct: after.fast_blit_ratio_pct - before.fast_blit_ratio_pct,
            smoothness_score_delta: after.smoothness_score_0_to_100 - before.smoothness_score_0_to_100,
        }
    }
}

// ----------------------------------------------------------------------------
// Manual RFC-8259 Safe JSON Serializer
// ----------------------------------------------------------------------------

/// Zero-dependency RFC-8259 compliant JSON writer supporting compact and
/// indented formatting, full string control-character escaping, and finite float
/// sanitization (`NaN`/`Inf` safely serialized as `0.0`).
#[derive(Debug, Clone)]
struct JsonWriter {
    buf: String,
    pretty: bool,
    depth: usize,
    needs_comma: Vec<bool>,
}

impl JsonWriter {
    fn new(pretty: bool) -> Self {
        Self {
            buf: String::with_capacity(2_048),
            pretty,
            depth: 0,
            needs_comma: Vec::with_capacity(16),
        }
    }

    fn push_indent(&mut self) {
        if self.pretty {
            self.buf.push('\n');
            for _ in 0..self.depth {
                self.buf.push_str("  ");
            }
        }
    }

    fn before_value(&mut self) {
        if let Some(last) = self.needs_comma.last_mut() {
            if *last {
                self.buf.push(',');
            }
            *last = true;
            if self.pretty {
                self.push_indent();
            }
        }
    }

    fn begin_object(&mut self) {
        self.before_value();
        self.buf.push('{');
        self.depth += 1;
        self.needs_comma.push(false);
    }

    fn end_object(&mut self) {
        let had_items = self.needs_comma.pop().unwrap_or(false);
        self.depth = self.depth.saturating_sub(1);
        if had_items {
            self.push_indent();
        }
        self.buf.push('}');
    }

    fn end_array(&mut self) {
        let had_items = self.needs_comma.pop().unwrap_or(false);
        self.depth = self.depth.saturating_sub(1);
        if had_items {
            self.push_indent();
        }
        self.buf.push(']');
    }

    fn write_key(&mut self, key: &str) {
        if let Some(last) = self.needs_comma.last_mut() {
            if *last {
                self.buf.push(',');
            }
            *last = false; // Value following this key sets comma true via before_value? No:
        }
        // In an object, write_key handles comma & indent; the value must not emit another comma/indent!
        if self.pretty {
            self.push_indent();
        }
        self.write_escaped_str(key);
        if self.pretty {
            self.buf.push_str(": ");
        } else {
            self.buf.push(':');
        }
    }

    fn begin_object_field(&mut self, key: &str) {
        self.write_key(key);
        self.buf.push('{');
        self.depth += 1;
        self.needs_comma.push(false);
    }

    fn end_object_field(&mut self) {
        self.end_object();
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn begin_array_field(&mut self, key: &str) {
        self.write_key(key);
        self.buf.push('[');
        self.depth += 1;
        self.needs_comma.push(false);
    }

    fn end_array_field(&mut self) {
        self.end_array();
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn field_str(&mut self, key: &str, value: &str) {
        self.write_key(key);
        self.write_escaped_str(value);
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn field_u64(&mut self, key: &str, value: u64) {
        self.write_key(key);
        let _ = write!(self.buf, "{value}");
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn field_u128(&mut self, key: &str, value: u128) {
        self.write_key(key);
        let _ = write!(self.buf, "{value}");
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn field_bool(&mut self, key: &str, value: bool) {
        self.write_key(key);
        self.buf.push_str(if value { "true" } else { "false" });
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn field_f64(&mut self, key: &str, value: f64) {
        self.write_key(key);
        let safe = sanitize_finite_f64(value, 0.0);
        let _ = write!(self.buf, "{safe:.3}");
        if let Some(last) = self.needs_comma.last_mut() {
            *last = true;
        }
    }

    fn write_escaped_str(&mut self, s: &str) {
        self.buf.push('"');
        for ch in s.chars() {
            match ch {
                '"' => self.buf.push_str("\\\""),
                '\\' => self.buf.push_str("\\\\"),
                '\x08' => self.buf.push_str("\\b"),
                '\x0C' => self.buf.push_str("\\f"),
                '\n' => self.buf.push_str("\\n"),
                '\r' => self.buf.push_str("\\r"),
                '\t' => self.buf.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(self.buf, "\\u{:04x}", c as u32);
                }
                c => self.buf.push(c),
            }
        }
        self.buf.push('"');
    }

    fn finish(self) -> String {
        self.buf
    }
}

/// RFC-8259 safe JSON serializer for [`SmoothScrollCoordinator`] diagnostics.
#[derive(Debug, Clone, Copy, Default)]
pub struct SmoothScrollDiagnosticsJson;

impl SmoothScrollDiagnosticsJson {
    /// Escapes a string slice according to RFC 8259 (without surrounding quotes).
    pub fn escape_rfc8259(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for ch in input.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\x08' => out.push_str("\\b"),
                '\x0C' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out
    }

    /// Serializes a complete diagnostic payload from `coord` at `now_ns`.
    pub fn serialize(coord: &SmoothScrollCoordinator, now_ns: FrameTimestampNs, pretty: bool) -> String {
        let raw_ns = now_ns.as_nanos();
        let health = coord.health_snapshot(raw_ns);
        let breakdown = coord.smoothness_breakdown(raw_ns);
        let touch_state = coord.touch_arbiter.activity_state(now_ns);
        let (restyles_dispatched, restyles_avoided, repaints_dispatched, repaints_avoided) =
            coord.animation_coalescer.savings_counters();
        let (css_tracks, img_tracks) = coord.animation_coalescer.track_counts();
        let (load_ingested, load_flushed, load_deduped) = coord.loading_coalescer.counters();
        let (blit_shifted, blit_full, blit_noop) = coord.scroll_blit.counters();
        let (gestures, flings) = coord.touch_arbiter.gesture_counters();
        let lock_summary = coord.touch_arbiter.lock_tracker().ui_wait_summary();
        let reports = coord.subsystem_reports(raw_ns);

        let mut w = JsonWriter::new(pretty);
        w.begin_object();
        w.field_u64("schema_version", 1);
        w.field_u64("timestamp_ns", now_ns.as_nanos());

        w.begin_object_field("health");
        w.field_u64("total_frames", health.total_frames);
        w.field_u64("jank_frames", health.jank_frames);
        w.field_u64("minor_jank_frames", health.minor_jank_frames);
        w.field_u64("moderate_jank_frames", health.moderate_jank_frames);
        w.field_u64("major_jank_frames", health.major_jank_frames);
        w.field_u64("freeze_frames", health.freeze_frames);
        w.field_f64("jank_rate_pct", health.jank_rate_pct);
        w.field_u64("dropped_vsyncs_total", health.dropped_vsyncs_total);
        w.field_f64("p50_frame_ms", health.p50_frame_ms);
        w.field_f64("p90_frame_ms", health.p90_frame_ms);
        w.field_f64("p95_frame_ms", health.p95_frame_ms);
        w.field_f64("p99_frame_ms", health.p99_frame_ms);
        w.field_f64("max_frame_ms", health.max_frame_ms);
        w.field_f64("smoothness_score", health.smoothness_score_0_to_100);
        w.field_str("quality_tier", health.quality_tier.as_str());
        w.field_str("primary_bottleneck", health.primary_bottleneck.as_str());
        w.end_object_field();

        w.begin_object_field("smoothness_breakdown");
        w.field_f64("frame_pacing_score", breakdown.frame_pacing_score);
        w.field_f64("jank_freedom_score", breakdown.jank_freedom_score);
        w.field_f64("lock_freedom_score", breakdown.lock_freedom_score);
        w.field_f64("fast_blit_efficiency_score", breakdown.fast_blit_efficiency_score);
        w.field_f64("coalesce_efficiency_score", breakdown.coalesce_efficiency_score);
        w.field_f64("total_score", breakdown.total_score);
        w.end_object_field();

        w.begin_object_field("display");
        w.field_u64("active_hz", u64::from(health.active_refresh_hz));
        w.field_u64("min_hz", u64::from(coord.clock.refresh_spec().min_hz()));
        w.field_u64("max_hz", u64::from(coord.clock.refresh_spec().max_hz()));
        w.field_bool("is_vrr", coord.clock.refresh_spec().is_vrr());
        w.field_f64("nominal_period_ms", coord.clock.refresh_spec().nominal_period_ms());
        w.field_str("cadence_pattern", coord.clock.cadence_pattern().as_str());
        w.field_u64("cadence_stability_score", u64::from(health.cadence_stability_score));
        w.field_str("thermal_tier", health.thermal_tier.as_str());
        w.end_object_field();

        w.begin_object_field("touch_arbiter");
        w.field_str("phase", touch_state.phase.as_str());
        w.field_u64("active_pointers", u64::from(touch_state.active_pointers));
        w.field_f64("speed_px_per_sec", f64::from(touch_state.speed_px_per_sec));
        w.field_u64("cooldown_remaining_ms", touch_state.cooldown_remaining_ms);
        w.field_str("lock_contention", touch_state.contention.as_str());
        w.field_f64("lock_wait_p95_ms", lock_summary.p95_ms());
        w.field_u64("lock_contention_events", coord.touch_arbiter.lock_tracker().contention_events());
        w.field_u64(
            "starvation_overrides",
            coord.touch_arbiter.starvation_guard().total_starvation_overrides(),
        );
        w.field_u64("total_gestures", gestures);
        w.field_u64("total_flings", flings);
        w.end_object_field();

        w.begin_object_field("animation_coalescer");
        w.field_u64("css_tracks", css_tracks as u64);
        w.field_u64("image_tracks", img_tracks as u64);
        w.field_u64("restyles_dispatched", restyles_dispatched);
        w.field_u64("restyles_avoided", restyles_avoided);
        w.field_u64("repaints_dispatched", repaints_dispatched);
        w.field_u64("repaints_avoided", repaints_avoided);
        w.field_f64("restyle_savings_pct", health.restyle_coalesce_savings_pct);
        w.field_f64("repaint_savings_pct", health.repaint_coalesce_savings_pct);
        w.field_u64("backoff_level", u64::from(coord.animation_coalescer.backoff_level()));
        w.end_object_field();

        w.begin_object_field("loading_coalescer");
        w.field_str("stage", health.current_load_stage.as_str());
        w.field_u64("pending_count", coord.loading_coalescer.pending_count() as u64);
        w.field_u64("events_ingested", load_ingested);
        w.field_u64("paints_flushed", load_flushed);
        w.field_u64("events_deduplicated", load_deduped);
        w.field_f64("paint_storm_reduction_pct", health.loading_paint_reduction_pct);
        w.end_object_field();

        w.begin_object_field("scroll_blit");
        w.field_u64("shifted_frames", blit_shifted);
        w.field_u64("full_repaints", blit_full);
        w.field_u64("noop_frames", blit_noop);
        w.field_f64("fast_blit_ratio_pct", health.fast_blit_ratio_pct);
        w.field_u128("saved_pixels_total", coord.scroll_blit.saved_pixels_total());
        w.field_u64(
            "suppressed_jitter_events",
            coord.motion_predictor.suppressed_jitter_events(),
        );
        w.end_object_field();

        w.begin_array_field("latency_histogram");
        for (label, &count) in LATENCY_BUCKET_LABELS.iter().zip(coord.histogram.counts().iter()) {
            w.begin_object();
            w.field_str("bucket", label);
            w.field_u64("count", count);
            w.end_object();
        }
        w.end_array_field();

        w.begin_array_field("subsystems");
        for rep in reports {
            w.begin_object();
            w.field_str("name", rep.subsystem);
            w.field_str("status", rep.status.as_str());
            w.field_str("summary", &rep.summary);
            w.end_object();
        }
        w.end_array_field();

        w.begin_array_field("recent_jank_incidents");
        for inc in coord.jank_detector.recent_incidents().iter().rev().take(12) {
            w.begin_object();
            w.field_u64("frame_id", inc.frame_id);
            w.field_u64("timestamp_ns", inc.timestamp_ns.as_nanos());
            w.field_f64("frame_ms", inc.frame_ns as f64 / NS_PER_MS as f64);
            w.field_str("severity", inc.severity.as_str());
            w.field_str("bottleneck", inc.bottleneck.as_str());
            w.field_u64("dropped_vsyncs", inc.dropped_vsyncs);
            w.end_object();
        }
        w.end_array_field();

        w.end_object();
        w.finish()
    }
}

// ----------------------------------------------------------------------------
// Unified SmoothScrollCoordinator
// ----------------------------------------------------------------------------

/// Top-level configuration for [`SmoothScrollCoordinator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothScrollCoordinatorConfig {
    /// Display refresh specification (60Hz/90Hz/120Hz/144Hz/VRR).
    pub refresh_spec: DisplayRefreshSpec,
    /// Touch/lock contention arbiter configuration.
    pub touch_arbiter: TouchArbiterConfig,
    /// Animation restyle/image coalescer policy.
    pub animation_policy: AnimationCoalescePolicy,
    /// Loading burst coalescer policy.
    pub loading_policy: LoadingBurstPolicy,
    /// Scroll-blit planner policy.
    pub blit_policy: ScrollBlitPolicy,
    /// Touch motion jitter filter & Holt predictor config.
    pub motion_predictor: MotionPredictorConfig,
    /// Initial adaptive quality tier.
    pub initial_quality_tier: QualityTier,
}

impl Default for SmoothScrollCoordinatorConfig {
    fn default() -> Self {
        Self {
            refresh_spec: DisplayRefreshSpec::Hz60,
            touch_arbiter: TouchArbiterConfig::default(),
            animation_policy: AnimationCoalescePolicy::default(),
            loading_policy: LoadingBurstPolicy::default(),
            blit_policy: ScrollBlitPolicy::default(),
            motion_predictor: MotionPredictorConfig::default(),
            initial_quality_tier: QualityTier::High,
        }
    }
}

/// Unified VSync frame-budget scheduler, animation restyle coalescer, loading
/// burst coalescer, scroll-blit damage planner, and jank telemetry coordinator
/// for `NirvanaEngine`.
#[derive(Debug, Clone)]
pub struct SmoothScrollCoordinator {
    clock: FramePacingClock,
    touch_arbiter: TouchActivityArbiter,
    input_resampler: TouchInputResampler,
    scrollers: MultiScrollerArbiter,
    animation_coalescer: AnimationCoalescer,
    loading_coalescer: LoadingInvalidationCoalescer,
    scroll_blit: ScrollBlitPlanner,
    motion_predictor: ScrollMotionPredictor,
    histogram: FrameLatencyHistogram,
    jank_detector: JankBurstDetector,
    quality_controller: QualityTierController,
    style_restyle_ring: RollingPercentileWindow,
    layout_ring: RollingPercentileWindow,
    paint_blit_ring: RollingPercentileWindow,
    script_timer_ring: RollingPercentileWindow,
    last_recorded_ns: FrameTimestampNs,
}

impl SmoothScrollCoordinator {
    /// Constructs a new coordinator for a viewport `(width_px, height_px)` with
    /// `render_scale` and `config`.
    pub fn new(
        viewport_width_px: i64,
        viewport_height_px: i64,
        render_scale: f32,
        config: SmoothScrollCoordinatorConfig,
    ) -> Result<Self, SchedulerError> {
        let mut scroll_blit =
            ScrollBlitPlanner::new(viewport_width_px, viewport_height_px, render_scale)?;
        scroll_blit.set_policy(config.blit_policy);

        Ok(Self {
            clock: FramePacingClock::new(config.refresh_spec),
            touch_arbiter: TouchActivityArbiter::new(config.touch_arbiter),
            input_resampler: TouchInputResampler::default(),
            scrollers: MultiScrollerArbiter::default(),
            animation_coalescer: AnimationCoalescer::new(config.animation_policy),
            loading_coalescer: LoadingInvalidationCoalescer::new(config.loading_policy),
            scroll_blit,
            motion_predictor: ScrollMotionPredictor::new(config.motion_predictor),
            histogram: FrameLatencyHistogram::new(),
            jank_detector: JankBurstDetector::default(),
            quality_controller: QualityTierController::new(config.initial_quality_tier),
            style_restyle_ring: RollingPercentileWindow::new(),
            layout_ring: RollingPercentileWindow::new(),
            paint_blit_ring: RollingPercentileWindow::new(),
            script_timer_ring: RollingPercentileWindow::new(),
            last_recorded_ns: FrameTimestampNs::ZERO,
        })
    }

    /// Creates a coordinator using default policies for a given viewport and refresh rate.
    pub fn with_defaults(
        viewport_width_px: i64,
        viewport_height_px: i64,
        render_scale: f32,
        refresh_spec: DisplayRefreshSpec,
    ) -> Result<Self, SchedulerError> {
        let cfg = SmoothScrollCoordinatorConfig {
            refresh_spec,
            ..SmoothScrollCoordinatorConfig::default()
        };
        Self::new(viewport_width_px, viewport_height_px, render_scale, cfg)
    }

    // ------------------------------------------------------------------------
    // Ergonomic Primary Entry Points for NirvanaEngine
    // ------------------------------------------------------------------------

    /// Notifies the coordinator that a touch gesture began at `(x_px, y_px)`.
    pub fn begin_touch_scroll(&mut self, now_ns: u64, x_px: f32, y_px: f32) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        self.touch_arbiter.on_touch_down(ts, x_px, y_px);
        self.motion_predictor.reset_motion();
        self.input_resampler.reset();
        self.input_resampler.push_sample(RawTouchSample {
            timestamp_ns: ts,
            x_px,
            y_px,
        });
        self.clock.adapt_vrr_for_motion(0.0, true);
    }

    /// Filters a raw touch/scroll delta `(dx_px, dy_px)` through the jitter
    /// deadband and updates active drag momentum + VRR rate.
    ///
    /// Returns the clean, jitter-filtered displacement `(clean_dx_px, clean_dy_px)`.
    pub fn notify_scroll_delta(&mut self, now_ns: u64, dx_px: f32, dy_px: f32) -> (f32, f32) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        let (clean_dx, clean_dy) = self.motion_predictor.filter_input_delta(ts, dx_px, dy_px);
        self.touch_arbiter.on_touch_move_delta(ts, clean_dx, clean_dy);
        let (vx, vy) = self.motion_predictor.smoothed_velocity_px_per_sec();
        let speed = (vx * vx + vy * vy).sqrt();
        self.clock.adapt_vrr_for_motion(speed, true);
        (clean_dx, clean_dy)
    }

    /// Notifies pointer release without fling velocity (enters `Cooldown`).
    pub fn end_touch_scroll(&mut self, now_ns: u64) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        self.touch_arbiter.on_touch_up(ts);
        self.input_resampler.reset();
    }

    /// Cancels the active touch gesture (e.g. Android `ACTION_CANCEL`).
    pub fn cancel_touch_scroll(&mut self, now_ns: u64) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        self.touch_arbiter.on_touch_cancel(ts);
        self.motion_predictor.reset_motion();
        self.input_resampler.reset();
    }

    /// Initiates an inertial fling with velocity `(vx_px_per_sec, vy_px_per_sec)`.
    pub fn begin_fling(&mut self, now_ns: u64, vx_px_per_sec: f32, vy_px_per_sec: f32) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        self.touch_arbiter.on_fling_start(ts, vx_px_per_sec, vy_px_per_sec);
        let speed = (sanitize_finite_f32(vx_px_per_sec, 0.0).powi(2)
            + sanitize_finite_f32(vy_px_per_sec, 0.0).powi(2))
        .sqrt();
        self.clock.adapt_vrr_for_motion(speed, true);
    }

    /// Steps the inertial fling model to `now_ns`, returning incremental
    /// displacement `(dx_px, dy_px)` and adapting VRR refresh rate to decay.
    pub fn step_fling(&mut self, now_ns: u64) -> (f32, f32) {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        let delta = self.touch_arbiter.step_fling(ts);
        let state = self.touch_arbiter.activity_state(ts);
        self.clock.adapt_vrr_for_motion(
            state.speed_px_per_sec,
            self.animation_coalescer.has_active_animations(),
        );
        delta
    }

    /// Computes the adaptive [`TimerSliceBudget`] for `NirvanaEngine::step_timers`.
    pub fn plan_timer_tick(&mut self, now_ns: u64) -> TimerSliceBudget {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        let refresh = self.clock.refresh_spec();
        let thermal = self.clock.thermal_tier();
        let mut budget = self
            .touch_arbiter
            .compute_timer_slice_budget(ts, refresh, thermal);

        // Apply adaptive quality tier floor when idle so constrained devices don't spike.
        let profile = self.quality_controller.tier().profile();
        if self.touch_arbiter.current_phase() == TouchScrollPhase::Idle
            && !budget.starvation_override_active
        {
            budget.max_script_budget_ms *= profile.background_script_scale;
            budget.max_images_per_tick = budget.max_images_per_tick.min(profile.max_loading_batch_size);
        }
        budget
    }

    /// Evaluates CSS & image animations at `now_ms`, advancing image frame schedules
    /// and deciding whether restyle, relayout, and/or repaint are required.
    pub fn plan_animation_tick(&mut self, now_ms: u64) -> AnimationTickDecision {
        let ts = FrameTimestampNs::from_millis(now_ms);
        self.touch_arbiter.advance_clock(ts);
        let phase = self.touch_arbiter.current_phase();
        let refresh = self.clock.refresh_spec();
        let thermal = self.clock.thermal_tier();
        self.animation_coalescer
            .plan_animation_tick(now_ms, phase, refresh, thermal)
    }

    /// Lightweight read-only check answering whether an animation tick at `now_ms`
    /// requires a repaint (zero no-op repaint loops).
    pub fn should_repaint_animation_tick(&self, now_ms: u64) -> bool {
        self.animation_coalescer.should_repaint_animation_tick(
            now_ms,
            self.touch_arbiter.current_phase(),
            self.clock.refresh_spec(),
            self.clock.thermal_tier(),
        )
    }

    /// Computes the current target CSS restyle interval (ms) accounting for
    /// active scrolling, loading spinners, thermal tier, and restyle cost backoff.
    pub fn plan_restyle_interval_ms(&self, now_ms: u64) -> u64 {
        let _ = now_ms;
        let base = self.animation_coalescer.plan_restyle_interval_ms(
            self.touch_arbiter.current_phase(),
            self.clock.refresh_spec(),
            self.clock.thermal_tier(),
        );
        let floor = self.quality_controller.tier().profile().animation_interval_floor_ms;
        base.max(floor)
    }

    /// Plans incremental scroll-blit vs full repaint for `(scroll_x, scroll_y)`
    /// with pre-scroll and post-scroll overlay bands.
    pub fn plan_scroll_blit(
        &mut self,
        scroll_x: f32,
        scroll_y: f32,
        overlays_before: &[OverlayBandSpec],
        overlays_after: &[OverlayBandSpec],
    ) -> ScrollBlitPlan {
        self.scroll_blit
            .plan(scroll_x, scroll_y, overlays_before, overlays_after)
    }

    /// Convenience wrapper returning only [`ScrollBlitDecision`].
    pub fn plan_scroll_blit_decision(
        &mut self,
        scroll_x: f32,
        scroll_y: f32,
        overlays_before: &[OverlayBandSpec],
        overlays_after: &[OverlayBandSpec],
    ) -> ScrollBlitDecision {
        self.plan_scroll_blit(scroll_x, scroll_y, overlays_before, overlays_after)
            .decision
    }

    /// Records completed frame timings into rolling percentiles, histogram,
    /// jank burst detector, animation backoff controller, and quality tier controller.
    pub fn record_frame_timings(&mut self, timings: FramePhaseTimings) -> JankSeverity {
        let effective_ns = timings.effective_total_ns();
        let period_ns = if timings.vsync_budget_ns > 0 {
            timings.vsync_budget_ns
        } else {
            self.clock.refresh_spec().nominal_period_ns()
        };

        let present_ns = timings.vsync_timestamp_ns.saturating_add_ns(effective_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(present_ns);

        self.clock.record_frame_completion(present_ns, effective_ns);
        self.histogram.record_ns(effective_ns);

        if timings.lock_wait_ns > 0 {
            self.touch_arbiter.record_lock_wait(LockContentionSample {
                timestamp_ns: timings.vsync_timestamp_ns,
                acquire_wait_ns: timings.lock_wait_ns,
                hold_duration_ns: timings.script_timers_ns,
                is_ui_thread: true,
            });
        }

        self.style_restyle_ring.push(timings.style_restyle_ns);
        self.layout_ring.push(timings.layout_ns);
        self.paint_blit_ring.push(timings.paint_blit_ns);
        self.script_timer_ring.push(timings.script_timers_ns);

        if timings.style_restyle_ns > 0 || timings.layout_ns > 0 {
            self.animation_coalescer.record_restyle_relayout_cost(
                timings.style_restyle_ns as f64 / NS_PER_MS as f64,
                timings.layout_ns as f64 / NS_PER_MS as f64,
            );
        }

        let severity = self.jank_detector.observe(&timings, period_ns);
        let summary = self.clock.latency_summary();
        let thermal = self.clock.thermal_tier();
        self.quality_controller
            .evaluate(present_ns, &self.jank_detector, &summary, period_ns, thermal);

        severity
    }

    // ------------------------------------------------------------------------
    // Subsystem Forwarding & Lifecycle Management
    // ------------------------------------------------------------------------

    /// Allocates a [`FrameDeadlineBudget`] for the frame starting at `now_ns`.
    pub fn begin_frame_budget(&mut self, now_ns: u64) -> FrameDeadlineBudget {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.last_recorded_ns = self.last_recorded_ns.max(ts);
        self.touch_arbiter.advance_clock(ts);
        self.clock
            .start_frame_budget(ts, self.touch_arbiter.is_scroll_critical())
    }

    /// Pushes a raw pointer sample for VSync-aligned touch resampling.
    pub fn push_raw_touch_sample(&mut self, now_ns: u64, x_px: f32, y_px: f32) {
        self.input_resampler.push_sample(RawTouchSample {
            timestamp_ns: FrameTimestampNs::from_nanos(now_ns),
            x_px,
            y_px,
        });
    }

    /// Resamples buffered touch samples for a target VSync timestamp.
    pub fn resample_touch_for_vsync(&mut self, vsync_ns: u64) -> ResampledTouchFrame {
        let enable_pred = self.quality_controller.tier().profile().enable_motion_prediction;
        self.input_resampler.resample_for_vsync(
            FrameTimestampNs::from_nanos(vsync_ns),
            &self.motion_predictor,
            enable_pred,
        )
    }

    /// Records `engineLock` contention observed on UI or background threads.
    pub fn record_lock_wait(&mut self, sample: LockContentionSample) -> ContentionSeverity {
        self.touch_arbiter.record_lock_wait(sample)
    }

    /// Marks that JS timer work executed forward progress at `now_ns`.
    pub fn record_script_progress(&mut self, now_ns: u64) {
        self.touch_arbiter
            .record_script_progress(FrameTimestampNs::from_nanos(now_ns));
    }

    /// Marks that image commit work made forward progress at `now_ns`.
    pub fn record_image_progress(&mut self, now_ns: u64) {
        self.touch_arbiter
            .record_image_progress(FrameTimestampNs::from_nanos(now_ns));
    }

    /// Registers or updates a CSS animation track.
    pub fn upsert_css_animation(&mut self, track: CssAnimationTrackSnapshot) {
        self.animation_coalescer.upsert_css_track(track);
    }

    /// Removes a CSS animation track.
    pub fn remove_css_animation(&mut self, track_id: u64) -> bool {
        self.animation_coalescer.remove_css_track(track_id)
    }

    /// Registers or updates an animated image track.
    pub fn upsert_animated_image(&mut self, track: AnimatedImageTrack) {
        self.animation_coalescer.upsert_image_track(track);
    }

    /// Removes an animated image track.
    pub fn remove_animated_image(&mut self, image_id: u64) -> bool {
        self.animation_coalescer.remove_image_track(image_id)
    }

    /// Bumps the animation script epoch (`currentTime = ...` / `pause()`).
    pub fn notify_animation_script_epoch(&mut self, epoch: u64) {
        self.animation_coalescer.notify_script_epoch_bump(epoch);
    }

    /// Enqueues a loading invalidation event (decoded image, stylesheet, font, DOM burst).
    pub fn enqueue_loading_invalidation(&mut self, event: LoadingInvalidationEvent) {
        self.loading_coalescer.enqueue(event);
    }

    /// Plans a progressive paint batch flush at `now_ns`.
    pub fn plan_loading_flush(
        &mut self,
        now_ns: u64,
        budget: Option<&FrameDeadlineBudget>,
    ) -> ProgressivePaintBatchPlan {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        self.touch_arbiter.advance_clock(ts);
        self.loading_coalescer
            .plan_flush(ts, self.touch_arbiter.current_phase(), budget)
    }

    /// Updates the current document [`LoadBurstStage`].
    pub fn set_load_stage(&mut self, stage: LoadBurstStage) {
        self.loading_coalescer.set_stage(stage);
    }

    /// Updates the device [`ThermalHeadroomTier`].
    pub fn set_thermal_tier(&mut self, tier: ThermalHeadroomTier) {
        self.clock.set_thermal_tier(tier);
    }

    /// Updates the display refresh specification.
    pub fn set_display_refresh(&mut self, spec: DisplayRefreshSpec) {
        self.clock.set_refresh_spec(spec);
    }

    /// Updates viewport dimensions in device pixels.
    pub fn on_viewport_resized(&mut self, width_px: i64, height_px: i64) -> Result<(), SchedulerError> {
        self.scroll_blit.set_viewport_size(width_px, height_px)
    }

    /// Updates render scale and pinch zoom factor.
    pub fn on_zoom_changed(&mut self, render_scale: f32, zoom_factor: f32) -> Result<(), SchedulerError> {
        self.scroll_blit.set_scale_and_zoom(render_scale, zoom_factor)
    }

    /// Marks the framebuffer dirty so the next frame performs a full paint.
    pub fn mark_framebuffer_dirty(&mut self) {
        self.scroll_blit.mark_framebuffer_dirty();
    }

    /// Commits a full-paint scroll anchor after rendering a full frame.
    pub fn commit_full_paint_anchor(&mut self, scroll_x: f32, scroll_y: f32) {
        self.scroll_blit.commit_full_paint_anchor(scroll_x, scroll_y);
    }

    /// Updates root document scroll bounds.
    pub fn set_root_scroll_bounds(&mut self, max_x: f32, max_y: f32) {
        self.scrollers.set_root_bounds(max_x, max_y);
    }

    /// Registers or updates an element scroll container.
    pub fn upsert_element_scroller(&mut self, node_id: u64, max_x: f32, max_y: f32) {
        self.scrollers.upsert_element_scroller(node_id, max_x, max_y);
    }

    /// Latches the active scroll gesture onto root viewport or an inner element scroller.
    pub fn latch_scroll_target(&mut self, target: ScrollTargetId) {
        self.scrollers.latch_target(target);
    }

    /// Routes scroll deltas with optional scroll-chaining to the root viewport.
    pub fn route_scroll_delta(
        &mut self,
        dx: f32,
        dy: f32,
        allow_chaining: bool,
    ) -> (ScrollTargetId, (f32, f32), (f32, f32)) {
        self.scrollers.route_delta(dx, dy, allow_chaining)
    }

    /// Returns current root scroll position `(scroll_x, scroll_y)`.
    #[inline]
    pub const fn root_scroll(&self) -> (f32, f32) {
        self.scrollers.root_scroll()
    }

    /// Resets per-page transient state on navigation commit.
    pub fn on_navigation_reset(&mut self) {
        self.touch_arbiter.reset();
        self.input_resampler.reset();
        self.scrollers.reset();
        self.animation_coalescer.reset();
        self.loading_coalescer.reset_for_navigation();
        self.scroll_blit.reset();
        self.motion_predictor.reset_motion();
        self.clock.reset_statistics();
        self.histogram.clear();
        self.jank_detector.reset();
        self.style_restyle_ring.clear();
        self.layout_ring.clear();
        self.paint_blit_ring.clear();
        self.script_timer_ring.clear();
    }

    // ------------------------------------------------------------------------
    // Telemetry, Smoothness Scoring & JSON Export
    // ------------------------------------------------------------------------

    /// Computes detailed composite smoothness score breakdown (`0..=100`).
    pub fn smoothness_breakdown(&self, now_ns: u64) -> SmoothnessScoreBreakdown {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        let summary = self.clock.latency_summary();
        let period_ms = self.clock.refresh_spec().nominal_period_ms().max(1.0);

        let frame_pacing_score = if summary.count == 0 {
            100.0
        } else {
            let ratio = summary.p95_ms() / period_ms;
            if ratio <= 1.0 {
                100.0
            } else {
                (100.0 - (ratio - 1.0) * 65.0).clamp(0.0, 100.0)
            }
        };

        let jank_rate = self.jank_detector.jank_rate_pct();
        let freeze_penalty = (self.jank_detector.freeze_frames as f64) * 8.0;
        let jank_freedom_score = (100.0 - jank_rate * 2.0 - freeze_penalty).clamp(0.0, 100.0);

        let lock_p95_ms = self.touch_arbiter.lock_tracker().ui_wait_summary().p95_ms();
        let lock_freedom_score = match self.touch_arbiter.lock_tracker().severity(ts) {
            ContentionSeverity::None => 100.0,
            ContentionSeverity::Mild => (92.0 - lock_p95_ms * 4.0).clamp(70.0, 95.0),
            ContentionSeverity::Elevated => (75.0 - lock_p95_ms * 5.0).clamp(35.0, 75.0),
            ContentionSeverity::Severe => (45.0 - lock_p95_ms * 4.0).clamp(0.0, 45.0),
        };

        let (shifted, full, _) = self.scroll_blit.counters();
        let fast_blit_efficiency_score = if shifted + full == 0 {
            100.0
        } else {
            self.scroll_blit.fast_blit_ratio_pct().clamp(0.0, 100.0)
        };

        let restyle_sav = self.animation_coalescer.restyle_savings_pct();
        let load_sav = self.loading_coalescer.paint_storm_reduction_pct();
        let coalesce_efficiency_score = if restyle_sav == 0.0 && load_sav == 0.0 {
            100.0
        } else {
            ((restyle_sav + load_sav) * 0.5).max(50.0).clamp(0.0, 100.0)
        };

        let total_score = (0.35 * frame_pacing_score
            + 0.25 * jank_freedom_score
            + 0.15 * lock_freedom_score
            + 0.15 * fast_blit_efficiency_score
            + 0.10 * coalesce_efficiency_score)
            .clamp(0.0, 100.0);

        SmoothnessScoreBreakdown {
            frame_pacing_score,
            jank_freedom_score,
            lock_freedom_score,
            fast_blit_efficiency_score,
            coalesce_efficiency_score,
            total_score,
        }
    }

    /// Computes a complete [`ScrollingHealthSnapshot`] at `now_ns`.
    pub fn health_snapshot(&self, now_ns: u64) -> ScrollingHealthSnapshot {
        let summary = self.clock.latency_summary();
        let lock_summary = self.touch_arbiter.lock_tracker().ui_wait_summary();
        let breakdown = self.smoothness_breakdown(now_ns);

        ScrollingHealthSnapshot {
            total_frames: self.jank_detector.total_frames,
            jank_frames: self.jank_detector.jank_frames,
            minor_jank_frames: self.jank_detector.minor_jank_frames,
            moderate_jank_frames: self.jank_detector.moderate_jank_frames,
            major_jank_frames: self.jank_detector.major_jank_frames,
            freeze_frames: self.jank_detector.freeze_frames,
            jank_rate_pct: self.jank_detector.jank_rate_pct(),
            dropped_vsyncs_total: self.jank_detector.dropped_vsyncs_total,
            p50_frame_ms: summary.p50_ms(),
            p90_frame_ms: summary.p90_ms(),
            p95_frame_ms: summary.p95_ms(),
            p99_frame_ms: summary.p99_ms(),
            max_frame_ms: summary.max_ms(),
            lock_wait_p95_ms: lock_summary.p95_ms(),
            fast_blit_ratio_pct: self.scroll_blit.fast_blit_ratio_pct(),
            restyle_coalesce_savings_pct: self.animation_coalescer.restyle_savings_pct(),
            repaint_coalesce_savings_pct: self.animation_coalescer.repaint_savings_pct(),
            loading_paint_reduction_pct: self.loading_coalescer.paint_storm_reduction_pct(),
            active_refresh_hz: self.clock.refresh_spec().active_hz(),
            cadence_stability_score: self.clock.cadence_stability_score(),
            quality_tier: self.quality_controller.tier(),
            current_touch_phase: self.touch_arbiter.current_phase(),
            current_load_stage: self.loading_coalescer.stage(),
            thermal_tier: self.clock.thermal_tier(),
            primary_bottleneck: self.jank_detector.primary_bottleneck(),
            smoothness_score_0_to_100: breakdown.total_score,
        }
    }

    /// Generates per-subsystem diagnostic reports.
    pub fn subsystem_reports(&self, now_ns: u64) -> Vec<SubsystemHealthReport> {
        let ts = FrameTimestampNs::from_nanos(now_ns);
        let snap = self.health_snapshot(now_ns);
        let period_ms = self.clock.refresh_spec().nominal_period_ms();

        let pacing_status = if snap.total_frames == 0 || snap.p95_frame_ms <= period_ms * 1.05 {
            SubsystemStatusKind::Healthy
        } else if snap.p95_frame_ms <= period_ms * 1.75 && snap.freeze_frames == 0 {
            SubsystemStatusKind::Degraded
        } else {
            SubsystemStatusKind::Critical
        };

        let lock_sev = self.touch_arbiter.lock_tracker().severity(ts);
        let lock_status = match lock_sev {
            ContentionSeverity::None | ContentionSeverity::Mild => SubsystemStatusKind::Healthy,
            ContentionSeverity::Elevated => SubsystemStatusKind::Degraded,
            ContentionSeverity::Severe => SubsystemStatusKind::Critical,
        };

        let anim_status = if self.animation_coalescer.backoff_level() >= 3 {
            SubsystemStatusKind::Degraded
        } else {
            SubsystemStatusKind::Healthy
        };

        let load_status = if self.loading_coalescer.pending_count() > 256 {
            SubsystemStatusKind::Degraded
        } else {
            SubsystemStatusKind::Healthy
        };

        let (shifted, full, _) = self.scroll_blit.counters();
        let blit_status = if shifted + full >= 6 && snap.fast_blit_ratio_pct < 30.0 {
            SubsystemStatusKind::Degraded
        } else {
            SubsystemStatusKind::Healthy
        };

        vec![
            SubsystemHealthReport {
                subsystem: "frame_pacing",
                status: pacing_status,
                summary: format!(
                    "hz={} p95={:.2}ms jank={:.1}% cadence={}",
                    snap.active_refresh_hz,
                    snap.p95_frame_ms,
                    snap.jank_rate_pct,
                    snap.cadence_stability_score
                ),
            },
            SubsystemHealthReport {
                subsystem: "touch_lock_arbiter",
                status: lock_status,
                summary: format!(
                    "phase={} contention={} lock_p95={:.2}ms",
                    snap.current_touch_phase.as_str(),
                    lock_sev.as_str(),
                    snap.lock_wait_p95_ms
                ),
            },
            SubsystemHealthReport {
                subsystem: "animation_coalescer",
                status: anim_status,
                summary: format!(
                    "restyle_saved={:.1}% repaint_saved={:.1}% backoff={}",
                    snap.restyle_coalesce_savings_pct,
                    snap.repaint_coalesce_savings_pct,
                    self.animation_coalescer.backoff_level()
                ),
            },
            SubsystemHealthReport {
                subsystem: "loading_coalescer",
                status: load_status,
                summary: format!(
                    "stage={} pending={} storm_reduction={:.1}%",
                    snap.current_load_stage.as_str(),
                    self.loading_coalescer.pending_count(),
                    snap.loading_paint_reduction_pct
                ),
            },
            SubsystemHealthReport {
                subsystem: "scroll_blit",
                status: blit_status,
                summary: format!(
                    "shifted={} full={} fast_ratio={:.1}%",
                    shifted, full, snap.fast_blit_ratio_pct
                ),
            },
        ]
    }

    /// Exports compact RFC-8259 compliant diagnostic JSON.
    pub fn export_telemetry_json(&self, now_ns: u64) -> String {
        SmoothScrollDiagnosticsJson::serialize(self, FrameTimestampNs::from_nanos(now_ns), false)
    }

    /// Exports pretty-printed RFC-8259 compliant diagnostic JSON.
    pub fn export_telemetry_json_pretty(&self, now_ns: u64) -> String {
        SmoothScrollDiagnosticsJson::serialize(self, FrameTimestampNs::from_nanos(now_ns), true)
    }

    /// Returns an immutable reference to the underlying [`FramePacingClock`].
    #[inline]
    pub const fn clock(&self) -> &FramePacingClock {
        &self.clock
    }

    /// Returns an immutable reference to the underlying [`TouchActivityArbiter`].
    #[inline]
    pub const fn touch_arbiter(&self) -> &TouchActivityArbiter {
        &self.touch_arbiter
    }

    /// Returns an immutable reference to the underlying [`AnimationCoalescer`].
    #[inline]
    pub const fn animation_coalescer(&self) -> &AnimationCoalescer {
        &self.animation_coalescer
    }

    /// Returns an immutable reference to the underlying [`LoadingInvalidationCoalescer`].
    #[inline]
    pub const fn loading_coalescer(&self) -> &LoadingInvalidationCoalescer {
        &self.loading_coalescer
    }

    /// Returns an immutable reference to the underlying [`ScrollBlitPlanner`].
    #[inline]
    pub const fn scroll_blit_planner(&self) -> &ScrollBlitPlanner {
        &self.scroll_blit
    }

    /// Returns an immutable reference to the underlying [`FrameLatencyHistogram`].
    #[inline]
    pub const fn latency_histogram(&self) -> &FrameLatencyHistogram {
        &self.histogram
    }

    /// Returns an immutable reference to the underlying [`QualityTierController`].
    #[inline]
    pub const fn quality_controller(&self) -> &QualityTierController {
        &self.quality_controller
    }

    /// Returns style recalculation phase latency percentiles.
    pub fn style_restyle_summary(&self) -> PercentileSummary {
        self.style_restyle_ring.summary()
    }

    /// Returns layout phase latency percentiles.
    pub fn layout_summary(&self) -> PercentileSummary {
        self.layout_ring.summary()
    }

    /// Returns paint/blit phase latency percentiles.
    pub fn paint_blit_summary(&self) -> PercentileSummary {
        self.paint_blit_ring.summary()
    }

    /// Returns script timer phase latency percentiles.
    pub fn script_timer_summary(&self) -> PercentileSummary {
        self.script_timer_ring.summary()
    }
}

// ============================================================================
// Section 6B: Tile Raster Budgeting, Scroll-Anchor Drift & Hardware Cost Model
// ============================================================================

/// Identifies a cache-aligned rasterization tile `(col, row)` inside a viewport
/// or display-list damage band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileCoord {
    /// Zero-based tile column index.
    pub col: i64,
    /// Zero-based tile row index.
    pub row: i64,
}

/// Priority of a raster tile relative to the user's current scroll trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TileRasterPriority {
    /// Pre-rasterization lookahead strip just outside the leading scroll edge.
    PrepaintLookahead = 0,
    /// Visible tile inside the viewport but away from the leading edge.
    VisibleViewport = 1,
    /// Visible tile along the active scroll/fling leading edge or overlay band.
    LeadingEdgeCritical = 2,
}

/// Planned raster work item emitted by [`TileGridRasterPlanner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileInvalidationTask {
    /// Tile grid coordinate.
    pub coord: TileCoord,
    /// Clipped device-pixel rectangle to rasterize for this tile.
    pub rect_px: RectPx,
    /// Scheduling priority.
    pub priority: TileRasterPriority,
    /// Estimated rasterization time in nanoseconds.
    pub estimated_cost_ns: u64,
}

/// Summary of tile-grid raster scheduling within a single VSync deadline.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TileRasterBatch {
    /// Tiles selected to rasterize inside the current frame budget.
    pub scheduled_tiles: Vec<TileInvalidationTask>,
    /// Tiles deferred to the next VSync because frame budget ran out.
    pub deferred_tiles: Vec<TileInvalidationTask>,
    /// Total pixel area scheduled this frame.
    pub scheduled_area_px: u64,
    /// Total estimated rasterization duration (ns) for `scheduled_tiles`.
    pub total_estimated_ns: u64,
    /// Whether any visible tile had to be deferred past this frame.
    pub budget_exhausted: bool,
}

/// Splits damage regions from [`ScrollBlitDecision`] into cache-friendly tiles
/// (e.g. 256x256 px), prioritizes leading-edge tiles along the active scroll
/// direction, and enforces per-frame raster budget ceilings.
#[derive(Debug, Clone)]
pub struct TileGridRasterPlanner {
    tile_size_px: i64,
    ns_per_megapixel_ewma: EwmaEstimator,
    lookahead_margin_px: i64,
}

impl Default for TileGridRasterPlanner {
    fn default() -> Self {
        Self::new(256, 128)
    }
}

impl TileGridRasterPlanner {
    /// Creates a tile planner with square `tile_size_px` tiles and `lookahead_margin_px`
    /// prepaint margin.
    pub fn new(tile_size_px: i64, lookahead_margin_px: i64) -> Self {
        let mut ewma = EwmaEstimator::new(0.35, 0.15, 4.0, 500_000.0);
        // Default initial estimate: ~1.8 ms per megapixel on mobile CPU/GPU.
        ewma.seed_ns(1_800_000.0);
        Self {
            tile_size_px: tile_size_px.clamp(64, 1_024),
            ns_per_megapixel_ewma: ewma,
            lookahead_margin_px: lookahead_margin_px.clamp(0, 1_024),
        }
    }

    /// Updates observed raster throughput from an actual `(painted_area_px, duration_ns)` sample.
    pub fn record_raster_throughput(&mut self, painted_area_px: u64, duration_ns: u64) {
        if painted_area_px == 0 || duration_ns == 0 {
            return;
        }
        let mpix = painted_area_px as f64 / 1_000_000.0;
        let scaled = ((duration_ns as f64) / mpix.max(0.01)).round() as u64;
        self.ns_per_megapixel_ewma.update_ns(scaled);
    }

    /// Estimates rasterization cost in nanoseconds for `area_px`.
    #[inline]
    pub fn estimate_area_cost_ns(&self, area_px: u64) -> u64 {
        let ns_per_mp = self.ns_per_megapixel_ewma.estimate_ns().max(250_000) as f64;
        ((area_px as f64 / 1_000_000.0) * ns_per_mp).ceil() as u64
    }

    /// Partitions `damage` inside `viewport` into prioritized tiles constrained by
    /// `max_budget_ns`, using `(scroll_vx, scroll_vy)` to prioritize leading-edge strips.
    pub fn plan_tiles(
        &self,
        damage: &DamageRegionList,
        viewport: RectPx,
        scroll_vx_px_per_sec: f32,
        scroll_vy_px_per_sec: f32,
        max_budget_ns: u64,
    ) -> TileRasterBatch {
        if damage.is_empty() || viewport.is_empty() {
            return TileRasterBatch::default();
        }

        let ts = self.tile_size_px;
        let mut tasks: Vec<TileInvalidationTask> = Vec::new();
        let mut seen_coords: Vec<TileCoord> = Vec::new();

        for &dirty in damage.regions() {
            let clipped = dirty.clamp_to(viewport);
            if clipped.is_empty() {
                continue;
            }
            let c0 = clipped.x.div_euclid(ts);
            let c1 = (clipped.right() - 1).div_euclid(ts);
            let r0 = clipped.y.div_euclid(ts);
            let r1 = (clipped.bottom() - 1).div_euclid(ts);

            for row in r0..=r1 {
                for col in c0..=c1 {
                    let coord = TileCoord { col, row };
                    if seen_coords.contains(&coord) {
                        continue;
                    }
                    seen_coords.push(coord);

                    let tile_rect = RectPx::from_xywh(col * ts, row * ts, ts, ts).clamp_to(clipped);
                    if tile_rect.is_empty() {
                        continue;
                    }

                    let priority = Self::classify_tile_priority(
                        tile_rect,
                        viewport,
                        scroll_vx_px_per_sec,
                        scroll_vy_px_per_sec,
                        self.lookahead_margin_px,
                    );
                    let cost = self.estimate_area_cost_ns(tile_rect.area());
                    tasks.push(TileInvalidationTask {
                        coord,
                        rect_px: tile_rect,
                        priority,
                        estimated_cost_ns: cost,
                    });
                }
            }
        }

        // Highest priority first, then smallest estimated cost for packing efficiency.
        tasks.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.estimated_cost_ns.cmp(&b.estimated_cost_ns))
        });

        let mut batch = TileRasterBatch::default();
        let budget = max_budget_ns.max(250_000);

        for task in tasks {
            let would_exceed = !batch.scheduled_tiles.is_empty()
                && batch.total_estimated_ns.saturating_add(task.estimated_cost_ns) > budget;
            if would_exceed {
                batch.budget_exhausted = true;
                batch.deferred_tiles.push(task);
            } else {
                batch.total_estimated_ns =
                    batch.total_estimated_ns.saturating_add(task.estimated_cost_ns);
                batch.scheduled_area_px =
                    batch.scheduled_area_px.saturating_add(task.rect_px.area());
                batch.scheduled_tiles.push(task);
            }
        }

        batch
    }

    fn classify_tile_priority(
        tile: RectPx,
        viewport: RectPx,
        vx: f32,
        vy: f32,
        margin: i64,
    ) -> TileRasterPriority {
        let lead_margin = margin.max(64);
        let near_bottom = vy > 40.0 && tile.bottom() >= viewport.bottom().saturating_sub(lead_margin);
        let near_top = vy < -40.0 && tile.y <= viewport.y.saturating_add(lead_margin);
        let near_right = vx > 40.0 && tile.right() >= viewport.right().saturating_sub(lead_margin);
        let near_left = vx < -40.0 && tile.x <= viewport.x.saturating_add(lead_margin);

        if near_bottom || near_top || near_right || near_left {
            TileRasterPriority::LeadingEdgeCritical
        } else if viewport.intersects(tile) {
            TileRasterPriority::VisibleViewport
        } else {
            TileRasterPriority::PrepaintLookahead
        }
    }

    /// Returns the tile size in device pixels.
    #[inline]
    pub const fn tile_size_px(&self) -> i64 {
        self.tile_size_px
    }

    /// Returns smoothed raster cost per megapixel in milliseconds.
    #[inline]
    pub fn ms_per_megapixel(&self) -> f64 {
        self.ns_per_megapixel_ewma.estimate_ms()
    }
}

/// Compensates scroll offsets when late images or webfonts trigger relayout
/// above the viewport, preserving visual scroll stability (`CLS` prevention)
/// and updating [`ScrollBlitPlanner`] anchors cleanly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollAnchorAdjustment {
    /// Logical scroll X compensation delta in CSS pixels.
    pub delta_x: f32,
    /// Logical scroll Y compensation delta in CSS pixels.
    pub delta_y: f32,
    /// Whether compensation was applied (false when jump was suppressed or zero).
    pub applied: bool,
}

/// Tracks a visible scroll-anchor element's layout position across progressive
/// paint flushes to keep viewport content visually pinned during page load.
#[derive(Debug, Clone, Default)]
pub struct ScrollAnchorCompensator {
    anchor_node_id: Option<u64>,
    anchor_offset_x_css: f32,
    anchor_offset_y_css: f32,
    total_adjustments_applied: u64,
    cumulative_compensated_y_css: f64,
}

impl ScrollAnchorCompensator {
    /// Creates an unanchored compensator.
    pub const fn new() -> Self {
        Self {
            anchor_node_id: None,
            anchor_offset_x_css: 0.0,
            anchor_offset_y_css: 0.0,
            total_adjustments_applied: 0,
            cumulative_compensated_y_css: 0.0,
        }
    }

    /// Captures the pre-relayout anchor node position in CSS pixels.
    pub fn capture_anchor(&mut self, node_id: u64, offset_x_css: f32, offset_y_css: f32) {
        self.anchor_node_id = Some(node_id);
        self.anchor_offset_x_css = sanitize_finite_f32(offset_x_css, 0.0);
        self.anchor_offset_y_css = sanitize_finite_f32(offset_y_css, 0.0);
    }

    /// Computes scroll compensation after relayout if `node_id` matches the active anchor.
    pub fn resolve_post_relayout(
        &mut self,
        node_id: u64,
        new_offset_x_css: f32,
        new_offset_y_css: f32,
        current_scroll_y: f32,
    ) -> ScrollAnchorAdjustment {
        if self.anchor_node_id != Some(node_id) || current_scroll_y <= 0.5 {
            return ScrollAnchorAdjustment { delta_x: 0.0, delta_y: 0.0, applied: false };
        }
        let nx = sanitize_finite_f32(new_offset_x_css, self.anchor_offset_x_css);
        let ny = sanitize_finite_f32(new_offset_y_css, self.anchor_offset_y_css);
        let dx = nx - self.anchor_offset_x_css;
        let dy = ny - self.anchor_offset_y_css;

        self.anchor_offset_x_css = nx;
        self.anchor_offset_y_css = ny;

        if dx.abs() < 0.25 && dy.abs() < 0.25 {
            return ScrollAnchorAdjustment { delta_x: 0.0, delta_y: 0.0, applied: false };
        }

        self.total_adjustments_applied = self.total_adjustments_applied.saturating_add(1);
        self.cumulative_compensated_y_css += f64::from(dy);
        ScrollAnchorAdjustment { delta_x: dx, delta_y: dy, applied: true }
    }

    /// Clears the current scroll anchor.
    pub fn clear(&mut self) {
        self.anchor_node_id = None;
        self.anchor_offset_x_css = 0.0;
        self.anchor_offset_y_css = 0.0;
    }

    /// Returns `(total_adjustments_applied, cumulative_compensated_y_css)`.
    #[inline]
    pub const fn stats(&self) -> (u64, f64) {
        (self.total_adjustments_applied, self.cumulative_compensated_y_css)
    }
}

/// Actionable mitigation hint generated from live jank & bottleneck telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MitigationRecommendation {
    /// Frame pacing is healthy; no mitigation needed.
    NoneNeeded,
    /// Throttle infinite CSS loading spinners / increase animation restyle interval.
    ThrottleSpinnersAndAnimations,
    /// Shrink `step_timers` JS execution slice and yield `engineLock` earlier.
    ShrinkScriptSliceAndYieldLock,
    /// Enable tile-budgeted progressive rasterization for large damage areas.
    EnableTileBudgeting,
    /// Defer offscreen image decodes and font swaps until fling settles.
    DeferOffscreenLoadingBursts,
    /// Cap VRR target refresh rate at 90 Hz or 60 Hz for sustained cadence stability.
    CapVrrRefreshRate,
}

impl MitigationRecommendation {
    /// Static snake_case identifier for diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoneNeeded => "none_needed",
            Self::ThrottleSpinnersAndAnimations => "throttle_spinners_and_animations",
            Self::ShrinkScriptSliceAndYieldLock => "shrink_script_slice_and_yield_lock",
            Self::EnableTileBudgeting => "enable_tile_budgeting",
            Self::DeferOffscreenLoadingBursts => "defer_offscreen_loading_bursts",
            Self::CapVrrRefreshRate => "cap_vrr_refresh_rate",
        }
    }
}

impl SmoothScrollCoordinator {
    /// Plans cache-aligned raster tiles for a [`ScrollBlitDecision`] inside the
    /// active frame's paint budget.
    pub fn plan_raster_tiles_for_decision(
        &self,
        decision: &ScrollBlitDecision,
        viewport: RectPx,
        max_budget_ns: u64,
        planner: &TileGridRasterPlanner,
    ) -> TileRasterBatch {
        let damage = decision.combined_damage(viewport);
        let (vx, vy) = self.motion_predictor.smoothed_velocity_px_per_sec();
        planner.plan_tiles(&damage, viewport, vx, vy, max_budget_ns)
    }

    /// Applies a [`ScrollAnchorAdjustment`] cleanly to the root scroller and marks
    /// the blit planner anchor consistent if needed.
    pub fn apply_scroll_anchor_adjustment(&mut self, adj: ScrollAnchorAdjustment) {
        if !adj.applied {
            return;
        }
        let (sx, sy) = self.scrollers.root_scroll();
        self.scrollers.set_root_scroll(sx + adj.delta_x, sy + adj.delta_y);
        self.scroll_blit.mark_framebuffer_dirty();
    }

    /// Evaluates current health and returns a prioritized list of engine mitigations.
    pub fn recommend_mitigations(&self, now_ns: u64) -> Vec<MitigationRecommendation> {
        let snap = self.health_snapshot(now_ns);
        let mut recs: Vec<MitigationRecommendation> = Vec::new();

        if snap.jank_rate_pct > 8.0 {
            match snap.primary_bottleneck {
                FrameBottleneckPhase::EngineLockContention
                | FrameBottleneckPhase::ScriptTimers => {
                    recs.push(MitigationRecommendation::ShrinkScriptSliceAndYieldLock);
                }
                FrameBottleneckPhase::AnimationSampling
                | FrameBottleneckPhase::StyleRecalc => {
                    recs.push(MitigationRecommendation::ThrottleSpinnersAndAnimations);
                }
                FrameBottleneckPhase::LayoutReflow => {
                    recs.push(MitigationRecommendation::DeferOffscreenLoadingBursts);
                }
                FrameBottleneckPhase::PaintAndBlit | FrameBottleneckPhase::GpuSubmission => {
                    recs.push(MitigationRecommendation::EnableTileBudgeting);
                }
                _ => {}
            }
        }

        if snap.active_refresh_hz > 90 && snap.p95_frame_ms > 10.5 {
            recs.push(MitigationRecommendation::CapVrrRefreshRate);
        }

        if recs.is_empty() {
            recs.push(MitigationRecommendation::NoneNeeded);
        }
        recs
    }
}

/// Per-track diagnostic summary exported by [`AnimationCoalescer::track_summaries`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CssTrackDiagnosticSummary {
    /// Track identifier.
    pub track_id: u64,
    /// Target DOM node identifier.
    pub node_id: u64,
    /// Property class (`CompositorTransformOpacity`, `PaintVisualOnly`, `LayoutGeometry`).
    pub property_class: AnimationPropertyClass,
    /// Whether this track is classified as an infinite loading spinner.
    pub is_loading_spinner: bool,
    /// Whether the track is currently offscreen or occluded.
    pub offscreen_or_occluded: bool,
    /// Whether the track is actively advancing.
    pub active: bool,
    /// Last sampled logical clock timestamp in milliseconds.
    pub last_sampled_ms: u64,
}

impl AnimationCoalescer {
    /// Returns diagnostic summaries for all currently registered CSS tracks.
    pub fn track_summaries(&self) -> Vec<CssTrackDiagnosticSummary> {
        self.css_tracks
            .values()
            .map(|t| CssTrackDiagnosticSummary {
                track_id: t.track_id,
                node_id: t.node_id,
                property_class: t.property_class,
                is_loading_spinner: t.is_loading_spinner,
                offscreen_or_occluded: t.offscreen_or_occluded,
                active: t.is_active(),
                last_sampled_ms: t.last_sampled_ms,
            })
            .collect()
    }

    /// Updates visibility of an existing CSS animation track without resetting its
    /// timeline progress or quantized visual step.
    pub fn set_css_track_offscreen(&mut self, track_id: u64, offscreen: bool) -> bool {
        if let Some(track) = self.css_tracks.get_mut(&track_id) {
            track.offscreen_or_occluded = offscreen;
            true
        } else {
            false
        }
    }

    /// Updates viewport visibility of an existing animated image track.
    pub fn set_image_track_visible(&mut self, image_id: u64, visible: bool) -> bool {
        if let Some(img) = self.image_tracks.get_mut(&image_id) {
            img.visible_in_viewport = visible;
            true
        } else {
            false
        }
    }

    /// Returns total evaluated animation ticks.
    #[inline]
    pub const fn total_ticks_evaluated(&self) -> u64 {
        self.total_ticks_evaluated
    }
}

/// Breakdown of pending items inside [`LoadingInvalidationCoalescer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoadingQueueBreakdown {
    /// Total queued events.
    pub total_pending: usize,
    /// Critical above-the-fold pending events.
    pub critical_above_fold: usize,
    /// Normal priority pending events.
    pub normal: usize,
    /// Low-priority lazy pending events.
    pub low_lazy: usize,
    /// Number of pending image decodes.
    pub pending_images: usize,
    /// Number of pending stylesheets.
    pub pending_stylesheets: usize,
    /// Number of pending webfont swaps.
    pub pending_fonts: usize,
    /// Number of pending DOM/style mutation bursts.
    pub pending_mutations: usize,
    /// Total pending decoded RGBA image bytes.
    pub pending_image_bytes: usize,
}

impl LoadingInvalidationCoalescer {
    /// Computes an itemized breakdown of currently queued invalidations.
    pub fn queue_breakdown(&self) -> LoadingQueueBreakdown {
        let mut out = LoadingQueueBreakdown {
            total_pending: self.pending.len(),
            ..LoadingQueueBreakdown::default()
        };
        for ev in &self.pending {
            match ev.priority {
                LoadingInvalidationPriority::CriticalAboveFold => out.critical_above_fold += 1,
                LoadingInvalidationPriority::Normal => out.normal += 1,
                LoadingInvalidationPriority::LowLazy => out.low_lazy += 1,
            }
            match ev.kind {
                LoadingInvalidationKind::ImageDecoded { decoded_bytes, .. } => {
                    out.pending_images += 1;
                    out.pending_image_bytes =
                        out.pending_image_bytes.saturating_add(decoded_bytes);
                }
                LoadingInvalidationKind::StylesheetApplied { .. } => {
                    out.pending_stylesheets += 1;
                }
                LoadingInvalidationKind::WebFontLoaded { .. } => {
                    out.pending_fonts += 1;
                }
                LoadingInvalidationKind::DomMutationBurst { .. }
                | LoadingInvalidationKind::ScriptStyleDirty { .. } => {
                    out.pending_mutations += 1;
                }
            }
        }
        out
    }
}

/// Phase-by-phase latency percentile summary across the entire rendering pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PipelinePhaseBreakdownReport {
    /// End-to-end frame duration percentiles.
    pub total_frame: PercentileSummary,
    /// Style recalculation percentiles.
    pub style_restyle: PercentileSummary,
    /// Layout / reflow percentiles.
    pub layout: PercentileSummary,
    /// Paint & scroll-blit percentiles.
    pub paint_blit: PercentileSummary,
    /// Script timer execution percentiles.
    pub script_timers: PercentileSummary,
    /// UI thread `engineLock` wait percentiles.
    pub lock_wait: PercentileSummary,
}

impl SmoothScrollCoordinator {
    /// Returns a unified phase-by-phase percentile breakdown across frame,
    /// style, layout, paint/blit, script, and `engineLock` wait times.
    pub fn pipeline_phase_breakdown(&self) -> PipelinePhaseBreakdownReport {
        PipelinePhaseBreakdownReport {
            total_frame: self.clock.latency_summary(),
            style_restyle: self.style_restyle_summary(),
            layout: self.layout_summary(),
            paint_blit: self.paint_blit_summary(),
            script_timers: self.script_timer_summary(),
            lock_wait: self.touch_arbiter.lock_tracker().ui_wait_summary(),
        }
    }

    /// Convenience helper combining [`Self::plan_scroll_blit`] and
    /// [`Self::plan_raster_tiles_for_decision`] for the current viewport.
    pub fn plan_scroll_blit_and_tiles(
        &mut self,
        scroll_x: f32,
        scroll_y: f32,
        overlays_before: &[OverlayBandSpec],
        overlays_after: &[OverlayBandSpec],
        max_tile_budget_ns: u64,
        tile_planner: &TileGridRasterPlanner,
    ) -> (ScrollBlitPlan, TileRasterBatch) {
        let viewport = RectPx::from_xywh(
            0,
            0,
            self.scroll_blit.viewport_width_px,
            self.scroll_blit.viewport_height_px,
        );
        let plan = self.plan_scroll_blit(scroll_x, scroll_y, overlays_before, overlays_after);
        let tiles = self.plan_raster_tiles_for_decision(
            &plan.decision,
            viewport,
            max_tile_budget_ns,
            tile_planner,
        );
        (plan, tiles)
    }

    /// Returns a snapshot of the current touch/scroll interaction state at `now_ns`.
    pub fn touch_activity_state(&self, now_ns: u64) -> TouchActivityState {
        self.touch_arbiter
            .activity_state(FrameTimestampNs::from_nanos(now_ns))
    }

    /// Returns whether scroll responsiveness is currently latency-critical.
    #[inline]
    pub const fn is_scroll_critical(&self) -> bool {
        self.touch_arbiter.is_scroll_critical()
    }
}
