//! Integration tests for `nirvana_ipc` (Phase 15/15).
//!
//! Covers:
//! 1. `NIPC` CRC-32 framed binary protocol, `FrameStreamDecoder`, `TileRingBuffer`, and `IpcChannel` duplex messaging.
//! 2. `ProcessManager` site-isolation affinity, heartbeat timeout detection, and automatic Tab Crash Recovery with crash-loop backoff.
//! 3. `DownloadManager` HTTP `Range` resume, `Content-Disposition` filename sanitization & deduplication, speed/ETA, and SHA-256 verification.
//! 4. `ReaderModeExtractor` article extraction & `FindInPageEngine` Unicode search/cycling over `nirvana_dom::DomTree`.

use std::thread;
use std::time::Duration;

use nirvana_dom::DomTree;
use nirvana_ipc::downloads::{
    DownloadError, DownloadManager, DownloadRequest, DownloadState, ResumeResponseAction, sha256_hex,
};
use nirvana_ipc::isolation::{
    CrashLoopPolicy, IsolationError, IsolationMode, ProcessManager, ProcessManagerConfig,
    RecoveryDecision, SandboxCapabilities, SiteOrigin, TabProcessState, WatchdogConfig,
};
use nirvana_ipc::protocol::{
    BrowserToRenderer, ColorScheme, CrashDumpInfo, CrashSignal, DirtyRect, FindOptions,
    FrameFlags, FrameStreamDecoder, InputEvent, IpcEnvelope, Modifiers, MouseButton, PixelFormat,
    ProtocolError, RendererToBrowser, RequestId, TabId, TileRingBuffer, TileRingConfig,
    ViewportMetrics, create_browser_renderer_channel,
};
use nirvana_ipc::reader_find::{FindInPageEngine, FindQuery, ReaderConfig, ReaderModeExtractor};

// ============================================================================
// 1. NIPC Wire Protocol, TileRingBuffer & Duplex IpcChannel
// ============================================================================

#[test]
fn nipc_wire_protocol_encode_decode_stream_and_crc_resync() {
    let nav = BrowserToRenderer::Navigate {
        tab_id: TabId(7),
        url: "https://example.com/article?lang=en".to_string(),
        referrer: Some("https://search.example.org/".to_string()),
        reload: false,
        bypass_cache: true,
    };
    let input = BrowserToRenderer::InputEvent {
        tab_id: TabId(7),
        timestamp_ms: 1234,
        event: InputEvent::Tap {
            x: 120.5,
            y: 340.0,
            button: MouseButton::Left,
            click_count: 2,
            modifiers: Modifiers::CTRL.with(Modifiers::SHIFT),
        },
    };
    let find = BrowserToRenderer::FindInPage {
        request_id: RequestId(99),
        tab_id: TabId(7),
        query: "Nirvana".to_string(),
        options: FindOptions {
            case_sensitive: false,
            whole_word: true,
            wildcard: false,
            forward: true,
            wrap_around: true,
        },
    };
    let dark = BrowserToRenderer::SetDarkMode {
        tab_id: TabId(7),
        scheme: ColorScheme::Dark,
        force_invert_images: false,
    };

    let f1 = IpcEnvelope::new(1, FrameFlags::HIGH_PRIORITY, nav.clone())
        .encode_frame()
        .expect("encode nav");
    let f2 = IpcEnvelope::new(2, FrameFlags::REQUIRES_ACK, input.clone())
        .encode_frame()
        .expect("encode input");
    let f3 = IpcEnvelope::new(3, FrameFlags::NONE, find.clone())
        .encode_frame()
        .expect("encode find");
    let f4 = IpcEnvelope::new(4, FrameFlags::END_OF_STREAM, dark.clone())
        .encode_frame()
        .expect("encode dark");

    // Corrupt a payload byte inside f2 to verify CRC-32 failure + stream resync.
    let mut corrupted_f2 = f2.clone();
    let last = corrupted_f2.len() - 1;
    corrupted_f2[last] ^= 0xFF;

    let mut stream = Vec::new();
    stream.extend_from_slice(&f1);
    stream.extend_from_slice(&corrupted_f2);
    stream.extend_from_slice(b"GARBAGE_NOISE");
    stream.extend_from_slice(&f3);
    stream.extend_from_slice(&f4);

    let mut decoder = FrameStreamDecoder::new();
    // Feed in small irregular chunks to exercise partial header/payload buffering.
    for chunk in stream.chunks(7) {
        decoder.push_bytes(chunk);
    }

    let d1 = decoder
        .next_frame::<BrowserToRenderer>()
        .expect("f1 decode")
        .expect("f1 present");
    assert_eq!(d1.sequence_id, 1);
    assert!(d1.flags.contains(FrameFlags::HIGH_PRIORITY));
    assert_eq!(d1.message, nav);

    let err = decoder
        .next_frame::<BrowserToRenderer>()
        .expect_err("corrupted f2 must fail CRC-32");
    assert!(matches!(err, ProtocolError::ChecksumMismatch { .. }));

    // Next bytes are "GARBAGE_NOISE" -> BadMagic, then resync_to_magic recovers f3 and f4.
    let bad_magic = decoder
        .next_frame::<BrowserToRenderer>()
        .expect_err("garbage bytes must fail magic");
    assert!(matches!(bad_magic, ProtocolError::BadMagic(_)));
    assert!(decoder.resync_to_magic());
    assert_eq!(decoder.bytes_discarded_resync(), b"GARBAGE_NOISE".len() as u64);

    let d3 = decoder
        .next_frame::<BrowserToRenderer>()
        .expect("f3 decode")
        .expect("f3 present");
    assert_eq!(d3.message, find);

    let d4 = decoder
        .next_frame::<BrowserToRenderer>()
        .expect("f4 decode")
        .expect("f4 present");
    assert_eq!(d4.message, dark);
    assert!(decoder.next_frame::<BrowserToRenderer>().unwrap().is_none());
    assert_eq!(decoder.frames_decoded(), 3);
}

#[test]
fn tile_ring_buffer_and_duplex_ipc_channel_roundtrip() {
    let cfg = TileRingConfig {
        tile_width: 4,
        tile_height: 4,
        tiles_per_buffer: 4,
        format: PixelFormat::Rgba8888,
    };
    let ring = TileRingBuffer::new(cfg).expect("valid tile ring config");

    // Frame 1: write two 4x4 RGBA tiles at (0,0) and (4,0).
    ring.begin_back_frame();
    let tile_a = vec![0xAAu8; cfg.tile_byte_len()];
    let tile_b = vec![0x55u8; cfg.tile_byte_len()];
    let desc_a = ring.write_back_tile(10, 0, 0, 0, &tile_a).expect("write tile a");
    let desc_b = ring.write_back_tile(11, 1, 4, 0, &tile_b).expect("write tile b");
    let (gen1, committed_tiles, dirty) = ring.commit_back_buffer();

    assert_eq!(gen1, 1);
    assert_eq!(committed_tiles.len(), 2);
    assert_eq!(dirty, vec![DirtyRect::new(0, 0, 4, 4), DirtyRect::new(4, 0, 4, 4)]);
    assert_eq!(ring.read_front_tile(&desc_a).unwrap(), tile_a);
    assert_eq!(ring.read_front_tile(&desc_b).unwrap(), tile_b);

    let mut fb = vec![0u8; 8 * 4 * 4];
    let composited = ring
        .composite_front_to_framebuffer(8, 4, &mut fb)
        .expect("composite");
    assert_eq!(composited, 2);
    // Row 0: first 4 pixels (16 bytes) are 0xAA, next 4 pixels (16 bytes) are 0x55.
    assert!(fb[..16].iter().all(|&b| b == 0xAA));
    assert!(fb[16..32].iter().all(|&b| b == 0x55));

    // Duplex Browser <-> Renderer channel across threads.
    let (browser, renderer) = create_browser_renderer_channel(8);
    let handle = thread::spawn(move || {
        let env1 = renderer.recv().expect("recv resize");
        if let BrowserToRenderer::ResizeViewport { tab_id, metrics } = env1.message {
            assert_eq!(tab_id, TabId(1));
            assert_eq!(metrics.width, 1280);
            renderer
                .send(RendererToBrowser::FrameReady {
                    tab_id,
                    frame_id: nirvana_ipc::protocol::FrameId(1),
                    generation: gen1,
                    viewport_width: metrics.width,
                    viewport_height: metrics.height,
                    scroll_x: 0.0,
                    scroll_y: 0.0,
                    tiles: committed_tiles,
                    dirty_rects: dirty,
                    render_time_us: 1500,
                })
                .expect("send FrameReady");
        } else {
            panic!("unexpected first message");
        }

        let env2 = renderer.recv().expect("recv ping");
        if let BrowserToRenderer::Ping { nonce, sent_at_ms } = env2.message {
            renderer
                .send(RendererToBrowser::Pong {
                    nonce,
                    echoed_sent_at_ms: sent_at_ms,
                    responder_uptime_ms: 42,
                    heap_used_bytes: 4_194_304,
                })
                .expect("send Pong");
        } else {
            panic!("unexpected second message");
        }

        let env3 = renderer.recv().expect("recv shutdown");
        assert!(matches!(env3.message, BrowserToRenderer::Shutdown { .. }));
    });

    browser
        .send(BrowserToRenderer::ResizeViewport {
            tab_id: TabId(1),
            metrics: ViewportMetrics {
                width: 1280,
                height: 720,
                device_scale_factor: 1.0,
                safe_area_insets: [0.0; 4],
                zoom_level: 1.0,
            },
        })
        .expect("send resize");

    let frame_msg = browser
        .recv_timeout(Duration::from_secs(2))
        .expect("recv FrameReady");
    assert!(matches!(
        frame_msg.message,
        RendererToBrowser::FrameReady { generation: 1, .. }
    ));

    browser
        .send(BrowserToRenderer::Ping {
            nonce: 42,
            sent_at_ms: 1000,
        })
        .expect("send ping");
    let pong_msg = browser
        .recv_timeout(Duration::from_secs(2))
        .expect("recv Pong");
    assert!(matches!(
        pong_msg.message,
        RendererToBrowser::Pong {
            nonce: 42,
            heap_used_bytes: 4_194_304,
            ..
        }
    ));

    browser
        .send(BrowserToRenderer::Shutdown {
            graceful_timeout_ms: 500,
            reason: "test_complete".to_string(),
        })
        .expect("send shutdown");
    handle.join().expect("renderer thread join");

    let stats = browser.stats();
    assert_eq!(stats.frames_sent, 3);
    assert_eq!(stats.frames_received, 2);
    assert_eq!(stats.checksum_errors, 0);
}

// ============================================================================
// 2. ProcessManager Site Isolation, Heartbeat Watchdog & Crash Recovery
// ============================================================================

#[test]
fn process_manager_site_isolation_affinity_and_capabilities() {
    let mut pm = ProcessManager::new(ProcessManagerConfig {
        isolation_mode: IsolationMode::SitePerProcess,
        ..Default::default()
    });

    // Two subdomains sharing eTLD+1 (`example.co.uk`) must share a renderer process.
    let tab1 = pm.open_tab("https://app.example.co.uk/home", 100).unwrap();
    pm.mark_process_ready(tab1.process_id, 110).unwrap();

    let tab2 = pm.open_tab("https://cdn.example.co.uk/assets", 120).unwrap();
    assert_eq!(tab1.process_id, tab2.process_id);
    assert_eq!(tab1.site_instance_id, tab2.site_instance_id);
    assert!(tab2.spawned_renderer_endpoint.is_none());

    // Cross-site navigation on tab1 must swap to a new process.
    let swapped = pm
        .navigate_tab(tab1.tab_id, "https://bank.other.org/login", 200)
        .unwrap();
    assert!(swapped.swapped_process);
    assert_ne!(swapped.process_id, tab1.process_id);
    assert_ne!(swapped.site_instance_id, tab1.site_instance_id);

    // Privileged nirvana:// page gets PRIVILEGED_INTERNAL capability.
    let settings_tab = pm.open_tab("nirvana://settings", 300).unwrap();
    let settings_proc = pm.process(settings_tab.process_id).unwrap();
    assert!(
        settings_proc
            .capabilities
            .contains(SandboxCapabilities::PRIVILEGED_INTERNAL)
    );

    // Two opaque data: URLs must be isolated from each other and use opaque_sandbox().
    let data1 = pm.open_tab("data:text/html,<h1>A</h1>", 310).unwrap();
    let data2 = pm.open_tab("data:text/html,<h1>B</h1>", 320).unwrap();
    assert_ne!(data1.process_id, data2.process_id);
    assert_eq!(
        pm.process(data1.process_id).unwrap().capabilities,
        SandboxCapabilities::opaque_sandbox()
    );
    assert!(SiteOrigin::from_url("data:text/html,hi", 1).is_opaque());
    assert!(SiteOrigin::from_url("nirvana://history", 1).is_internal());
}

#[test]
fn process_manager_watchdog_timeout_crash_recovery_and_backoff_quarantine() {
    let cfg = ProcessManagerConfig {
        isolation_mode: IsolationMode::SitePerProcess,
        watchdog: WatchdogConfig {
            heartbeat_interval_ms: 1_000,
            unresponsive_threshold_ms: 2_500,
            kill_timeout_ms: 5_000,
            spawn_timeout_ms: 3_000,
        },
        crash_loop_policy: CrashLoopPolicy {
            window_ms: 60_000,
            max_crashes_in_window: 2,
            base_backoff_ms: 500,
            max_backoff_ms: 4_000,
            stability_reset_ms: 30_000,
        },
        ..Default::default()
    };
    let mut pm = ProcessManager::new(cfg);

    let tab = pm.open_tab("https://docs.nirvana.dev/guide", 0).unwrap();
    let pid1 = tab.process_id;
    pm.mark_process_ready(pid1, 50).unwrap();

    // Save history, scroll offset, zoom, and form drafts (password must be redacted).
    pm.navigate_tab(tab.tab_id, "https://docs.nirvana.dev/guide/ipc", 100)
        .unwrap();
    pm.update_tab_view_state(tab.tab_id, Some("IPC Guide".into()), 12.0, 480.0, 1.25)
        .unwrap();
    pm.record_form_draft(tab.tab_id, "#comment", "comment", "hello world", false)
        .unwrap();
    pm.record_form_draft(tab.tab_id, "#secret", "password", "super-secret", true)
        .unwrap();

    // Healthy Ping/Pong cycle at t=1_000 -> t=1_050.
    let tick1 = pm.tick(1_000);
    assert_eq!(tick1.pings_sent.len(), 1);
    let nonce = tick1.pings_sent[0].1;
    assert!(pm.handle_pong(pid1, nonce, 10_000_000, 1_050).unwrap());
    assert_eq!(pm.process(pid1).unwrap().state, TabProcessState::Running);

    // Silence until t=3_600 (3600 - 1050 = 2550ms >= 2500ms) -> Unresponsive.
    let tick2 = pm.tick(3_600);
    assert!(tick2.newly_unresponsive.contains(&pid1));
    assert_eq!(pm.process(pid1).unwrap().state, TabProcessState::Unresponsive);

    // Silence until t=6_100 (6100 - 1050 = 5050ms >= 5000ms) -> WatchdogTimeout crash + scheduled restart.
    let tick3 = pm.tick(6_100);
    assert!(tick3.watchdog_killed.contains(&pid1));
    assert_eq!(pm.process(pid1).unwrap().state, TabProcessState::Crashed);

    // First crash backoff = base_backoff_ms (500ms) -> due at 6_600.
    let rec_tick = pm.tick(6_600);
    assert_eq!(rec_tick.recovered_tabs.len(), 1);
    let outcome = &rec_tick.recovered_tabs[0];
    assert_eq!(outcome.tab_id, tab.tab_id);
    assert_ne!(outcome.new_process_id, pid1);
    assert_eq!(
        (
            outcome.restored_snapshot.scroll_x,
            outcome.restored_snapshot.scroll_y
        ),
        (12.0, 480.0)
    );
    assert_eq!(outcome.restored_snapshot.zoom_level, 1.25);
    assert_eq!(outcome.restored_snapshot.history_stack.len(), 2);
    assert_eq!(outcome.restored_snapshot.form_drafts.len(), 2);

    let tab_rec = pm.tab(tab.tab_id).unwrap();
    assert_eq!(tab_rec.form_drafts["#comment"].value, "hello world");
    assert!(!tab_rec.form_drafts["#comment"].redacted);
    assert!(tab_rec.form_drafts["#secret"].redacted);
    assert!(tab_rec.form_drafts["#secret"].value.is_empty());

    // Trigger 2 more rapid crashes to hit max_crashes_in_window (3) -> SadTabQuarantine.
    let pid2 = outcome.new_process_id;
    pm.mark_process_ready(pid2, 6_610).unwrap();
    let d2 = pm
        .record_crash(
            CrashDumpInfo {
                process_id: pid2,
                tab_id: tab.tab_id,
                signal: CrashSignal::Segfault,
                message: "segfault #2".into(),
                url: "https://docs.nirvana.dev/guide/ipc".into(),
                backtrace: vec![],
                memory_rss_bytes: 0,
                uptime_ms: 100,
            },
            7_000,
        )
        .unwrap();
    // 2nd crash backoff = 500 * 2 = 1000ms -> restart at 8_000.
    assert!(matches!(
        d2[0].1,
        RecoveryDecision::ScheduleRestart {
            backoff_ms: 1_000,
            restart_at_ms: 8_000,
            ..
        }
    ));
    let r2 = pm.tick(8_000);
    let pid3 = r2.recovered_tabs[0].new_process_id;
    pm.mark_process_ready(pid3, 8_010).unwrap();

    let d3 = pm
        .record_crash(
            CrashDumpInfo {
                process_id: pid3,
                tab_id: tab.tab_id,
                signal: CrashSignal::Panic,
                message: "panic #3".into(),
                url: "https://docs.nirvana.dev/guide/ipc".into(),
                backtrace: vec![],
                memory_rss_bytes: 0,
                uptime_ms: 100,
            },
            8_500,
        )
        .unwrap();
    assert!(matches!(d3[0].1, RecoveryDecision::SadTabQuarantine { .. }));
    assert!(pm.tab(tab.tab_id).unwrap().is_quarantined);

    // Manual reload clears quarantine and spawns a fresh process.
    let (manual_outcome, _) = pm.manual_reload_quarantined_tab(tab.tab_id, 9_000).unwrap();
    assert!(!pm.tab(tab.tab_id).unwrap().is_quarantined);
    assert_ne!(manual_outcome.new_process_id, pid3);
    assert!(matches!(
        pm.manual_reload_quarantined_tab(tab.tab_id, 9_100),
        Err(IsolationError::TabNotQuarantined(_))
    ));
}

// ============================================================================
// 3. DownloadManager Range Resume, Sanitization, Deduplication, Speed/ETA & SHA-256
// ============================================================================

#[test]
fn download_manager_range_resume_sanitization_dedup_speed_eta_and_sha256() {
    let mut dm = DownloadManager::new(2);
    dm.register_existing_filename("report.pdf");

    let payload = b"NirvanaBrowserEngine-Download-Payload-0123456789ABCDEF";
    let expected_hash = sha256_hex(payload);

    // 1. Path traversal + Content-Disposition sanitization + deduplication ("report (1).pdf").
    let id1 = dm.enqueue(
        DownloadRequest {
            url: "https://cdn.example.com/files/ignored.bin".into(),
            referrer: None,
            save_dir: "/downloads".into(),
            content_disposition: Some("attachment; filename=\"../../report.pdf\"".into()),
            suggested_filename: None,
            mime_type: Some("application/pdf".into()),
            total_bytes: Some(payload.len() as u64),
            etag: Some("\"v1-etag\"".into()),
            last_modified: None,
            accept_ranges: true,
            expected_sha256: Some(expected_hash.clone()),
        },
        1_000,
    );

    let item1 = dm.get(id1).unwrap();
    assert_eq!(item1.filename, "report (1).pdf");
    assert_eq!(item1.final_path, "/downloads/report (1).pdf");
    assert_eq!(item1.state, DownloadState::InProgress);
    assert!(!item1.is_dangerous_type);

    // Dangerous executable filename flagging.
    let id_danger = dm.enqueue(
        DownloadRequest {
            url: "https://example.com/setup.exe".into(),
            referrer: None,
            save_dir: "/downloads".into(),
            content_disposition: None,
            suggested_filename: None,
            mime_type: None,
            total_bytes: Some(10),
            etag: None,
            last_modified: None,
            accept_ranges: false,
            expected_sha256: None,
        },
        1_000,
    );
    assert!(dm.get(id_danger).unwrap().is_dangerous_type);
    dm.cancel(id_danger, 1_050).unwrap();

    // 2. Receive first half, pause, resume with HTTP Range headers, 206 Partial Content.
    let mid = payload.len() / 2;
    dm.receive_chunk(id1, &payload[..mid], 1_500).unwrap();
    assert!(dm.get(id1).unwrap().speed_bps() > 0.0);
    assert!(dm.get(id1).unwrap().eta_seconds().is_some());

    dm.pause(id1, 1_600).unwrap();
    assert_eq!(dm.get(id1).unwrap().state, DownloadState::Paused);

    let headers = dm.resume(id1, 2_000).unwrap();
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "Range" && v == &format!("bytes={}-", mid))
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "If-Range" && v == "\"v1-etag\"")
    );

    let cr = format!("bytes {}-{}/{}", mid, payload.len() - 1, payload.len());
    let action = dm
        .apply_resume_response(id1, 206, Some(&cr), 2_050)
        .unwrap();
    assert_eq!(action, ResumeResponseAction::AppendFromOffset(mid as u64));

    dm.receive_chunk(id1, &payload[mid..], 2_500).unwrap();
    let final_hash = dm.complete(id1, 2_600).unwrap();
    assert_eq!(final_hash, expected_hash);
    assert_eq!(dm.get(id1).unwrap().state, DownloadState::Completed);

    // 3. SHA-256 mismatch failure.
    let id_bad = dm.enqueue(
        DownloadRequest {
            url: "https://example.com/archive.tar.gz".into(),
            referrer: None,
            save_dir: "/downloads".into(),
            content_disposition: None,
            suggested_filename: Some("archive.tar.gz".into()),
            mime_type: Some("application/gzip".into()),
            total_bytes: Some(5),
            etag: None,
            last_modified: None,
            accept_ranges: false,
            expected_sha256: Some("0".repeat(64)),
        },
        3_000,
    );
    dm.receive_chunk(id_bad, b"hello", 3_100).unwrap();
    let err = dm.complete(id_bad, 3_200).unwrap_err();
    assert!(matches!(err, DownloadError::IntegrityMismatch { .. }));
    assert!(matches!(
        dm.get(id_bad).unwrap().state,
        DownloadState::Failed(_)
    ));

    // 4. CRC-32 protected binary persistence roundtrip.
    let blob = dm.serialize_binary();
    let restored = DownloadManager::deserialize_binary(&blob).expect("deserialize NDLM");
    assert_eq!(restored.get(id1).unwrap().filename, "report (1).pdf");
    assert_eq!(restored.get(id1).unwrap().state, DownloadState::Completed);
}

// ============================================================================
// 4. ReaderModeExtractor & FindInPageEngine over nirvana_dom::DomTree
// ============================================================================

fn build_article_dom() -> DomTree {
    let mut dom = DomTree::new();
    let root = dom.root_id();

    let html = dom.create_element("html");
    let head = dom.create_element("head");
    let title = dom.create_element("title");
    let title_text = dom.create_text("Sovereign Rendering Engines | Nirvana Blog");
    let meta_author = dom.create_element("meta");
    let _ = dom.set_attribute(meta_author, "name", "author");
    let _ = dom.set_attribute(meta_author, "content", "Ada Lovelace");
    let meta_site = dom.create_element("meta");
    let _ = dom.set_attribute(meta_site, "property", "og:site_name");
    let _ = dom.set_attribute(meta_site, "content", "Nirvana Engineering");

    let body = dom.create_element("body");

    // Navigation clutter (should be stripped by ReaderModeExtractor)
    let nav = dom.create_element("nav");
    let _ = dom.set_attribute(nav, "class", "navbar");
    let nav_link = dom.create_element("a");
    let _ = dom.set_attribute(nav_link, "href", "/");
    let nav_text = dom.create_text("Home | Docs | Pricing | Login");
    let _ = dom.append_child(nav_link, nav_text);
    let _ = dom.append_child(nav, nav_link);

    // Main article
    let article = dom.create_element("article");
    let _ = dom.set_attribute(article, "class", "post-content");

    let h1 = dom.create_element("h1");
    let h1_text = dom.create_text("Building a Zero-Unsafe Browser Engine");
    let _ = dom.append_child(h1, h1_text);

    let p1 = dom.create_element("p");
    let p1_pre = dom.create_text("Modern ");
    let b_nir = dom.create_element("b");
    let b_nir_text = dom.create_text("Nir");
    let _ = dom.append_child(b_nir, b_nir_text);
    let p1_post = dom.create_text(
        "vana isolates every origin in its own sandboxed process, ensuring that a renderer crash never compromises the browser UI or neighboring tabs. Café-grade reliability requires deterministic IPC.",
    );
    let _ = dom.append_child(p1, p1_pre);
    let _ = dom.append_child(p1, b_nir);
    let _ = dom.append_child(p1, p1_post);

    let p2 = dom.create_element("p");
    let p2_text = dom.create_text(
        "Furthermore, the naïve approach of sharing a single heap across tabs fails under adversarial workloads. By enforcing CRC-32 framed binary channels and double-buffered tile rings, Nirvana achieves smooth compositing.",
    );
    let _ = dom.append_child(p2, p2_text);

    let img = dom.create_element("img");
    let _ = dom.set_attribute(img, "src", "https://nirvana.dev/arch.png");
    let _ = dom.set_attribute(img, "alt", "Process Architecture");

    let _ = dom.append_child(article, h1);
    let _ = dom.append_child(article, p1);
    let _ = dom.append_child(article, p2);
    let _ = dom.append_child(article, img);

    // Footer clutter
    let footer = dom.create_element("footer");
    let _ = dom.set_attribute(footer, "class", "site-footer");
    let footer_text = dom.create_text("Copyright 2026 Nirvana");
    let _ = dom.append_child(footer, footer_text);

    let _ = dom.append_child(title, title_text);
    let _ = dom.append_child(head, title);
    let _ = dom.append_child(head, meta_author);
    let _ = dom.append_child(head, meta_site);

    let _ = dom.append_child(body, nav);
    let _ = dom.append_child(body, article);
    let _ = dom.append_child(body, footer);

    let _ = dom.append_child(html, head);
    let _ = dom.append_child(html, body);
    let _ = dom.append_child(root, html);

    dom
}

#[test]
fn reader_mode_and_find_in_page_unicode_cross_node_and_cycling() {
    let mut dom = build_article_dom();

    // Reader Mode extraction
    let extractor = ReaderModeExtractor::new(ReaderConfig::default());
    assert!(extractor.is_probably_readerable(&dom));

    let doc = extractor.extract(&dom).expect("should extract article");
    assert_eq!(doc.byline.as_deref(), Some("Ada Lovelace"));
    assert_eq!(doc.site_name.as_deref(), Some("Nirvana Engineering"));
    assert_eq!(doc.paragraph_count, 2);
    assert_eq!(doc.images.len(), 1);
    assert_eq!(doc.images[0].src, "https://nirvana.dev/arch.png");
    assert!(doc.text_content.contains("deterministic IPC"));
    assert!(!doc.text_content.contains("Pricing | Login"));
    assert!(doc.reading_time.word_count > 30);

    // Find-in-Page: cross-node inline match ("Nirvana" split across <b>Nir</b> + "vana", plus 2nd occurrence)
    let engine = FindInPageEngine::new();
    let mut session = engine.search(&dom, FindQuery::literal("nirvana"));
    assert_eq!(session.total_matches(), 3); // title is in <head> (skipped), 2 in article + 1 in footer = 3
    assert_eq!(session.active_index, Some(0));
    assert_eq!(session.matches[0].spans.len(), 2); // cross-node <b>Nir</b> + "vana"

    let s1 = session.find_next();
    assert_eq!(s1.active_index, 1);
    assert!(!s1.wrapped);

    let s2 = session.find_next();
    assert_eq!(s2.active_index, 2);
    assert!(!s2.wrapped);

    let s3 = session.find_next();
    assert_eq!(s3.active_index, 0);
    assert!(s3.wrapped);

    let prev = session.find_prev();
    assert_eq!(prev.active_index, 2);
    assert!(prev.wrapped);

    // Unicode case-insensitive search ("café" matches "Café", "NAÏVE" matches "naïve")
    let cafe_session = engine.search(&dom, FindQuery::literal("café"));
    assert_eq!(cafe_session.total_matches(), 1);
    assert_eq!(cafe_session.matches[0].matched_text, "Café");

    let naive_session = engine.search(&dom, FindQuery::literal("NAÏVE"));
    assert_eq!(naive_session.total_matches(), 1);
    assert_eq!(naive_session.matches[0].matched_text, "naïve");

    // Mutating the DOM marks existing FindSession stale.
    assert!(!session.is_stale(&dom));
    let extra = dom.create_text("extra");
    let _ = dom.append_child(dom.root_id(), extra);
    assert!(session.is_stale(&dom));
}
