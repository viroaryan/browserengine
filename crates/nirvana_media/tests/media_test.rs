use nirvana_media::hls_dash::{
    AbrConfig, AbrController, AbrReason, AbrRepresentation, DashMpdType, EwmaThroughputEstimator,
    HlsEncryptionMethod, HlsPlaylist, parse_dash_mpd, parse_hls_playlist, parse_iso8601_duration,
    resolve_uri,
};
use nirvana_media::mse::{
    AppendMode, ContainerFormat, FourCC, MediaSource, MediaSourceReadyState, TrackKind,
    build_fmp4_init_segment, build_fmp4_media_segment, build_webm_cluster, build_webm_init_segment,
    detect_mime_format, extract_fmp4_frames, extract_webm_frames, parse_fmp4, parse_webm,
};
use nirvana_media::subtitles::{
    CueEvent, CueTextNode, TextTrack, TextTrackKind, TextTrackList, TextTrackMode, parse_srt,
    parse_ttml, parse_ttml_time, parse_vtt_cue_text, parse_webvtt, serialize_webvtt,
};
use nirvana_media::web_audio::{
    AudioBuffer, AudioContext, AudioContextState, AudioNodeKind, BiquadFilterType,
    MediaMetadata, MediaPlaybackState, MediaPositionState, MediaSession, MediaSessionAction,
    MediaSessionActionDetails, OfflineAudioContext, OscillatorType, PeriodicWave,
    PictureInPictureController, PictureInPictureState, RENDER_QUANTUM_FRAMES, WebAudioError,
    fft_radix2,
};
use std::f32::consts::TAU;

// ---------------------------------------------------------------------------
// 1. HLS M3U8 Tests
// ---------------------------------------------------------------------------

#[test]
fn test_hls_master_and_media_playlists() {
    let master = "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"subs/en.vtt\"
#EXT-X-STREAM-INF:BANDWIDTH=1200000,AVERAGE-BANDWIDTH=1000000,RESOLUTION=1280x720,FRAME-RATE=30.0,CODECS=\"avc1.4d401f,mp4a.40.2\",AUDIO=\"aac\",SUBTITLES=\"subs\"
720p/stream.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aac\"
1080p/stream.m3u8
";
    let parsed = parse_hls_playlist(master, Some("https://cdn.example.com/live/master.m3u8"))
        .expect("parse master");
    let HlsPlaylist::Master(m) = parsed else {
        panic!("expected master playlist");
    };
    assert_eq!(m.version, 7);
    assert!(m.independent_segments);
    assert_eq!(m.variants.len(), 2);
    let sorted = m.variants_by_bandwidth();
    assert_eq!(sorted[0].bandwidth, 1_200_000);
    assert_eq!(sorted[1].bandwidth, 3_500_000);
    assert_eq!(
        sorted[1].uri,
        "https://cdn.example.com/live/1080p/stream.m3u8"
    );
    assert_eq!(m.audio_renditions_for(sorted[0]).len(), 1);
    assert_eq!(m.subtitle_renditions_for(sorted[0]).len(), 1);
    assert_eq!(m.to_abr_representations().len(), 2);

    let media = "\
#EXTM3U
#EXT-X-VERSION:6
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:100
#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"
#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example.com/k1\",IV=0x000102030405060708090a0b0c0d0e0f
#EXTINF:6.0,Segment 100
seg100.m4s
#EXTINF:5.5,Segment 101
seg101.m4s
#EXT-X-ENDLIST
";
    let parsed_media =
        parse_hls_playlist(media, Some("https://cdn.example.com/live/720p/stream.m3u8"))
            .expect("parse media");
    let HlsPlaylist::Media(pl) = parsed_media else {
        panic!("expected media playlist");
    };
    assert!(!pl.is_live());
    assert_eq!(pl.media_sequence, 100);
    assert_eq!(pl.segments.len(), 2);
    assert!((pl.total_duration() - 11.5).abs() < 1e-6);
    assert_eq!(pl.segment_at_time(7.0), Some((1, 1.0)));
    let key = pl.segments[0].key.as_ref().expect("segment key");
    assert_eq!(key.method, HlsEncryptionMethod::Aes128);
    assert_eq!(key.iv.as_ref().map(Vec::len), Some(16));
    assert_eq!(
        resolve_uri(Some("https://a.example/b/c.m3u8"), "../d.m4s"),
        "https://a.example/d.m4s"
    );
}

// ---------------------------------------------------------------------------
// 2. DASH MPD + ABR Tests
// ---------------------------------------------------------------------------

#[test]
fn test_dash_mpd_and_abr_controller() {
    assert!((parse_iso8601_duration("PT1M30.5S").unwrap() - 90.5).abs() < 1e-6);

    let mpd_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT12S" minBufferTime="PT2S">
  <BaseURL>https://dash.example.com/vod/</BaseURL>
  <Period id="p0" duration="PT12S">
    <AdaptationSet mimeType="video/mp4" codecs="avc1.4d401f">
      <SegmentTemplate timescale="1000" initialization="init-$RepresentationID$.mp4" media="chunk-$RepresentationID$-$Number$.m4s" startNumber="1">
        <SegmentTimeline>
          <S t="0" d="4000" r="2"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="low" bandwidth="800000" width="640" height="360"/>
      <Representation id="high" bandwidth="2500000" width="1920" height="1080"/>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let mpd = parse_dash_mpd(mpd_xml).expect("parse DASH MPD");
    assert_eq!(mpd.mpd_type, DashMpdType::Static);
    assert_eq!(mpd.periods.len(), 1);
    let segs = mpd
        .resolve_segments(None, 0, 0, 1)
        .expect("resolve segments");
    assert_eq!(segs.len(), 3);
    assert_eq!(
        segs[0].media_url,
        "https://dash.example.com/vod/chunk-high-1.m4s"
    );
    assert_eq!(
        segs[2].init_url.as_deref(),
        Some("https://dash.example.com/vod/init-high.mp4")
    );

    let ladder = mpd.adaptation_to_abr(0, 0);
    assert_eq!(ladder.len(), 2);

    let mut est = EwmaThroughputEstimator::new(1_000_000.0);
    est.record_sample(1_000_000, 1.0); // 8 Mbps
    assert!(est.estimate_bps() > 1_000_000.0);

    let mut abr = AbrController::new(
        vec![
            AbrRepresentation {
                id: "low".into(),
                bandwidth_bps: 500_000,
                peak_bandwidth_bps: 600_000,
                width: 640,
                height: 360,
                frame_rate: 30.0,
                codecs: vec![],
            },
            AbrRepresentation {
                id: "high".into(),
                bandwidth_bps: 2_500_000,
                peak_bandwidth_bps: 3_000_000,
                width: 1920,
                height: 1080,
                frame_rate: 30.0,
                codecs: vec![],
            },
        ],
        AbrConfig::default(),
    );
    // Feed high-throughput downloads with healthy buffer
    for _ in 0..4 {
        abr.report_download(1_500_000, 1.0); // 12 Mbps
    }
    let _ = abr.select(20.0, 5.0);
    let _ = abr.select(20.0, 10.0);
    let up = abr.select(20.0, 15.0).expect("ABR decision");
    assert_eq!(up.rung_index, 1);

    // Critically low buffer forces panic downgrade
    let down = abr.select(0.5, 17.0).expect("panic downgrade");
    assert_eq!(down.rung_index, 0);
    assert_eq!(down.reason, AbrReason::RebufferPanic);
}

// ---------------------------------------------------------------------------
// 3. MSE (ISO-BMFF fMP4 & WebM) Tests
// ---------------------------------------------------------------------------

#[test]
fn test_mse_fmp4_and_webm_pipeline() {
    assert_eq!(
        detect_mime_format("video/mp4; codecs=\"avc1.42E01E\"").unwrap(),
        ContainerFormat::IsoBmff
    );
    assert_eq!(
        detect_mime_format("video/webm; codecs=\"vp9\"").unwrap(),
        ContainerFormat::WebM
    );

    let fmp4_init = build_fmp4_init_segment(1, TrackKind::Video, 1000, FourCC(*b"avc1"), 1280, 720);
    let parsed_init = parse_fmp4(&fmp4_init).expect("parse fMP4 init");
    assert!(parsed_init.moov.is_some());

    let fmp4_media = build_fmp4_media_segment(
        1,
        1,
        0,
        &[(500, true, b"frame0"), (500, false, b"frame1")],
    );
    let parsed_media = parse_fmp4(&fmp4_media).expect("parse fMP4 media");
    let frames = extract_fmp4_frames(
        &fmp4_media,
        &parsed_media,
        parsed_init.moov.as_ref().expect("moov"),
    )
    .expect("extract fMP4 frames");
    assert_eq!(frames.len(), 2);
    assert!(frames[0].is_keyframe);
    assert!(!frames[1].is_keyframe);

    let webm_init = build_webm_init_segment(1, TrackKind::Video, "V_VP9", 33_333_333, 1280, 720);
    let webm_cluster = build_webm_cluster(0, 1, &[(0, true, b"vp9_0"), (33, false, b"vp9_1")]);
    let mut webm_all = Vec::new();
    webm_all.extend_from_slice(&webm_init);
    webm_all.extend_from_slice(&webm_cluster);
    let parsed_webm = parse_webm(&webm_all).expect("parse WebM");
    let wframes = extract_webm_frames(
        &parsed_webm.clusters,
        parsed_webm.info.as_ref().expect("webm info"),
        &parsed_webm.tracks,
    );
    assert_eq!(wframes.len(), 2);

    let mut ms = MediaSource::new();
    assert!(MediaSource::is_type_supported("video/mp4; codecs=\"avc1.42E01E\""));
    let sb_idx = ms
        .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
        .expect("add SourceBuffer");
    {
        let sb = ms.source_buffer_mut(sb_idx).unwrap();
        sb.set_mode(AppendMode::Segments);
        sb.append_buffer(&fmp4_init).expect("append init");
        assert!(sb.has_init_segment());
        let count = sb.append_buffer(&fmp4_media).expect("append media");
        assert_eq!(count, 2);
    }
    let buffered = ms.buffered();
    assert_eq!(buffered.len(), 1);
    assert!(buffered.end(0).unwrap() > 0.9);
    ms.end_of_stream(None).expect("end_of_stream");
    assert_eq!(ms.ready_state, MediaSourceReadyState::Ended);
}

// ---------------------------------------------------------------------------
// 4. Subtitles (WebVTT / SRT / TTML) Tests
// ---------------------------------------------------------------------------

#[test]
fn test_subtitles_webvtt_srt_ttml_and_text_track() {
    let vtt = "\
WEBVTT

STYLE
::cue { color: white; }

1
00:00:01.000 --> 00:00:04.000 align:center line:85%
<v Alice>Hello <b>world</b>!</v>

2
00:00:05.000 --> 00:00:08.500
Second cue
";
    let doc = parse_webvtt(vtt).expect("parse WebVTT");
    assert_eq!(doc.cues.len(), 2);
    assert_eq!(doc.cues[0].plain_text(), "Hello world!");
    assert_eq!(doc.cues[0].speakers(), vec!["Alice"]);
    let nodes = parse_vtt_cue_text("<c.highlight>Hi</c><00:00:02.000>");
    assert!(matches!(nodes[0], CueTextNode::ClassSpan { .. }));
    assert!(matches!(nodes[1], CueTextNode::Timestamp(_)));

    let serialized = serialize_webvtt(&doc.cues);
    let reparsed = parse_webvtt(&serialized).expect("reparse serialized WebVTT");
    assert_eq!(reparsed.cues.len(), 2);

    let srt = "\
1
00:00:01,500 --> 00:00:03,000
<font color=\"#00ff00\">SRT line</font>
";
    let srt_cues = parse_srt(srt).expect("parse SRT");
    assert_eq!(srt_cues.len(), 1);
    assert_eq!(srt_cues[0].plain_text(), "SRT line");

    assert!((parse_ttml_time("100t", 30.0, 100.0).unwrap() - 1.0).abs() < 1e-6);
    let ttml = r#"<?xml version="1.0" encoding="utf-8"?>
<tt xml:lang="en" xmlns="http://www.w3.org/ns/ttml">
  <head>
    <styling><style id="s1" tts:color="yellow"/></styling>
    <layout><region id="r1" tts:origin="10% 80%" tts:extent="80% 15%"/></layout>
  </head>
  <body>
    <div>
      <p begin="00:00:02.000" end="00:00:05.000" style="s1" region="r1">TTML caption</p>
    </div>
  </body>
</tt>"#;
    let ttml_doc = parse_ttml(ttml).expect("parse TTML");
    assert_eq!(ttml_doc.cues.len(), 1);
    assert_eq!(ttml_doc.cues[0].plain_text(), "TTML caption");

    let mut list = TextTrackList::new();
    let mut track = TextTrack::new("t1", TextTrackKind::Subtitles, "English", "en");
    track.mode = TextTrackMode::Showing;
    track.load_webvtt(vtt).expect("load_webvtt");
    let events_enter = track.update_time(2.0);
    assert!(matches!(
        events_enter.as_slice(),
        [CueEvent::Enter { .. }]
    ));
    let events_exit = track.update_time(4.5);
    assert!(matches!(
        events_exit.as_slice(),
        [CueEvent::Exit { .. }]
    ));
    list.add_track(track);
    assert_eq!(list.showing_cues_at(6.0).len(), 1);
}

// ---------------------------------------------------------------------------
// 5. Web Audio DSP Graph, FFT, MediaSession & PiP Tests
// ---------------------------------------------------------------------------

#[test]
fn test_web_audio_oscillator_gain_automation_and_cycle_detection() {
    let mut ctx = AudioContext::new(48_000.0);
    assert_eq!(ctx.state(), AudioContextState::Suspended);
    let osc = ctx.create_oscillator();
    let gain = ctx.create_gain();
    ctx.connect(osc, gain).unwrap();
    ctx.connect(gain, ctx.destination()).unwrap();
    // Cycle detection
    assert_eq!(ctx.connect(gain, osc), Err(WebAudioError::CycleDetected));

    // Suspended renders silence
    let silent = ctx.render_quantum().unwrap();
    assert!(silent[0].iter().all(|&s| s == 0.0));

    ctx.resume().unwrap();
    if let AudioNodeKind::Oscillator(o) = ctx.node_mut(osc).unwrap() {
        o.oscillator_type = OscillatorType::Sine;
        o.frequency.set_value(440.0);
        o.start(0.0);
    }
    let block = ctx.render_quantum().unwrap();
    assert_eq!(block[0].len(), RENDER_QUANTUM_FRAMES);
    let peak = block[0].iter().fold(0.0_f32, |m, &x| m.max(x.abs()));
    assert!(peak > 0.9);

    ctx.close();
    assert!(ctx.resume().is_err());

    // OfflineAudioContext with Gain linear ramp
    let mut offline = OfflineAudioContext::new(2, 4800, 48_000.0).unwrap();
    let o2 = offline.create_oscillator();
    let g2 = offline.create_gain();
    offline.connect(o2, g2).unwrap();
    offline.connect(g2, offline.destination()).unwrap();
    if let AudioNodeKind::Oscillator(o) = offline.node_mut(o2).unwrap() {
        o.oscillator_type = OscillatorType::Square;
        o.start(0.0);
    }
    if let AudioNodeKind::Gain(g) = offline.node_mut(g2).unwrap() {
        g.gain.set_value_at_time(0.0, 0.0).unwrap();
        g.gain.linear_ramp_to_value_at_time(1.0, 0.1).unwrap();
    }
    let rendered = offline.start_rendering().unwrap();
    assert_eq!(rendered.length(), 4800);
    let ch0 = rendered.channel_data(0).unwrap();
    assert!(ch0[0].abs() < 1e-4);
    assert!(ch0[4799].abs() > 0.9);
}

#[test]
fn test_web_audio_biquad_delay_panner_compressor_and_fft() {
    let sr = 48_000.0;

    // BiquadFilterNode frequency response check (lowpass at 1000 Hz)
    let mut offline = OfflineAudioContext::new(1, 2048, sr).unwrap();
    let osc = offline.create_oscillator();
    let flt = offline.create_biquad_filter();
    offline.connect(osc, flt).unwrap();
    offline.connect(flt, offline.destination()).unwrap();
    if let AudioNodeKind::BiquadFilter(f) = offline.node_mut(flt).unwrap() {
        f.filter_type = BiquadFilterType::Lowpass;
        f.frequency.set_value(1000.0);
        f.q.set_value(0.0);
        let mut mag = [0.0_f32; 2];
        let mut phase = [0.0_f32; 2];
        f.get_frequency_response(sr, &[100.0, 10_000.0], &mut mag, &mut phase)
            .unwrap();
        assert!(mag[0] > 0.95);
        assert!(mag[1] < 0.05);
    }

    // Pure-Rust radix-2 FFT peak bin verification for 1000 Hz sine at 48000 Hz
    let mut offline_fft = OfflineAudioContext::new(1, 2048, sr).unwrap();
    let o_fft = offline_fft.create_oscillator();
    let an_id = offline_fft.create_analyser();
    offline_fft.connect(o_fft, an_id).unwrap();
    offline_fft.connect(an_id, offline_fft.destination()).unwrap();
    if let AudioNodeKind::Oscillator(o) = offline_fft.node_mut(o_fft).unwrap() {
        o.oscillator_type = OscillatorType::Sine;
        o.frequency.set_value(1500.0);
        o.start(0.0);
    }
    let _buf = offline_fft.start_rendering().unwrap();
    if let AudioNodeKind::Analyser(an) = offline_fft.node_mut(an_id).unwrap() {
        an.set_fft_size(1024).unwrap();
        an.smoothing_time_constant = 0.0;
        let mut bins = vec![-200.0_f32; an.frequency_bin_count()];
        an.get_float_frequency_data(&mut bins);
        let (peak_bin, _) = bins
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        // Expected bin: 1500 * 1024 / 48000 = 32
        assert!((peak_bin as isize - 32).abs() <= 1);
    }

    // Direct fft_radix2 sanity check
    let mut re = [1.0_f32, 0.0, 0.0, 0.0];
    let mut im = [0.0_f32; 4];
    fft_radix2(&mut re, &mut im).unwrap();
    assert!(re.iter().all(|&x| (x - 1.0).abs() < 1e-5));

    // StereoPannerNode hard left & hard right
    let mut pan_ctx = OfflineAudioContext::new(2, 128, sr).unwrap();
    let p_osc = pan_ctx.create_oscillator();
    let panner = pan_ctx.create_stereo_panner();
    pan_ctx.connect(p_osc, panner).unwrap();
    pan_ctx.connect(panner, pan_ctx.destination()).unwrap();
    if let AudioNodeKind::Oscillator(o) = pan_ctx.node_mut(p_osc).unwrap() {
        o.start(0.0);
    }
    if let AudioNodeKind::StereoPanner(p) = pan_ctx.node_mut(panner).unwrap() {
        p.pan.set_value(-1.0);
    }
    let p_buf = pan_ctx.start_rendering().unwrap();
    let r_energy: f32 = p_buf.channel_data(1).unwrap().iter().map(|x| x * x).sum();
    let l_energy: f32 = p_buf.channel_data(0).unwrap().iter().map(|x| x * x).sum();
    assert!(l_energy > 10.0);
    assert!(r_energy < 1e-5);

    // DelayNode, DynamicsCompressorNode, AudioBufferSourceNode, PeriodicWave
    let mut fx_ctx = OfflineAudioContext::new(1, 512, sr).unwrap();
    let src = fx_ctx.create_buffer_source();
    let dly = fx_ctx.create_delay(1.0).unwrap();
    let comp = fx_ctx.create_dynamics_compressor();
    fx_ctx.connect(src, dly).unwrap();
    fx_ctx.connect(dly, comp).unwrap();
    fx_ctx.connect(comp, fx_ctx.destination()).unwrap();

    let wave = PeriodicWave::new(vec![0.0, 0.0], vec![0.0, 1.0]).unwrap();
    assert!((wave.sample(0.25) - 1.0).abs() < 1e-5);
    let mut pcm = vec![0.0_f32; 256];
    for (i, s) in pcm.iter_mut().enumerate() {
        *s = (TAU * (i as f32) / 32.0).sin() * 2.0;
    }
    let ab = AudioBuffer::from_channels(vec![pcm], sr).unwrap();
    if let AudioNodeKind::BufferSource(bs) = fx_ctx.node_mut(src).unwrap() {
        bs.buffer = Some(ab);
        bs.loop_enabled = true;
        bs.start(0.0, None, None);
    }
    if let AudioNodeKind::Delay(d) = fx_ctx.node_mut(dly).unwrap() {
        d.delay_time.set_value(128.0 / sr);
    }
    let fx_out = fx_ctx.start_rendering().unwrap();
    // First 128 samples delayed -> silent; later samples compressed
    assert!(fx_out.channel_data(0).unwrap()[..128].iter().all(|&x| x.abs() < 1e-6));
    if let AudioNodeKind::DynamicsCompressor(c) = fx_ctx.node(comp).unwrap() {
        assert!(c.reduction() < 0.0);
    }
}

#[test]
fn test_media_session_and_pip_controller() {
    let mut ms = MediaSession::new();
    ms.set_metadata(Some(MediaMetadata {
        title: "Nirvana Track".into(),
        artist: "Browser Engine".into(),
        album: "Phase 12".into(),
        artwork: vec![],
    }));
    ms.set_playback_state(MediaPlaybackState::Playing);
    let pos = MediaPositionState::new(120.0, 1.0, 30.0).unwrap();
    ms.set_position_state(Some(pos)).unwrap();
    assert!((ms.position_state().unwrap().position_at(15.0) - 45.0).abs() < 1e-6);

    ms.set_action_handler(MediaSessionAction::Play, true);
    ms.set_action_handler(MediaSessionAction::SeekTo, true);
    assert!(ms.dispatch_action(MediaSessionActionDetails::simple(MediaSessionAction::Play)));
    assert!(!ms.dispatch_action(MediaSessionActionDetails::simple(MediaSessionAction::Pause)));
    assert_eq!(ms.drain_actions().len(), 1);

    let mut pip = PictureInPictureController::new();
    assert_eq!(pip.state(), PictureInPictureState::Inactive);
    pip.request_picture_in_picture().unwrap();
    assert_eq!(pip.state(), PictureInPictureState::Entering);
    pip.complete_enter(640, 360).unwrap();
    assert!(pip.is_active());
    pip.resize_window(800, 450).unwrap();
    assert_eq!(pip.window().unwrap().width, 800);
    pip.exit_picture_in_picture().unwrap();
    pip.complete_exit().unwrap();
    assert_eq!(pip.state(), PictureInPictureState::Inactive);
}
