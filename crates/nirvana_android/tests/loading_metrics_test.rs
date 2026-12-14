//! Integration tests for `nirvana_engine::loading_metrics`
//! (`L-01`, `L-25`, `I-01`, `I-02`, `F-25`).

use nirvana_engine::loading_metrics::{
    ConnectingStage, DIAG_RING_BUFFER_CAPACITY_BYTES, DiagCategory, DiagLevel, DiagRingBuffer,
    LcpCandidateKind, NavigationPhase, NavigationProgressEvent,
    NavigationProgressTracker, PageLoadTelemetry, ProgressBarDisplayState, ProgressBarUpdate,
    SmoothProgressAnimator, StopReason, UserInputKind, ViewportRect, VitalRating,
    WebVitalsTracker, redact_to_host_only, sanitize_diag_detail,
};

#[test]
fn navigation_progress_monotonic_lifecycle_and_blank_commit() {
    let mut tracker = NavigationProgressTracker::new();
    assert_eq!(tracker.phase(), NavigationPhase::Idle);
    assert!(!tracker.should_blank_old_page());
    assert_eq!(tracker.progress(), 0.0);

    let u0 = tracker.start_navigation("https://user:pass@example.com:8443/article?id=42", 1000.0);
    assert_eq!(u0.phase, NavigationPhase::Connecting);
    assert!(u0.visible);
    assert!(u0.indeterminate);
    assert!(!u0.should_blank_old_page);
    assert_eq!(tracker.host(), "example.com");

    let mut prev = u0.progress;
    for stage in [
        ConnectingStage::DnsLookup,
        ConnectingStage::TcpConnect,
        ConnectingStage::TlsHandshake,
        ConnectingStage::SendingRequest,
        ConnectingStage::AwaitingHeaders,
    ] {
        let u = tracker.set_connecting_stage(stage);
        assert!(u.progress >= prev, "progress regressed at {stage:?}");
        assert!(!u.should_blank_old_page, "must not blank before headers commit");
        prev = u.progress;
    }

    // Redirect while connecting keeps old page visible and updates host.
    let u_redir = tracker.on_redirect("https://www.example.com/news/today?utm=1");
    assert!(u_redir.progress >= prev);
    assert!(!u_redir.should_blank_old_page);
    assert_eq!(tracker.host(), "www.example.com");
    assert_eq!(tracker.redirect_count(), 1);
    prev = u_redir.progress;

    // Headers commit: L-01 emits should_blank_old_page = true.
    let u_hdr = tracker.on_headers_received(200, Some(100_000), 1120.0);
    assert_eq!(u_hdr.phase, NavigationPhase::HeadersReceived);
    assert!(u_hdr.should_blank_old_page);
    assert!(!u_hdr.indeterminate);
    assert_eq!(u_hdr.display_state, ProgressBarDisplayState::Determinate);
    assert!(u_hdr.progress >= prev);
    prev = u_hdr.progress;

    // Streaming HTML advances monotonically.
    for bytes in [10_000, 45_000, 80_000, 100_000] {
        let u = tracker.on_html_bytes(bytes);
        assert!(u.progress >= prev, "HTML progress regressed at {bytes}");
        prev = u.progress;
    }

    // Out-of-order smaller HTML byte count must NOT regress progress.
    let u_stale_bytes = tracker.on_html_bytes(5_000);
    assert!(u_stale_bytes.progress >= prev);

    // CSS wave.
    let u_css1 = tracker.on_css_wave(1, 3);
    assert!(u_css1.progress >= prev);
    prev = u_css1.progress;
    let u_css2 = tracker.on_css_wave(3, 3);
    assert!(u_css2.progress >= prev);
    prev = u_css2.progress;

    // FirstPaintReady.
    let u_fp = tracker.on_first_paint_ready();
    assert_eq!(u_fp.phase, NavigationPhase::FirstPaintReady);
    assert!(u_fp.progress >= prev);
    prev = u_fp.progress;

    // Subresources.
    let u_sub1 = tracker.on_subresource_progress(4, 10);
    assert!(u_sub1.progress >= prev);
    prev = u_sub1.progress;
    let u_sub2 = tracker.on_subresource_progress(10, 10);
    assert!(u_sub2.progress >= prev);
    prev = u_sub2.progress;

    // Complete.
    let u_done = tracker.on_complete(1850.0);
    assert_eq!(u_done.phase, NavigationPhase::Complete);
    assert_eq!(u_done.progress, 1.0);
    assert_eq!(u_done.percent, 100);
    assert_eq!(u_done.display_state, ProgressBarDisplayState::CompletingFadeOut);
    assert!(u_done.progress >= prev);
    assert!(!tracker.is_active());

    // Verify BlankOldPageCommitted event was emitted.
    let events = tracker.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        NavigationProgressEvent::BlankOldPageCommitted {
            http_status: 200,
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        NavigationProgressEvent::NavigationCompleted { .. }
    )));
}

#[test]
fn navigation_progress_stop_button_cancellation_and_supersede() {
    let mut tracker = NavigationProgressTracker::new();
    tracker.start_navigation("https://slow.example.org/page", 500.0);
    tracker.on_headers_received(200, None, 700.0);
    let before_stop = tracker.on_html_bytes(32_768).progress;
    assert!(before_stop > 0.20);

    // User presses Stop button (I-01).
    let stopped = tracker.cancel(StopReason::UserStopButton, 900.0);
    assert_eq!(stopped.phase, NavigationPhase::Stopped);
    assert!(!stopped.visible);
    assert_eq!(stopped.display_state, ProgressBarDisplayState::Hidden);
    assert_eq!(stopped.stop_reason, Some(StopReason::UserStopButton));
    assert!(tracker.is_stopped());
    assert!(!tracker.is_active());

    // Subsequent late callbacks for the cancelled load are ignored.
    let after_late_css = tracker.on_css_wave(2, 2);
    assert_eq!(after_late_css.phase, NavigationPhase::Stopped);
    assert_eq!(after_late_css.progress, before_stop);

    let after_late_complete = tracker.on_complete(1200.0);
    assert_eq!(after_late_complete.phase, NavigationPhase::Stopped);

    // Starting a new navigation resets state and increments navigation_id.
    let nav2 = tracker.start_navigation("https://fast.example.org/", 1300.0);
    assert_eq!(nav2.navigation_id, 2);
    assert_eq!(nav2.phase, NavigationPhase::Connecting);
    assert!(!nav2.should_blank_old_page);
    assert!(tracker.is_active());

    // Superseding an active navigation emits NavigationStopped(SupersededByNewNavigation).
    let _ = tracker.drain_events();
    let nav3 = tracker.start_navigation("https://next.example.org/", 1400.0);
    assert_eq!(nav3.navigation_id, 3);
    let events = tracker.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        NavigationProgressEvent::NavigationStopped {
            navigation_id: 2,
            reason: StopReason::SupersededByNewNavigation,
            ..
        }
    )));
}

#[test]
fn progress_bar_jni_packing_animator_and_formatting() {
    let mut tracker = NavigationProgressTracker::new();
    let mut anim = SmoothProgressAnimator::new();

    let u1 = tracker.start_navigation("https://example.com", 100.0);
    anim.apply_update(&u1);
    let (p1, op1) = anim.tick(16.0);
    assert!(p1 > 0.0 && p1 <= u1.progress);
    assert_eq!(op1, 1.0);

    tracker.on_headers_received(200, Some(10_000), 200.0);
    let u2 = tracker.on_first_paint_ready();
    anim.apply_update(&u2);

    // Pack and unpack JNI state.
    let packed = u2.pack_jni_state();
    let (pct, vis, ind, blank, rank) = ProgressBarUpdate::unpack_jni_state(packed);
    assert_eq!(pct, u2.percent);
    assert!(vis);
    assert!(!ind);
    assert!(blank);
    assert_eq!(rank, NavigationPhase::FirstPaintReady.rank());

    let ascii = u2.format_ascii_bar(20);
    assert!(ascii.contains("FirstPaintReady"));
    assert!(ascii.contains('%'));
    assert!(u2.format_accessibility_label().contains("percent"));

    let u_done = tracker.on_complete(500.0);
    anim.apply_update(&u_done);
    // Advance enough ticks to reach 1.0 and complete fade-out.
    for _ in 0..40 {
        anim.tick(20.0);
    }
    let (final_p, final_op) = anim.tick(20.0);
    assert_eq!(final_p, 1.0);
    assert_eq!(final_op, 0.0);
}

#[test]
fn web_vitals_fcp_and_lcp_candidate_replacement_and_user_input_finalization() {
    let mut vitals = WebVitalsTracker::new(1000.0, 360.0, 640.0);
    vitals.record_dns(12.0);
    vitals.record_tcp(18.0);
    vitals.record_tls(24.0);
    vitals.record_ttfb(1090.0);
    vitals.record_first_paint(1220.0);
    vitals.record_first_contentful_paint(1260.0);

    assert_eq!(vitals.ttfb_ms(), Some(90.0));
    assert_eq!(vitals.fp_ms(), Some(220.0));
    assert_eq!(vitals.fcp_ms(), Some(260.0));

    // 1. Offscreen candidate (outside 360x640 viewport) must be ignored.
    let offscreen_accepted = vitals.record_lcp_candidate(
        1,
        LcpCandidateKind::Image,
        ViewportRect::new(0.0, 800.0, 360.0, 240.0),
        1270.0,
        Some(1280.0),
        Some("https://cdn.example.com/offscreen.jpg"),
    );
    assert!(!offscreen_accepted);
    assert_eq!(vitals.lcp_ms(), None);

    // 2. Initial heading text block (320x60 = 19,200 px^2) becomes LCP.
    let heading_accepted = vitals.record_lcp_candidate(
        2,
        LcpCandidateKind::TextBlock,
        ViewportRect::new(20.0, 40.0, 320.0, 60.0),
        1260.0,
        None,
        None,
    );
    assert!(heading_accepted);
    assert_eq!(vitals.lcp_ms(), Some(260.0));
    assert_eq!(
        vitals.lcp_candidate().map(|c| c.kind),
        Some(LcpCandidateKind::TextBlock)
    );

    // 3. Smaller badge image (48x48 = 2,304 px^2) must NOT replace heading LCP.
    let badge_accepted = vitals.record_lcp_candidate(
        3,
        LcpCandidateKind::Image,
        ViewportRect::new(20.0, 120.0, 48.0, 48.0),
        1350.0,
        Some(1380.0),
        Some("https://cdn.example.com/badge.png"),
    );
    assert!(!badge_accepted);
    assert_eq!(vitals.lcp_candidate().map(|c| c.element_id), Some(2));

    // 4. Larger hero image (360x240 = 86,400 px^2) replaces initial heading LCP!
    // Effective LCP time for image is max(paint_time, load_time) = 1650 - 1000 = 650ms.
    let hero_accepted = vitals.record_lcp_candidate(
        4,
        LcpCandidateKind::Image,
        ViewportRect::new(0.0, 110.0, 360.0, 240.0),
        1620.0,
        Some(1650.0),
        Some("https://cdn.example.com/hero.webp?size=large"),
    );
    assert!(hero_accepted);
    assert_eq!(vitals.lcp_ms(), Some(650.0));
    assert_eq!(
        vitals.lcp_candidate().and_then(|c| c.url_host.as_deref()),
        Some("cdn.example.com")
    );

    // 5. User taps screen -> LCP is finalized!
    vitals.on_user_input(UserInputKind::Tap, 1800.0, Some(8.0));
    assert!(vitals.lcp_finalized());

    // 6. A huge full-screen modal painted AFTER user tap must NOT replace LCP.
    let post_tap_accepted = vitals.record_lcp_candidate(
        5,
        LcpCandidateKind::Image,
        ViewportRect::new(0.0, 0.0, 360.0, 640.0),
        2100.0,
        Some(2120.0),
        None,
    );
    assert!(!post_tap_accepted);
    assert_eq!(vitals.lcp_ms(), Some(650.0));
    assert_eq!(vitals.lcp_candidate().map(|c| c.element_id), Some(4));

    vitals.record_dom_content_loaded(1500.0);
    vitals.record_load(1950.0);
    let snap = vitals.snapshot();
    assert_eq!(snap.dcl_ms, Some(500.0));
    assert_eq!(snap.load_ms, Some(950.0));
    assert_eq!(snap.ttfb_rating(), Some(VitalRating::Good));
    assert_eq!(snap.fcp_rating(), Some(VitalRating::Good));
    assert_eq!(snap.lcp_rating(), Some(VitalRating::Good));
}

#[test]
fn web_vitals_cls_session_windows_and_input_exclusion() {
    let mut vitals = WebVitalsTracker::new(0.0, 360.0, 640.0);

    // Window 1: two shifts 300ms apart -> summed into 0.04 + 0.05 = 0.09.
    assert!((vitals.record_layout_shift(200.0, 0.2, 0.2, 2) - 0.04).abs() < 1e-6);
    assert!((vitals.record_layout_shift(500.0, 0.25, 0.2, 1) - 0.05).abs() < 1e-6);
    assert!((vitals.cls() - 0.09).abs() < 1e-5);

    // User scrolls at 1000ms; shift at 1200ms (within 500ms) is excluded!
    vitals.on_user_input(UserInputKind::Scroll, 1000.0, None);
    let excluded = vitals.record_layout_shift(1200.0, 0.5, 0.5, 4);
    assert_eq!(excluded, 0.0);
    assert!((vitals.cls() - 0.09).abs() < 1e-5);

    // Window 2 (> 1000ms gap after Window 1): 0.12 -> becomes new max session window!
    assert!((vitals.record_layout_shift(2600.0, 0.4, 0.3, 3) - 0.12).abs() < 1e-6);
    assert!((vitals.cls() - 0.12).abs() < 1e-5);
    assert!((vitals.raw_cls() - 0.21).abs() < 1e-5);
    assert_eq!(vitals.cls_windows().len(), 2);
    assert_eq!(vitals.snapshot().cls_rating(), VitalRating::NeedsImprovement);
}

#[test]
fn diag_ring_buffer_512kib_rotation_and_privacy_redaction() {
    assert_eq!(DIAG_RING_BUFFER_CAPACITY_BYTES, 512 * 1024);

    // Verify strict host-only redaction across URL shapes.
    assert_eq!(
        redact_to_host_only("https://alice:hunter2@shop.example.com:8443/checkout/step2?token=secret&user=alice#pay"),
        "shop.example.com"
    );
    assert_eq!(
        redact_to_host_only("https://[2001:db8::1]:9000/api/v1?k=v"),
        "[2001:db8::1]"
    );
    assert_eq!(redact_to_host_only("data:text/html,<h1>secret</h1>"), "[data]");
    assert_eq!(redact_to_host_only("blob:https://example.com/uuid-123"), "[blob]");
    assert_eq!(redact_to_host_only("file:///home/alice/secret.html"), "[file]");
    assert_eq!(redact_to_host_only("about:blank#foo"), "about:blank");

    let sanitized = sanitize_diag_detail(
        "fetch https://api.example.com/v2/users?auth=secret alice@example.com /private/key ttfb=42.5ms",
    );
    assert!(!sanitized.contains("secret"));
    assert!(!sanitized.contains("alice@example.com"));
    assert!(!sanitized.contains("/private/key"));
    assert!(sanitized.contains("api.example.com"));
    assert!(sanitized.contains("ttfb=42.5ms"));

    // Verify 512 KiB ring buffer rotation.
    let mut ring = DiagRingBuffer::new();
    assert_eq!(ring.capacity_bytes(), 512 * 1024);

    let payload = "ttfb=12.3ms fcp=120.4ms lcp=340.5ms scroll_avg=4.2ms jank=0";
    // Each entry is ~100 bytes; 7,000 entries (~700 KiB) forces rotation past 512 KiB.
    for i in 0..7_000_u64 {
        ring.log(
            DiagLevel::Info,
            DiagCategory::WebVitals,
            "https://user:pass@news.example.org/secret/path?session=xyz",
            i as f64 * 10.0,
            payload,
        );
    }

    assert!(ring.used_bytes() <= DIAG_RING_BUFFER_CAPACITY_BYTES);
    assert!(ring.used_bytes() > 400 * 1024);
    assert!(ring.evicted_count() > 0);
    assert_eq!(ring.total_written(), 7_000);

    // Ensure FIFO eviction kept the newest entries and zero PII leaked.
    let dump = ring.format_dump();
    assert!(!dump.contains("pass"));
    assert!(!dump.contains("/secret/path"));
    assert!(!dump.contains("session=xyz"));
    assert!(dump.contains("news.example.org"));
    assert!(dump.contains("#7000 "));
    assert!(!dump.contains("#1 "));
}

#[test]
fn frame_timing_overlay_and_page_load_telemetry_integration() {
    let mut telemetry = PageLoadTelemetry::new(412.0, 915.0);
    telemetry.begin_navigation("https://docs.example.com/guide?ref=home", 1000.0, 412.0, 915.0);
    telemetry.commit_headers(200, Some(50_000), 1085.0);
    telemetry.vitals.record_first_contentful_paint(1310.0);
    telemetry.vitals.record_lcp_candidate(
        10,
        LcpCandidateKind::Image,
        ViewportRect::new(0.0, 80.0, 412.0, 260.0),
        1520.0,
        Some(1560.0),
        Some("https://img.example.com/hero.png"),
    );

    // Record 5 scroll frames: 4 smooth (6-9ms), 1 janky (24ms > 16.67ms).
    assert!(!telemetry.record_frame(1600.0, 6.0, true));
    assert!(!telemetry.record_frame(1616.0, 8.0, true));
    assert!(!telemetry.record_frame(1632.0, 7.0, true));
    assert!(!telemetry.record_frame(1648.0, 9.0, true));
    assert!(telemetry.record_frame(1675.0, 24.0, true));

    telemetry.complete_navigation(1900.0);

    let overlay = telemetry.overlay();
    assert_eq!(overlay.ttfb_ms, Some(85.0));
    assert_eq!(overlay.fcp_ms, Some(310.0));
    assert_eq!(overlay.lcp_ms, Some(560.0));
    assert_eq!(overlay.jank_frame_count, 1);
    assert_eq!(overlay.total_frame_count, 5);
    assert!((overlay.avg_scroll_ms - 10.8).abs() < 1e-6);
    assert_eq!(overlay.max_scroll_ms, 24.0);
    assert!(overlay.is_within_budgets());

    let compact = overlay.format_compact_hud();
    assert!(compact.contains("TTFB: 85.0ms"));
    assert!(compact.contains("FCP: 310.0ms"));
    assert!(compact.contains("LCP: 560.0ms"));
    assert!(compact.contains("Jank: 1/5"));

    let lines = overlay.format_hud_lines();
    assert_eq!(lines.len(), 5);

    let host_dump = telemetry.diag.format_dump_for_host("docs.example.com");
    assert!(host_dump.contains("commit status=200"));
    assert!(host_dump.contains("kind=scroll frame_ms=24.00 jank=true"));
    assert!(host_dump.contains("ttfb=85.0ms fcp=310.0ms lcp=560.0ms"));
    assert!(!host_dump.contains("/guide"));
    assert!(!host_dump.contains("ref=home"));
}
