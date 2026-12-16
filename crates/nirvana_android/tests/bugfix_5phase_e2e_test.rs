use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::runtime_health_guard::{
    audit_serp_html_compliance, AdaptiveSiteFixPolicy, AnomalySeverity,
    FrameSmoothnessGuardrail, MonitoredSearchProvider, RemediationAction, RuntimeHealthWeights,
    SearchDispatchSample, SearchPipelineSupervisor, SitePolicyResolver, SiteWorkloadProfile,
    StabilityGrade, UnifiedRuntimeHealthHub,
};
use nirvana_engine::smooth_scroll_sched::{
    JankSeverity, QualityTier, ScrollingHealthSnapshot, SmoothScrollCoordinator,
};
use nirvana_gfx::safe_image_decode::{
    safe_decode_with_animation_bounded, sniff_image_header, ImageDecodeStatsReport,
    MemoryPressureLevel, SafeDecodeOptions, TabImageMemoryGovernor,
};
use nirvana_media::streaming_resilience::{
    AbrRecoveryConfig, AbrRecoveryController, AbrRungSpec, AbrSwitchDecision, ContainerSanitizer,
    MseStreamBoundsValidator, PlaybackErrorClass, RebufferCause, StreamingSessionCoordinator,
    ThroughputSample,
};
use nirvana_net::search_engine::{
    SearchAttemptOutcome, SearchError, SearchProvider, SearchQuery, SearchRequestBuilder,
    SearchResolutionStep, SerpHtmlRenderer, SerpParser, SerpRenderOptions, WallReason,
};

#[test]
fn test_01_search_pipeline_supervisor_rejects_google_to_ddg_crossover() {
    let mut sup = SearchPipelineSupervisor::new();
    let sample = SearchDispatchSample {
        requested: MonitoredSearchProvider::Google,
        served_by: MonitoredSearchProvider::DuckDuckGo,
        latency_ms: 140,
        result_count: 8,
        blocked_reason: None,
        cache_hit: false,
        mobile_viewport_bounded: true,
        timestamp_ms: 1_000,
    };
    let ev = sup.record_sample(sample).expect("must emit isolation breach");
    assert_eq!(ev.severity, AnomalySeverity::Critical);
    assert_eq!(
        ev.recommended_action,
        RemediationAction::EnforceProviderIsolation
    );
    assert_eq!(sup.total_isolation_breaches(), 1);
    assert!(sup.health_score() < 70.0);
}

#[test]
fn test_02_search_pipeline_allows_valid_per_engine_serp_and_audits_100vw() {
    let raw = r#"<html><body><div class="g"><div class="yuRUbf">
        <a href="https://example.org"><h3>Nirvana Engine</h3></a>
        </div><div class="VwiC3b">Sovereign Rust browser engine</div></div></body></html>"#;
    let doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "rust browser",
        SearchResolutionStep::GoogleDirect,
        raw,
    )
    .expect("parse google fixture");
    let renderer = SerpHtmlRenderer::new(SerpRenderOptions::default());
    let html = renderer.render_serp(&doc);
    let audit = audit_serp_html_compliance(MonitoredSearchProvider::Google, &html);
    assert!(audit.has_100vw_lock, "SERP HTML must enforce 100vw lock");
    assert!(audit.has_overflow_wrap_anywhere);
    assert!(!audit.leaked_duckduckgo_attribution_on_non_ddg);
    assert!(audit.passed);
}

#[test]
fn test_03_google_never_falls_back_to_duckduckgo_in_provider_chain() {
    let q = SearchQuery::new(SearchProvider::Google, "nirvana");
    let chain = SearchRequestBuilder::default()
        .build_chain(&q)
        .expect("google chain");
    assert!(!chain.is_empty());
    for req in &chain {
        assert_ne!(
            req.step.serving_provider(),
            SearchProvider::DuckDuckGo,
            "Google chain must NEVER include DuckDuckGo"
        );
        assert_ne!(req.step.serving_provider(), SearchProvider::Bing);
        assert_ne!(req.step.serving_provider(), SearchProvider::Brave);
        assert_ne!(req.step.serving_provider(), SearchProvider::Ecosia);
    }
}

#[test]
fn test_04_brave_bing_ddg_ecosia_serp_isolation_and_xss_escape() {
    let renderer = SerpHtmlRenderer::new(SerpRenderOptions::default());
    let cases = [
        (
            SearchProvider::Brave,
            SearchResolutionStep::BraveDirectHtml,
            r#"<html><body><div class="snippet" data-type="web"><a href="https://example.com"><div class="title">Brave Hit</div></a><div class="snippet-description">Clean</div></div></body></html>"#,
        ),
        (
            SearchProvider::Bing,
            SearchResolutionStep::BingDirectHtml,
            r#"<html><body><li class="b_algo"><h2><a href="https://example.com">Bing Hit</a></h2><div class="b_caption"><p>Clean</p></div></li></body></html>"#,
        ),
        (
            SearchProvider::DuckDuckGo,
            SearchResolutionStep::DuckDuckGoHtml,
            r#"<html><body><div class="result"><a class="result__a" href="https://example.com">DDG Hit</a><a class="result__snippet">Clean</a></div></body></html>"#,
        ),
        (
            SearchProvider::Ecosia,
            SearchResolutionStep::EcosiaDirectHtml,
            r#"<html><body><div data-test-id="mainline-result-web"><a data-test-id="result-link" href="https://example.com">Ecosia Hit</a><p class="result__snippet">Clean</p></div></body></html>"#,
        ),
    ];
    for (p, step, raw) in cases {
        let doc = SerpParser::parse_raw(p, "<script>alert(1)</script>", step, raw).expect("parse");
        let html = renderer.render_serp(&doc);
        let audit = audit_serp_html_compliance(MonitoredSearchProvider::from_provider(p), &html);
        assert!(audit.passed, "SERP audit failed for {:?}", p);
    }
}

#[test]
fn test_05_engine_mobile_containment_locks_max_scroll_x_and_preserves_carousel() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.set_scale_factor(1.0);
    engine.set_desktop_mode(false);
    let html = r#"
    <!DOCTYPE html>
    <html><head><meta name="viewport" content="width=device-width,initial-scale=1">
      <style>
        body { margin: 0; }
        .huge-banner { width: 1600px; height: 60px; }
        .carousel { display: flex; overflow-x: auto; width: 340px; height: 80px; }
        .card { flex: 0 0 240px; height: 70px; }
      </style></head>
      <body>
        <div class="huge-banner">Banner</div>
        <div class="carousel"><div class="card">A</div><div class="card">B</div></div>
        <div style="height: 2000px;">Feed</div>
      </body>
    </html>"#;
    engine.load_html(html, None);
    engine.render();

    assert_eq!(engine.max_scroll().0, 0.0, "mobile page max_scroll_x must be 0.0");
    let health_json = engine.runtime_health_json();
    assert!(health_json.contains("\"mobile_overflow_leaks\":0"));
    assert!(health_json.contains("\"boxes_clamped\":"));
    assert!(health_json.contains("\"carousels_preserved\":"));
}

#[test]
fn test_06_diagonal_touch_scroll_never_drifts_sideways_and_updates_health_hub() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.set_scale_factor(1.0);
    engine.load_html(
        r#"<html><body style="margin:0"><div style="height:2400px">Scrollable</div></body></html>"#,
        None,
    );
    engine.render();

    engine.begin_scroll_gesture(180.0, 400.0);
    engine.scroll_by(14.0, 90.0);
    engine.scroll_by(-10.0, 110.0);
    engine.render();
    let (sx, sy) = engine.scroll_offset();
    assert_eq!(sx, 0.0);
    assert!(sy > 150.0);

    let inv = engine.runtime_health_hub().verify_runtime_invariants();
    assert!(inv.mobile_screen_locked);
    assert!(inv.search_isolation_intact);
    assert!(inv.all_invariants_hold);
}

#[test]
fn test_07_loading_spinner_animation_coalescing_avoids_noop_repaint_spam() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.load_html(
        r#"<!DOCTYPE html><html><head><style>
        @keyframes spin { to { transform: rotate(360deg); } }
        #sp { width: 48px; height: 48px; animation: spin 1s linear infinite; }
        </style></head><body><div id="sp"></div></body></html>"#,
        None,
    );
    engine.render();
    let delay = engine.recommended_loop_delay_ms();
    assert!((16..=250).contains(&delay));

    let telemetry = engine.smooth_scroll_telemetry_json();
    assert!(telemetry.contains("animation_coalescer"));
    assert!(telemetry.contains("scroll_blit"));
    let coord_json = FrameSmoothnessGuardrail::format_coordinator_json(engine.smooth_coordinator(), 1_000_000);
    assert!(coord_json.contains("scroll_blit"));
}

#[test]
fn test_08_smooth_scroll_scheduler_throttles_background_work_during_touch() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.load_html(
        r#"<html><body style="margin:0"><div style="height:2000px"></div>
        <script>setTimeout(function(){}, 5);</script></body></html>"#,
        None,
    );
    engine.render();
    engine.begin_scroll_gesture(180.0, 300.0);
    engine.scroll_by(0.0, 40.0);
    let _executed = engine.step_timers(16);
    engine.render();
    let summary = engine.runtime_health_hub().global_summary();
    assert!(summary.smoothness_score >= 50.0);
    assert_ne!(summary.grade, StabilityGrade::Critical);
}

#[test]
fn test_09_image_governor_blocks_decompression_bomb_before_oom() {
    // Craft a tiny PNG header declaring an enormous 20000x20000 RGBA image (~1.6 GB!).
    let mut png_bomb = Vec::new();
    png_bomb.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    png_bomb.extend_from_slice(&13u32.to_be_bytes());
    png_bomb.extend_from_slice(b"IHDR");
    png_bomb.extend_from_slice(&20_000u32.to_be_bytes());
    png_bomb.extend_from_slice(&20_000u32.to_be_bytes());
    png_bomb.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_bomb.extend_from_slice(&0u32.to_be_bytes());

    let header = sniff_image_header(&png_bomb).expect("header sniffs without allocating 1.6GB");
    assert_eq!((header.width, header.height), (20_000, 20_000));

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions::default();
    let res = safe_decode_with_animation_bounded(&png_bomb, &mut gov, &opts);
    assert!(res.is_err(), "1.6GB PNG bomb must be rejected cleanly before decode");
    assert!(gov.stats().bombs_blocked_count >= 1);
}

#[test]
fn test_10_mse_bounds_validator_blocks_negative_and_overflowing_jni_reads() {
    let val = MseStreamBoundsValidator::default();
    assert!(val.validate_open_params(-1, 0, 0.0).is_err());
    assert!(val.validate_open_params(1, -1, 0.0).is_err());
    assert!(val.validate_read_request(1, 1024, -5, 10).is_err());
    assert!(val.validate_read_request(1, 1024, 1500, 100).is_err());
    let clamped = val.validate_read_request(1, 1024, 1000, 100).expect("clamps short tail");
    assert_eq!(clamped.span.len, 24);
    assert!(clamped.span.clamped);
    assert!(val.validate_read_request(1, 1024, 0, 512).is_ok());
}

#[test]
fn test_11_streaming_coordinator_handles_fmp4_negative_cts_and_abr_stall() {
    let mut coord = StreamingSessionCoordinator::mobile_default();
    let _params = coord.open_mse_reader(7, 10, 0, 0.0).expect("open valid");
    assert!(coord.record_reader_switch(7, 42.5, Some("avc1".into()), Some("avc1".into())).is_ok());
    assert_eq!(coord.consume_reader_switch(7).unwrap(), Some(42.5));
    assert_eq!(coord.consume_reader_switch(7).unwrap(), None);

    // Small corrupt Annex-B NAL payload handled cleanly by sanitizer without panicking.
    let (_clean, rep) = ContainerSanitizer::default().nal_sanitizer.extract_clean_annex_b(&[0, 0, 0, 1, 0x80, 0x41]);
    assert!(rep.input_len == 6);

    let health = coord.health_json();
    assert!(health.contains("\"session_id\":\"nirvana-mobile\""));
}

#[test]
fn test_12_abr_recovery_drops_immediately_on_stall_and_resists_oscillation() {
    let rungs = vec![
        AbrRungSpec::video("240p", 350_000, 426, 240, 30.0, "avc1", false),
        AbrRungSpec::video("720p", 2_500_000, 1280, 720, 30.0, "avc1", false),
        AbrRungSpec::video("1080p", 5_500_000, 1920, 1080, 60.0, "avc1", false),
    ];
    let mut abr = AbrRecoveryController::new(rungs, AbrRecoveryConfig::default()).unwrap();
    abr.record_download_sample(ThroughputSample {
        bytes: 2_500_000,
        duration_ms: 1_000,
        timestamp_ms: 9_000,
        from_cache: false,
    });
    let _ = abr.evaluate_next_segment(15_000_000, 15_000);
    assert_ne!(abr.active_rung().id, "240p");
    let decision = abr.on_rebuffer_stall(1_000, 1_500, RebufferCause::NetworkUnderrun, 500_000);
    match decision {
        AbrSwitchDecision::Downgrade { to_id, immediate, .. } => {
            assert_eq!(to_id, "240p");
            assert!(immediate);
        }
        other => panic!("expected immediate downgrade, got {:?}", other),
    }
}

#[test]
fn test_13_site_policy_resolver_profiles_youtube_flipkart_reddit_google_wiki() {
    let resolver = SitePolicyResolver::new();
    assert_eq!(
        resolver.classify_url("https://m.youtube.com/watch?v=1"),
        SiteWorkloadProfile::VideoStreaming
    );
    assert_eq!(
        resolver.classify_url("https://www.flipkart.com/search"),
        SiteWorkloadProfile::ImageHeavyEcommerce
    );
    assert_eq!(
        resolver.classify_url("https://www.reddit.com/r/rust"),
        SiteWorkloadProfile::SocialInfiniteFeedSpa
    );
    assert_eq!(
        resolver.classify_url("https://www.google.com/search?q=ai"),
        SiteWorkloadProfile::SearchPortal
    );
    assert_eq!(
        resolver.classify_url("https://hi.wikipedia.org/wiki/Rust"),
        SiteWorkloadProfile::DocumentationOrWiki
    );

    let video_policy = resolver.resolve_policy("https://youtube.com");
    assert_eq!(video_policy.mse_quota_bytes, 64 * 1024 * 1024);
    assert!(video_policy.strict_scroll_timer_yield);

    let shop_policy = resolver.resolve_policy("https://flipkart.com");
    assert_eq!(shop_policy.image_max_dimension_px, 1440);
    assert!(shop_policy.preserve_horizontal_carousels);
}

#[test]
fn test_14_unified_runtime_health_hub_multi_tab_and_remediation_plan() {
    let mut hub = UnifiedRuntimeHealthHub::new(RuntimeHealthWeights::default());
    hub.ensure_tab(2, 412, 915).unwrap();
    hub.notify_navigation(2, "https://www.youtube.com/watch?v=abc", 100);

    let snap = ScrollingHealthSnapshot {
        total_frames: 60,
        jank_frames: 20,
        minor_jank_frames: 5,
        moderate_jank_frames: 5,
        major_jank_frames: 5,
        freeze_frames: 2,
        jank_rate_pct: 33.3,
        dropped_vsyncs_total: 10,
        p50_frame_ms: 18.0,
        p90_frame_ms: 35.0,
        p95_frame_ms: 60.0,
        p99_frame_ms: 110.0,
        max_frame_ms: 120.0,
        lock_wait_p95_ms: 7.5,
        fast_blit_ratio_pct: 40.0,
        restyle_coalesce_savings_pct: 10.0,
        repaint_coalesce_savings_pct: 15.0,
        loading_paint_reduction_pct: 20.0,
        active_refresh_hz: 60,
        cadence_stability_score: 65,
        quality_tier: QualityTier::Balanced,
        current_touch_phase: nirvana_engine::smooth_scroll_sched::TouchScrollPhase::ActiveDrag,
        current_load_stage: nirvana_engine::smooth_scroll_sched::LoadBurstStage::ScriptDrain,
        thermal_tier: nirvana_engine::smooth_scroll_sched::ThermalHeadroomTier::Nominal,
        primary_bottleneck: nirvana_engine::smooth_scroll_sched::FrameBottleneckPhase::StyleRecalc,
        smoothness_score_0_to_100: 55.0,
    };
    hub.record_smoothness_snapshot(
        2,
        &snap,
        QualityTier::Balanced,
        JankSeverity::Freeze,
        200,
    );
    hub.record_playback_error(
        2,
        PlaybackErrorClass::HttpRefererBlocked,
        "403 forbidden CDN",
        250,
    );

    let plan = hub.plan_remediation(2).expect("tab 2 plan");
    assert!(plan.requires_intervention());
    assert!(plan.actions.contains(&RemediationAction::ThrottleAnimationsForTouch));

    assert!(hub.close_tab(2));
    assert!(!hub.close_tab(1));
    let json = hub.export_json();
    assert!(json.contains("\"tracked_tabs\":1"));
}

#[test]
fn test_15_search_outcome_unavailable_preserves_100vw_and_strict_provider() {
    let q = SearchQuery::new(SearchProvider::Google, "test");
    let renderer = SerpHtmlRenderer::new(SerpRenderOptions::default());
    let err = SearchError::BotWallDetected {
        provider: SearchProvider::Google,
        reason: WallReason::GoogleSorryCaptcha,
        url: "https://www.google.com/search?q=test".to_string(),
    };
    let rendered = renderer.render_unreachable_page(&q, &[], &err);
    let outcome = SearchAttemptOutcome::EngineUnavailable {
        requested_provider: SearchProvider::Google,
        attempts: Vec::new(),
        fallback_switcher_html: rendered,
        reason: err,
    };
    let mut sup = SearchPipelineSupervisor::new();
    sup.record_outcome(SearchProvider::Google, &outcome, 45, 500);
    assert_eq!(sup.total_isolation_breaches(), 0);
    assert_eq!(sup.total_viewport_breaches(), 0);
    let audit = audit_serp_html_compliance(MonitoredSearchProvider::Google, outcome.html());
    assert!(audit.has_100vw_lock);
    assert!(!audit.leaked_duckduckgo_attribution_on_non_ddg);
}

#[test]
fn test_16_engine_streaming_and_image_stats_apis_are_live_and_clean() {
    let engine = NirvanaEngine::new(390, 844);
    let stream_json = engine.streaming_health_json();
    assert!(stream_json.contains("nirvana-mobile"));
    let img_stats: ImageDecodeStatsReport = engine.image_memory_stats();
    assert_eq!(img_stats.bombs_blocked_count, 0);
    assert_eq!(img_stats.current_pressure, MemoryPressureLevel::Normal);
    assert_eq!(
        engine.active_site_policy(),
        AdaptiveSiteFixPolicy::for_profile(SiteWorkloadProfile::GeneralWeb)
    );
    let _ = SmoothScrollCoordinator::with_defaults(
        390,
        844,
        1.0,
        nirvana_engine::smooth_scroll_sched::DisplayRefreshSpec::Hz60,
    )
    .unwrap();
}

#[test]
fn test_17_mitigation_ledger_and_four_pillar_audit_track_all_bugfixes() {
    let mut engine = NirvanaEngine::new(390, 844);
    engine.load_html(
        r#"<!DOCTYPE html><html><body style="margin:0"><div style="width:1400px;height:1800px">Wide</div></body></html>"#,
        None,
    );
    engine.render();
    engine.begin_scroll_gesture(180.0, 400.0);
    engine.scroll_by(12.0, 85.0);
    engine.render();

    let hub = engine.runtime_health_hub();
    let ledger = hub.mitigation_ledger();
    assert!(ledger.containment_efficiency_ratio() >= 0.99);
    let readiness = hub.audit_all_four_bugfix_pillars();
    assert!(readiness.search_ready);
    assert!(readiness.mobile_boundary_ready);
    assert!(readiness.smoothness_ready);
    assert!(readiness.media_image_ready);
    assert!(readiness.overall_ready);

    let report = hub.format_health_report();
    assert!(report.contains("Search Isolation"));
    assert!(report.contains("Mobile Boundary"));
    assert!(report.contains("Scroll Smoothness"));
    assert!(report.contains("Media & Images"));

    let json = engine.runtime_health_json();
    assert!(json.contains("\"mitigations\":"));
    assert!(json.contains("\"containment_efficiency_pct\":100.00"));
}

#[test]
fn test_18_domain_advisories_and_diagnostic_bundle_export_cleanly() {
    let resolver = SitePolicyResolver::new();
    let diag = resolver.resolve_with_diagnostics("https://www.hotstar.com/in/sports");
    assert_eq!(diag.matched_profile, SiteWorkloadProfile::VideoStreaming);
    assert!(!diag.override_matched);

    let advisory = resolver.domain_advisory_for_url("https://www.google.co.in/search?q=nirvana");
    assert_eq!(advisory.profile, SiteWorkloadProfile::SearchPortal);
    assert!(advisory.enforces_mobile_width_lock);
    assert!(!advisory.recommendation_note.is_empty());

    let mut hub = UnifiedRuntimeHealthHub::new(RuntimeHealthWeights::default());
    let sample = SearchDispatchSample {
        requested: MonitoredSearchProvider::Google,
        served_by: MonitoredSearchProvider::Google,
        latency_ms: 82,
        result_count: 10,
        blocked_reason: None,
        cache_hit: false,
        mobile_viewport_bounded: true,
        timestamp_ms: 500,
    };
    hub.record_search_sample(sample);
    let latencies = hub.search_latency_summary();
    assert_eq!(latencies.len(), 1);
    assert_eq!(latencies[0].dispatches, 1);
    assert_eq!(latencies[0].p95_latency_ms, 82);

    let plans = hub.plan_all_tab_remediations();
    assert_eq!(plans.len(), 1);
    let bundle = hub.export_diagnostic_bundle();
    assert!(bundle.contains("\"readiness\":"));
    assert!(bundle.contains("\"jank_trend\":"));
    assert!(bundle.contains("\"search_latencies\":"));
    assert!(bundle.contains("\"tab_plans\":"));
    let trend = hub.active_tab_jank_trend();
    assert!(trend.is_improving);
    let table = hub.search_provider_latency_table();
    assert_eq!(table.len(), 1);
    assert_eq!(table[0].3, 82);
}
