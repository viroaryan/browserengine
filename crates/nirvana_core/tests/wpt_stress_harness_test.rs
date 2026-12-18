//! Integration tests for Phase 10 Stress Audit Framework, Unified WPT Conformance Runner,
//! and Chrome-Parity Performance & Release Readiness Gate (`M-01..M-06`, `M-08..M-10`).

use nirvana_core::wpt_stress_harness::{
    ChromeParityScorecard, CompatibilityTier, CoordBounds, CoordSafetyVerifier, CoreWebVitals,
    DeepTreeConfig, DeepTreeGenerator, DeterministicRng, HostileCssConfig, HostileCssGenerator,
    LatencyHistogram, MemoryBudget, MemoryBudgetAuditor, PerfBudgetGate, RefreshRateTier,
    ReleaseDecision, ReleaseReadinessGate, SiteCategory, SiteCompatibilityMatrix,
    StressAuditSuite, StressScenario, WebVitalRating, WptCategory, WptCheckKind,
    WptDashboardGenerator, WptOutcome, WptPriority, WptSuiteRegistry, WptTestCase,
    compute_selector_specificity,
};

#[test]
fn test_deterministic_rng_reproducibility_and_fork() {
    let mut a = DeterministicRng::from_seed(0xCAFE_BABE_1234_5678);
    let mut b = DeterministicRng::from_seed(0xCAFE_BABE_1234_5678);
    for _ in 0..128 {
        assert_eq!(a.next_u64(), b.next_u64());
    }
    assert_eq!(a.draws(), 128);

    let mut fork1 = a.fork(1);
    let mut fork2 = a.fork(2);
    assert_ne!(fork1.next_u64(), fork2.next_u64());

    let mut items = vec![1, 2, 3, 4, 5, 6, 7, 8];
    a.shuffle(&mut items);
    assert_eq!(items.len(), 8);
    assert_eq!(items.iter().sum::<i32>(), 36);
}

#[test]
fn test_m01_deep_dom_50k_chain_stack_safety() {
    let generator = DeepTreeGenerator::with_defaults();
    let tree = generator.generate_chain(50_000, 0xA11C_E001);
    assert_eq!(tree.total_nodes, 50_000);
    assert_eq!(tree.max_observed_depth, 49_999);

    let integrity = DeepTreeGenerator::verify_tree_integrity(&tree);
    assert!(integrity.passed);
    assert!(integrity.acyclic);
    assert!(integrity.parent_links_valid);
    assert_eq!(integrity.visited_nodes, 50_000);
    assert_eq!(integrity.root_subtree_size, 50_000);
    assert_eq!(integrity.max_depth_verified, 49_999);
    assert_eq!(integrity.max_subtree_height, 49_999);

    let html = DeepTreeGenerator::serialize_html_iterative(&tree, 64 * 1024);
    assert!(html.starts_with("<html"));
    assert!(html.len() >= 64 * 1024);
}

#[test]
fn test_m01_comb_and_wide_fanout_topologies() {
    let generator = DeepTreeGenerator::new(DeepTreeConfig {
        max_total_nodes: 20_000,
        ..DeepTreeConfig::default()
    });

    let comb = generator.generate_comb(1_000, 3, 0xC0AB_0001);
    let comb_check = DeepTreeGenerator::verify_tree_integrity(&comb);
    assert!(comb_check.passed);
    assert!(comb.total_nodes > 3_500);
    assert!(comb_check.max_depth_verified >= 999);

    let fanout = generator.generate_wide_fanout(2_500, 2, 0xFA00_0002);
    let fanout_check = DeepTreeGenerator::verify_tree_integrity(&fanout);
    assert!(fanout_check.passed);
    assert_eq!(fanout.nodes[0].children.len(), 2_500);
    assert_eq!(fanout_check.max_depth_verified, 3);
}

#[test]
fn test_m02_hostile_css_selectors_and_calc_nesting() {
    let generator = HostileCssGenerator::new(HostileCssConfig {
        rule_count: 64,
        max_selector_depth: 28,
        max_calc_depth: 96,
        var_cycle_nodes: 24,
        ..HostileCssConfig::default()
    });
    let payload = generator.generate_stylesheet(0xC55_B0AB);
    assert!(payload.rule_count >= 64);
    assert!(payload.metrics.balanced_delimiters);
    assert!(payload.metrics.max_paren_depth >= 60);
    assert!(payload.metrics.calc_occurrences > 50);
    assert!(payload.metrics.var_occurrences > 50);
    assert!(payload.metrics.has_pseudo_occurrences > 10);
    assert!(payload.metrics.complexity_score > 100.0);

    let calc_only = generator.generate_calc_bomb(128, 0x1234);
    let calc_metrics = HostileCssGenerator::analyze_css_complexity(&calc_only);
    assert!(calc_metrics.balanced_delimiters);
    assert_eq!(calc_metrics.max_paren_depth, 128);
}

#[test]
fn test_m03_giant_1e9_coord_safety_and_transforms() {
    let verifier = CoordSafetyVerifier::new(CoordBounds::default());
    let cases = verifier.generate_adversarial_cases(0x0C00_D1E9, 256);
    assert_eq!(cases.len(), 256);

    let audit = verifier.verify_cases(&cases);
    assert!(audit.passed);
    assert!(audit.all_finite_after_clamp);
    assert_eq!(audit.cases_tested, 256);
    assert!(audit.violations.len() >= 10);
    assert!(audit.singular_transforms_caught >= 1);

    for rect in &audit.f32_rects {
        assert!(rect.x().is_finite());
        assert!(rect.y().is_finite());
        assert!(rect.width().is_finite() && rect.width() >= 0.0);
        assert!(rect.height().is_finite() && rect.height() >= 0.0);
    }
}

#[test]
fn test_m04_memory_budget_auditor_limits_and_leaks() {
    let mut auditor = MemoryBudgetAuditor::new(MemoryBudget {
        hard_limit_bytes: 1024 * 1024,
        soft_warning_bytes: 512 * 1024,
        per_allocation_limit_bytes: 512 * 1024,
        max_allocation_count: 100,
        max_elapsed_ms: 1_000,
    });

    assert!(auditor.try_alloc("dom", 300 * 1024).is_ok());
    assert!(auditor.try_alloc("css", 300 * 1024).is_ok());
    assert!(auditor.snapshot().breached_soft_limit);
    assert!(!auditor.snapshot().breached_hard_limit);

    // Exceeds per-allocation limit
    assert!(auditor.try_alloc("oversized", 600 * 1024).is_err());
    // Exceeds hard limit
    assert!(auditor.try_alloc("oom", 500 * 1024).is_err());
    assert!(auditor.snapshot().breached_hard_limit);
    assert_eq!(auditor.snapshot().rejected_allocations, 2);

    // Leak detection
    let leak_verdict = auditor.audit_verdict(50, true);
    assert!(!leak_verdict.passed);
    assert_eq!(leak_verdict.leaked_bytes, 600 * 1024);

    // Clean auditor with zero leaks passes
    let mut clean = MemoryBudgetAuditor::new(MemoryBudget::default());
    assert!(clean.try_alloc("arena", 4096).is_ok());
    clean.record_free("arena", 4096);
    let ok_verdict = clean.audit_verdict(10, true);
    assert!(ok_verdict.passed);
    assert_eq!(ok_verdict.leaked_bytes, 0);
}

#[test]
fn test_m05_stress_audit_suite_full_default_catalog() {
    let suite = StressAuditSuite::with_default_scenarios(0x2026_1000);
    assert_eq!(suite.scenarios().len(), 8);

    let report = suite.run_all();
    assert!(report.all_passed, "failures: {:?}", report.failures());
    assert_eq!(report.passed_scenarios, 8);
    assert_eq!(report.failed_scenarios, 0);
    assert!((report.pass_rate_pct() - 100.0).abs() < 1e-6);

    let md = report.to_markdown();
    assert!(md.contains("M01-DOM-50K"));
    assert!(md.contains("M03-COORD-1E9"));
    assert!(md.contains("PASS"));

    let json = report.to_json();
    assert!(json.contains("\"all_passed\": true"));
    assert!(json.contains("\"M05-COMBINED\""));
}

#[test]
fn test_m06_wpt_builtin_suite_all_12_categories_pass() {
    let registry = WptSuiteRegistry::with_builtin_suite("nirvana-0.10.0");
    assert_eq!(registry.len(), 48);

    let report = registry.run_all("ci-run-001");
    assert_eq!(report.total_tests, 48);
    assert_eq!(report.passed, 48, "failures: {:?}", report.failures());
    assert_eq!(report.failed, 0);
    assert_eq!(report.categories.len(), 12);
    assert!((report.overall_pass_rate_pct - 100.0).abs() < 1e-6);
    assert!((report.weighted_pass_rate_pct - 100.0).abs() < 1e-6);
    assert!((report.p0_pass_rate_pct - 100.0).abs() < 1e-6);

    for cat in &report.categories {
        assert_eq!(cat.total, 4);
        assert!(cat.meets_target);
    }
}

#[test]
fn test_m06_wpt_selector_specificity_edge_cases() {
    assert_eq!(compute_selector_specificity("#app .nav > ul li.active::after"), (1, 2, 3));
    assert_eq!(compute_selector_specificity(":where(#a.b.c)"), (0, 0, 0));
    assert_eq!(compute_selector_specificity(":is(#hero, .btn, div)"), (1, 0, 0));
    assert_eq!(compute_selector_specificity("ul > li:not(.disabled):has(> a[href])"), (0, 2, 3));
    assert_eq!(compute_selector_specificity("tr:nth-child(2n+1 of .row.visible)"), (0, 3, 1));
}

#[test]
fn test_m06_wpt_filtering_by_category_priority_tag() {
    let registry = WptSuiteRegistry::with_builtin_suite("nirvana-0.10.0");
    assert_eq!(registry.filter_by_category(WptCategory::CssGridSubgrid).len(), 4);
    assert_eq!(registry.filter_by_category(WptCategory::JsEs2025).len(), 4);
    assert!(registry.filter_by_priority(WptPriority::P0Blocker).len() >= 18);
    assert!(registry.filter_by_tag("security").len() >= 3);

    let filtered = registry.run_filtered("p0-only", |tc| tc.priority == WptPriority::P0Blocker);
    assert!(filtered.total_tests >= 18);
    assert_eq!(filtered.failed, 0);
}

#[test]
fn test_m06_wpt_baseline_regression_diff_detects_regressions_and_fixes() {
    let mut base_reg = WptSuiteRegistry::with_builtin_suite("nirvana-0.9.9");
    base_reg.register(WptTestCase {
        id: "custom/flaky-fix-001.html".into(),
        title: "Previously failing test".into(),
        category: WptCategory::JsEs2025,
        spec_ref: "ECMA-262".into(),
        priority: WptPriority::P1Core,
        timeout_ms: 1_000,
        tags: vec!["custom".into()],
        check: WptCheckKind::StaticAssertion {
            outcome: WptOutcome::Fail {
                reason: "old bug".into(),
            },
        },
    });
    let base_report = base_reg.run_all("baseline-0.9.9");
    let baseline = base_report.to_baseline("v0.9.9");

    // Current run: fixes custom/flaky-fix-001, introduces a regression on an existing P0 test, and adds a new test.
    let mut cur_reg = WptSuiteRegistry::new("nirvana-0.10.0");
    for mut tc in WptSuiteRegistry::builtin_test_catalog() {
        if tc.id == "css/css-grid/grid-fr-gap-001.html" {
            tc.check = WptCheckKind::StaticAssertion {
                outcome: WptOutcome::Fail {
                    reason: "intentional regression".into(),
                },
            };
        }
        cur_reg.register(tc);
    }
    cur_reg.register(WptTestCase {
        id: "custom/flaky-fix-001.html".into(),
        title: "Previously failing test".into(),
        category: WptCategory::JsEs2025,
        spec_ref: "ECMA-262".into(),
        priority: WptPriority::P1Core,
        timeout_ms: 1_000,
        tags: vec!["custom".into()],
        check: WptCheckKind::StaticAssertion {
            outcome: WptOutcome::Pass,
        },
    });
    cur_reg.register(WptTestCase {
        id: "custom/brand-new-002.html".into(),
        title: "Brand new conformance check".into(),
        category: WptCategory::AccessibilityA11y,
        spec_ref: "ARIA 1.2".into(),
        priority: WptPriority::P2Standard,
        timeout_ms: 1_000,
        tags: vec!["new".into()],
        check: WptCheckKind::StaticAssertion {
            outcome: WptOutcome::Pass,
        },
    });

    let cur_report = cur_reg.run_all("current-0.10.0");
    let diff = WptSuiteRegistry::compare_with_baseline(&baseline, &cur_report);

    assert!(diff.has_blocking_regressions);
    assert_eq!(diff.regressions.len(), 1);
    assert_eq!(diff.regressions[0].test_id, "css/css-grid/grid-fr-gap-001.html");
    assert_eq!(diff.fixes.len(), 1);
    assert_eq!(diff.fixes[0].test_id, "custom/flaky-fix-001.html");
    assert_eq!(diff.new_tests, vec!["custom/brand-new-002.html".to_string()]);
    assert!(diff.removed_tests.is_empty());
}

#[test]
fn test_m06_wpt_dashboard_markdown_json_ci_summary() {
    let registry = WptSuiteRegistry::with_builtin_suite("nirvana-0.10.0");
    let report = registry.run_all("dash-run-42");
    let baseline = report.to_baseline("dash-base");
    let diff = WptSuiteRegistry::compare_with_baseline(&baseline, &report);

    let dash = WptDashboardGenerator::new();
    let md = dash.render_markdown(&report, Some(&diff));
    assert!(md.contains("# WPT Conformance Dashboard"));
    assert!(md.contains("CSS Grid & Subgrid"));
    assert!(md.contains("Baseline Regression Diff"));

    let json = dash.render_json(&report, Some(&diff));
    assert!(json.contains("\"run_id\": \"dash-run-42\""));
    assert!(json.contains("\"has_blocking_regressions\": false"));

    let ci = dash.render_ci_summary(&report, Some(&diff));
    assert!(ci.contains("WPT [dash-run-42]: 48/48"));
}

#[test]
fn test_m08_latency_histogram_percentiles_and_buckets() {
    let mut hist = LatencyHistogram::new("frame_time");
    for i in 1..=100 {
        hist.record_ms(i as f64 * 0.15); // 0.15 ms .. 15.00 ms
    }
    assert_eq!(hist.count(), 100);
    assert!((hist.min_ms() - 0.15).abs() < 1e-6);
    assert!((hist.max_ms() - 15.0).abs() < 1e-6);
    assert!((hist.p50_ms() - 7.575).abs() < 0.05);
    assert!((hist.p95_ms() - 14.2575).abs() < 0.05);
    assert!((hist.p99_ms() - 14.8515).abs() < 0.05);
    assert!((hist.exceedance_rate_pct(16.667) - 0.0).abs() < 1e-6);

    let buckets = hist.buckets(&[4.0, 8.0, 12.0, 16.0]);
    assert_eq!(buckets.len(), 5);
    let total_bucket_count: usize = buckets.iter().map(|b| b.count).sum();
    assert_eq!(total_bucket_count, 100);

    let spark = hist.render_ascii_sparkline(&[4.0, 8.0, 12.0, 16.0]);
    assert_eq!(spark.len(), 5);
}

#[test]
fn test_m08_core_web_vitals_ratings_and_scoring() {
    let good = CoreWebVitals {
        ttfb_ms: 180.0,
        fcp_ms: 720.0,
        lcp_ms: 1_250.0,
        cls: 0.02,
        inp_ms: 48.0,
        tbt_ms: 35.0,
    };
    assert!(good.all_good());
    assert!((good.weighted_score_pct() - 100.0).abs() < 1e-6);

    let poor = CoreWebVitals {
        ttfb_ms: 2_400.0,
        fcp_ms: 3_500.0,
        lcp_ms: 5_200.0,
        cls: 0.42,
        inp_ms: 750.0,
        tbt_ms: 900.0,
    };
    assert!(!poor.all_good());
    assert_eq!(poor.rate_ttfb(), WebVitalRating::Poor);
    assert_eq!(poor.rate_lcp(), WebVitalRating::Poor);
    assert_eq!(poor.rate_cls(), WebVitalRating::Poor);
    assert!((poor.weighted_score_pct() - 20.0).abs() < 1e-6);
}

#[test]
fn test_m08_perf_budget_gate_60_90_120hz_pass_and_fail() {
    let mut fast_frames = LatencyHistogram::new("frames_120hz");
    let mut fast_loads = LatencyHistogram::new("loads");
    for i in 0..200 {
        fast_frames.record_ms(4.2 + (i % 10) as f64 * 0.25); // 4.2 .. 6.45 ms
        fast_loads.record_ms(800.0 + (i % 20) as f64 * 35.0);
    }
    let cwv = CoreWebVitals {
        ttfb_ms: 190.0,
        fcp_ms: 750.0,
        lcp_ms: 1_350.0,
        cls: 0.03,
        inp_ms: 60.0,
        tbt_ms: 45.0,
    };

    let v60 = PerfBudgetGate::strict_60hz().evaluate(&fast_frames, &fast_loads, cwv, Some(1_300.0));
    let v90 = PerfBudgetGate::strict_90hz().evaluate(&fast_frames, &fast_loads, cwv, Some(1_300.0));
    let v120 = PerfBudgetGate::strict_120hz().evaluate(&fast_frames, &fast_loads, cwv, Some(1_300.0));
    assert!(v60.passed);
    assert!(v90.passed);
    assert!(v120.passed);
    assert_eq!(v120.refresh_rate, RefreshRateTier::Hz120);

    // Slow frames + bad CLS fail 120Hz gate
    let slow_frames = LatencyHistogram::from_samples_ms("slow", &[14.0, 18.0, 22.0, 25.0, 30.0]);
    let bad_cwv = CoreWebVitals {
        cls: 0.32,
        lcp_ms: 3_100.0,
        ..cwv
    };
    let fail_v =
        PerfBudgetGate::strict_120hz().evaluate(&slow_frames, &fast_loads, bad_cwv, Some(1_500.0));
    assert!(!fail_v.passed);
    assert!(fail_v.violations.iter().any(|v| v.metric == "frame_p95"));
    assert!(fail_v.violations.iter().any(|v| v.metric == "cwv_cls"));
    assert!(fail_v.violations.iter().any(|v| v.metric == "chrome_lcp_ratio"));
}

#[test]
fn test_m09_site_compatibility_matrix_200_sites() {
    let mut matrix = SiteCompatibilityMatrix::with_top_200_catalog(CompatibilityTier::Tier1FullParity);
    assert_eq!(matrix.total_sites(), 200);
    assert_eq!(matrix.tested_sites(), 200);
    assert_eq!(matrix.category_breakdown().len(), SiteCategory::all().len());
    for cat in matrix.category_breakdown() {
        assert_eq!(cat.total, 20);
    }

    assert!(matrix.record_site_result(
        "youtube.com",
        CompatibilityTier::Tier2MinorGlitch,
        0.962,
        0.04,
        1_420.0,
        0,
        "minor ambient glow delta",
    ));
    assert!(matrix.record_site_result(
        "shadertoy.com",
        CompatibilityTier::Tier4Broken,
        0.41,
        0.30,
        4_500.0,
        3,
        "WebGL2 uniform block edge case",
    ));

    assert_eq!(matrix.broken_sites().len(), 1);
    assert_eq!(matrix.broken_sites()[0].domain, "shadertoy.com");
    assert!((matrix.usable_rate_pct() - 99.5).abs() < 1e-6);
    assert!((matrix.top_n_usable_rate_pct(50) - 100.0).abs() < 1e-6);
    assert!(matrix.mean_visual_ssim() > 0.98);
}

#[test]
fn test_m10_chrome_parity_scorecard_and_release_gate_approved() {
    let stress_report = StressAuditSuite::with_default_scenarios(0x5050).run_all();
    let wpt_report = WptSuiteRegistry::with_builtin_suite("nirvana-1.0.0").run_all("rc-1");
    let baseline = wpt_report.to_baseline("prev-rc");
    let wpt_diff = WptSuiteRegistry::compare_with_baseline(&baseline, &wpt_report);

    let frames = LatencyHistogram::from_samples_ms("frames", &[5.0, 6.2, 7.1, 8.0, 9.5, 10.2]);
    let loads = LatencyHistogram::from_samples_ms("loads", &[900.0, 1_100.0, 1_300.0, 1_450.0]);
    let cwv = CoreWebVitals {
        ttfb_ms: 160.0,
        fcp_ms: 680.0,
        lcp_ms: 1_220.0,
        cls: 0.02,
        inp_ms: 45.0,
        tbt_ms: 30.0,
    };
    let perf_verdict =
        PerfBudgetGate::strict_60hz().evaluate(&frames, &loads, cwv, Some(1_200.0));
    let matrix = SiteCompatibilityMatrix::with_top_200_catalog(CompatibilityTier::Tier1FullParity);

    let scorecard = ChromeParityScorecard::build(
        "build-1.0.0-rc1",
        "nirvana-1.0.0",
        stress_report,
        wpt_report,
        Some(wpt_diff),
        perf_verdict,
        matrix,
    );
    assert!(scorecard.composite_parity_score >= 99.0);

    let md = scorecard.to_markdown();
    assert!(md.contains("Composite Chrome-Parity Index"));
    assert!(md.contains("200-Site Compatibility Breakdown"));
    let json = scorecard.to_json();
    assert!(json.contains("\"build_id\": \"build-1.0.0-rc1\""));

    let verdict = ReleaseReadinessGate::production_ga().evaluate(&scorecard);
    assert_eq!(verdict.decision, ReleaseDecision::Approved);
    assert!(verdict.blocking_failures.is_empty());
    assert!(verdict.warnings.is_empty());
    assert!(verdict.summary_markdown.contains("APPROVED"));
    assert!(verdict.summary_json.contains("\"decision\": \"APPROVED\""));
}

#[test]
fn test_m10_release_readiness_gate_blocked_on_regressions_and_broken_sites() {
    let mut stress_suite = StressAuditSuite::new("minimal-stress", 0x99);
    stress_suite.add_scenario(StressScenario::giant_coords("M03-SMALL", 1e9, 64, 0x99));
    let stress_report = stress_suite.run_all();

    let wpt_reg = WptSuiteRegistry::with_builtin_suite("nirvana-1.0.0");
    let baseline = wpt_reg.run_all("base").to_baseline("base");

    // Introduce 2 P0 failures
    let mut broken_reg = WptSuiteRegistry::new("nirvana-1.0.0");
    for (idx, mut tc) in WptSuiteRegistry::builtin_test_catalog().into_iter().enumerate() {
        if idx < 2 {
            tc.check = WptCheckKind::StaticAssertion {
                outcome: WptOutcome::Fail {
                    reason: "broken layout".into(),
                },
            };
        }
        broken_reg.register(tc);
    }
    let wpt_report = broken_reg.run_all("broken-rc");
    let wpt_diff = WptSuiteRegistry::compare_with_baseline(&baseline, &wpt_report);

    let frames = LatencyHistogram::from_samples_ms("frames", &[6.0, 7.0, 8.0]);
    let loads = LatencyHistogram::from_samples_ms("loads", &[1_000.0, 1_200.0]);
    let cwv = CoreWebVitals {
        ttfb_ms: 200.0,
        fcp_ms: 800.0,
        lcp_ms: 1_400.0,
        cls: 0.04,
        inp_ms: 70.0,
        tbt_ms: 50.0,
    };
    let perf_verdict = PerfBudgetGate::strict_60hz().evaluate(&frames, &loads, cwv, Some(1_300.0));

    let mut matrix = SiteCompatibilityMatrix::with_top_200_catalog(CompatibilityTier::Tier1FullParity);
    for domain in ["google.com", "youtube.com", "amazon.com", "github.com"] {
        matrix.record_site_result(domain, CompatibilityTier::Tier4Broken, 0.2, 0.5, 5_000.0, 9, "crash");
    }

    let scorecard = ChromeParityScorecard::build(
        "build-broken",
        "nirvana-1.0.0",
        stress_report,
        wpt_report,
        Some(wpt_diff),
        perf_verdict,
        matrix,
    );
    let verdict = ReleaseReadinessGate::production_ga().evaluate(&scorecard);
    assert_eq!(verdict.decision, ReleaseDecision::Blocked);
    assert!(verdict.blocking_failures.len() >= 3);
    assert!(verdict.summary_markdown.contains("BLOCKED"));
}

#[test]
fn test_m10_release_readiness_gate_conditional_pass_on_nightly_policy() {
    let mut stress_suite = StressAuditSuite::new("nightly-stress", 0x77);
    stress_suite.add_scenario(StressScenario::giant_coords("M03-FAST", 1e9, 32, 0x77));
    let stress_report = stress_suite.run_all();

    let wpt_report = WptSuiteRegistry::with_builtin_suite("nirvana-nightly").run_all("nightly-1");

    // Violate perf budget (non-blocking in nightly_ci policy)
    let slow_frames = LatencyHistogram::from_samples_ms("slow", &[20.0, 22.0, 25.0]);
    let loads = LatencyHistogram::from_samples_ms("loads", &[1_500.0, 1_800.0]);
    let cwv = CoreWebVitals {
        ttfb_ms: 250.0,
        fcp_ms: 900.0,
        lcp_ms: 1_600.0,
        cls: 0.05,
        inp_ms: 80.0,
        tbt_ms: 60.0,
    };
    let perf_verdict = PerfBudgetGate::strict_60hz().evaluate(&slow_frames, &loads, cwv, None);
    assert!(!perf_verdict.passed);

    let matrix = SiteCompatibilityMatrix::with_top_200_catalog(CompatibilityTier::Tier1FullParity);
    let scorecard = ChromeParityScorecard::build(
        "nightly-2026-12-14",
        "nirvana-nightly",
        stress_report,
        wpt_report,
        None,
        perf_verdict,
        matrix,
    );
    let verdict = ReleaseReadinessGate::nightly_ci().evaluate(&scorecard);
    assert_eq!(verdict.decision, ReleaseDecision::ConditionalPass);
    assert!(verdict.blocking_failures.is_empty());
    assert_eq!(verdict.warnings.len(), 1);
}
