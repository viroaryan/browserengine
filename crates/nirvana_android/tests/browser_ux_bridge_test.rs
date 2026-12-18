//! Integration tests for Phase 5/10 Part C (`browser_ux_bridge`):
//! `I-11` DevToolsBridge, `I-12`/`K-06`/`S-19` TabIsolationBridge,
//! `I-13` DownloadsReaderFindBridge, and unified `BrowserUxBridge`.

use nirvana_core::geometry::Rect;
use nirvana_devtools::{
    CallFrame, ConsoleLevel, EvalResult, InspectorTab, InspectorTheme, RemoteObject,
    ResourceTiming, parse_json,
};
use nirvana_dom::{DomTree, NodeData, NodeId};
use nirvana_engine::browser_ux_bridge::{
    BrowserUxBridge, DevToolsDomain, DownloadFilter, DownloadNotificationKind, DownloadRetryPolicy,
    FreezeExemptionReason, FreezePolicyConfig, HarExportOptions, MemoryPressureLevel,
    NetworkThrottlingProfile, ReaderFontFamily, ReaderPreferences, ReaderTheme,
    SuspendedSubsystemMask, TabCacheFootprint, TabIsolationBridge, TabIsolationConfig,
    TabLifecycleState, UxAuditCategory, UxBridgeError,
};
use nirvana_ipc::downloads::{DownloadRequest, DownloadState, ResumeResponseAction, sha256_hex};
use nirvana_ipc::isolation::{CrashLoopPolicy, RecoveryDecision, TabProcessState, WatchdogConfig};
use nirvana_ipc::protocol::{CrashDumpInfo, CrashSignal};
use nirvana_ipc::reader_find::FindQuery;
use nirvana_layout::{BoxType, Dimensions, LayoutBox};

fn build_article_dom() -> (DomTree, NodeId, NodeId) {
    let mut dom = DomTree::new();
    let doc = dom.root_id();
    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let title_el = dom.create_element("title");
    let title_txt = dom.create_text("Sovereign Browser Architecture Deep Dive");
    let _ = dom.append_child(title_el, title_txt);
    let _ = dom.append_child(head, title_el);

    let body = dom.create_element("body");
    let nav = dom.create_element("nav");
    let nav_txt = dom.create_text("Home | Docs | About | Login");
    let _ = dom.append_child(nav, nav_txt);
    let _ = dom.append_child(body, nav);

    let article = dom.create_element("article");
    let h1 = dom.create_element("h1");
    let h1_txt = dom.create_text("Sovereign Browser Architecture Deep Dive");
    let _ = dom.append_child(h1, h1_txt);
    let _ = dom.append_child(article, h1);

    let h2 = dom.create_element("h2");
    let h2_txt = dom.create_text("Site Isolation and Rendering");
    let _ = dom.append_child(h2, h2_txt);
    let _ = dom.append_child(article, h2);

    let p1 = dom.create_element("p");
    let p1_txt = dom.create_text(
        "Modern web browsers rely on strict site-per-process isolation to protect sensitive user \
         credentials across cross-origin documents, ensuring that a compromised renderer cannot \
         read cookies or memory belonging to another origin in the Nirvana browser engine.",
    );
    let _ = dom.append_child(p1, p1_txt);
    let _ = dom.append_child(article, p1);

    let p2 = dom.create_element("p");
    let p2_txt = dom.create_text(
        "Background tab freezing suspends JavaScript timers and CSS animations while reclaiming \
         decoded image caches and style buffers, dramatically extending mobile battery life on \
         Android devices without losing user scroll position or unsaved form drafts in Nirvana.",
    );
    let _ = dom.append_child(p2, p2_txt);
    let _ = dom.append_child(article, p2);

    let p3 = dom.create_element("p");
    let p3_txt = dom.create_text(
        "When users open Reader Mode or search with Unicode Find-in-Page for Café or NIRVANA, \
         the engine extracts clean semantic typography and projects exact highlight rectangles \
         directly from the layout tree.",
    );
    let _ = dom.append_child(p3, p3_txt);
    let _ = dom.append_child(article, p3);

    let _ = dom.append_child(body, article);
    let _ = dom.append_child(html, head);
    let _ = dom.append_child(html, body);
    let _ = dom.append_child(doc, html);

    (dom, p1_txt, p3_txt)
}

fn build_layout_for_text_nodes(
    root_node: NodeId,
    p1_txt: NodeId,
    p1_str: &str,
    p3_txt: NodeId,
    p3_str: &str,
) -> LayoutBox {
    let mut root = LayoutBox::new(BoxType::BlockNode(root_node));
    root.dimensions = Dimensions {
        content: Rect::new(0.0, 0.0, 800.0, 1000.0),
        ..Default::default()
    };

    let mut b1 = LayoutBox::new(BoxType::InlineNode(p1_txt));
    b1.dimensions = Dimensions {
        content: Rect::new(20.0, 120.0, 760.0, 24.0),
        ..Default::default()
    };
    b1.text_content = Some(p1_str.to_string());

    let mut b3 = LayoutBox::new(BoxType::InlineNode(p3_txt));
    b3.dimensions = Dimensions {
        content: Rect::new(20.0, 620.0, 760.0, 24.0),
        ..Default::default()
    };
    b3.text_content = Some(p3_str.to_string());

    root.children.push(b1);
    root.children.push(b3);
    root
}

#[test]
fn i11_devtools_domains_and_json_rpc_dispatch() {
    let mut bridge = BrowserUxBridge::new();
    let (mut dom, _, _) = build_article_dom();

    bridge.devtools.enable_standard_domains(&mut dom);
    assert!(bridge.devtools.is_domain_enabled(DevToolsDomain::Dom));
    assert!(bridge.devtools.is_domain_enabled(DevToolsDomain::Css));
    assert!(bridge.devtools.is_domain_enabled(DevToolsDomain::Runtime));
    assert!(bridge.devtools.is_domain_enabled(DevToolsDomain::Network));
    assert!(bridge.devtools.is_domain_enabled(DevToolsDomain::Performance));

    bridge.devtools.set_js_evaluator(|expr| {
        if expr == "6 * 7" {
            EvalResult::ok(RemoteObject::number(42.0))
        } else {
            EvalResult::ok(RemoteObject::string(format!("eval:{expr}")))
        }
    });

    // Single JSON-RPC 2.0 request.
    let raw_eval = r#"{"id":10,"method":"Runtime.evaluate","params":{"expression":"6 * 7"}}"#;
    let resp_str = bridge
        .devtools
        .dispatch_rpc_raw(raw_eval, &mut dom, None, None);
    let parsed = parse_json(&resp_str).expect("valid JSON-RPC response");
    assert_eq!(parsed.get("id").and_then(|v| v.as_i64()), Some(10));
    assert_eq!(
        parsed
            .get("result")
            .and_then(|r| r.get("result"))
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_f64()),
        Some(42.0)
    );

    // JSON-RPC 2.0 batch request.
    let batch = r#"[
        {"id":11,"method":"DOM.getDocument","params":{"depth":2}},
        {"id":12,"method":"Performance.getMetrics","params":{}}
    ]"#;
    let batch_resp = bridge
        .devtools
        .dispatch_rpc_raw(batch, &mut dom, None, None);
    let batch_json = parse_json(&batch_resp).expect("valid batch JSON");
    assert_eq!(batch_json.as_array().map(|a| a.len()), Some(2));

    // Invalid JSON increments error telemetry.
    let bad_resp = bridge
        .devtools
        .dispatch_rpc_raw("{not valid json", &mut dom, None, None);
    let bad_json = parse_json(&bad_resp).expect("valid error JSON");
    assert!(bad_json.get("error").is_some());
    assert!(bridge.devtools.stats().total_rpc_errors >= 1);
}

#[test]
fn i11_devtools_console_capture_grouping_counters_and_timers() {
    let mut bridge = BrowserUxBridge::new();
    let (mut dom, _, _) = build_article_dom();
    let _ = bridge.devtools.enable_domain(DevToolsDomain::Runtime, &mut dom);
    bridge.devtools.set_clock_ms(1_000.0);

    let depth = bridge.devtools.console_group_start("Boot");
    assert_eq!(depth, 1);
    let msg = bridge
        .devtools
        .log_console_text(ConsoleLevel::Info, "Engine initialized", Vec::new());
    assert!(msg.text.contains("  Engine initialized"));
    assert_eq!(bridge.devtools.console_group_end(), 0);

    assert_eq!(bridge.devtools.console_count("render"), 1);
    assert_eq!(bridge.devtools.console_count("render"), 2);
    bridge.devtools.console_count_reset("render");
    assert_eq!(bridge.devtools.console_count("render"), 1);

    bridge.devtools.console_time_start("layout", 100.0);
    let elapsed = bridge.devtools.console_time_end("layout", 112.5);
    assert_eq!(elapsed, Some(12.5));

    let _ = bridge.devtools.log_exception(
        "TypeError",
        "cannot read property 'x' of undefined",
        Some("https://example.com/app.js"),
        42,
        9,
    );
    let _ = bridge
        .devtools
        .log_console_text(ConsoleLevel::Warn, "Deprecated API", Vec::new());

    let counts = bridge.devtools.console_level_counts();
    assert_eq!(counts.errors, 1);
    assert_eq!(counts.warnings, 1);
    assert!(counts.total >= 7);

    let events = bridge.devtools.drain_protocol_events();
    assert!(!events.is_empty());

    let exported = bridge.devtools.export_console_json();
    assert_eq!(exported.as_array().map(|a| a.len()), Some(counts.total));

    bridge.devtools.clear_console();
    assert_eq!(bridge.devtools.console_level_counts().total, 0);
}

#[test]
fn i11_devtools_network_instrumentation_throttling_and_har_redaction() {
    let mut bridge = BrowserUxBridge::new();
    let (mut dom, _, _) = build_article_dom();
    let _ = bridge.devtools.enable_domain(DevToolsDomain::Network, &mut dom);
    bridge.devtools.set_clock_ms(5_000.0);

    // Offline throttling fails immediately.
    bridge
        .devtools
        .set_throttling_profile(NetworkThrottlingProfile::Offline);
    let offline_res = bridge.devtools.begin_network_request(
        "https://api.example.com/v1/profile",
        "GET",
        "XHR",
        Vec::new(),
        None,
    );
    assert!(offline_res.is_err());

    // Switch to Fast3G and record a full request/response/finish lifecycle with sensitive headers.
    bridge
        .devtools
        .set_throttling_profile(NetworkThrottlingProfile::Fast3G);
    let req_id = bridge
        .devtools
        .begin_network_request(
            "https://api.example.com/v1/session",
            "POST",
            "Fetch",
            vec![
                ("Authorization".to_string(), "Bearer super-secret-token".to_string()),
                ("Cookie".to_string(), "sid=abc123".to_string()),
                ("Accept".to_string(), "application/json".to_string()),
            ],
            Some(r#"{"ok":true}"#.to_string()),
        )
        .expect("request recorded");

    bridge.devtools.record_network_response(
        &req_id,
        200,
        "OK",
        "application/json",
        vec![("Set-Cookie".to_string(), "session=xyz; HttpOnly".to_string())],
        ResourceTiming {
            wait_ms: 25.0,
            ..Default::default()
        },
    );
    bridge
        .devtools
        .record_network_finish(&req_id, br#"{"status":"authenticated"}"#.to_vec(), 26);

    let summary = bridge.devtools.network_stats_summary();
    assert_eq!(summary.total_requests, 2);
    assert_eq!(summary.completed_requests, 1);
    assert_eq!(summary.failed_requests, 1);
    assert_eq!(summary.total_encoded_bytes, 26);
    assert!(summary.average_wait_ms >= 562.0); // Fast3G latency added

    // Export HAR 1.2 with sensitive header redaction enabled.
    let har_str = bridge.devtools.export_har_string(&HarExportOptions {
        redact_sensitive_headers: true,
        pretty: false,
        comment: Some("Nirvana QA trace".to_string()),
    });
    assert!(har_str.contains("\"version\":\"1.2\""));
    assert!(har_str.contains("[REDACTED]"));
    assert!(!har_str.contains("super-secret-token"));
    assert!(!har_str.contains("sid=abc123"));
    assert!(!har_str.contains("session=xyz"));
    assert!(har_str.contains("Nirvana QA trace"));
}

#[test]
fn i11_devtools_inspector_html_profiling_and_discovery() {
    let mut bridge = BrowserUxBridge::new();
    let (dom, _, _) = build_article_dom();

    bridge
        .devtools
        .set_page_metadata("https://nirvana.dev/docs", "Nirvana Docs");
    bridge.devtools.set_inspector_tab(InspectorTab::Elements);
    bridge.devtools.set_inspector_theme(InspectorTheme::Dark);

    // Record frame & CPU profile samples.
    bridge
        .devtools
        .record_performance_frame(16.2, 0.002, 0.004, 0.003, 0.001, 4_000_000, 8_000_000);
    bridge.devtools.start_cpu_profile(1_000, 100);
    bridge.devtools.record_cpu_sample(
        &[CallFrame::new("renderFrame", "https://nirvana.dev/app.js", 10, 1)],
        250,
    );
    let (profile, spans) = bridge
        .devtools
        .stop_cpu_profile()
        .expect("CPU profile produced");
    assert!(!profile.nodes.is_empty());
    assert!(!spans.is_empty());

    let perf_snap = bridge.devtools.snapshot_performance(&dom);
    assert!(perf_snap.fps > 0.0);

    let flat = bridge.devtools.flatten_dom_tree(&dom, 4);
    assert!(!flat.is_empty());
    let hits = bridge.devtools.search_inspector_dom(&dom, "article");
    assert!(!hits.is_empty());

    let html = bridge
        .devtools
        .generate_inspector_html(Some(&dom), None, None, true);
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("Nirvana DevTools"));
    assert!(html.contains("ws://127.0.0.1:9222/devtools/page/nirvana-main-page"));

    let version = bridge.devtools.discovery_version_json();
    assert_eq!(
        version.get("Protocol-Version").and_then(|v| v.as_str()),
        Some("1.3")
    );
    let target = bridge.devtools.discovery_target();
    assert_eq!(target.url, "https://nirvana.dev/docs");
    let server_cfg = bridge.devtools.build_server_config();
    assert!(server_cfg.bind_addr.ip().is_loopback());
}

#[test]
fn i11_devtools_box_model_overlay_and_hit_test_inspect() {
    let mut bridge = BrowserUxBridge::new();
    let (dom, p1_txt, p3_txt) = build_article_dom();
    let layout = build_layout_for_text_nodes(dom.root_id(), p1_txt, "first", p3_txt, "third");

    let overlay = bridge
        .devtools
        .select_and_inspect_node(&dom, p1_txt, Some(&layout), None)
        .expect("overlay computed");
    assert_eq!(overlay.content_rect.x, 20.0);
    assert_eq!(overlay.content_rect.y, 120.0);

    let (hit_id, hit_overlay) = bridge
        .devtools
        .hit_test_inspect(&dom, &layout, None, 50.0, 630.0)
        .expect("hit test matched p3_txt");
    assert_eq!(hit_id, p3_txt);
    assert_eq!(hit_overlay.content_rect.y, 620.0);
}

#[test]
fn i11_devtools_navigation_reset_respects_preserve_log() {
    let mut bridge = BrowserUxBridge::new();
    let _ = bridge
        .devtools
        .log_console_text(ConsoleLevel::Log, "before nav", Vec::new());
    let _ = bridge.devtools.begin_network_request(
        "https://a.example/1",
        "GET",
        "Document",
        Vec::new(),
        None,
    );
    assert_eq!(bridge.devtools.stats().console_message_count, 1);
    assert_eq!(bridge.devtools.stats().network_entry_count, 1);

    // Default preserve_log=false clears logs on navigation.
    bridge.devtools.on_navigation_reset("https://b.example/2");
    assert_eq!(bridge.devtools.stats().console_message_count, 0);
    assert_eq!(bridge.devtools.stats().network_entry_count, 0);

    // With preserve_log=true, logs survive navigation.
    bridge.devtools.set_preserve_log(true);
    let _ = bridge
        .devtools
        .log_console_text(ConsoleLevel::Warn, "persisted warn", Vec::new());
    bridge.devtools.on_navigation_reset("https://c.example/3");
    assert_eq!(bridge.devtools.stats().console_message_count, 1);
}

#[test]
fn i12_site_isolation_process_assignment_and_cross_site_swap() {
    let mut iso = TabIsolationBridge::default();

    let t1 = iso
        .open_tab("https://alpha.example.com/home", true, 1_000)
        .expect("open t1");
    let t2 = iso
        .open_tab("https://beta.example.org/dashboard", false, 1_010)
        .expect("open t2");
    let t3 = iso
        .open_tab("https://sub.alpha.example.com/profile", false, 1_020)
        .expect("open t3");

    // Cross-site tabs MUST be in separate processes.
    assert!(
        iso.verify_cross_origin_isolation(t1.tab_id, t2.tab_id)
            .expect("isolation check")
    );
    // Same registrable site shares process under SitePerProcess.
    assert_eq!(t1.process_id, t3.process_id);
    assert_ne!(t1.process_id, t2.process_id);

    // Cross-site navigation on t2 triggers a process swap.
    let swapped = iso
        .navigate_tab(t2.tab_id, "https://gamma.example.net/login", 2_000)
        .expect("cross-site navigate");
    assert!(swapped.swapped_process);
    assert_ne!(swapped.process_id, t2.process_id);

    let summary = iso.site_isolation_summary();
    assert!(summary.len() >= 2);
    assert_eq!(iso.stats().process_stats.total_cross_site_swaps, 1);
}

#[test]
fn i12_k06_watchdog_heartbeats_and_pong_recovery() {
    let mut cfg = TabIsolationConfig::default();
    cfg.process_manager.watchdog = WatchdogConfig {
        heartbeat_interval_ms: 1_000,
        unresponsive_threshold_ms: 2_000,
        kill_timeout_ms: 5_000,
        ..Default::default()
    };
    let mut iso = TabIsolationBridge::new(cfg);

    let attach = iso
        .open_tab("https://watchdog.example.com", true, 1_000)
        .expect("open tab");
    iso.mark_process_ready(attach.process_id, 1_050)
        .expect("mark ready");

    // Tick at 2_500ms sends a ping.
    let tick1 = iso.tick(2_500);
    assert_eq!(tick1.watchdog.pings_sent.len(), 1);
    let (pid, nonce) = tick1.watchdog.pings_sent[0];
    assert_eq!(pid, attach.process_id);

    // Tick at 5_000ms without pong marks process Unresponsive.
    let tick2 = iso.tick(5_000);
    assert!(tick2.watchdog.newly_unresponsive.contains(&pid));
    assert_eq!(
        iso.process(pid).map(|p| p.state),
        Some(TabProcessState::Unresponsive)
    );

    // Late pong recovers the process back to Running and records heap RSS.
    let matched = iso
        .handle_renderer_pong(pid, nonce, 32 * 1024 * 1024, 5_100)
        .expect("pong handled");
    assert!(matched);
    assert_eq!(
        iso.process(pid).map(|p| p.state),
        Some(TabProcessState::Running)
    );
    assert_eq!(iso.stats().total_pongs_received, 1);
}

#[test]
fn i12_k06_crash_detection_session_restore_and_quarantine() {
    let mut cfg = TabIsolationConfig::default();
    cfg.process_manager.crash_loop_policy = CrashLoopPolicy {
        max_crashes_in_window: 1,
        window_ms: 60_000,
        base_backoff_ms: 1_000,
        max_backoff_ms: 10_000,
        ..Default::default()
    };
    let mut iso = TabIsolationBridge::new(cfg);

    let attach = iso
        .open_tab("https://editor.example.com/doc/42", true, 1_000)
        .expect("open tab");
    iso.mark_process_ready(attach.process_id, 1_050)
        .expect("ready");
    iso.update_tab_view_state(
        attach.tab_id,
        Some("Quarterly Report".to_string()),
        12.0,
        480.0,
        1.25,
    )
    .expect("update view state");
    iso.record_form_draft(attach.tab_id, "#notes", "notes", "Draft paragraph", false)
        .expect("draft");
    iso.record_form_draft(attach.tab_id, "#pwd", "password", "secret123", true)
        .expect("pwd draft");

    // First crash -> scheduled restart + session snapshot captured.
    let dump1 = CrashDumpInfo {
        process_id: attach.process_id,
        tab_id: attach.tab_id,
        signal: CrashSignal::Segfault,
        message: "SIGSEGV in layout".to_string(),
        url: "https://editor.example.com/doc/42".to_string(),
        backtrace: vec!["layout_block".to_string()],
        memory_rss_bytes: 64 * 1024 * 1024,
        uptime_ms: 1_000,
    };
    let reports1 = iso.report_process_crash(dump1, 2_000).expect("crash 1");
    assert_eq!(reports1.len(), 1);
    assert!(matches!(
        reports1[0].recovery_decision,
        RecoveryDecision::ScheduleRestart { .. }
    ));

    let snap = iso
        .latest_snapshot(attach.tab_id)
        .expect("snapshot captured");
    assert_eq!(snap.title, "Quarterly Report");
    assert_eq!(snap.scroll_y, 480.0);
    assert_eq!(snap.zoom_level, 1.25);
    assert!(snap.form_drafts.iter().any(|d| d.value == "Draft paragraph"));
    assert!(snap.form_drafts.iter().all(|d| d.value != "secret123"));

    // Tick past backoff -> automatic recovery spawns fresh process.
    let tick_rec = iso.tick(4_000);
    assert_eq!(tick_rec.watchdog.recovered_tabs.len(), 1);
    let new_pid = tick_rec.watchdog.recovered_tabs[0].new_process_id;
    assert_ne!(new_pid, attach.process_id);

    // Second crash within window -> SadTabQuarantine.
    let dump2 = CrashDumpInfo {
        process_id: new_pid,
        tab_id: attach.tab_id,
        signal: CrashSignal::OutOfMemory,
        message: "OOM".to_string(),
        url: "https://editor.example.com/doc/42".to_string(),
        backtrace: Vec::new(),
        memory_rss_bytes: 512 * 1024 * 1024,
        uptime_ms: 500,
    };
    let reports2 = iso.report_process_crash(dump2, 5_000).expect("crash 2");
    assert!(matches!(
        reports2[0].recovery_decision,
        RecoveryDecision::SadTabQuarantine { .. }
    ));

    // Manual reload recovers quarantined tab.
    let reload = iso
        .manual_reload_quarantined_tab(attach.tab_id, 6_000)
        .expect("manual reload");
    assert_ne!(reload.new_process_id, new_pid);

    // Restore from snapshot opens a live tab with preserved view state.
    let restored = iso
        .restore_tab_from_snapshot(attach.tab_id, true, 7_000)
        .expect("restore snapshot");
    let restored_rec = iso.tab(restored.tab_id).expect("restored tab record");
    assert_eq!(restored_rec.title, "Quarterly Report");
    assert_eq!(restored_rec.scroll_y, 480.0);
}

#[test]
fn s19_background_tab_freeze_thaw_lifecycle_and_cache_reclamation() {
    let mut iso = TabIsolationBridge::default();

    let fg = iso
        .open_tab("https://fg.example.com", true, 1_000)
        .expect("fg tab");
    let bg = iso
        .open_tab("https://bg.example.org", false, 1_010)
        .expect("bg tab");

    assert_eq!(
        iso.lifecycle(fg.tab_id).map(|l| l.state),
        Some(TabLifecycleState::ActiveForeground)
    );
    assert_eq!(
        iso.lifecycle(bg.tab_id).map(|l| l.state),
        Some(TabLifecycleState::BackgroundRunning)
    );

    iso.update_tab_cache_footprint(
        bg.tab_id,
        TabCacheFootprint {
            decoded_image_bytes: 8 * 1024 * 1024,
            style_layout_cache_bytes: 2 * 1024 * 1024,
            media_decoder_cache_bytes: 4 * 1024 * 1024,
            network_prefetch_bytes: 1024 * 1024,
            js_reclaimable_heap_bytes: 3 * 1024 * 1024,
        },
    )
    .expect("cache footprint");

    // Freeze background tab.
    let freeze_action = iso.freeze_tab(bg.tab_id, 2_000).expect("freeze bg tab");
    assert_eq!(freeze_action.released_cache_bytes, 18 * 1024 * 1024);
    assert!(
        freeze_action
            .suspended_subsystems
            .contains(SuspendedSubsystemMask::JS_TIMERS)
    );
    assert!(
        freeze_action
            .suspended_subsystems
            .contains(SuspendedSubsystemMask::RAF_ANIMATIONS)
    );
    assert!(
        freeze_action
            .suspended_subsystems
            .contains(SuspendedSubsystemMask::DECODED_IMAGE_CACHE)
    );
    assert!(freeze_action.dispatch_page_lifecycle_freeze_event);

    let bg_lc = iso.lifecycle(bg.tab_id).expect("bg lifecycle");
    assert_eq!(bg_lc.state, TabLifecycleState::Frozen);
    assert!(bg_lc.animations_paused);
    assert_eq!(bg_lc.freeze_count, 1);

    // Defer timers while frozen.
    assert_eq!(iso.record_deferred_timer(bg.tab_id).expect("defer 1"), 1);
    assert_eq!(iso.record_deferred_timer(bg.tab_id).expect("defer 2"), 2);

    // Focusing bg tab automatically thaws it and flushes deferred timers.
    let thaw_action = iso
        .set_active_tab(bg.tab_id, 12_000)
        .expect("focus bg")
        .expect("thaw action emitted");
    assert_eq!(thaw_action.deferred_timers_to_flush, 2);
    assert_eq!(thaw_action.freeze_duration_ms, 10_000);
    assert!(thaw_action.dispatch_page_lifecycle_resume_event);
    assert_eq!(
        iso.lifecycle(bg.tab_id).map(|l| l.state),
        Some(TabLifecycleState::ActiveForeground)
    );
    assert_eq!(
        iso.lifecycle(fg.tab_id).map(|l| l.state),
        Some(TabLifecycleState::BackgroundRunning)
    );

    let stats = iso.stats();
    assert_eq!(stats.total_freezes, 1);
    assert_eq!(stats.total_thaws, 1);
    assert_eq!(stats.total_reclaimed_cache_bytes, 18 * 1024 * 1024);
}

#[test]
fn s19_freeze_exemptions_for_foreground_audio_pinned_devtools_and_drafts() {
    let mut iso = TabIsolationBridge::default();

    let fg = iso.open_tab("https://fg.example.com", true, 1_000).unwrap();
    let bg = iso.open_tab("https://bg.example.org", false, 1_010).unwrap();

    // Foreground tab is always exempt.
    assert_eq!(
        iso.freeze_tab(fg.tab_id, 2_000),
        Err(UxBridgeError::FreezeExempt {
            tab_id: fg.tab_id,
            reason: FreezeExemptionReason::ForegroundActive,
        })
    );

    // Audible tab is exempt.
    iso.set_tab_audible(bg.tab_id, true).unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::PlayingAudio)
    );
    iso.set_tab_audible(bg.tab_id, false).unwrap();

    // Active download is exempt.
    iso.set_tab_active_download(bg.tab_id, true).unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::ActiveDownload)
    );
    iso.set_tab_active_download(bg.tab_id, false).unwrap();

    // Pinned tab is exempt.
    iso.set_tab_pinned(bg.tab_id, true).unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::PinnedTab)
    );
    iso.set_tab_pinned(bg.tab_id, false).unwrap();

    // DevTools attached is exempt.
    iso.set_tab_devtools_attached(bg.tab_id, true).unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::DevToolsAttached)
    );
    iso.set_tab_devtools_attached(bg.tab_id, false).unwrap();

    // Manual opt-out is exempt.
    iso.set_tab_manual_freeze_opt_out(bg.tab_id, true).unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::ManualOptOut)
    );
    iso.set_tab_manual_freeze_opt_out(bg.tab_id, false).unwrap();

    // Unsaved form draft is exempt.
    iso.record_form_draft(bg.tab_id, "#comment", "comment", "WIP", false)
        .unwrap();
    assert_eq!(
        iso.check_freeze_eligibility(bg.tab_id),
        Err(FreezeExemptionReason::UnsavedFormDraft)
    );
}

#[test]
fn s19_automatic_background_sweep_and_memory_pressure_escalation() {
    let cfg = TabIsolationConfig {
        freeze_policy: FreezePolicyConfig {
            throttle_after_ms: 5_000,
            throttled_timer_interval_ms: 1_000,
            freeze_after_ms: 20_000,
            discard_after_frozen_ms: 30_000,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut iso = TabIsolationBridge::new(cfg);

    let _fg = iso.open_tab("https://fg.example.com", true, 1_000).unwrap();
    let bg1 = iso.open_tab("https://bg1.example.org", false, 1_000).unwrap();
    let bg2 = iso.open_tab("https://bg2.example.net", false, 1_000).unwrap();

    iso.update_tab_cache_footprint(
        bg1.tab_id,
        TabCacheFootprint {
            decoded_image_bytes: 5_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    iso.update_tab_cache_footprint(
        bg2.tab_id,
        TabCacheFootprint {
            decoded_image_bytes: 4_000_000,
            ..Default::default()
        },
    )
    .unwrap();

    // At 7_000ms (6s idle): bg1 & bg2 transition to BackgroundThrottled.
    let sweep1 = iso.evaluate_background_lifecycle(7_000);
    assert_eq!(sweep1.throttled_tabs.len(), 2);
    assert_eq!(
        iso.lifecycle(bg1.tab_id).map(|l| l.state),
        Some(TabLifecycleState::BackgroundThrottled)
    );

    // At 22_000ms (21s idle): bg1 & bg2 freeze automatically.
    let sweep2 = iso.evaluate_background_lifecycle(22_000);
    assert_eq!(sweep2.frozen_actions.len(), 2);
    assert_eq!(sweep2.total_reclaimed_bytes, 9_000_000);

    // Emergency memory pressure at 60_000ms (38s frozen > 30s discard threshold) discards them
    // after capturing session restore snapshots.
    let pressure = iso.handle_memory_pressure(MemoryPressureLevel::Emergency, 60_000);
    assert_eq!(pressure.discarded_tabs.len(), 2);
    assert_eq!(
        iso.lifecycle(bg1.tab_id).map(|l| l.state),
        Some(TabLifecycleState::Discarded)
    );
    assert!(iso.latest_snapshot(bg1.tab_id).is_some());
}

#[test]
fn i13_downloads_resumable_range_pause_resume_complete_and_sha256() {
    let mut bridge = BrowserUxBridge::new();
    let part1 = b"Nirvana Sovereign Browser ";
    let part2 = b"Resumable Range Download Payload!";
    let mut full = Vec::new();
    full.extend_from_slice(part1);
    full.extend_from_slice(part2);
    let expected_sha = sha256_hex(&full);

    let dl_id = bridge.ux.start_download(
        DownloadRequest {
            url: "https://cdn.nirvana.dev/releases/nirvana-1.0.apk".to_string(),
            referrer: Some("https://nirvana.dev/download".to_string()),
            save_dir: "/storage/emulated/0/Download".to_string(),
            suggested_filename: None,
            content_disposition: Some("attachment; filename=\"nirvana-1.0.apk\"".to_string()),
            mime_type: Some("application/vnd.android.package-archive".to_string()),
            total_bytes: Some(full.len() as u64),
            etag: Some("\"v1-etag\"".to_string()),
            last_modified: None,
            accept_ranges: true,
            expected_sha256: Some(expected_sha.clone()),
        },
        1_000,
    );

    let snap1 = bridge
        .ux
        .receive_download_chunk(dl_id, part1, 1_500)
        .expect("chunk 1");
    assert_eq!(snap1.bytes_received, part1.len() as u64);
    assert!(snap1.is_dangerous_type); // .apk flagged

    bridge.ux.pause_download(dl_id, 2_000).expect("pause");
    let headers = bridge.ux.resume_download(dl_id, 3_000).expect("resume");
    assert!(headers.iter().any(|(k, v)| k == "Range" && v == &format!("bytes={}-", part1.len())));
    assert!(headers.iter().any(|(k, v)| k == "If-Range" && v == "\"v1-etag\""));

    let range_hdr = format!("bytes {}-{}/{}", part1.len(), full.len() - 1, full.len());
    let action = bridge
        .ux
        .apply_download_resume_response(dl_id, 206, Some(&range_hdr), 3_100)
        .expect("206 accepted");
    assert_eq!(action, ResumeResponseAction::AppendFromOffset(part1.len() as u64));

    let _ = bridge
        .ux
        .receive_download_chunk(dl_id, part2, 3_500)
        .expect("chunk 2");
    let digest = bridge.ux.complete_download(dl_id, 4_000).expect("complete");
    assert_eq!(digest, expected_sha);

    let notifs = bridge.ux.drain_download_notifications();
    assert!(notifs.iter().any(|n| n.kind == DownloadNotificationKind::Started));
    assert!(notifs.iter().any(|n| n.kind == DownloadNotificationKind::Paused));
    assert!(notifs.iter().any(|n| n.kind == DownloadNotificationKind::Resumed));
    assert!(notifs.iter().any(|n| n.kind == DownloadNotificationKind::Completed));

    // Binary persistence round-trip (`NDLM` v1).
    let blob = bridge.ux.serialize_downloads_binary();
    let mut restored_bridge = BrowserUxBridge::new();
    let restored_count = restored_bridge
        .ux
        .restore_downloads_binary(&blob)
        .expect("restore binary");
    assert_eq!(restored_count, 1);
    assert_eq!(
        restored_bridge.ux.download_manager().get(dl_id).map(|i| &i.state),
        Some(&DownloadState::Completed)
    );
}

#[test]
fn i13_downloads_failure_exponential_backoff_retry_and_cancel() {
    let mut bridge = BrowserUxBridge::new();
    assert!(DownloadRetryPolicy::is_retryable_http_status(503));
    assert!(!DownloadRetryPolicy::is_retryable_http_status(404));

    let dl_id = bridge.ux.start_download(
        DownloadRequest {
            url: "https://files.example.com/archive.tar.gz".to_string(),
            referrer: None,
            save_dir: "/downloads".to_string(),
            suggested_filename: Some("archive.tar.gz".to_string()),
            content_disposition: None,
            mime_type: Some("application/gzip".to_string()),
            total_bytes: Some(10_000),
            etag: None,
            last_modified: None,
            accept_ranges: true,
            expected_sha256: None,
        },
        1_000,
    );

    let retry_at = bridge
        .ux
        .fail_download(dl_id, "HTTP 503 Service Unavailable", true, 2_000)
        .expect("fail transient")
        .expect("retry scheduled");
    assert_eq!(retry_at, 3_500); // default base_backoff_ms = 1_500

    // Not due yet at 3_000ms.
    assert!(bridge.ux.poll_scheduled_retries(3_000).is_empty());
    // Due at 3_500ms -> automatically promoted.
    let promoted = bridge.ux.poll_scheduled_retries(3_500);
    assert_eq!(promoted.len(), 1);
    assert_eq!(promoted[0].0, dl_id);

    // Non-transient failure followed by manual retry and then cancel.
    assert_eq!(
        bridge
            .ux
            .fail_download(dl_id, "connection reset", false, 4_000)
            .expect("fail"),
        None
    );
    let _ = bridge.ux.retry_download(dl_id, 4_500).expect("manual retry");
    bridge.ux.cancel_download(dl_id, 5_000).expect("cancel");

    let filtered = bridge.ux.list_downloads(&DownloadFilter {
        query: Some("archive".to_string()),
        ..Default::default()
    });
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].state_label, "cancelled");
}

#[test]
fn i13_reader_mode_extraction_themes_and_typography_preferences() {
    let mut bridge = BrowserUxBridge::new();
    let (dom, _, _) = build_article_dom();

    assert!(bridge.ux.is_probably_readerable(&dom));
    {
        let rendered = bridge
            .ux
            .enter_reader_mode(&dom)
            .expect("reader mode extracted");
        assert!(rendered.document.text_content.contains("site-per-process isolation"));
        assert!(rendered.rendered_html.contains("data-reader-theme=\"light\""));
        assert!(!rendered.outline_headings.is_empty());
        assert!(rendered.reading_time().word_count >= 60);
    }
    assert!(bridge.ux.is_reader_mode_active());

    // Update theme, font family, and font size (with clamping).
    bridge.ux.set_reader_theme(ReaderTheme::Sepia);
    bridge.ux.set_reader_font_family(ReaderFontFamily::OpenDyslexic);
    let clamped_big = bridge.ux.adjust_reader_font_size(50);
    assert_eq!(clamped_big, 36);
    let clamped_small = bridge.ux.adjust_reader_font_size(-50);
    assert_eq!(clamped_small, 12);

    let updated = bridge
        .ux
        .active_reader_document()
        .expect("re-rendered reader doc");
    assert!(updated.rendered_html.contains("data-reader-theme=\"sepia\""));
    assert!(updated.generated_css.contains("#F6EFE2"));
    assert!(updated.generated_css.contains("OpenDyslexic"));

    bridge.ux.set_reader_preferences(ReaderPreferences {
        theme: ReaderTheme::AmoledBlack,
        font_size_px: 22,
        ..Default::default()
    });
    let amoled = bridge.ux.active_reader_document().expect("amoled doc");
    assert!(amoled.generated_css.contains("#000000"));

    bridge.ux.exit_reader_mode();
    assert!(!bridge.ux.is_reader_mode_active());
}

#[test]
fn i13_find_in_page_unicode_case_insensitive_navigation_and_staleness() {
    let mut bridge = BrowserUxBridge::new();
    let (mut dom, p1_txt, _) = build_article_dom();

    // Case-insensitive search for "nirvana" matches "Nirvana", "Nirvana", "NIRVANA".
    let status = bridge.ux.find_simple(&dom, None, "nirvana");
    assert_eq!(status.total_matches, 3);
    assert_eq!(status.active_index, Some(0));
    assert_eq!(status.active_ordinal, 1);
    assert!(!status.is_stale);

    // Unicode case-insensitive search for "café".
    let unicode_status = bridge.ux.find_simple(&dom, None, "café");
    assert_eq!(unicode_status.total_matches, 1);

    // Re-search "nirvana" and test next/prev wrap-around + jump_to.
    let _ = bridge.ux.find_in_page(&dom, None, FindQuery::literal("nirvana"));
    let (step1, _) = bridge.ux.find_next(Some(&dom), None).unwrap();
    assert_eq!(step1.active_index, 1);
    assert!(!step1.wrapped);

    let (step2, _) = bridge.ux.find_next(Some(&dom), None).unwrap();
    assert_eq!(step2.active_index, 2);

    let (step3, _) = bridge.ux.find_next(Some(&dom), None).unwrap();
    assert_eq!(step3.active_index, 0);
    assert!(step3.wrapped);

    let (step_prev, _) = bridge.ux.find_prev(Some(&dom), None).unwrap();
    assert_eq!(step_prev.active_index, 2);
    assert!(step_prev.wrapped);

    let jumped = bridge.ux.find_jump_to(1, Some(&dom), None).unwrap();
    assert_eq!(jumped.active_index, Some(1));

    // Mutate DOM -> session becomes stale -> refresh_find_if_stale updates matches.
    if let Some(node) = dom.get_node_mut(p1_txt)
        && let NodeData::Text(ref mut s) = node.data
    {
        *s = "Updated text without the keyword.".to_string();
    }
    let stale_view = bridge.ux.current_find_status(Some(&dom), None).unwrap();
    assert!(stale_view.is_stale);

    let refreshed = bridge.ux.refresh_find_if_stale(&dom, None).unwrap();
    assert!(!refreshed.is_stale);
    assert_eq!(refreshed.total_matches, 2);

    assert_eq!(bridge.ux.recent_find_queries()[0], "nirvana");
    bridge.ux.clear_find();
    assert!(bridge.ux.current_find_status(Some(&dom), None).is_none());
}

#[test]
fn i13_find_in_page_layout_highlight_rects_and_scrollbar_ticks() {
    let mut bridge = BrowserUxBridge::new();
    let (dom, p1_txt, p3_txt) = build_article_dom();
    let p1_text = match &dom.get_node(p1_txt).unwrap().data {
        NodeData::Text(s) => s.clone(),
        _ => panic!("expected text node"),
    };
    let p3_text = match &dom.get_node(p3_txt).unwrap().data {
        NodeData::Text(s) => s.clone(),
        _ => panic!("expected text node"),
    };
    let layout = build_layout_for_text_nodes(dom.root_id(), p1_txt, &p1_text, p3_txt, &p3_text);

    let status = bridge.ux.find_simple(&dom, Some(&layout), "nirvana");
    assert_eq!(status.total_matches, 3);
    assert_eq!(status.highlight_rects.len(), 2); // p1_txt and p3_txt have layout boxes
    assert_eq!(status.scrollbar_tick_positions.len(), 2);
    assert!(status.highlight_rects[0].is_active);
    assert!(!status.highlight_rects[1].is_active);
    assert!((status.scrollbar_tick_positions[0] - 0.12).abs() < 0.01);
    assert!((status.scrollbar_tick_positions[1] - 0.62).abs() < 0.01);

    let active_rect = bridge
        .ux
        .active_find_highlight_rect(Some(&dom), Some(&layout))
        .expect("active highlight rect");
    assert_eq!(active_rect.y, 120.0);
}

#[test]
fn unified_browser_ux_bridge_navigation_reset_tick_and_stats() {
    let mut bridge = BrowserUxBridge::new();
    let (dom, _, _) = build_article_dom();

    let t1 = bridge
        .isolation
        .open_tab("https://site-a.example.com", true, 1_000)
        .unwrap();
    let t2 = bridge
        .isolation
        .open_tab("https://site-b.example.org", false, 1_010)
        .unwrap();
    bridge
        .isolation
        .update_tab_cache_footprint(
            t2.tab_id,
            TabCacheFootprint {
                decoded_image_bytes: 2_048_000,
                ..Default::default()
            },
        )
        .unwrap();

    // Start a download, enter reader mode, start find-in-page, log console.
    let _dl = bridge.ux.start_download(
        DownloadRequest {
            url: "https://site-a.example.com/report.pdf".to_string(),
            referrer: None,
            save_dir: "/downloads".to_string(),
            suggested_filename: Some("report.pdf".to_string()),
            content_disposition: None,
            mime_type: Some("application/pdf".to_string()),
            total_bytes: Some(50_000),
            etag: None,
            last_modified: None,
            accept_ranges: true,
            expected_sha256: None,
        },
        1_100,
    );
    let _ = bridge.ux.enter_reader_mode(&dom).unwrap();
    let _ = bridge.ux.find_simple(&dom, None, "nirvana");
    let _ = bridge
        .devtools
        .log_console_text(ConsoleLevel::Log, "nav test", Vec::new());

    // Navigation reset clears DevTools logs, Reader Mode, and Find-in-Page,
    // while preserving active Downloads and Tab Isolation state.
    bridge.on_navigation_reset("https://site-a.example.com/page2", 2_000);
    bridge.on_title_changed("Page 2", 2_050);

    assert!(!bridge.ux.is_reader_mode_active());
    assert!(bridge.ux.current_find_status(Some(&dom), None).is_none());
    assert_eq!(bridge.devtools.stats().console_message_count, 0);
    assert_eq!(bridge.ux.downloads_stats().total_downloads, 1);
    assert_eq!(bridge.isolation.tab(t1.tab_id).unwrap().title, "Page 2");

    // Memory pressure freezes background tab t2 and logs audit event.
    let mp = bridge.handle_memory_pressure(MemoryPressureLevel::Critical, 3_000);
    assert_eq!(mp.frozen_actions.len(), 1);
    assert_eq!(mp.total_reclaimed_bytes, 2_048_000);

    // Periodic tick runs cleanly.
    let (_iso_tick, _retried) = bridge.tick(4_000);

    let stats = bridge.snapshot_stats();
    assert_eq!(stats.navigation_count, 1);
    assert_eq!(stats.current_url.as_deref(), Some("https://site-a.example.com/page2"));
    assert_eq!(stats.current_title.as_deref(), Some("Page 2"));
    assert_eq!(stats.isolation.frozen_tabs, 1);
    assert_eq!(stats.ux.downloads.total_downloads, 1);
    assert!(stats.audit_event_count >= 3);

    let stats_json = bridge.snapshot_stats_json();
    assert!(stats_json.get("devtools").is_some());
    assert!(stats_json.get("isolation").is_some());
    assert!(stats_json.get("ux").is_some());
    assert!(
        !bridge
            .audit_log()
            .events_by_category(UxAuditCategory::Navigation)
            .is_empty()
    );
}
