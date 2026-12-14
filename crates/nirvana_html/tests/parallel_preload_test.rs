use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, NodeId};
use nirvana_html::parallel_preload::{
    ColorSchemePreference, ConnectionHintKind, CssDiscoveredKind, CssImportCoordinator,
    CssImportScanner, CssScannerConfig, EnqueueOutcome, FirstPaintStatus, FontFormat,
    ImageFormatSupport, ImgCandidateInput, PictureSource, PreloadPriority, PreloadRequest,
    PreloadScheduler, PreloadSchedulerConfig, ProgressiveLoadConfig, ProgressiveLoadSession,
    SelectionPolicy, SelectionReason, SrcsetSelector, ViewportEnvironment, canonicalize_url,
    evaluate_media_query_list, evaluate_sizes_attr, normalize_dot_segments, parse_css_length_px,
    resolve_url,
};
use nirvana_html::streaming::{
    CrossOriginMode, FetchPriority, ResourceKind, StepResult, StreamingParserOptions, TextEncoding,
};
use nirvana_html::parse_html;

fn collect_text(tree: &DomTree, id: NodeId, out: &mut String) {
    if let Some(node) = tree.get_node(id)
        && let NodeData::Text(ref t) = node.data
    {
        out.push_str(t);
    }
    for child in tree.children(id) {
        collect_text(tree, child, out);
    }
}

fn find_first_tag(tree: &DomTree, tag: &str) -> Option<NodeId> {
    tree.nodes()
        .find(|&id| tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag)))
}

// ============================================================================
// 1. First-Paint Readiness on Partial HTML Before EOF (L-02, L-03)
// ============================================================================

#[test]
fn first_paint_triggers_immediately_after_head_and_hero_before_eof() {
    let mut session = ProgressiveLoadSession::new(ProgressiveLoadConfig {
        document_url: "https://news.example.com/article".to_string(),
        viewport: ViewportEnvironment::phone_2_625(),
        ..Default::default()
    });

    // Chunk 1: still inside <head>
    let step1 = session.push_html_str(
        "<!doctype html><html><head><title>Breaking</title><link rel=\"stylesheet\" href=\"/styles/main.css\">",
    );
    assert_eq!(step1.parser_step, StepResult::NeedMoreInput);
    assert!(!step1.first_paint_ready);
    assert!(!step1.first_paint_triggered_now);
    assert_eq!(session.first_paint_status(), FirstPaintStatus::PendingHead);
    assert!(session.take_first_paint_trigger().is_none());

    // Chunk 2: </head><body> opens body, but no body content yet -> HeadClosedWaitingBody
    let step2 = session.push_html_str("</head><body>");
    assert!(!step2.first_paint_ready);
    assert_eq!(
        session.first_paint_status(),
        FirstPaintStatus::HeadClosedWaitingBody
    );

    // Chunk 3: initial hero arrives BEFORE EOF and BEFORE subresources finish!
    let step3 = session.push_html_str("<h1>Hero</h1>");
    assert!(step3.first_paint_ready);
    assert!(step3.first_paint_triggered_now);
    assert!(session.is_first_paint_ready());

    let event = session
        .take_first_paint_trigger()
        .expect("one-shot FirstPaintEvent should be emitted");
    assert!(!event.html_eof_reached);
    assert!(event.body_elements_at_trigger >= 1);
    assert!(event.body_text_chars_at_trigger >= 4);

    // Subsequent chunks do not re-trigger the one-shot first-paint event.
    let step4 = session.push_html_str("<p>Rest of article still streaming...</p>");
    assert!(step4.first_paint_ready);
    assert!(!step4.first_paint_triggered_now);
    assert!(session.take_first_paint_trigger().is_none());

    // Verify DOM already has <h1>Hero</h1> before EOF.
    let h1 = find_first_tag(session.dom(), "h1").expect("h1 should be in partial DOM");
    let mut h1_text = String::new();
    collect_text(session.dom(), h1, &mut h1_text);
    assert_eq!(h1_text, "Hero");

    // Finish HTML stream.
    let fin = session.finish_html();
    assert_eq!(fin.parser_step, StepResult::Finished);
    assert!(session.stats().html_eof_reached);
}

#[test]
fn first_paint_with_single_partial_chunk_head_close_body_hero() {
    let mut session = ProgressiveLoadSession::new(ProgressiveLoadConfig::default());
    let step = session.push_html_bytes(b"</head><body><h1>Hero</h1>");
    assert!(step.first_paint_ready);
    assert!(step.first_paint_triggered_now);
    assert!(matches!(
        session.first_paint_status(),
        FirstPaintStatus::Ready { .. }
    ));
    let patches = session.drain_dom_patches();
    assert!(!patches.is_empty());
}

#[test]
fn blocking_script_pauses_dom_while_preloads_continue_ahead_then_paints_before_eof() {
    let mut session = ProgressiveLoadSession::new(ProgressiveLoadConfig {
        document_url: "https://app.example.com/".to_string(),
        parser_options: StreamingParserOptions {
            scripting: true,
            transport_encoding: Some(TextEncoding::Utf8),
            ..Default::default()
        },
        ..Default::default()
    });

    // Blocking script in <head> pauses DOM construction.
    let step1 = session.push_html_str(
        "<!doctype html><html><head><script src=\"/boot.js\"></script>",
    );
    assert!(matches!(step1.parser_step, StepResult::PausedForScript(_)));
    assert!(!step1.first_paint_ready);
    assert!(session.paused_script().is_some());

    // More HTML arrives while paused: PreloadScanner discovers stylesheet & font ahead!
    let step2 = session.push_html_str(
        "<link rel=\"stylesheet\" href=\"/app.css\"><link rel=\"preload\" as=\"font\" href=\"/inter.woff2\" crossorigin></head><body><h1>Hero</h1>",
    );
    assert!(matches!(step2.parser_step, StepResult::PausedForScript(_)));
    assert!(step2.newly_scheduled_preloads >= 2);
    assert!(!step2.first_paint_ready);

    // Resume after /boot.js finishes executing -> body parses and first-paint triggers before EOF!
    let step3 = session.resume_after_script();
    assert_eq!(step3.parser_step, StepResult::NeedMoreInput);
    assert!(step3.first_paint_ready);
    assert!(step3.first_paint_triggered_now);

    let preloads = session.drain_all_preloads_ordered();
    assert_eq!(preloads[0].priority, PreloadPriority::CriticalCss);
    assert_eq!(preloads[0].url.resolved, "https://app.example.com/app.css");
    assert_eq!(preloads[1].priority, PreloadPriority::PreloadFont);
    assert_eq!(
        preloads[1].url.resolved,
        "https://app.example.com/inter.woff2"
    );
}

// ============================================================================
// 2. Parallel Discovery: <link>, @import, @font-face, PreloadScheduler (L-04, L-09)
// ============================================================================

#[test]
fn parallel_discovery_of_link_stylesheet_import_font_face_and_modulepreload() {
    let mut session = ProgressiveLoadSession::new(ProgressiveLoadConfig {
        document_url: "https://cdn.example.com/pages/home.html".to_string(),
        viewport: ViewportEnvironment::desktop_2x(),
        ..Default::default()
    });

    let html = r#"<!doctype html>
    <html>
      <head>
        <base href="https://static.example.com/v2/">
        <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
        <link rel="dns-prefetch" href="https://analytics.example.com">
        <link rel="stylesheet" href="css/main.css">
        <link rel="preload" as="font" href="fonts/brand.woff2" crossorigin="anonymous">
        <link rel="modulepreload" href="js/runtime.mjs">
        <script defer src="js/defer-app.js"></script>
      </head>
      <body>
        <img src="img/hero.jpg" fetchpriority="high">
        <img src="img/footer.jpg" loading="lazy">
      </body>
    </html>"#;

    let step = session.push_html_str(html);
    assert!(step.first_paint_ready);

    let hints = session.drain_connection_hints();
    assert!(hints.iter().any(|h| {
        h.kind == ConnectionHintKind::Preconnect
            && h.origin == "https://fonts.gstatic.com"
            && h.crossorigin == Some(CrossOriginMode::Anonymous)
    }));
    assert!(hints.iter().any(|h| {
        h.kind == ConnectionHintKind::DnsPrefetch
            && h.origin == "https://analytics.example.com"
    }));

    // Simulate main.css arriving in two incremental chunks with @import and @font-face!
    let css_chunk_1 = "/* header @import \"ignored.css\"; */\n@import \"./reset.css\";\n@import url(\"../themes/dark";
    let css_chunk_2 = ".css\") screen and (min-width: 800px);\n@font-face { font-family: 'Inter'; font-display: swap; src: local('Inter'), url('../fonts/inter.woff2') format('woff2'), url('../fonts/inter.ttf') format('truetype'); }\n.hero { background-image: url('../img/bg.webp'); }";

    let disc1 = session.push_css_chunk("css/main.css", css_chunk_1);
    assert_eq!(disc1.len(), 1);
    assert_eq!(
        disc1[0].url.resolved,
        "https://static.example.com/v2/css/reset.css"
    );
    assert_eq!(disc1[0].priority, PreloadPriority::CriticalCss);

    let disc2 = session.push_css_chunk("css/main.css", css_chunk_2);
    assert!(disc2.iter().any(|r| {
        r.priority == PreloadPriority::CriticalCss
            && r.url.resolved == "https://static.example.com/v2/themes/dark.css"
    }));
    assert!(disc2.iter().any(|r| {
        r.priority == PreloadPriority::PreloadFont
            && r.url.resolved == "https://static.example.com/v2/fonts/inter.woff2"
    }));
    // ttf should NOT be scheduled because woff2 was selected as best format for that @font-face!
    assert!(!disc2.iter().any(|r| r.url.resolved.ends_with("inter.ttf")));

    let ordered = session.drain_all_preloads_ordered();
    let priorities: Vec<PreloadPriority> = ordered.iter().map(|r| r.priority).collect();

    // Verify strict descending priority order across all tiers:
    // CriticalCss > PreloadFont > ModulePreload > AsyncScript > ViewportImage > LazyImage
    for pair in priorities.windows(2) {
        assert!(
            pair[0] >= pair[1],
            "priority order violated: {:?} before {:?}",
            pair[0],
            pair[1]
        );
    }

    assert!(ordered.iter().any(|r| r.priority == PreloadPriority::ModulePreload
        && r.url.resolved == "https://static.example.com/v2/js/runtime.mjs"));
    assert!(ordered.iter().any(|r| r.priority == PreloadPriority::AsyncScript
        && r.url.resolved == "https://static.example.com/v2/js/defer-app.js"));
    assert!(ordered.iter().any(|r| r.priority == PreloadPriority::ViewportImage
        && r.url.resolved == "https://static.example.com/v2/img/hero.jpg"));
    assert!(ordered.iter().any(|r| r.priority == PreloadPriority::LazyImage
        && r.url.resolved == "https://static.example.com/v2/img/footer.jpg"));
}

#[test]
fn css_import_scanner_handles_byte_chunks_comments_escapes_and_cycle_depth() {
    let css = r#"
        /* @import "commented-out.css"; */
        @import 'a.css' layer(base) screen;
        @import url("sub/b.css");
        @font-face {
            font-family: "IconFont\"Pro";
            src: url("fonts/icons.woff2?v=2") format("woff2");
        }
    "#;

    let mut scanner = CssImportScanner::new(
        "https://example.com/assets/app.css",
        0,
        CssScannerConfig::default(),
    );
    let mut all = Vec::new();
    for chunk in css.as_bytes().chunks(5) {
        let s = std::str::from_utf8(chunk).unwrap();
        all.extend(scanner.push_chunk(s));
    }
    all.extend(scanner.finish());

    assert_eq!(all.len(), 3);
    assert!(!all.iter().any(|r| r.url.resolved.contains("commented-out")));

    assert_eq!(all[0].kind, CssDiscoveredKind::ImportStylesheet);
    assert_eq!(all[0].url.resolved, "https://example.com/assets/a.css");
    assert_eq!(all[0].layer.as_deref(), Some("base"));
    assert_eq!(all[0].media.as_deref(), Some("screen"));
    assert_eq!(all[0].depth, 1);

    assert_eq!(all[1].kind, CssDiscoveredKind::ImportStylesheet);
    assert_eq!(all[1].url.resolved, "https://example.com/assets/sub/b.css");

    assert_eq!(all[2].kind, CssDiscoveredKind::FontFace);
    assert_eq!(
        all[2].url.resolved,
        "https://example.com/assets/fonts/icons.woff2?v=2"
    );
    assert_eq!(
        all[2].font_metadata.as_ref().and_then(|m| m.format),
        Some(FontFormat::Woff2)
    );

    // Cycle / depth guard via CssImportCoordinator.
    let mut coord = CssImportCoordinator::new(CssScannerConfig {
        max_import_depth: 1,
        ..Default::default()
    });
    assert!(coord.register_stylesheet("https://example.com/root.css", 0));
    let d1 = coord.push_css_chunk("https://example.com/root.css", "@import \"level1.css\";");
    assert_eq!(d1.len(), 1);
    // level1.css is at depth 1 == max_import_depth, so nested @import inside it is suppressed.
    let d2 = coord.push_css_chunk("https://example.com/level1.css", "@import \"level2.css\";");
    assert!(d2.is_empty());
}

#[test]
fn preload_scheduler_priority_order_dedup_upgrade_and_concurrency() {
    let mut sched = PreloadScheduler::new(PreloadSchedulerConfig {
        max_in_flight: 10,
        max_in_flight_per_origin: 2,
    });

    let base = "https://example.com/";
    let make_req = |url: &str, kind: ResourceKind, priority: PreloadPriority| PreloadRequest {
        kind,
        priority,
        url: canonicalize_url(base, url),
        discovery_source: nirvana_html::parallel_preload::DiscoverySource::HtmlPreloadScanner,
        fetch_priority: FetchPriority::Auto,
        crossorigin: None,
        integrity: None,
        media: None,
        as_type: None,
        import_depth: 0,
    };

    assert!(matches!(
        sched.enqueue(make_req("/lazy.jpg", ResourceKind::Image, PreloadPriority::LazyImage)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/hero.jpg", ResourceKind::Image, PreloadPriority::ViewportImage)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/async.js", ResourceKind::Script, PreloadPriority::AsyncScript)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/block.js", ResourceKind::Script, PreloadPriority::BlockingScript)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/mod.mjs", ResourceKind::ModulePreload, PreloadPriority::ModulePreload)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/font.woff2", ResourceKind::Font, PreloadPriority::PreloadFont)),
        EnqueueOutcome::Enqueued(_)
    ));
    assert!(matches!(
        sched.enqueue(make_req("/style.css", ResourceKind::Stylesheet, PreloadPriority::CriticalCss)),
        EnqueueOutcome::Enqueued(_)
    ));

    // Duplicate with fragment is deduplicated.
    assert!(matches!(
        sched.enqueue(make_req(
            "https://EXAMPLE.COM:443/style.css#top",
            ResourceKind::Stylesheet,
            PreloadPriority::CriticalCss
        )),
        EnqueueOutcome::Deduplicated(_)
    ));

    // Upgrade /lazy.jpg from LazyImage -> ViewportImage.
    assert!(matches!(
        sched.enqueue(make_req("/lazy.jpg", ResourceKind::Image, PreloadPriority::ViewportImage)),
        EnqueueOutcome::Upgraded(_)
    ));

    // Non-network data: URL is ignored.
    assert_eq!(
        sched.enqueue(make_req(
            "data:image/png;base64,AAAA",
            ResourceKind::Image,
            PreloadPriority::ViewportImage
        )),
        EnqueueOutcome::IgnoredNonNetwork
    );

    // Pop respects max_in_flight_per_origin = 2.
    let batch1 = sched.pop_ready_batch(4);
    assert_eq!(batch1.len(), 2);
    assert_eq!(batch1[0].priority, PreloadPriority::CriticalCss);
    assert_eq!(batch1[1].priority, PreloadPriority::PreloadFont);
    assert_eq!(sched.in_flight_count(), 2);

    // Cannot pop more from same origin until one completes.
    assert!(sched.pop_ready_batch(2).is_empty());
    assert!(sched.mark_completed(batch1[0].id));
    assert!(sched.mark_completed(batch1[1].id));
    assert_eq!(sched.in_flight_count(), 0);

    let rest = sched.drain_all_ordered();
    let urls: Vec<&str> = rest.iter().map(|r| r.url.resolved.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://example.com/mod.mjs",
            "https://example.com/block.js",
            "https://example.com/async.js",
            "https://example.com/lazy.jpg",
            "https://example.com/hero.jpg",
        ]
    );
}

// ============================================================================
// 3. SrcsetSelector & <picture><source> Selection at DPR 2.625 / 1.0 / 2.0 (L-13)
// ============================================================================

#[test]
fn srcset_density_descriptors_phone_2_625_and_desktop_1x_2x() {
    let selector = SrcsetSelector::new();
    let srcset = "img-1x.jpg 1x, img-2x.jpg 2x, img-3x.jpg 3x";

    // Phone DPR 2.625: geometric mean of 2x and 3x is sqrt(6)=2.449 < 2.625 -> selects 3x!
    let phone = ViewportEnvironment::phone_2_625();
    let p_sel = selector
        .select_from_srcset(srcset, None, Some("fallback.jpg"), &phone)
        .unwrap();
    assert_eq!(p_sel.url, "img-3x.jpg");
    assert!((p_sel.effective_density - 3.0).abs() < 0.01);

    // Desktop DPR 1.0 -> selects 1x.
    let desk1 = ViewportEnvironment::desktop_1x();
    let d1_sel = selector
        .select_from_srcset(srcset, None, Some("fallback.jpg"), &desk1)
        .unwrap();
    assert_eq!(d1_sel.url, "img-1x.jpg");

    // Desktop DPR 2.0 -> selects 2x.
    let desk2 = ViewportEnvironment::desktop_2x();
    let d2_sel = selector
        .select_from_srcset(srcset, None, Some("fallback.jpg"), &desk2)
        .unwrap();
    assert_eq!(d2_sel.url, "img-2x.jpg");
}

#[test]
fn srcset_width_descriptors_and_sizes_calc_phone_2_625_vs_desktop() {
    let selector = SrcsetSelector::with_policy(
        SelectionPolicy::BestFitGeometricMean,
        Some("https://cdn.example.com/photos/".to_string()),
    );
    let srcset = "card-400.jpg 400w, card-800.jpg 800w, card-1200.jpg 1200w, card-1600.jpg 1600w";
    let sizes = "(min-width: 1024px) 50vw, calc(100vw - 32px)";

    // Phone (412px, DPR 2.625): source_size = 412 - 32 = 380px.
    // Target device px = 380 * 2.625 = 997.5px.
    // Densities: 800/380=2.105, 1200/380=3.158; geom_mean=2.578 < 2.625 -> selects card-1200.jpg!
    let phone = ViewportEnvironment::phone_2_625();
    let p_sel = selector
        .select_from_srcset(srcset, Some(sizes), None, &phone)
        .unwrap();
    assert_eq!(p_sel.url, "https://cdn.example.com/photos/card-1200.jpg");
    assert_eq!(p_sel.intrinsic_width, Some(1200));
    assert!((p_sel.source_size_px - 380.0).abs() < 0.5);

    // Desktop 1x (1440px, DPR 1.0): source_size = 720px -> 800/720 = 1.11x vs 400/720 = 0.55x -> 800w!
    let desk1 = ViewportEnvironment::desktop_1x();
    let d1_sel = selector
        .select_from_srcset(srcset, Some(sizes), None, &desk1)
        .unwrap();
    assert_eq!(d1_sel.url, "https://cdn.example.com/photos/card-800.jpg");

    // Desktop 2x (1440px, DPR 2.0): source_size = 720px, target = 1440px -> 1600w!
    let desk2 = ViewportEnvironment::desktop_2x();
    let d2_sel = selector
        .select_from_srcset(srcset, Some(sizes), None, &desk2)
        .unwrap();
    assert_eq!(d2_sel.url, "https://cdn.example.com/photos/card-1600.jpg");
}

#[test]
fn picture_source_selection_respects_media_mime_and_dom_tree() {
    let html = r#"<!doctype html><html><body>
        <picture>
            <source type="image/heic" srcset="unsupported.heic 1x, unsupported-3x.heic 3x">
            <source media="(min-width: 1024px)" type="image/avif" srcset="desk-720.avif 720w, desk-1440.avif 1440w" sizes="50vw">
            <source media="(max-width: 600px)" type="image/webp" srcset="mob-400.webp 400w, mob-800.webp 800w, mob-1200.webp 1200w" sizes="100vw">
            <img src="fallback.jpg" srcset="fallback-1x.jpg 1x, fallback-2x.jpg 2x" alt="hero">
        </picture>
    </body></html>"#;

    let dom = parse_html(html);
    let img_id = find_first_tag(&dom, "img").unwrap();
    let selector = SrcsetSelector::new();

    // Phone DPR 2.625 (412px): skips HEIC, skips min-width:1024px, matches max-width:600px webp -> mob-1200.webp!
    let phone_sel = selector
        .select_from_dom_img(&dom, img_id, &ViewportEnvironment::phone_2_625())
        .unwrap();
    assert_eq!(phone_sel.url, "mob-1200.webp");
    assert_eq!(phone_sel.reason, SelectionReason::PictureSourceSrcset);
    assert_eq!(phone_sel.matched_mime_type.as_deref(), Some("image/webp"));

    // Desktop 2x (1440px): matches min-width:1024px avif -> desk-1440.avif!
    let desk_sel = selector
        .select_from_dom_img(&dom, img_id, &ViewportEnvironment::desktop_2x())
        .unwrap();
    assert_eq!(desk_sel.url, "desk-1440.avif");
    assert_eq!(desk_sel.matched_mime_type.as_deref(), Some("image/avif"));

    // If AVIF & WebP are disabled, falls back to <img> srcset!
    let mut no_modern = ViewportEnvironment::desktop_2x();
    no_modern.supported_formats = ImageFormatSupport {
        avif: false,
        webp: false,
        ..Default::default()
    };
    let fallback_sel = selector.select_from_dom_img(&dom, img_id, &no_modern).unwrap();
    assert_eq!(fallback_sel.url, "fallback-2x.jpg");
    assert_eq!(fallback_sel.reason, SelectionReason::ImgSrcset);

    // Direct ImgCandidateInput with Save-Data enabled picks lower-res candidate.
    let mut save_data_env = ViewportEnvironment::phone_2_625();
    save_data_env.save_data = true;
    let save_sel = selector
        .select_for_img(
            &ImgCandidateInput {
                srcset: Some("lo.jpg 1x, mid.jpg 2x, hi.jpg 3x".to_string()),
                sources: vec![PictureSource::default()],
                ..Default::default()
            },
            &save_data_env,
        )
        .unwrap();
    assert_eq!(save_sel.url, "lo.jpg");
}

// ============================================================================
// 4. URL Canonicalization, Media Queries & CSS Length Evaluation
// ============================================================================

#[test]
fn url_canonicalization_and_media_queries() {
    assert_eq!(normalize_dot_segments("/a/b/../c/./d.css"), "/a/c/d.css");
    assert_eq!(
        resolve_url("https://CDN.Example.COM:443/v1/css/app.css", "../fonts/inter.woff2#v1"),
        "https://cdn.example.com/v1/fonts/inter.woff2#v1"
    );
    assert_eq!(
        resolve_url("https://example.com/page", "//static.example.com/a.js"),
        "https://static.example.com/a.js"
    );

    let c1 = canonicalize_url("https://example.com:443/a/", "../b/c.css#frag");
    let c2 = canonicalize_url("https://EXAMPLE.COM/b/c.css", "");
    assert_eq!(c1.dedup_key, c2.dedup_key);
    assert_eq!(c1.origin.as_deref(), Some("https://example.com"));

    let mut phone = ViewportEnvironment::phone_2_625();
    phone.prefers_color_scheme = ColorSchemePreference::Dark;
    assert!(evaluate_media_query_list(
        "screen and (400px <= width <= 500px) and (prefers-color-scheme: dark)",
        &phone
    ));
    assert!(evaluate_media_query_list("(min-resolution: 2.5dppx)", &phone));
    assert!(!evaluate_media_query_list("print", &phone));
    assert!(evaluate_media_query_list("not (min-width: 800px)", &phone));

    assert!((parse_css_length_px("clamp(100px, 50vw, 300px)", &phone).unwrap() - 206.0).abs() < 0.5);
    assert!((evaluate_sizes_attr(Some("(min-width: 800px) 50vw, min(100vw, 360px)"), &phone) - 360.0).abs() < 0.5);
}
