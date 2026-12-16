//! Brutal Stress, Correctness, Geometry, Pacing & Adversarial Resilience Tests
//! for `nirvana_engine::smooth_scroll_sched`.
//!
//! Covers all 6 subsystems + coordinator end-to-end:
//! 1. Display VSync & Frame Clock Domain (60/90/120/144Hz/VRR, phase transitions,
//!    rolling percentiles, EWMA outlier rejection, cadence stability, thermal caps)
//! 2. Touch Activity & Engine-Lock Contention Arbiter (drag/fling/cooldown physics,
//!    lock contention backoff, starvation guard forward-progress guarantees)
//! 3. CSS & Image Animation Restyle Coalescer (zero no-op repaint loops, spinner
//!    throttling, compositor vs layout classification, script epoch invalidation,
//!    exponential restyle cost backoff, GIF/APNG/WebP fast-forward catchup)
//! 4. Loading Burst & Progressive Paint Coalescer (50 images over 300ms batched
//!    into bounded progressive paints, priority ordering, deduplication, VSync
//!    deadline cutoff, active-scroll deferral with max-defer ceiling)
//! 5. Incremental Scroll-Blit & Damage Region Planner (vertical/horizontal/2D L-strip
//!    blits, fixed/sticky/backdrop-filter dilation, sweep-line exact damage area,
//!    2/3 coverage fallback, subpixel drift-free snapping, zoom/resize invalidation,
//!    micro-jitter deadband & Holt double-exponential predictor)
//! 6. Pipeline Jank Telemetry, Quality Adaptation, Tile Rasterization, Scroll
//!    Anchoring & RFC-8259 Safe JSON Diagnostics

#![forbid(unsafe_code)]

use nirvana_engine::smooth_scroll_sched::{
    AnimatedImageTrack, AnimationCoalescePolicy, AnimationCoalescer, AnimationPropertyClass,
    AnimationPropertyMask, AnimationTickReason, BurstFlushReason, CadencePattern,
    ContentionSeverity, CssAnimationTrackSnapshot, DamageRegionList, DisplayRefreshSpec,
    EwmaEstimator, FrameBottleneckPhase, FrameCadenceAnalyzer, FrameDeadlineBudget,
    FrameLatencyHistogram, FramePacingClock, FramePhaseTimings, FrameTimestampNs,
    FullRepaintReason, JankBurstDetector, JankSeverity, LoadBurstStage, LoadingBurstPolicy,
    LoadingInvalidationCoalescer, LoadingInvalidationEvent, LoadingInvalidationKind,
    MitigationRecommendation, MotionPredictorConfig, MultiScrollerArbiter, OverlayBandKind,
    OverlayBandSpec, QualityTier, QualityTierController, RawTouchSample, RectPx,
    RollingPercentileRing, RollingPercentileWindow, SchedulerError, ScrollAnchorCompensator,
    ScrollBlitDecision, ScrollBlitPlanner, ScrollBlitPolicy, ScrollMotionPredictor,
    ScrollTargetId, ScrollTelemetryDiff, SmoothScrollCoordinator, SmoothScrollDiagnosticsJson,
    StarvationGuardConfig, ThermalHeadroomTier, TileGridRasterPlanner, TouchActivityArbiter,
    TouchArbiterConfig, TouchInputResampler, TouchScrollPhase, VsyncPhase, VsyncPhaseMachine,
    NS_PER_MS, VSYNC_PERIOD_120HZ_NS, VSYNC_PERIOD_144HZ_NS, VSYNC_PERIOD_60HZ_NS,
    VSYNC_PERIOD_90HZ_NS,
};

// ============================================================================
// Minimal RFC-8259 Recursive-Descent JSON Validator (Zero External Deps)
// ============================================================================

struct JsonValidator<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonValidator<'a> {
    fn new(input: &'a str) -> Self {
        Self { bytes: input.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\n' | b'\r' | b'\t' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_document(&mut self) -> Result<(), String> {
        self.skip_ws();
        self.parse_value()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing bytes at offset {}", self.pos));
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        let b = *self.bytes.get(self.pos).ok_or_else(|| "unexpected EOF".to_string())?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string(),
            b't' => self.expect_bytes(b"true"),
            b'f' => self.expect_bytes(b"false"),
            b'n' => self.expect_bytes(b"null"),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("unexpected byte 0x{other:02x} at {}", self.pos)),
        }
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + expected.len()) == Some(expected) {
            self.pos += expected.len();
            Ok(())
        } else {
            Err(format!("expected literal at {}", self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<(), String> {
        self.pos += 1; // '{'
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err(format!("expected object key string at {}", self.pos));
            }
            self.parse_string()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("expected ':' at {}", self.pos));
            }
            self.pos += 1;
            self.parse_value()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(format!("expected ',' or '}}' at {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<(), String> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.parse_value()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(format!("expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<(), String> {
        self.pos += 1; // '"'
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                self.pos += 1;
                return Ok(());
            }
            if b < 0x20 {
                return Err(format!("unescaped control char 0x{b:02x} at {}", self.pos));
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or_else(|| "EOF in escape".to_string())?;
                match esc {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.pos += 1,
                    b'u' => {
                        self.pos += 1;
                        for _ in 0..4 {
                            let h = *self.bytes.get(self.pos).ok_or_else(|| "EOF in \\u".to_string())?;
                            if !h.is_ascii_hexdigit() {
                                return Err(format!("invalid hex escape at {}", self.pos));
                            }
                            self.pos += 1;
                        }
                    }
                    other => return Err(format!("invalid escape \\{} at {}", other as char, self.pos)),
                }
            } else {
                self.pos += 1;
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_number(&mut self) -> Result<(), String> {
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos) {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at {}", self.pos)),
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(format!("expected fraction digit at {}", self.pos));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(format!("expected exponent digit at {}", self.pos));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }
}

fn assert_valid_json(json: &str) {
    if let Err(err) = JsonValidator::new(json).parse_document() {
        panic!("invalid RFC-8259 JSON: {err}\npayload:\n{json}");
    }
}

// ============================================================================
// Section 1 Tests: Display VSync, Timestamps, Phase Machine, Percentiles & EWMA
// ============================================================================

#[test]
fn test_01_display_refresh_specs_and_vrr_adaptation() {
    assert_eq!(DisplayRefreshSpec::Hz60.nominal_period_ns(), VSYNC_PERIOD_60HZ_NS);
    assert_eq!(DisplayRefreshSpec::Hz90.nominal_period_ns(), VSYNC_PERIOD_90HZ_NS);
    assert_eq!(DisplayRefreshSpec::Hz120.nominal_period_ns(), VSYNC_PERIOD_120HZ_NS);
    assert_eq!(DisplayRefreshSpec::Hz144.nominal_period_ns(), VSYNC_PERIOD_144HZ_NS);

    assert!(!DisplayRefreshSpec::Hz60.is_high_refresh());
    assert!(DisplayRefreshSpec::Hz90.is_high_refresh());
    assert!(DisplayRefreshSpec::Hz120.is_high_refresh());
    assert!(DisplayRefreshSpec::Hz144.is_high_refresh());

    assert!(matches!(
        DisplayRefreshSpec::custom_fixed(15),
        Err(SchedulerError::InvalidRefreshRate { hz: 15 })
    ));
    assert!(matches!(
        DisplayRefreshSpec::custom_fixed(300),
        Err(SchedulerError::InvalidRefreshRate { hz: 300 })
    ));
    assert!(matches!(
        DisplayRefreshSpec::variable_vrr(120, 60, 90),
        Err(SchedulerError::InvalidVrrBounds { min_hz: 120, max_hz: 60 })
    ));

    let vrr = DisplayRefreshSpec::variable_vrr(24, 120, 60).expect("valid VRR");
    assert!(vrr.is_vrr());
    assert_eq!(vrr.min_hz(), 24);
    assert_eq!(vrr.max_hz(), 120);

    // High-velocity fling ramps VRR to 120Hz.
    let fast = vrr.adapt_vrr_target(2_400.0, true, 144);
    assert_eq!(fast.active_hz(), 120);

    // Moderate scroll drops to ~90Hz.
    let mid = vrr.adapt_vrr_target(400.0, true, 144);
    assert_eq!(mid.active_hz(), 90);

    // Static idle page drops to 30Hz power-save target.
    let idle = vrr.adapt_vrr_target(0.0, false, 144);
    assert_eq!(idle.active_hz(), 30);

    // Severe thermal throttling caps VRR even during fast scroll.
    let thermal_capped = vrr.adapt_vrr_target(3_500.0, true, 60);
    assert_eq!(thermal_capped.active_hz(), 60);

    // Non-finite velocity never panics or corrupts VRR.
    let nan_safe = vrr.adapt_vrr_target(f32::NAN, false, 120);
    assert_eq!(nan_safe.active_hz(), 30);
}

#[test]
fn test_02_frame_timestamp_alignment_and_phase_offsets() {
    let epoch = FrameTimestampNs::from_millis(1_000);
    let period = VSYNC_PERIOD_120HZ_NS;

    let exactly_on_grid = epoch.saturating_add_ns(period * 5);
    assert_eq!(exactly_on_grid.align_to_next_vsync(epoch, period), exactly_on_grid);
    assert_eq!(exactly_on_grid.vsync_phase_offset_ns(epoch, period), 0);

    let mid_frame = epoch.saturating_add_ns(period * 5 + 2_500_000);
    assert_eq!(
        mid_frame.align_to_next_vsync(epoch, period),
        epoch.saturating_add_ns(period * 6)
    );
    assert_eq!(mid_frame.vsync_phase_offset_ns(epoch, period), 2_500_000);
    assert_eq!(mid_frame.vsync_intervals_since(epoch, period), 5);

    // Timestamp before epoch snaps forward to epoch and wraps phase cleanly.
    let pre_epoch = FrameTimestampNs::from_nanos(epoch.as_nanos() - 1_000_000);
    assert_eq!(pre_epoch.align_to_next_vsync(epoch, period), epoch);
    assert_eq!(pre_epoch.vsync_phase_offset_ns(epoch, period), period - 1_000_000);

    // Saturating arithmetic resilience near u64::MAX.
    let max_ts = FrameTimestampNs::from_nanos(u64::MAX - 10);
    assert_eq!(max_ts.saturating_add_ns(1_000).as_nanos(), u64::MAX);
    assert_eq!(max_ts.signed_diff_ns(FrameTimestampNs::ZERO), i64::MAX);
    assert_eq!(FrameTimestampNs::ZERO.signed_diff_ns(max_ts), i64::MIN);
}

#[test]
fn test_03_vsync_phase_machine_legal_and_illegal_transitions() {
    let mut pm = VsyncPhaseMachine::new();
    assert_eq!(pm.phase(), VsyncPhase::Idle);

    // Cannot enter AnimationSample directly from Idle.
    let bad = pm.enter_animation_sample(FrameTimestampNs::from_millis(10));
    assert!(matches!(bad, Err(SchedulerError::InvalidVsyncTransition { .. })));

    let t0 = FrameTimestampNs::from_millis(100);
    pm.schedule_vsync(t0).expect("schedule vsync");
    assert!(matches!(pm.phase(), VsyncPhase::AwaitingVsync { .. }));

    let fid = pm.begin_frame(t0, 7_000_000).expect("begin frame");
    assert_eq!(fid, 1);
    assert!(pm.phase().is_in_frame());

    // Cannot schedule vsync mid-frame.
    assert!(pm.schedule_vsync(t0).is_err());

    pm.enter_animation_sample(t0.saturating_add_ns(1_000_000)).unwrap();
    pm.enter_style_and_layout(t0.saturating_add_ns(2_200_000)).unwrap();
    pm.enter_paint_and_blit(t0.saturating_add_ns(4_000_000)).unwrap();

    // Finish within budget -> SwapPresented.
    let rec = pm
        .finish_frame(t0.saturating_add_ns(6_500_000), VSYNC_PERIOD_120HZ_NS)
        .expect("finish on time");
    assert_eq!(rec.overrun_ns, 0);
    assert_eq!(rec.skipped_vsyncs, 0);
    assert_eq!(rec.input_ns, 1_000_000);
    assert_eq!(rec.animation_ns, 1_200_000);
    assert_eq!(rec.style_layout_ns, 1_800_000);
    assert_eq!(rec.paint_blit_ns, 2_500_000);
    assert!(matches!(pm.phase(), VsyncPhase::SwapPresented { .. }));

    // Next frame overruns soft deadline -> OverrunRecovery.
    let t1 = t0.saturating_add_ns(VSYNC_PERIOD_120HZ_NS);
    pm.begin_frame(t1, 7_000_000).unwrap();
    let rec2 = pm
        .finish_frame(t1.saturating_add_ns(25_000_000), VSYNC_PERIOD_120HZ_NS)
        .unwrap();
    assert_eq!(rec2.overrun_ns, 18_000_000);
    assert_eq!(rec2.skipped_vsyncs, 3);
    assert!(matches!(pm.phase(), VsyncPhase::OverrunRecovery { skipped_vsyncs: 3, .. }));
    assert_eq!(pm.total_frames_presented(), 2);
    assert_eq!(pm.total_overrun_frames(), 1);
    assert_eq!(pm.total_missed_vsyncs(), 3);
}

#[test]
fn test_04_rolling_percentile_ring_exact_order_statistics_and_wraparound() {
    let mut ring: RollingPercentileRing<100> = RollingPercentileRing::new();
    assert!(ring.is_empty());
    assert_eq!(ring.summary().count, 0);

    // Push 250 values so the 100-slot ring wraps 2.5 times.
    // Final window contains 151..=250 ms (in ns).
    for ms in 1u64..=250 {
        ring.push(ms * NS_PER_MS);
    }
    assert_eq!(ring.len(), 100);
    assert_eq!(ring.total_pushed(), 250);
    assert_eq!(ring.latest(), Some(250 * NS_PER_MS));

    let s = ring.summary();
    assert_eq!(s.count, 100);
    assert_eq!(s.min_ns, 151 * NS_PER_MS);
    assert_eq!(s.p50_ns, 200 * NS_PER_MS);
    assert_eq!(s.p75_ns, 225 * NS_PER_MS);
    assert_eq!(s.p90_ns, 240 * NS_PER_MS);
    assert_eq!(s.p95_ns, 245 * NS_PER_MS);
    assert_eq!(s.p99_ns, 249 * NS_PER_MS);
    assert_eq!(s.max_ns, 250 * NS_PER_MS);
    assert!((s.mean_ms() - 200.5).abs() < 1e-6);
    assert!(s.stddev_ns > 0.0);
    assert_eq!(ring.percentile(0), 151 * NS_PER_MS);
    assert_eq!(ring.percentile(100), 250 * NS_PER_MS);

    let default_win = RollingPercentileWindow::new();
    assert_eq!(default_win.capacity(), 256);
}

#[test]
fn test_05_ewma_outlier_rejection_and_asymmetric_attack_decay() {
    let mut ewma = EwmaEstimator::new(0.4, 0.1, 3.0, 2_000_000.0);
    // Warm up with 6 steady 4ms frames.
    for _ in 0..6 {
        assert!(!ewma.update_ns(4 * NS_PER_MS));
    }
    assert!((ewma.estimate_ms() - 4.0).abs() < 0.05);

    // Inject a massive 120ms GC pause spike -> must be clamped as outlier!
    let clamped = ewma.update_ns(120 * NS_PER_MS);
    assert!(clamped);
    assert_eq!(ewma.rejected_outliers(), 1);
    assert_eq!(ewma.peak_raw_ns(), 120 * NS_PER_MS);
    // Clamped to 3 * 4ms = 12ms, then smoothed by alpha_attack=0.4 -> ~7.2ms, NOT 50ms!
    assert!(ewma.estimate_ms() < 8.5, "estimate poisoned by spike: {}", ewma.estimate_ms());

    // Verify conservative estimate >= estimate.
    assert!(ewma.conservative_estimate_ns() >= ewma.estimate_ns());
}

#[test]
fn test_06_frame_deadline_budget_and_cadence_stability() {
    let budget_idle = FrameDeadlineBudget::compute(
        1,
        FrameTimestampNs::from_millis(100),
        DisplayRefreshSpec::Hz120,
        ThermalHeadroomTier::Nominal,
        false,
        2_000_000,
    );
    let budget_scroll = FrameDeadlineBudget::compute(
        2,
        FrameTimestampNs::from_millis(100),
        DisplayRefreshSpec::Hz120,
        ThermalHeadroomTier::Nominal,
        true,
        2_000_000,
    );

    // Scroll-critical frames allocate significantly less script slice than idle frames.
    assert!(budget_scroll.script_and_timer_slice_ns < budget_idle.script_and_timer_slice_ns);
    assert!(budget_scroll.paint_blit_slice_ns >= 2_000_000);

    let mut b = budget_scroll;
    assert!(!b.is_deadline_imperiled());
    b.consume_ns(b.remaining_ns + 500_000);
    assert_eq!(b.remaining_ns, 0);
    assert_eq!(b.overrun_ns, 500_000);
    assert!(b.is_deadline_imperiled());

    // Cadence analyzer: steady 1:1 on 120Hz vs erratic jitter.
    let mut cadence = FrameCadenceAnalyzer::new();
    for i in 0..20u64 {
        cadence.record_present(
            FrameTimestampNs::from_nanos(1_000_000_000 + i * VSYNC_PERIOD_120HZ_NS),
            VSYNC_PERIOD_120HZ_NS,
        );
    }
    assert_eq!(cadence.pattern(), CadencePattern::SteadyFullRate);
    assert!(cadence.stability_score() >= 90);

    cadence.reset();
    let erratic_deltas_ms = [8u64, 24, 9, 31, 7, 29, 10, 27, 8, 33];
    let mut cursor_ns = 1_000_000_000u64;
    for d in erratic_deltas_ms {
        cursor_ns += d * NS_PER_MS;
        cadence.record_present(FrameTimestampNs::from_nanos(cursor_ns), VSYNC_PERIOD_120HZ_NS);
    }
    assert_eq!(cadence.pattern(), CadencePattern::ErraticJitter);
    assert!(cadence.stability_score() < 60);
}

// ============================================================================
// Section 2 Tests: Touch Activity, Fling Physics, Lock Contention & Starvation
// ============================================================================

#[test]
fn test_07_touch_arbiter_phases_and_cooldown_decay() {
    let mut arbiter = TouchActivityArbiter::default();
    let t0 = FrameTimestampNs::from_millis(1_000);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::Idle);

    arbiter.on_touch_down(t0, 500.0, 900.0);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::TouchDown);

    // Small movement inside touch slop (< 4px) stays in TouchDown.
    arbiter.on_touch_move_delta(t0.saturating_add_ms(8), 0.0, -2.0);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::TouchDown);

    // Movement past slop enters ActiveDrag.
    arbiter.on_touch_move_delta(t0.saturating_add_ms(16), 0.0, -18.0);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::ActiveDrag);
    assert!(arbiter.is_scroll_critical());

    // Release without fling enters Cooldown.
    let t_up = t0.saturating_add_ms(32);
    arbiter.on_touch_up(t_up);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::Cooldown);

    let budget_cool = arbiter.compute_timer_slice_budget(
        t_up.saturating_add_ms(40),
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(budget_cool.cooldown_remaining_ms > 0);
    assert!(budget_cool.defer_heavy_layout);

    // After cooldown expires (160ms), phase returns to Idle with full budget.
    let budget_idle = arbiter.compute_timer_slice_budget(
        t_up.saturating_add_ms(200),
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::Idle);
    assert_eq!(budget_idle.cooldown_remaining_ms, 0);
    assert!(!budget_idle.defer_heavy_layout);
    assert!(budget_idle.max_script_budget_ms >= 7.5);
}

#[test]
fn test_08_inertial_fling_physics_monotonic_deceleration_and_stop() {
    let mut arbiter = TouchActivityArbiter::default();
    let t0 = FrameTimestampNs::from_millis(500);
    arbiter.on_fling_start(t0, 0.0, 3_000.0);
    assert_eq!(arbiter.current_phase(), TouchScrollPhase::InertialFling);

    let mut total_dy = 0.0f32;
    let mut prev_step = f32::MAX;
    for step in 1..=120u64 {
        let now = t0.saturating_add_ms(step * 16);
        let (_, dy) = arbiter.step_fling(now);
        if arbiter.current_phase() == TouchScrollPhase::InertialFling {
            assert!(dy > 0.0);
            assert!(dy <= prev_step + 1e-4, "fling step must decay monotonically");
            prev_step = dy;
        }
        total_dy += dy;
        if arbiter.current_phase() != TouchScrollPhase::InertialFling {
            break;
        }
    }

    assert_eq!(arbiter.current_phase(), TouchScrollPhase::Cooldown);
    // Analytical integral of 3000 * exp(-2.6 * t) from 0..inf is 3000 / 2.6 = 1153.8 px.
    assert!(total_dy > 1_050.0 && total_dy < 1_160.0, "total_dy={total_dy}");
}

#[test]
fn test_09_engine_lock_contention_shrinks_timer_slices() {
    let mut arbiter = TouchActivityArbiter::default();
    let t0 = FrameTimestampNs::from_millis(2_000);

    let baseline = arbiter.compute_timer_slice_budget(
        t0,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(baseline.max_script_budget_ms > 7.0);

    // Inject repeated UI lock waits >= 3.5 ms (severe contention).
    for i in 0..5u64 {
        let sev = arbiter.record_lock_wait(nirvana_engine::smooth_scroll_sched::LockContentionSample {
            timestamp_ns: t0.saturating_add_ms(i * 16),
            acquire_wait_ns: 4_000_000,
            hold_duration_ns: 8_000_000,
            is_ui_thread: true,
        });
        if i >= 2 {
            assert_eq!(sev, ContentionSeverity::Severe);
        }
    }

    let contended = arbiter.compute_timer_slice_budget(
        t0.saturating_add_ms(80),
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(contended.max_script_budget_ms <= 1.0);
    assert!(contended.max_images_per_tick <= 1);
    assert!(contended.defer_heavy_layout);
    assert!(contended.lock_yield_threshold_us <= 400);
}

#[test]
fn test_10_starvation_guard_guarantees_forward_progress_during_infinite_scroll() {
    let cfg = TouchArbiterConfig {
        starvation: StarvationGuardConfig {
            max_script_starvation_ms: 100,
            max_image_starvation_ms: 120,
            max_consecutive_script_deferrals: 6,
            guaranteed_script_slice_ms: 1.5,
            guaranteed_images_per_tick: 1,
        },
        ..TouchArbiterConfig::default()
    };
    let mut arbiter = TouchActivityArbiter::new(cfg);
    let t0 = FrameTimestampNs::from_millis(10_000);
    arbiter.on_touch_down(t0, 200.0, 800.0);

    let mut overrides_seen = 0u32;
    let mut images_allowed = 0usize;

    // Continuous 400 ms active drag without lifting finger.
    for frame in 1..=25u64 {
        let now = t0.saturating_add_ms(frame * 16);
        arbiter.on_touch_move_delta(now, 0.0, -14.0);
        let budget = arbiter.compute_timer_slice_budget(
            now,
            DisplayRefreshSpec::Hz60,
            ThermalHeadroomTier::Nominal,
        );
        if budget.starvation_override_active {
            overrides_seen += 1;
            assert!(budget.max_script_budget_ms >= 1.5);
            arbiter.record_script_progress(now);
            if budget.max_images_per_tick >= 1 {
                images_allowed += budget.max_images_per_tick;
                arbiter.record_image_progress(now);
            }
        }
    }

    assert!(overrides_seen >= 2, "starvation guard must rescue continuous scroll");
    assert!(images_allowed >= 2, "image commits must not deadlock during scroll");
    assert!(arbiter.starvation_guard().total_starvation_overrides() >= 2);
}

// ============================================================================
// Section 3 Tests: CSS & Image Animation Restyle Coalescer (Bottleneck A)
// ============================================================================

#[test]
fn test_11_animation_coalescer_eliminates_noop_repaint_loops_and_throttles_spinners() {
    let mut coalescer = AnimationCoalescer::default();

    // No active animations -> zero restyles, zero repaints, long poll interval.
    let idle_dec = coalescer.plan_animation_tick(
        1_000,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(!idle_dec.needs_restyle);
    assert!(!idle_dec.needs_repaint);
    assert_eq!(idle_dec.reason, AnimationTickReason::NoActiveAnimations);
    assert!(idle_dec.recommended_next_poll_ms >= 500);

    // Register an infinite CSS spinner animating `transform` (compositor-friendly!).
    let mut spinner = CssAnimationTrackSnapshot::new(
        1,
        42,
        AnimationPropertyMask::TRANSFORM,
        1_000.0,
        true,
    );
    spinner.is_loading_spinner = true;
    coalescer.upsert_css_track(spinner);

    // First tick samples at 1000ms.
    let dec1 = coalescer.plan_animation_tick(
        1_000,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(dec1.needs_repaint);
    assert!(dec1.compositor_only_update);
    assert!(!dec1.needs_relayout);

    // Poll 2ms later (1002ms): must be coalesced without restyle or repaint!
    assert!(!coalescer.should_repaint_animation_tick(
        1_002,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    ));
    let dec2 = coalescer.plan_animation_tick(
        1_002,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(!dec2.needs_restyle);
    assert!(!dec2.needs_repaint);
    assert_eq!(dec2.reason, AnimationTickReason::CoalescedNoVisualDelta);

    // Under active drag, spinner restyle interval increases to >= 48ms.
    let scroll_interval = coalescer.plan_restyle_interval_ms(
        TouchScrollPhase::ActiveDrag,
        DisplayRefreshSpec::Hz120,
        ThermalHeadroomTier::Nominal,
    );
    assert!(scroll_interval >= 48);
}

#[test]
fn test_12_compositor_vs_paint_vs_layout_property_classification_and_backoff() {
    assert_eq!(
        AnimationPropertyMask::TRANSFORM.union(AnimationPropertyMask::OPACITY).classify(),
        AnimationPropertyClass::CompositorTransformOpacity
    );
    assert_eq!(
        AnimationPropertyMask::COLOR.union(AnimationPropertyMask::SHADOW).classify(),
        AnimationPropertyClass::PaintVisualOnly
    );
    assert_eq!(
        AnimationPropertyMask::TRANSFORM
            .union(AnimationPropertyMask::LAYOUT_GEOMETRY)
            .classify(),
        AnimationPropertyClass::LayoutGeometry
    );

    let mut coalescer = AnimationCoalescer::default();
    let layout_track = CssAnimationTrackSnapshot::new(
        7,
        99,
        AnimationPropertyMask::LAYOUT_GEOMETRY,
        800.0,
        true,
    );
    coalescer.upsert_css_track(layout_track);

    let d0 = coalescer.plan_animation_tick(
        100,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(d0.needs_restyle);
    assert!(d0.needs_relayout);
    assert!(!d0.compositor_only_update);

    // Simulate expensive restyle+relayout passes (> 5.5ms) -> backoff escalates.
    for _ in 0..8 {
        coalescer.record_restyle_relayout_cost(6.0, 5.5);
    }
    assert!(coalescer.backoff_level() >= 2);
    let backed_off_interval = coalescer.plan_restyle_interval_ms(
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(backed_off_interval >= 64, "interval should back off: {backed_off_interval}");
}

#[test]
fn test_13_script_epoch_bump_and_animated_image_fast_forward_coalescing() {
    let mut coalescer = AnimationCoalescer::default();

    // 4-frame GIF with 50ms per frame (200ms cycle), infinite loop.
    let gif = AnimatedImageTrack::new(501, vec![50, 50, 50, 50], 0, 1_000, true).unwrap();
    coalescer.upsert_image_track(gif);

    // At 1020ms: no frame swap due yet -> no-op!
    let d1 = coalescer.plan_animation_tick(
        1_020,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert_eq!(d1.images_swapped, 0);
    assert!(!d1.needs_repaint);

    // Jump 2,060 ms into the future (e.g., tab resumed): must fast-forward cleanly
    // without looping 40+ times and swap once!
    let d2 = coalescer.plan_animation_tick(
        3_060,
        TouchScrollPhase::Idle,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert_eq!(d2.images_swapped, 1);
    assert!(d2.needs_repaint);
    assert!(d2.coalesced_skipped_ticks >= 30);

    // Register a paused/throttled CSS track and bump script epoch -> must restyle immediately.
    let mut track = CssAnimationTrackSnapshot::new(11, 22, AnimationPropertyMask::COLOR, 1_000.0, true);
    track.is_loading_spinner = true;
    coalescer.upsert_css_track(track);
    let _ = coalescer.plan_animation_tick(
        3_100,
        TouchScrollPhase::ActiveDrag,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    coalescer.notify_script_epoch_bump(1);
    let forced = coalescer.plan_animation_tick(
        3_101,
        TouchScrollPhase::ActiveDrag,
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
    );
    assert!(forced.script_epoch_forced);
    assert!(forced.needs_restyle);
    assert_eq!(forced.reason, AnimationTickReason::ScriptEpochInvalidated);
}

#[test]
fn test_14_offscreen_animations_advance_logically_without_repaint_spam() {
    let mut coalescer = AnimationCoalescer::new(AnimationCoalescePolicy {
        suppress_offscreen_repaints: true,
        ..AnimationCoalescePolicy::default()
    });
    let mut offscreen_spinner = CssAnimationTrackSnapshot::new(
        9,
        88,
        AnimationPropertyMask::TRANSFORM.union(AnimationPropertyMask::COLOR),
        1_000.0,
        true,
    );
    offscreen_spinner.offscreen_or_occluded = true;
    coalescer.upsert_css_track(offscreen_spinner);

    let offscreen_gif = AnimatedImageTrack::new(77, vec![40, 40, 40], 0, 0, false).unwrap();
    coalescer.upsert_image_track(offscreen_gif);

    // Warm up once, then verify 20 ticks over 1 second never trigger viewport repaint!
    let mut repaints = 0u32;
    for step in 1..=20u64 {
        let dec = coalescer.plan_animation_tick(
            step * 50,
            TouchScrollPhase::Idle,
            DisplayRefreshSpec::Hz60,
            ThermalHeadroomTier::Nominal,
        );
        if dec.needs_repaint {
            repaints += 1;
        }
    }
    // Only the initial forced first restyle (before has_ever_restyled) can happen.
    assert!(repaints <= 1, "offscreen animations triggered {repaints} repaints");
    assert!(coalescer.repaint_savings_pct() >= 90.0);
}

// ============================================================================
// Section 4 Tests: Loading Burst & Progressive Paint Coalescer
// ============================================================================

#[test]
fn test_15_fifty_images_over_300ms_coalesce_into_bounded_progressive_paints() {
    let mut coalescer = LoadingInvalidationCoalescer::new(LoadingBurstPolicy::default());
    coalescer.set_stage(LoadBurstStage::LazyImages);

    let mut flushes = 0usize;
    let mut total_images_flushed = 0usize;

    // 50 distinct decoded images arriving 6ms apart over 300ms.
    for i in 0..50u64 {
        let now_ns = FrameTimestampNs::from_millis(1_000 + i * 6);
        coalescer.enqueue(LoadingInvalidationEvent::new(
            now_ns,
            LoadingInvalidationKind::ImageDecoded {
                image_id: 1000 + i,
                decoded_bytes: 128 * 1024,
                above_the_fold: false,
                intrinsic_size_changed: true,
            },
        ));
        let plan = coalescer.plan_flush(now_ns, TouchScrollPhase::Idle, None);
        if plan.should_flush_paint {
            flushes += 1;
            total_images_flushed += plan.batched_images_count;
            assert!(plan.batched_images_count <= plan.adaptive_batch_limit);
        }
    }

    // Drain any remainder after burst ends.
    let final_now = FrameTimestampNs::from_millis(1_450);
    while coalescer.pending_count() > 0 {
        let plan = coalescer.plan_flush(final_now, TouchScrollPhase::Idle, None);
        if plan.should_flush_paint {
            flushes += 1;
            total_images_flushed += plan.batched_images_count;
        } else {
            break;
        }
    }

    assert_eq!(total_images_flushed, 50);
    assert!(
        flushes <= 8,
        "50 images should coalesce into <= 8 progressive paints, got {flushes}"
    );
    assert!(coalescer.paint_storm_reduction_pct() >= 80.0);
}

#[test]
fn test_16_loading_coalescer_deduplication_priority_and_deadline_cutoff() {
    let mut coalescer = LoadingInvalidationCoalescer::default();
    coalescer.set_stage(LoadBurstStage::InitialDomPaint);
    let t0 = FrameTimestampNs::from_millis(500);

    // Enqueue same image 5 times -> deduplicated to 1 entry.
    for k in 0..5 {
        coalescer.enqueue(LoadingInvalidationEvent::new(
            t0.saturating_add_ms(k),
            LoadingInvalidationKind::ImageDecoded {
                image_id: 42,
                decoded_bytes: 64 * 1024,
                above_the_fold: false,
                intrinsic_size_changed: false,
            },
        ));
    }
    let b = coalescer.queue_breakdown();
    assert_eq!(b.pending_images, 1);

    // Enqueue critical stylesheet and verify tight budget triggers cutoff.
    coalescer.enqueue(LoadingInvalidationEvent::new(
        t0.saturating_add_ms(10),
        LoadingInvalidationKind::StylesheetApplied {
            sheet_id: 7,
            rule_count: 500,
            affects_above_fold: true,
        },
    ));

    let mut tight_budget = FrameDeadlineBudget::compute(
        1,
        t0,
        DisplayRefreshSpec::Hz120,
        ThermalHeadroomTier::Nominal,
        true,
        2_000_000,
    );
    tight_budget.consume_ns(tight_budget.remaining_ns.saturating_sub(500_000));

    let cut = coalescer.plan_flush(t0.saturating_add_ms(11), TouchScrollPhase::ActiveDrag, Some(&tight_budget));
    assert!(!cut.should_flush_paint);
    assert!(cut.deadline_cutoff_hit);
    assert_eq!(cut.flush_reason, BurstFlushReason::FrameDeadlineCutoff);

    // With healthy budget at t0+20ms, critical stylesheet flushes first!
    let healthy_budget = FrameDeadlineBudget::compute(
        2,
        t0.saturating_add_ms(20),
        DisplayRefreshSpec::Hz60,
        ThermalHeadroomTier::Nominal,
        false,
        1_500_000,
    );
    let flushed = coalescer.plan_flush(
        t0.saturating_add_ms(20),
        TouchScrollPhase::Idle,
        Some(&healthy_budget),
    );
    assert!(flushed.should_flush_paint);
    assert_eq!(flushed.batched_stylesheets_count, 1);
    assert_eq!(flushed.flushed_stylesheet_ids, vec![7]);
    assert!(flushed.needs_restyle);
    assert!(flushed.needs_relayout);
}

#[test]
fn test_17_loading_coalescer_defers_lazy_work_during_scroll_until_ceiling() {
    let mut coalescer = LoadingInvalidationCoalescer::default();
    coalescer.set_stage(LoadBurstStage::LazyImages);
    let t0 = FrameTimestampNs::from_millis(2_000);

    coalescer.enqueue(LoadingInvalidationEvent::new(
        t0,
        LoadingInvalidationKind::ImageDecoded {
            image_id: 901,
            decoded_bytes: 256 * 1024,
            above_the_fold: false,
            intrinsic_size_changed: false,
        },
    ));

    // At +40ms during ActiveDrag: deferred so scroll isn't interrupted.
    let deferred = coalescer.plan_flush(t0.saturating_add_ms(40), TouchScrollPhase::ActiveDrag, None);
    assert!(!deferred.should_flush_paint);
    assert_eq!(deferred.flush_reason, BurstFlushReason::DeferredForActiveScroll);

    // At +160ms (> max_defer_ceiling_ms=140ms): forced flush guarantees progressive progress!
    let forced = coalescer.plan_flush(t0.saturating_add_ms(160), TouchScrollPhase::ActiveDrag, None);
    assert!(forced.should_flush_paint);
    assert_eq!(forced.flush_reason, BurstFlushReason::MaxStarvationDeferReached);
    assert_eq!(forced.batched_images_count, 1);
}

// ============================================================================
// Section 5 Tests: Scroll-Blit Geometry, Overlays, Subpixels, Predictor
// ============================================================================

#[test]
fn test_18_damage_region_list_exact_sweep_line_and_coalescing() {
    let viewport = RectPx::from_xywh(0, 0, 1080, 2400);
    let mut list = DamageRegionList::default();

    // Two overlapping rectangles: 100x100 at (0,0) and 100x100 at (50,50).
    // Exact union area = 10_000 + 10_000 - 2_500 = 17_500 px^2.
    list.push_clipped(RectPx::from_xywh(0, 0, 100, 100), viewport);
    list.push_clipped(RectPx::from_xywh(50, 50, 100, 100), viewport);
    assert_eq!(list.exact_covered_area_px(), 17_500);

    // Adjacent aligned horizontal bands merge into one strip cleanly.
    let mut bands = DamageRegionList::default();
    bands.push_clipped(RectPx::from_xywh(0, 200, 1080, 50), viewport);
    bands.push_clipped(RectPx::from_xywh(0, 250, 1080, 50), viewport);
    assert_eq!(bands.len(), 1);
    assert_eq!(bands.regions()[0], RectPx::from_xywh(0, 200, 1080, 100));

    // Exceeding MAX_DAMAGE_REGIONS (16) collapses gracefully without exceeding cap.
    let mut many = DamageRegionList::default();
    for i in 0..30 {
        many.push_clipped(RectPx::from_xywh((i % 5) * 200, (i / 5) * 300, 40, 40), viewport);
    }
    assert!(many.len() <= 16);
}

#[test]
fn test_19_scroll_blit_vertical_horizontal_2d_overlays_and_backdrop_blur() {
    let mut planner = ScrollBlitPlanner::new(1080, 2400, 1.0).unwrap();

    // First frame must be FullRepaint(FirstFrame).
    let p0 = planner.plan(0.0, 0.0, &[], &[]);
    assert!(matches!(
        p0.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::FirstFrame }
    ));

    // Scroll down 120px with fixed 100px header and 120px footer + 20px backdrop blur banner.
    let header = OverlayBandSpec::opaque(
        OverlayBandKind::FixedHeader,
        RectPx::from_xywh(0, 0, 1080, 100),
        10,
    );
    let footer = OverlayBandSpec::opaque(
        OverlayBandKind::FixedFooter,
        RectPx::from_xywh(0, 2280, 1080, 120),
        10,
    );
    let blur = OverlayBandSpec::backdrop_blur(RectPx::from_xywh(0, 400, 1080, 80), 16, 20);

    let p1 = planner.plan(0.0, 120.0, &[header, footer, blur], &[header, footer, blur]);
    match &p1.decision {
        ScrollBlitDecision::FastBlitShift {
            dx_px,
            dy_px,
            shift_copy_rect,
            exposed_strips,
            overlay_repaints,
        } => {
            assert_eq!(*dx_px, 0);
            assert_eq!(*dy_px, 120);
            assert_eq!(*shift_copy_rect, RectPx::from_xywh(0, 0, 1080, 2280));
            assert_eq!(exposed_strips.regions(), &[RectPx::from_xywh(0, 2280, 1080, 120)]);
            assert!(!overlay_repaints.is_empty());
            // Blur band dilated by 16px should cover y=384..496 in after-bands.
            let blur_present = overlay_repaints
                .regions()
                .iter()
                .any(|r| r.y <= 384 && r.bottom() >= 496);
            assert!(blur_present);
        }
        other => panic!("expected FastBlitShift, got {other:?}"),
    }
    assert!(p1.viewport_coverage_ratio < 0.35);

    // 2D diagonal scroll (dx = +40, dy = -60): exact L-shaped non-overlapping exposed strips.
    let p2 = planner.plan(40.0, 60.0, &[], &[]);
    match &p2.decision {
        ScrollBlitDecision::FastBlitShift {
            dx_px,
            dy_px,
            shift_copy_rect,
            exposed_strips,
            ..
        } => {
            assert_eq!(*dx_px, 40);
            assert_eq!(*dy_px, -60);
            assert_eq!(*shift_copy_rect, RectPx::from_xywh(0, 60, 1040, 2340));
            // Exact area of L-strip: top 1080*60 + right 40*2340 = 64800 + 93600 = 158400.
            assert_eq!(exposed_strips.exact_covered_area_px(), 1080 * 60 + 40 * 2340);
        }
        other => panic!("expected 2D FastBlitShift, got {other:?}"),
    }
}

#[test]
fn test_20_scroll_blit_fallbacks_zoom_resize_dirty_and_coverage_threshold() {
    let mut planner = ScrollBlitPlanner::new(1000, 2000, 2.0).unwrap();
    let _ = planner.plan(0.0, 0.0, &[], &[]);

    // Shift >= 2/3 of viewport (1334 px / 2.0 scale = 667 CSS px -> 1334 device px) -> FullRepaint.
    let big_jump = planner.plan(0.0, 700.0, &[], &[]);
    assert!(matches!(
        big_jump.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::ShiftExceedsThreshold }
    ));

    // Zoom change invalidates previous blit cache.
    planner.set_scale_and_zoom(2.0, 1.5).unwrap();
    let zoom_repaint = planner.plan(0.0, 720.0, &[], &[]);
    assert!(matches!(
        zoom_repaint.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::ZoomChanged }
    ));

    // Viewport resize invalidates previous blit cache.
    planner.set_viewport_size(1200, 2400).unwrap();
    let resize_repaint = planner.plan(0.0, 730.0, &[], &[]);
    assert!(matches!(
        resize_repaint.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::ViewportResized }
    ));

    // Framebuffer dirty invalidates blit cache.
    planner.mark_framebuffer_dirty();
    let dirty_repaint = planner.plan(0.0, 740.0, &[], &[]);
    assert!(matches!(
        dirty_repaint.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::FramebufferDirty }
    ));

    // Combined exposed + sticky overlays exceeding 2/3 coverage falls back cleanly.
    let huge_sticky = OverlayBandSpec::opaque(
        OverlayBandKind::StickyBanner,
        RectPx::from_xywh(0, 0, 1200, 1300),
        10,
    );
    let cov_repaint = planner.plan(0.0, 900.0, &[huge_sticky], &[huge_sticky]);
    assert!(matches!(
        cov_repaint.decision,
        ScrollBlitDecision::FullRepaint {
            reason: FullRepaintReason::RepaintAreaExceedsThreshold
        }
    ));
}

#[test]
fn test_21_subpixel_snapping_drift_free_and_motion_predictor_jitter_filter() {
    let mut planner = ScrollBlitPlanner::new(1080, 2400, 2.625).unwrap();
    let _ = planner.plan(0.0, 0.0, &[], &[]);

    // Repeated 0.25 CSS px steps at 2.625 DPI (0.65625 device px/step):
    // snapped_scroll_y stays locked to device pixel grid without drift!
    let mut logical_y = 0.0f32;
    for _ in 0..40 {
        logical_y += 0.25;
        let p = planner.plan(0.0, logical_y, &[], &[]);
        assert!(p.subpixel_residual_y.abs() <= 0.500_1);
        let recon_px = (p.snapped_scroll_y * 2.625).round();
        assert!((p.snapped_scroll_y * 2.625 - recon_px).abs() < 1e-3);
    }

    // Motion predictor suppresses micro-jitter < 0.35px deadband.
    let mut pred = ScrollMotionPredictor::new(MotionPredictorConfig::default());
    let t0 = FrameTimestampNs::from_millis(100);
    assert_eq!(pred.filter_input_delta(t0, 0.1, -0.1), (0.0, 0.0));
    assert_eq!(pred.filter_input_delta(t0.saturating_add_ms(8), -0.1, 0.1), (0.0, 0.0));
    assert!(pred.suppressed_jitter_events() >= 2);

    // Steady scroll at 1200 px/s -> predictor gives smooth positive lookahead.
    for i in 1..=6u64 {
        let now = t0.saturating_add_ms(16 + i * 8);
        let (_, dy) = pred.filter_input_delta(now, 0.0, 9.6);
        assert!(dy > 9.0);
    }
    let (_, pred_dy) = pred.predict_delta_ahead_ms(8.0);
    assert!(pred_dy > 6.0 && pred_dy < 15.0, "pred_dy={pred_dy}");

    // Sharp reversal immediately resets acceleration trend (zero overshoot).
    let (_, rev_dy) = pred.filter_input_delta(t0.saturating_add_ms(100), 0.0, -25.0);
    assert!(rev_dy < 0.0);
    let (_, pred_after_rev) = pred.predict_delta_ahead_ms(8.0);
    assert!(pred_after_rev < 0.0);
}

// ============================================================================
// Section 6 Tests: Telemetry, Quality Tier, Resampler, MultiScroller, Tiles, JSON
// ============================================================================

#[test]
fn test_22_jank_burst_detector_histogram_and_quality_tier_hysteresis() {
    let mut coord = SmoothScrollCoordinator::with_defaults(
        1080,
        2400,
        2.0,
        DisplayRefreshSpec::Hz120,
    )
    .unwrap();

    // Feed 5 consecutive 16ms frames on a 120Hz (8.33ms) display -> Major/Moderate jank -> degrades!
    for i in 0..5u64 {
        let sev = coord.record_frame_timings(FramePhaseTimings {
            frame_id: i + 1,
            vsync_timestamp_ns: FrameTimestampNs::from_millis(100 + i * 50),
            touch_input_ns: 400_000,
            lock_wait_ns: 6_500_000,
            script_timers_ns: 5_000_000,
            animation_sample_ns: 300_000,
            style_restyle_ns: 600_000,
            layout_ns: 500_000,
            paint_blit_ns: 2_000_000,
            gpu_submit_ns: 700_000,
            total_frame_ns: 16_000_000,
            vsync_budget_ns: VSYNC_PERIOD_120HZ_NS,
            was_fast_blit: true,
            animations_coalesced: 2,
            loading_events_coalesced: 0,
        });
        assert_eq!(sev, JankSeverity::Moderate);
    }

    let snap_bad = coord.health_snapshot(400 * NS_PER_MS);
    assert_eq!(snap_bad.jank_frames, 5);
    assert_eq!(snap_bad.primary_bottleneck, FrameBottleneckPhase::EngineLockContention);
    assert!(snap_bad.quality_tier > QualityTier::High);

    let recs = coord.recommend_mitigations(400 * NS_PER_MS);
    assert!(recs.contains(&MitigationRecommendation::ShrinkScriptSliceAndYieldLock));

    // Verify histogram bucket accounting.
    assert_eq!(coord.latency_histogram().total_samples(), 5);
    assert!(coord.latency_histogram().fraction_within_ms(16.7) >= 99.9);

    // Feed 260 clean 5.0ms frames over 2.5 seconds -> window flushes & quality tier upgrades!
    for i in 0..260u64 {
        let sev = coord.record_frame_timings(FramePhaseTimings {
            frame_id: 10 + i,
            vsync_timestamp_ns: FrameTimestampNs::from_millis(1_000 + i * 9),
            touch_input_ns: 300_000,
            lock_wait_ns: 100_000,
            script_timers_ns: 500_000,
            animation_sample_ns: 200_000,
            style_restyle_ns: 400_000,
            layout_ns: 300_000,
            paint_blit_ns: 2_500_000,
            gpu_submit_ns: 700_000,
            total_frame_ns: 5_000_000,
            vsync_budget_ns: VSYNC_PERIOD_120HZ_NS,
            was_fast_blit: true,
            animations_coalesced: 4,
            loading_events_coalesced: 1,
        });
        assert_eq!(sev, JankSeverity::None);
    }

    let snap_recovered = coord.health_snapshot(4_000 * NS_PER_MS);
    let diff = ScrollTelemetryDiff::between(&snap_bad, &snap_recovered);
    assert!(diff.p95_frame_delta_ms < -5.0);
    assert!(diff.smoothness_score_delta > 0.0);
    assert!(snap_recovered.quality_tier <= QualityTier::High);
}

#[test]
fn test_23_touch_input_resampler_and_multi_scroller_chaining() {
    let mut resampler = TouchInputResampler::new(4_000_000);
    let pred = ScrollMotionPredictor::default();

    // Two raw samples bracketing target sample time (20ms - 4ms = 16ms).
    resampler.push_sample(RawTouchSample {
        timestamp_ns: FrameTimestampNs::from_millis(10),
        x_px: 100.0,
        y_px: 500.0,
    });
    resampler.push_sample(RawTouchSample {
        timestamp_ns: FrameTimestampNs::from_millis(22),
        x_px: 100.0,
        y_px: 380.0,
    });

    let res = resampler.resample_for_vsync(FrameTimestampNs::from_millis(20), &pred, true);
    assert!(res.interpolated);
    assert_eq!(res.coalesced_raw_count, 2);
    // Midpoint at 16ms is halfway between 500 and 380 -> 440 -> delta = -60.0 px.
    assert!((res.dy_px + 60.0).abs() < 1e-3, "dy={}", res.dy_px);

    // MultiScrollerArbiter: inner element scroller chains overflow to root viewport.
    let mut scrollers = MultiScrollerArbiter::new(0.0, 2_000.0);
    scrollers.upsert_element_scroller(77, 0.0, 100.0);
    scrollers.latch_target(ScrollTargetId::ElementScroller(77));

    let (target, elem_applied, root_applied) = scrollers.route_delta(0.0, 160.0, true);
    assert_eq!(target, ScrollTargetId::ElementScroller(77));
    assert_eq!(elem_applied, (0.0, 100.0));
    assert_eq!(root_applied, (0.0, 60.0));
    assert_eq!(scrollers.element_scroll(77), Some((0.0, 100.0)));
    assert_eq!(scrollers.root_scroll(), (0.0, 60.0));
}

#[test]
fn test_24_tile_grid_raster_planner_and_scroll_anchor_compensation() {
    let mut tiles = TileGridRasterPlanner::new(256, 128);
    tiles.record_raster_throughput(1_000_000, 2_000_000);
    assert!((tiles.ms_per_megapixel() - 1.8).abs() < 0.3);

    let viewport = RectPx::from_xywh(0, 0, 1024, 1024);
    let mut damage = DamageRegionList::default();
    damage.push_clipped(viewport, viewport);

    // Tight 1.0ms budget should schedule leading-edge bottom tiles first and defer the rest.
    let batch = tiles.plan_tiles(&damage, viewport, 0.0, 1_500.0, 1_000_000);
    assert!(batch.budget_exhausted);
    assert!(!batch.scheduled_tiles.is_empty());
    assert!(!batch.deferred_tiles.is_empty());
    assert!(batch.scheduled_tiles[0].rect_px.bottom() >= 768);

    // ScrollAnchorCompensator preserves scroll stability when late image shifts anchor down.
    let mut anchor = ScrollAnchorCompensator::new();
    anchor.capture_anchor(55, 0.0, 420.0);
    let adj = anchor.resolve_post_relayout(55, 0.0, 580.0, 300.0);
    assert!(adj.applied);
    assert!((adj.delta_y - 160.0).abs() < 1e-4);
    assert_eq!(anchor.stats().0, 1);
}

#[test]
fn test_25_unified_coordinator_end_to_end_scroll_session_and_rfc8259_json() {
    let mut coord = SmoothScrollCoordinator::with_defaults(
        1080,
        2400,
        2.0,
        DisplayRefreshSpec::variable_vrr(24, 120, 60).unwrap(),
    )
    .unwrap();

    coord.set_load_stage(LoadBurstStage::ScriptDrain);
    coord.set_root_scroll_bounds(0.0, 10_000.0);
    coord.commit_full_paint_anchor(0.0, 0.0);

    // Register a loading spinner and a heavy GIF.
    coord.upsert_css_animation(CssAnimationTrackSnapshot::new(
        1,
        10,
        AnimationPropertyMask::TRANSFORM,
        900.0,
        true,
    ));
    coord.upsert_animated_image(
        AnimatedImageTrack::new(2, vec![60, 60, 60], 0, 0, true).unwrap(),
    );

    // Simulate touch drag + fling while 30 lazy images arrive.
    coord.begin_touch_scroll(10 * NS_PER_MS, 500.0, 1_600.0);
    let mut scroll_y = 0.0f32;
    for frame in 1..=20u64 {
        let now_ns = (10 + frame * 8) * NS_PER_MS;
        let (_, clean_dy) = coord.notify_scroll_delta(now_ns, 0.0, 24.0);
        scroll_y += clean_dy;

        let timer_budget = coord.plan_timer_tick(now_ns);
        assert!(timer_budget.defer_heavy_layout);

        let _anim = coord.plan_animation_tick(now_ns / NS_PER_MS);
        let blit = coord.plan_scroll_blit(0.0, scroll_y, &[], &[]);
        assert!(blit.decision.is_fast_blit());

        coord.enqueue_loading_invalidation(LoadingInvalidationEvent::new(
            FrameTimestampNs::from_nanos(now_ns),
            LoadingInvalidationKind::ImageDecoded {
                image_id: 100 + frame,
                decoded_bytes: 96 * 1024,
                above_the_fold: false,
                intrinsic_size_changed: false,
            },
        ));
        let _load_plan = coord.plan_loading_flush(now_ns, None);

        let sev = coord.record_frame_timings(FramePhaseTimings {
            frame_id: frame,
            vsync_timestamp_ns: FrameTimestampNs::from_nanos(now_ns),
            touch_input_ns: 250_000,
            lock_wait_ns: 120_000,
            script_timers_ns: 450_000,
            animation_sample_ns: 180_000,
            style_restyle_ns: 200_000,
            layout_ns: 150_000,
            paint_blit_ns: 1_800_000,
            gpu_submit_ns: 650_000,
            total_frame_ns: 3_800_000,
            vsync_budget_ns: VSYNC_PERIOD_120HZ_NS,
            was_fast_blit: true,
            animations_coalesced: 1,
            loading_events_coalesced: 1,
        });
        assert_eq!(sev, JankSeverity::None);
    }

    // Begin fling and step several frames.
    coord.begin_fling(200 * NS_PER_MS, 0.0, 2_200.0);
    let (_, fling_dy) = coord.step_fling(216 * NS_PER_MS);
    assert!(fling_dy > 20.0);

    let json_compact = coord.export_telemetry_json(216 * NS_PER_MS);
    let json_pretty = coord.export_telemetry_json_pretty(216 * NS_PER_MS);
    assert_valid_json(&json_compact);
    assert_valid_json(&json_pretty);
    assert!(json_compact.contains("\"fast_blit_ratio_pct\":100.000"));
    assert!(json_compact.contains("\"latency_histogram\":["));
    assert!(json_compact.contains("\"subsystems\":["));

    // Verify RFC-8259 escaper handles quotes, backslashes, and control chars.
    let escaped = SmoothScrollDiagnosticsJson::escape_rfc8259("a\"b\\c\n\r\t\x01");
    assert_eq!(escaped, "a\\\"b\\\\c\\n\\r\\t\\u0001");
    let wrapped = format!("{{\"msg\":\"{escaped}\"}}");
    assert_valid_json(&wrapped);
}

#[test]
fn test_26_hostile_nan_inf_zero_and_navigation_reset_resilience() {
    assert!(matches!(
        ScrollBlitPlanner::new(0, 1080, 1.0),
        Err(SchedulerError::InvalidViewportDimensions { .. })
    ));
    assert!(matches!(
        ScrollBlitPlanner::new(1080, 2400, f32::NAN),
        Err(SchedulerError::InvalidScaleFactor { .. })
    ));
    assert!(matches!(
        AnimatedImageTrack::new(1, vec![], 0, 0, true),
        Err(SchedulerError::InvalidAnimatedImageSpec { frame_count: 0, .. })
    ));

    let mut coord = SmoothScrollCoordinator::with_defaults(
        1080,
        2400,
        2.0,
        DisplayRefreshSpec::Hz90,
    )
    .unwrap();

    // Feed hostile NaN / +/-Inf values into every public float entry point.
    coord.begin_touch_scroll(1_000_000, f32::NAN, f32::INFINITY);
    let (cdx, cdy) = coord.notify_scroll_delta(9_000_000, f32::NEG_INFINITY, f32::NAN);
    assert!(cdx.is_finite() && cdy.is_finite());
    coord.begin_fling(20_000_000, f32::INFINITY, f32::NAN);
    let (fdx, fdy) = coord.step_fling(36_000_000);
    assert!(fdx.is_finite() && fdy.is_finite());

    let p = coord.plan_scroll_blit(f32::NAN, f32::INFINITY, &[], &[]);
    assert!(p.snapped_scroll_x.is_finite() && p.snapped_scroll_y.is_finite());

    coord.set_thermal_tier(ThermalHeadroomTier::Critical);
    let json = coord.export_telemetry_json(50_000_000);
    assert_valid_json(&json);

    // Navigation reset clears transient state cleanly.
    coord.on_navigation_reset();
    let snap = coord.health_snapshot(60_000_000);
    assert_eq!(snap.total_frames, 0);
    assert_eq!(snap.current_touch_phase, TouchScrollPhase::Idle);
    assert_eq!(snap.current_load_stage, LoadBurstStage::NavigationCommit);
}

#[test]
fn test_27_quality_tier_controller_thermal_floor_and_scroll_anchor_integration() {
    let mut ctrl = QualityTierController::new(QualityTier::Ultra);
    let burst = JankBurstDetector::default();
    let latency = RollingPercentileWindow::new().summary();

    // Severe thermal state immediately enforces Constrained floor.
    let tier = ctrl.evaluate(
        FrameTimestampNs::from_millis(100),
        &burst,
        &latency,
        VSYNC_PERIOD_120HZ_NS,
        ThermalHeadroomTier::SevereThrottling,
    );
    assert_eq!(tier, QualityTier::Constrained);
    assert!(!tier.profile().allow_backdrop_blur);

    // Verify zero-delay GIF frames clamp to 100ms per browser standard, preventing 1000fps spin.
    let zero_gif = AnimatedImageTrack::new(9, vec![0, 0, 5], 0, 0, true).unwrap();
    assert_eq!(zero_gif.current_frame_delay_ms(), 100);
    assert_eq!(zero_gif.total_cycle_duration_ms(), 300);

    // ScrollAnchorAdjustment integration on SmoothScrollCoordinator.
    let mut coord = SmoothScrollCoordinator::with_defaults(
        1080,
        2400,
        1.0,
        DisplayRefreshSpec::Hz60,
    )
    .unwrap();
    coord.set_root_scroll_bounds(0.0, 5_000.0);
    coord.route_scroll_delta(0.0, 300.0, true);
    let _ = coord.plan_scroll_blit(0.0, 300.0, &[], &[]);

    let mut compensator = ScrollAnchorCompensator::new();
    compensator.capture_anchor(12, 0.0, 500.0);
    let adj = compensator.resolve_post_relayout(12, 0.0, 620.0, 300.0);
    coord.apply_scroll_anchor_adjustment(adj);
    assert_eq!(coord.root_scroll(), (0.0, 420.0));

    // Next scroll blit after anchor adjustment must do FullRepaint(FramebufferDirty) before fast blits resume.
    let after_anchor = coord.plan_scroll_blit(0.0, 420.0, &[], &[]);
    assert!(matches!(
        after_anchor.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::FramebufferDirty }
    ));

    let phase_report = coord.pipeline_phase_breakdown();
    assert_eq!(phase_report.total_frame.count, 0);
    let _reports = coord.subsystem_reports(10_000_000);
    assert!(!coord.is_scroll_critical());
    assert_eq!(coord.touch_activity_state(10_000_000).phase, TouchScrollPhase::Idle);

    // Direct verification of FrameLatencyHistogram, FramePacingClock, and ScrollBlitPolicy.
    let mut hist = FrameLatencyHistogram::new();
    hist.record_ns(5 * NS_PER_MS);
    hist.record_ns(20 * NS_PER_MS);
    assert_eq!(hist.total_samples(), 2);
    assert!((hist.fraction_within_ms(16.7) - 50.0).abs() < 1e-3);

    let mut clock = FramePacingClock::new(DisplayRefreshSpec::Hz90);
    clock.calibrate_vsync_epoch(FrameTimestampNs::ZERO);
    let next_vsync = clock.next_vsync_at_or_after(FrameTimestampNs::from_nanos(1));
    assert_eq!(next_vsync.as_nanos(), VSYNC_PERIOD_90HZ_NS);

    let mut blit_disabled = ScrollBlitPlanner::new(1080, 2400, 1.0).unwrap();
    blit_disabled.set_policy(ScrollBlitPolicy { enabled: false, ..ScrollBlitPolicy::default() });
    let disabled_plan = blit_disabled.plan(0.0, 20.0, &[], &[]);
    assert!(matches!(
        disabled_plan.decision,
        ScrollBlitDecision::FullRepaint { reason: FullRepaintReason::BlitDisabledByPolicy }
    ));
}
