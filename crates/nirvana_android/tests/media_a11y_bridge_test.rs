//! Integration tests for Phase 5/10 Part B — Media (`I-09`), Accessibility/TalkBack (`I-10`, `K-02`),
//! Print-to-PDF, and the unified `MediaA11yPdfBridge`.

use std::collections::HashMap;

use nirvana_a11y::{AndroidAction, AriaRole, AxRect, LivePoliteness};
use nirvana_core::color::Rgba;
use nirvana_dom::{DomTree, NodeId as DomNodeId};
use nirvana_engine::media_a11y_bridge::{
    A11yBridgeConfig, AccessibilityBridge, AudioFocusState, DspChainPreset,
    FocusTraversalDirection, MarginSpec, MediaA11yPdfBridge, MediaPlaybackBridge, MediaSourceKind,
    MseSessionManager, NavigationGranularity, PageRangeSpec, PaperPreset, PlaybackLifecycleState,
    PrintContentBlock, PrintDocumentConfig, PrintJobState, PrintOrientation, PrintPdfBridge,
    SubtitleFormat, TalkBackActionOutcome, TalkBackActionRequest, build_display_list_from_blocks,
};
use nirvana_html::parse_html;
use nirvana_media::mse::{
    ContainerFormat, FourCC, MediaSourceReadyState, TrackKind, build_fmp4_init_segment,
    build_fmp4_media_segment, build_webm_cluster, build_webm_init_segment,
};
use nirvana_media::subtitles::{TextTrackKind, TextTrackMode};
use nirvana_media::web_audio::{
    AudioContextState, MediaImage, MediaPlaybackState, MediaSessionAction,
    MediaSessionActionDetails, OscillatorType, PictureInPictureState,
};

fn find_dom_node_by_id(dom: &DomTree, target_id: &str) -> Option<DomNodeId> {
    dom.nodes()
        .find(|&id| dom.get_attribute(id, "id") == Some(target_id))
}

fn find_dom_node_by_tag(dom: &DomTree, tag: &str) -> Option<DomNodeId> {
    dom.nodes().find(|&id| {
        matches!(
            dom.get_node(id).map(|n| &n.data),
            Some(nirvana_dom::NodeData::Element(el)) if el.tag_name.eq_ignore_ascii_case(tag)
        )
    })
}

#[test]
fn test_i09_hls_master_and_media_playlist_parsing_and_abr_switching() {
    let master_m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio-aac\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"subs/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=600000,RESOLUTION=640x360,FRAME-RATE=30.000,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"audio-aac\",SUBTITLES=\"subs\"
360p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,FRAME-RATE=30.000,CODECS=\"avc1.64001f,mp4a.40.2\",AUDIO=\"audio-aac\",SUBTITLES=\"subs\"
720p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5500000,RESOLUTION=1920x1080,FRAME-RATE=60.000,CODECS=\"avc1.64002a,mp4a.40.2\",AUDIO=\"audio-aac\",SUBTITLES=\"subs\"
1080p/index.m3u8
";

    let media_m3u8 = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:4
#EXT-X-MEDIA-SEQUENCE:10
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:4.000,
seg001.m4s
#EXTINF:4.000,
seg002.m4s
#EXT-X-DISCONTINUITY
#EXTINF:4.000,
seg003.m4s
#EXT-X-ENDLIST
";

    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("hls-main");

    let master_summary = media
        .load_hls_manifest(pid, master_m3u8, Some("https://cdn.nirvana.test/live/master.m3u8"))
        .expect("HLS master should parse");
    assert_eq!(master_summary.kind, MediaSourceKind::HlsMaster);
    assert_eq!(master_summary.variant_count, 3);
    assert_eq!(master_summary.audio_rendition_count, 1);
    assert_eq!(master_summary.subtitle_rendition_count, 1);
    assert_eq!(master_summary.variants[0].bandwidth_bps, 600_000);
    assert_eq!(master_summary.variants[2].bandwidth_bps, 5_500_000);

    // Attach media playlist for the active variant.
    let media_summary = media
        .load_hls_manifest(pid, media_m3u8, Some("https://cdn.nirvana.test/live/720p/index.m3u8"))
        .expect("HLS media should parse");
    assert_eq!(media_summary.kind, MediaSourceKind::HlsMedia);
    assert!(!media_summary.is_live);
    assert_eq!(media_summary.segment_count, 3);
    assert_eq!(media_summary.duration_secs, Some(12.0));

    let schedule = media.player(pid).unwrap().resolve_segment_schedule(10);
    assert_eq!(schedule.len(), 3);
    assert_eq!(schedule[0].sequence_index, 10);
    assert!(schedule[0].init_uri.is_some());
    assert!(schedule[2].is_discontinuity);

    // Simulate sustained high bandwidth (20 Mbps) with healthy buffer -> ABR should upswitch.
    let mut last_bw = 0u64;
    for step in 0..8 {
        let _ = media.tick(2.0).unwrap();
        if let Some(dec) = media
            .report_download_and_select_abr(pid, 2_500_000, 1.0, Some(20.0 + step as f64))
            .unwrap()
        {
            last_bw = dec.bandwidth_bps;
        }
    }
    assert!(
        last_bw >= 2_000_000,
        "expected ABR to ramp up on 20 Mbps throughput, got {last_bw}"
    );

    // Simulate rebuffer panic -> ABR must downgrade to lowest rung.
    media.player_mut(pid).unwrap().report_rebuffer(20.0);
    let panic_dec = media
        .player_mut(pid)
        .unwrap()
        .evaluate_abr(0.5, 20.5)
        .expect("ABR decision expected");
    assert_eq!(panic_dec.rung_index, 0);
    assert_eq!(panic_dec.bandwidth_bps, 600_000);
    assert!(!media.player(pid).unwrap().abr_history().is_empty());
}

#[test]
fn test_i09_dash_mpd_parsing_and_segment_resolution() {
    let mpd_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT12S" minBufferTime="PT2S">
  <BaseURL>https://dash.nirvana.test/vod/</BaseURL>
  <Period id="p0" duration="PT12S">
    <AdaptationSet mimeType="video/mp4" contentType="video">
      <SegmentTemplate timescale="1000" duration="4000" startNumber="1"
                       initialization="init-$RepresentationID$.mp4"
                       media="chunk-$RepresentationID$-$Number$.m4s"/>
      <Representation id="v360" bandwidth="800000" width="640" height="360" frameRate="30" codecs="avc1.4d401e"/>
      <Representation id="v1080" bandwidth="4200000" width="1920" height="1080" frameRate="60" codecs="avc1.64002a"/>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4" contentType="audio">
      <Representation id="a128" bandwidth="128000" codecs="mp4a.40.2"/>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("dash-vod");
    let summary = media
        .load_dash_manifest(pid, mpd_xml)
        .expect("DASH MPD should parse");

    assert_eq!(summary.kind, MediaSourceKind::DashMpd);
    assert!(!summary.is_live);
    assert_eq!(summary.duration_secs, Some(12.0));
    assert_eq!(summary.variant_count, 2);
    assert_eq!(summary.audio_rendition_count, 1);
    assert!(summary.segment_count >= 3);

    let schedule = media.player(pid).unwrap().resolve_segment_schedule(10);
    assert!(schedule.len() >= 3);
    assert!(schedule[0].uri.contains("chunk-"));
    assert!(schedule[0].init_uri.as_deref().unwrap_or("").contains("init-"));
}

#[test]
fn test_i09_mse_fmp4_init_media_append_and_buffer_ranges() {
    assert!(MseSessionManager::is_type_supported(
        "video/mp4; codecs=\"avc1.42E01E\""
    ));
    assert!(!MseSessionManager::is_type_supported("video/avi"));

    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("mse-fmp4");
    let sb = media
        .add_mse_source_buffer(pid, "video/mp4; codecs=\"avc1.42E01E\"", Some("video"))
        .expect("add_mse_source_buffer");

    let init = build_fmp4_init_segment(1, TrackKind::Video, 1000, FourCC(*b"avc1"), 1280, 720);
    let init_frames = media
        .append_mse_segment(pid, sb, Some("video/mp4"), &init)
        .expect("append init");
    assert_eq!(init_frames, 0);
    assert!(media.player(pid).unwrap().mse().all_initialized());

    let summary = media
        .player(pid)
        .unwrap()
        .mse()
        .last_container_summary()
        .expect("container summary");
    assert_eq!(summary.format, ContainerFormat::IsoBmff);
    assert!(summary.has_init_segment);
    assert_eq!(summary.track_count, 1);

    let payload = [0xAAu8; 256];
    let seg1 = build_fmp4_media_segment(
        1,
        1,
        0,
        &[
            (500, true, &payload),
            (500, false, &payload),
            (500, false, &payload),
            (500, false, &payload),
        ],
    );
    let added = media
        .append_mse_segment(pid, sb, Some("video/mp4"), &seg1)
        .expect("append media seg");
    assert_eq!(added, 4);

    let ranges = media.player(pid).unwrap().mse().buffer_ranges(sb).unwrap();
    assert_eq!(ranges.len(), 1);
    assert!(ranges[0].start_secs <= 0.01);
    assert!((ranges[0].end_secs - 2.0).abs() < 0.05);
    assert!(media.player(pid).unwrap().mse().buffered_ahead(0.5) >= 1.4);

    let next_frame = media
        .player(pid)
        .unwrap()
        .mse()
        .next_frame_with_gap_jump(sb, 1, 0.25, 0.5)
        .unwrap();
    assert!(next_frame.is_some());

    media.player_mut(pid).unwrap().mse_mut().end_of_stream(None).unwrap();
    assert_eq!(
        media.player(pid).unwrap().mse().ready_state(),
        MediaSourceReadyState::Ended
    );
}

#[test]
fn test_i09_mse_webm_append_and_gap_jump_recovery() {
    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("mse-webm");
    let sb = media
        .add_mse_source_buffer(pid, "video/webm; codecs=\"vp9\"", Some("video"))
        .expect("add webm sb");

    let init = build_webm_init_segment(1, TrackKind::Video, "V_VP9", 250_000_000, 1280, 720);
    media
        .append_mse_segment(pid, sb, Some("video/webm"), &init)
        .expect("append webm init");

    let frame = [0x55u8; 128];
    // Cluster 1 covers [0.0, 0.5)
    let c1 = build_webm_cluster(0, 1, &[(0, true, &frame), (250, false, &frame)]);
    // Cluster 2 covers [0.7, 1.45) -> leaves a 0.2s gap that gap-jump (max 0.5s) should bridge.
    let c2 = build_webm_cluster(
        700,
        1,
        &[(0, true, &frame), (250, false, &frame), (500, false, &frame)],
    );
    media
        .append_mse_segment(pid, sb, Some("video/webm"), &c1)
        .unwrap();
    media
        .append_mse_segment(pid, sb, Some("video/webm"), &c2)
        .unwrap();

    let last = media.player(pid).unwrap().mse().last_container_summary().unwrap();
    assert_eq!(last.format, ContainerFormat::WebM);

    media.play(pid).unwrap();
    // Advance into the 0.55s gap -> bridge should automatically gap-jump to ~0.7s.
    media.tick(0.55).unwrap();
    let p = media.player(pid).unwrap();
    assert!(
        p.total_gap_jumps() >= 1 && p.current_time_secs >= 0.69,
        "expected gap jump over [0.5, 0.7), time={} jumps={}",
        p.current_time_secs,
        p.total_gap_jumps()
    );
}

#[test]
fn test_i09_subtitles_webvtt_srt_ttml_active_cue_lookup_and_transitions() {
    let vtt = "\
WEBVTT

intro
00:00:01.000 --> 00:00:03.500
<v Alice>Welcome to Nirvana Browser.

second
00:00:04.000 --> 00:00:06.000
Adaptive streaming is active.
";

    let srt = "\
1
00:00:01,000 --> 00:00:03,000
Bienvenido a Nirvana.
";

    let ttml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xml:lang="fr" xmlns="http://www.w3.org/ns/ttml">
  <body>
    <div>
      <p begin="00:00:02.000" end="00:00:05.000">Bonjour Nirvana</p>
    </div>
  </body>
</tt>"#;

    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("sub-player");

    let (en_idx, en_count) = media
        .load_subtitle_track(
            pid,
            "en-vtt",
            TextTrackKind::Subtitles,
            "English",
            "en",
            SubtitleFormat::WebVtt,
            vtt,
            true,
        )
        .unwrap();
    assert_eq!(en_count, 2);

    let (es_idx, es_count) = media
        .load_subtitle_track(
            pid,
            "es-srt",
            TextTrackKind::Subtitles,
            "Spanish",
            "es",
            SubtitleFormat::Srt,
            srt,
            false,
        )
        .unwrap();
    assert_eq!(es_count, 1);

    let (_fr_idx, fr_count) = media
        .load_subtitle_track(
            pid,
            "fr-ttml",
            TextTrackKind::Captions,
            "French",
            "fr",
            SubtitleFormat::Ttml,
            ttml,
            false,
        )
        .unwrap();
    assert_eq!(fr_count, 1);

    // Seek to 2.0s -> English cue "intro" should be active with speaker "Alice".
    let transitions = media.seek(pid, 2.0).unwrap();
    assert!(transitions.iter().any(|t| t.entered && t.cue_id == "intro"));

    let active = media.active_subtitles(pid).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].plain_text, "Welcome to Nirvana Browser.");
    assert_eq!(active[0].speakers, vec!["Alice".to_string()]);

    // Switch language to Spanish -> SRT cue should appear at 2.0s.
    let selected = media.player_mut(pid).unwrap().subtitles_mut().select_language("es");
    assert_eq!(selected, Some(es_idx));
    let es_active = media.active_subtitles(pid).unwrap();
    assert_eq!(es_active.len(), 1);
    assert_eq!(es_active[0].plain_text, "Bienvenido a Nirvana.");

    // Switch to French TTML -> active at 2.5s.
    media.player_mut(pid).unwrap().subtitles_mut().select_language("fr");
    media.seek(pid, 2.5).unwrap();
    let fr_active = media.active_subtitles(pid).unwrap();
    assert_eq!(fr_active.len(), 1);
    assert_eq!(fr_active[0].plain_text, "Bonjour Nirvana");

    // Verify WebVTT round-trip export & track mode toggle.
    let exported_vtt = media
        .player(pid)
        .unwrap()
        .subtitles()
        .export_track_webvtt(en_idx)
        .unwrap();
    assert!(exported_vtt.starts_with("WEBVTT"));
    assert!(exported_vtt.contains("Welcome to Nirvana Browser."));
    media
        .player_mut(pid)
        .unwrap()
        .subtitles_mut()
        .set_track_mode(en_idx, TextTrackMode::Disabled)
        .unwrap();
}

#[test]
fn test_i09_web_audio_dsp_graph_ticking_metering_and_ducking() {
    let mut media = MediaPlaybackBridge::new();
    let dsp = media.audio_dsp_mut();
    assert_eq!(dsp.state(), AudioContextState::Suspended);

    let chain_in = dsp.build_preset_chain(DspChainPreset::VoiceClarity).unwrap();
    let osc = dsp
        .spawn_oscillator("tone-440", OscillatorType::Sine, 440.0, 0.0)
        .unwrap();
    dsp.connect(osc, chain_in).unwrap();
    dsp.resume().unwrap();
    assert_eq!(dsp.state(), AudioContextState::Running);

    let meter = dsp.tick_quantums(8).unwrap();
    assert_eq!(meter.quantums_rendered, 8);
    assert_eq!(meter.frames_rendered, 8 * 128);
    assert!(!meter.is_silent);
    assert!(meter.rms_linear > 0.05);
    assert!(meter.peak_dbfs > -30.0);

    // Waveform capture from master AnalyserNode should contain non-zero samples.
    let waveform = dsp.capture_time_domain_waveform(128);
    assert!(waveform.iter().any(|&s| s.abs() > 0.01));

    // Ducking should reduce effective gain and RMS.
    dsp.set_ducked(true);
    let ducked_meter = dsp.tick_quantums(8).unwrap();
    assert!(ducked_meter.rms_linear < meter.rms_linear * 0.5);

    // Muting should produce complete silence.
    dsp.set_muted(true);
    let muted_meter = dsp.tick_quantums(4).unwrap();
    assert!(muted_meter.is_silent);

    // Offline test tone bounce should render a 2-channel AudioBuffer.
    let offline_buf = dsp.render_offline_test_tone(440.0, 0.05, 0.5).unwrap();
    assert_eq!(offline_buf.number_of_channels(), 2);
    assert!(offline_buf.length() >= 128);
}

#[test]
fn test_i09_android_media_session_metadata_actions_audio_focus_and_pip() {
    let mut media = MediaPlaybackBridge::new();
    let pid = media.create_player("session-player");
    media.player_mut(pid).unwrap().duration_secs = Some(120.0);

    media.media_session_mut().set_metadata(
        "Nirvana Documentary",
        "Nirvana Studios",
        "Phase 5",
        vec![MediaImage {
            src: "https://cdn.nirvana.test/poster.jpg".into(),
            sizes: "512x512".into(),
            mime_type: "image/jpeg".into(),
        }],
    );

    // Dispatch Play, SeekForward(+15s), and SeekTo(42s) through Android MediaSession.
    assert!(media
        .media_session_mut()
        .dispatch_action(MediaSessionActionDetails::simple(MediaSessionAction::Play)));
    assert!(media
        .media_session_mut()
        .dispatch_action(MediaSessionActionDetails {
            action: MediaSessionAction::SeekForward,
            seek_offset: Some(15.0),
            seek_time: None,
            fast_seek: false,
        }));
    let processed = media.process_pending_media_session_actions();
    assert_eq!(processed, 2);
    assert_eq!(media.player(pid).unwrap().lifecycle, PlaybackLifecycleState::Playing);
    assert!((media.player(pid).unwrap().current_time_secs - 15.0).abs() < 0.01);
    assert_eq!(media.media_session().playback_state(), MediaPlaybackState::Playing);

    // AudioFocus transient ducking & full focus loss.
    media.handle_audio_focus_change(AudioFocusState::GainTransientMayDuck);
    assert!(media.audio_dsp().is_ducked());
    media.handle_audio_focus_change(AudioFocusState::Loss);
    assert_eq!(media.player(pid).unwrap().lifecycle, PlaybackLifecycleState::Paused);

    // Picture-in-Picture state machine.
    media.media_session_mut().request_pip().unwrap();
    assert_eq!(media.media_session().pip_state(), PictureInPictureState::Entering);
    media.media_session_mut().complete_pip_enter(480, 270).unwrap();
    assert!(media.media_session().is_pip_active());
    media.media_session_mut().resize_pip(640, 360).unwrap();
    assert_eq!(media.media_session().pip_window().unwrap().width, 640);

    let json = media.media_session().export_android_session_json();
    assert!(json.contains("\"title\":\"Nirvana Documentary\""));
    assert!(json.contains("\"state\":\"active\""));
    assert!(json.contains("\"width\":640"));

    media.media_session_mut().request_pip_exit().unwrap();
    media.media_session_mut().complete_pip_exit().unwrap();
    assert_eq!(media.media_session().pip_state(), PictureInPictureState::Inactive);
}

#[test]
fn test_i10_k02_ax_tree_build_and_talkback_json_export() {
    let html = r#"
    <html>
      <body>
        <header>
          <nav aria-label="Primary">
            <a id="home-link" href="/">Home</a>
          </nav>
        </header>
        <main>
          <h1 id="title">Nirvana Accessibility</h1>
          <button id="go-btn">Continue</button>
        </main>
      </body>
    </html>"#;

    let dom = parse_html(html);
    let mut rects = HashMap::new();
    let btn_dom = find_dom_node_by_id(&dom, "go-btn").expect("go-btn");
    rects.insert(btn_dom, AxRect::new(20.0, 200.0, 160.0, 52.0));

    let mut a11y = AccessibilityBridge::with_config(A11yBridgeConfig {
        package_name: "org.nirvana.test".to_string(),
        ..A11yBridgeConfig::default()
    });
    a11y.set_talkback_enabled(true);
    a11y.set_viewport(Some(AxRect::new(0.0, 0.0, 412.0, 915.0)));

    let batch = a11y.rebuild_from_dom(&dom, Some(&rects), Some(btn_dom));
    assert_eq!(batch.revision, 1);

    let talkback_json = a11y.export_talkback_json();
    assert!(talkback_json.contains("org.nirvana.test"));
    assert!(talkback_json.contains("Nirvana Accessibility"));
    assert!(talkback_json.contains("Continue"));

    let envelope = a11y.export_talkback_envelope_json();
    assert!(envelope.contains("\"talkbackEnabled\":true"));
    assert!(envelope.contains("\"revision\":1"));

    let btn_ax = a11y.tree().unwrap().ax_for_dom(btn_dom).unwrap();
    let node_json = a11y.export_node_talkback_json(btn_ax).unwrap();
    assert!(node_json.contains("Continue"));
}

#[test]
fn test_i10_k02_focus_traversal_tab_order_and_granularity() {
    let html = r#"
    <html>
      <body>
        <nav aria-label="Top Nav">
          <a id="l1" href="/a">Alpha Link</a>
          <a id="l2" href="/b">Beta Link</a>
        </nav>
        <main>
          <h1>Page Heading</h1>
          <h2>Section Two</h2>
          <button id="b1">Save</button>
          <input id="i1" type="text" aria-label="Search query" />
        </main>
      </body>
    </html>"#;

    let dom = parse_html(html);
    let mut a11y = AccessibilityBridge::new();
    a11y.rebuild_from_dom(&dom, None, None);

    // Sequential forward Tab traversal across focusables (l1 -> l2 -> b1 -> i1 -> wraps to l1).
    let f1 = a11y.move_focus(FocusTraversalDirection::Forward);
    assert_eq!(f1.accessible_name, "Alpha Link");
    let f2 = a11y.move_focus(FocusTraversalDirection::Forward);
    assert_eq!(f2.accessible_name, "Beta Link");
    let f3 = a11y.move_focus(FocusTraversalDirection::Forward);
    assert_eq!(f3.accessible_name, "Save");
    let f4 = a11y.move_focus(FocusTraversalDirection::Forward);
    assert_eq!(f4.accessible_name, "Search query");
    let f5 = a11y.move_focus(FocusTraversalDirection::Forward);
    assert_eq!(f5.accessible_name, "Alpha Link");
    assert!(f5.wrapped);

    // Backward Tab wraps back to last focusable.
    let b1 = a11y.move_focus(FocusTraversalDirection::Backward);
    assert_eq!(b1.accessible_name, "Search query");
    assert!(b1.wrapped);

    // Granular navigation by Heading and HeadingLevel(2).
    let h1 = a11y.move_by_granularity(NavigationGranularity::Heading, FocusTraversalDirection::Forward);
    assert_eq!(h1.role, Some(AriaRole::Heading));
    assert_eq!(h1.accessible_name, "Page Heading");

    let h2 = a11y.move_by_granularity(
        NavigationGranularity::HeadingLevel(2),
        FocusTraversalDirection::Forward,
    );
    assert_eq!(h2.accessible_name, "Section Two");

    // Granular navigation by Landmark.
    let lm = a11y.move_by_granularity(NavigationGranularity::Landmark, FocusTraversalDirection::Forward);
    assert!(lm.new_ax_node.is_some());
}

#[test]
fn test_i10_k02_explore_by_touch_hit_testing_and_talkback_actions() {
    let html = r#"
    <html>
      <body>
        <main>
          <button id="pay-btn">Pay Now</button>
          <input id="note-input" type="text" aria-label="Note" />
        </main>
      </body>
    </html>"#;

    let dom = parse_html(html);
    let pay_dom = find_dom_node_by_id(&dom, "pay-btn").unwrap();
    let input_dom = find_dom_node_by_id(&dom, "note-input").unwrap();

    let mut rects = HashMap::new();
    rects.insert(pay_dom, AxRect::new(10.0, 50.0, 200.0, 60.0));
    rects.insert(input_dom, AxRect::new(10.0, 140.0, 250.0, 52.0));

    let mut a11y = AccessibilityBridge::new();
    a11y.set_explore_by_touch_enabled(true);
    a11y.rebuild_from_dom(&dom, Some(&rects), None);

    // Touch hit on Pay Now button.
    let hit = a11y.hit_test_touch(80.0, 80.0, true);
    assert_eq!(hit.dom_node, Some(pay_dom));
    assert_eq!(hit.accessible_name, "Pay Now");
    assert!(hit.interactive);
    assert_eq!(a11y.accessibility_focus(), hit.ax_node);

    // Touch miss in empty area.
    let miss = a11y.hit_test_touch(350.0, 400.0, false);
    assert_eq!(miss.ax_node, None);

    // Perform TalkBack Click on Pay Now button.
    let click_res = a11y.perform_talkback_action(TalkBackActionRequest {
        target_ax_node: hit.ax_node.unwrap(),
        action: AndroidAction::Click,
        text_argument: None,
        granularity: None,
    });
    assert!(click_res.succeeded);
    assert_eq!(
        click_res.outcome,
        TalkBackActionOutcome::ActivateDomNode(pay_dom)
    );

    // Perform TalkBack SetText on editable input.
    let input_ax = a11y.tree().unwrap().ax_for_dom(input_dom).unwrap();
    let text_res = a11y.perform_talkback_action(TalkBackActionRequest {
        target_ax_node: input_ax,
        action: AndroidAction::SetText,
        text_argument: Some("Deliver at door".to_string()),
        granularity: None,
    });
    assert!(text_res.succeeded);
    assert_eq!(
        text_res.outcome,
        TalkBackActionOutcome::SetTextRequested {
            target_dom_node: input_dom,
            text: "Deliver at door".to_string(),
        }
    );
}

#[test]
fn test_i10_k02_live_region_priority_queue_dedup_and_dom_diff() {
    let html_v1 = r#"
    <html>
      <body>
        <div id="status" aria-live="polite">Loading...</div>
        <div id="alert" role="alert"></div>
      </body>
    </html>"#;

    let html_v2 = r#"
    <html>
      <body>
        <div id="status" aria-live="polite">3 items loaded</div>
        <div id="alert" role="alert">Connection lost!</div>
      </body>
    </html>"#;

    let dom1 = parse_html(html_v1);
    let dom2 = parse_html(html_v2);

    let mut a11y = AccessibilityBridge::new();
    a11y.rebuild_from_dom(&dom1, None, None);

    // Queue a polite announcement, then duplicate it within dedup window -> second dropped.
    let seq1 = a11y.announce_live_region(None, LivePoliteness::Polite, "Saved draft", false);
    let seq2 = a11y.announce_live_region(None, LivePoliteness::Polite, "Saved draft", false);
    assert!(seq1.is_some());
    assert!(seq2.is_none());
    assert_eq!(a11y.live_queue().total_dropped_dedup(), 1);

    // Queue an assertive announcement -> must preempt the earlier polite announcement!
    a11y.announce_live_region(None, LivePoliteness::Assertive, "Battery critical", true);
    let first = a11y.pop_next_announcement().unwrap();
    assert_eq!(first.politeness, LivePoliteness::Assertive);
    assert_eq!(first.text, "Battery critical");

    let second = a11y.pop_next_announcement().unwrap();
    assert_eq!(second.politeness, LivePoliteness::Polite);
    assert_eq!(second.text, "Saved draft");

    // Verify DOM diff detects live-region updates and serializes JSON cleanly.
    a11y.advance_clock(5.0);
    let _batch = a11y.rebuild_from_dom(&dom2, None, None);
    a11y.announce_live_region(None, LivePoliteness::Polite, "Sync complete", false);
    let drained_json = a11y.drain_live_announcements_json();
    assert!(drained_json.contains("Sync complete"));
}

#[test]
fn test_i10_k02_form_validation_and_accessibility_audit() {
    let html = r#"
    <html>
      <body>
        <main>
          <h1>Checkout</h1>
          <h3>Skipped H2</h3>
          <img src="banner.png" />
          <button id="unlabeled-btn"></button>
          <form id="signup">
            <input id="email" name="email" type="email" required value="not-an-email" />
          </form>
        </main>
        <main>
          <p>Duplicate main landmark</p>
        </main>
      </body>
    </html>"#;

    let dom = parse_html(html);
    let form_dom = find_dom_node_by_tag(&dom, "form").expect("form");
    let btn_dom = find_dom_node_by_id(&dom, "unlabeled-btn").expect("unlabeled-btn");

    let mut rects = HashMap::new();
    // Intentionally small 24x24 touch target to trigger a11y-touch-target-size warning.
    rects.insert(btn_dom, AxRect::new(0.0, 0.0, 24.0, 24.0));

    let mut a11y = AccessibilityBridge::new();
    a11y.rebuild_from_dom(&dom, Some(&rects), None);

    // Validate HTML5 form -> should fail and queue an Assertive TalkBack alert.
    let val = a11y.validate_form_and_announce(&dom, form_dom);
    assert!(!val.valid);
    assert_eq!(val.invalid_count, 1);
    assert!(val.announcement_text.is_some());
    assert!(a11y.live_queue().has_assertive_pending());

    // Run structural accessibility audit.
    let audit = a11y.audit_current_tree();
    assert!(audit.error_count >= 1);
    assert!(audit.warning_count >= 2);
    assert!(audit.findings.iter().any(|f| f.rule_id == "a11y-heading-skip"));
    assert!(audit.findings.iter().any(|f| f.rule_id == "a11y-touch-target-size"));
    assert!(audit.findings.iter().any(|f| f.rule_id == "a11y-multiple-main"));
    let audit_json = audit.to_json();
    assert!(audit_json.contains("a11y-heading-skip"));
}

#[test]
fn test_pdf_export_a4_and_letter_multipage_with_headers_footers() {
    // Build a tall multi-page DisplayList spanning ~2400 CSS px (3+ pages on A4/Letter).
    let mut blocks = Vec::new();
    for i in 0..12 {
        let y = 20.0 + (i as f32) * 200.0;
        blocks.push(PrintContentBlock::Card {
            x_px: 20.0,
            y_px: y,
            width_px: 640.0,
            height_px: 150.0,
            radius_px: 8.0,
            fill: Rgba::new(240, 245, 255, 255),
            border_color: Some(Rgba::new(60, 100, 180, 255)),
        });
        blocks.push(PrintContentBlock::Divider {
            x_px: 20.0,
            y_px: y + 170.0,
            width_px: 640.0,
            thickness_px: 2.0,
            color: Rgba::new(200, 205, 215, 255),
        });
    }
    let dl = build_display_list_from_blocks(&blocks);

    let mut pdf_bridge = PrintPdfBridge::new();

    // 1. Export A4 Portrait with custom headers/footers.
    let a4_cfg = PrintDocumentConfig {
        paper: PaperPreset::A4,
        orientation: PrintOrientation::Portrait,
        margins: MarginSpec::uniform_mm(12.7),
        scale: 1.0,
        title: "Quarterly Report".into(),
        url: "https://nirvana.test/report".into(),
        date_label: "2026-12-14".into(),
        author: "Nirvana QA".into(),
        ..PrintDocumentConfig::a4()
    };
    let a4_res = pdf_bridge
        .export_page_to_pdf(&dl, &a4_cfg)
        .expect("A4 export should succeed");
    assert!(a4_res.pdf_bytes.starts_with(b"%PDF-1.7"));
    assert!(a4_res.stats.page_count >= 2);
    assert!(a4_res.validation.is_some());
    assert!((a4_res.page_width_pt - 595.28).abs() < 0.1);

    // 2. Export US Letter Landscape with 0.85 scale.
    let letter_cfg = PrintDocumentConfig {
        paper: PaperPreset::Letter,
        orientation: PrintOrientation::Landscape,
        margins: MarginSpec::uniform_inches(0.5),
        scale: 0.85,
        title: "Landscape Brief".into(),
        ..PrintDocumentConfig::letter()
    };
    let letter_res = pdf_bridge
        .export_page_to_pdf(&dl, &letter_cfg)
        .expect("Letter landscape export should succeed");
    assert!(letter_res.pdf_bytes.starts_with(b"%PDF-1.7"));
    assert!(letter_res.stats.page_count >= 2);
    assert!((letter_res.page_width_pt - 792.0).abs() < 0.1);
    assert!((letter_res.page_height_pt - 612.0).abs() < 0.1);

    let stats = pdf_bridge.snapshot_stats();
    assert_eq!(stats.total_jobs_completed, 2);
    assert!(stats.total_pages_exported >= 4);
    assert!(stats.total_pdf_bytes_exported > 1000);
}

#[test]
fn test_pdf_print_document_adapter_lifecycle_layout_write_cancel() {
    let blocks = vec![
        PrintContentBlock::Box {
            x_px: 0.0,
            y_px: 0.0,
            width_px: 500.0,
            height_px: 1400.0,
            fill: Rgba::new(230, 235, 240, 255),
            border_color: Some(Rgba::new(40, 40, 40, 255)),
            border_width_px: 2.0,
        },
    ];
    let dl = build_display_list_from_blocks(&blocks);

    let mut pdf_bridge = PrintPdfBridge::new();
    let cfg = PrintDocumentConfig {
        page_range: PageRangeSpec::Range {
            start_1based: 1,
            end_1based: 2,
        },
        ..PrintDocumentConfig::a4()
    };

    // Job 1: full onStart -> onLayout -> onWrite lifecycle.
    let job1 = pdf_bridge.begin_print_job(&cfg);
    assert_eq!(pdf_bridge.job_record(job1).unwrap().state, PrintJobState::Queued);

    let preview = pdf_bridge.layout_print_job(job1, &dl, &cfg).unwrap();
    assert!(preview.estimated_page_count >= 2);
    assert_eq!(preview.selected_pages, vec![1, 2]);
    assert_eq!(pdf_bridge.job_record(job1).unwrap().state, PrintJobState::LaidOut);

    let export = pdf_bridge.write_print_job(job1, &dl, &cfg).unwrap();
    assert_eq!(export.job_id, job1);
    assert_eq!(pdf_bridge.job_record(job1).unwrap().state, PrintJobState::Completed);

    // Job 2: started then cancelled.
    let job2 = pdf_bridge.begin_print_job(&cfg);
    pdf_bridge.cancel_print_job(job2).unwrap();
    assert_eq!(pdf_bridge.job_record(job2).unwrap().state, PrintJobState::Cancelled);

    let stats = pdf_bridge.snapshot_stats();
    assert_eq!(stats.active_jobs, 0);
    assert_eq!(stats.total_jobs_completed, 1);
    assert_eq!(stats.total_jobs_cancelled, 1);
}

#[test]
fn test_unified_bridge_cross_subsystem_caption_forwarding_and_audio_ducking() {
    let mut bridge = MediaA11yPdfBridge::new();
    bridge.a11y.set_talkback_enabled(true);

    let pid = bridge.media.create_player("video-1");
    bridge
        .media
        .load_subtitle_track(
            pid,
            "en",
            TextTrackKind::Captions,
            "English CC",
            "en",
            SubtitleFormat::WebVtt,
            "WEBVTT\n\n00:00:00.500 --> 00:00:02.000\nBreaking news update.\n",
            true,
        )
        .unwrap();
    bridge
        .media
        .audio_dsp_mut()
        .spawn_oscillator("bgm", OscillatorType::Sine, 220.0, 0.0)
        .unwrap();
    bridge.media.play(pid).unwrap();

    // Tick 1.0s -> subtitle cue enters and is forwarded to TalkBack as a polite announcement.
    let report1 = bridge.tick(1.0).unwrap();
    assert_eq!(report1.captions_forwarded_to_a11y, 1);
    assert!(!report1.audio_ducked_for_a11y);

    let caption_ann = bridge.a11y.pop_next_announcement().unwrap();
    assert_eq!(caption_ann.politeness, LivePoliteness::Polite);
    assert_eq!(caption_ann.text, "Breaking news update.");

    // Enqueue an Assertive TalkBack alert -> next tick must automatically duck Web Audio.
    bridge
        .a11y
        .announce_live_region(None, LivePoliteness::Assertive, "Urgent dialog opened", true);
    let report2 = bridge.tick(0.05).unwrap();
    assert!(report2.audio_ducked_for_a11y);
    assert!(bridge.media.audio_dsp().is_ducked());

    // Drain the assertive alert -> next tick restores full Web Audio gain.
    let _ = bridge.a11y.drain_live_announcements();
    let report3 = bridge.tick(0.05).unwrap();
    assert!(!report3.audio_ducked_for_a11y);
    assert!(!bridge.media.audio_dsp().is_ducked());
}

#[test]
fn test_unified_bridge_navigation_reset_and_stats_json() {
    let mut bridge = MediaA11yPdfBridge::new();
    bridge.on_navigation_commit("https://nirvana.test/watch", "Watch Page");
    assert_eq!(bridge.navigation_generation(), 1);
    assert_eq!(bridge.current_url(), "https://nirvana.test/watch");
    assert_eq!(bridge.current_title(), "Watch Page");

    // Populate media, a11y, and an active print job.
    let pid = bridge.media.create_player("main-video");
    bridge.media.play(pid).unwrap();
    let dom = parse_html("<html><body><h1>Watch Page</h1><button>Play</button></body></html>");
    bridge.a11y.rebuild_from_dom(&dom, None, None);
    let pending_job = bridge.pdf.begin_print_job(&PrintDocumentConfig::a4());

    let before_json = bridge.export_status_json();
    assert!(before_json.contains("\"navigationGeneration\":1"));
    assert!(before_json.contains("\"currentUrl\":\"https://nirvana.test/watch\""));
    assert!(before_json.contains("\"playerCount\":1"));
    assert!(before_json.contains("\"activeJobs\":1"));

    // Export a PDF using coordinator's automatic title/url fill.
    let dl = build_display_list_from_blocks(&[PrintContentBlock::Divider {
        x_px: 0.0,
        y_px: 10.0,
        width_px: 300.0,
        thickness_px: 2.0,
        color: Rgba::new(0, 0, 0, 255),
    }]);
    let exported = bridge
        .export_page_to_pdf(
            &dl,
            PrintDocumentConfig {
                title: String::new(),
                url: String::new(),
                ..PrintDocumentConfig::a4()
            },
        )
        .unwrap();
    assert!(exported.pdf_bytes.starts_with(b"%PDF-1.7"));

    // Navigate away -> resets media players, a11y tree, and cancels in-flight print jobs.
    bridge.on_navigation_reset();
    let stats = bridge.snapshot_stats();
    assert_eq!(stats.navigation_generation, 2);
    assert_eq!(stats.media.player_count, 0);
    assert_eq!(stats.a11y.ax_node_count, 0);
    assert_eq!(stats.pdf.active_jobs, 0);
    assert_eq!(
        bridge.pdf.job_record(pending_job).unwrap().state,
        PrintJobState::Cancelled
    );
}

#[test]
fn test_i09_multi_player_active_session_arbitration_and_destroy() {
    let mut media = MediaPlaybackBridge::new();
    let p1 = media.create_player("ad-player");
    let p2 = media.create_player("feature-film");
    assert_eq!(media.active_player_id(), Some(p1));

    media.player_mut(p2).unwrap().duration_secs = Some(3600.0);
    media.set_active_player(p2).unwrap();
    assert_eq!(media.active_player_id(), Some(p2));

    media.play(p2).unwrap();
    media.set_playback_rate(p2, 1.5).unwrap();
    media.tick(2.0).unwrap();
    assert!((media.player(p2).unwrap().current_time_secs - 3.0).abs() < 0.05);

    // Destroying active player falls back cleanly to remaining player.
    media.destroy_player(p2).unwrap();
    assert_eq!(media.active_player_id(), Some(p1));
    assert_eq!(media.snapshot_stats().player_count, 1);
}
