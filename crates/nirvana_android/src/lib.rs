//! Android embedding layer: engine, JNI bridge, sandbox telemetry, tab session,
//! and surface blitting.
//!
//! Safe modules keep `unsafe_code` forbidden. The crate root only *denies* it so
//! the JNI bridge (`jni_api`), the Android `__android_log_print` hook, and the
//! sandbox probes, which are inherently FFI, can opt back in with
//! `#![allow(unsafe_code)]`.
#![deny(unsafe_code)]

/// Opt-in faster allocator, see the `mimalloc` feature in `Cargo.toml`.
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod autofill_media_ux;
pub mod browser_ux_bridge;
pub mod compositor;
pub mod engine;
mod gpu_paint;
pub mod hit_test;
pub mod ime_pointer;
pub mod interaction;
pub mod jni_api;
pub mod js_dialog;
pub mod loading_metrics;
pub mod media_a11y_bridge;
mod mse_jni;
pub mod omnibox_history;
mod omnibox_jni;
mod platform_codec;
pub mod platform_services_hub;
pub mod runtime_health_guard;
pub mod resolved_style;
pub mod sandbox;
pub mod scroll_timelines;
pub mod smooth_scroll_sched;
pub mod surface;
pub mod sync_layout;
pub mod tabs;
pub mod web_platform_bridge;

pub use engine::NirvanaEngine;
pub use hit_test::HitTestResult;
pub use sandbox::{BudgetLimits, ResourceBudget, SandboxProfile};
pub use smooth_scroll_sched::{
    AnimatedImageTrack, AnimationCoalescePolicy, AnimationCoalescer, AnimationPropertyClass,
    AnimationPropertyMask, AnimationTickDecision, BurstFlushReason, CssAnimationTrackSnapshot,
    DamageRegionList, DisplayRefreshSpec, EwmaEstimator, FrameBottleneckPhase,
    FrameDeadlineBudget, FrameLatencyHistogram, FramePacingClock, FramePhaseTimings,
    FrameTimestampNs, FullRepaintReason, JankBurstDetector, JankSeverity, LoadBurstStage,
    LoadingBurstPolicy, LoadingInvalidationCoalescer, LoadingInvalidationEvent,
    LoadingInvalidationKind, MitigationRecommendation, OverlayBandKind, OverlayBandSpec,
    PercentileSummary, ProgressivePaintBatchPlan, QualityTier, RectPx, RollingPercentileWindow,
    SchedulerError, ScrollAnchorCompensator, ScrollBlitDecision, ScrollBlitPlan, ScrollBlitPlanner,
    ScrollBlitPolicy, ScrollMotionPredictor, ScrollTargetId, ScrollingHealthSnapshot,
    SmoothScrollCoordinator, SmoothScrollCoordinatorConfig, SmoothScrollDiagnosticsJson,
    ThermalHeadroomTier, TileGridRasterPlanner, TileRasterBatch, TimerSliceBudget,
    TouchActivityArbiter, TouchActivityState, TouchScrollPhase, VsyncPhase, VsyncPhaseMachine,
};
pub use surface::blit_rgba_to_buffer;
pub use tabs::{HistoryEntry, Selection, Tab, TabId, TabManager};
