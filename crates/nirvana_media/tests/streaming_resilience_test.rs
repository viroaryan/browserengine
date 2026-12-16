#![forbid(unsafe_code)]

use nirvana_media::streaming_resilience::{
    AbrRecoveryConfig, AbrRecoveryController, AbrRungSpec, AbrSwitchDecision, BoxSizeKind,
    CodedFrameRecord, ContainerAnomaly, ContainerAnomalyKind, ContainerFormatKind,
    ContainerSanitizer, DecoderImplementation, DEFAULT_MOBILE_MSE_QUOTA_BYTES,
    DeterministicJitterRng, EvictionPhase, GopSeekIndex, H264NalSanitizer, HttpFailureKind,
    KeyframeIndexEntry, LiveDriftAction, ManifestPollSnapshot, ManifestRefreshReason,
    ManifestStallDetector, MediaDecoderFallbackPlanner, MirrorCircuitState, MirrorEndpoint,
    MirrorEndpointPool, MseQuotaConfig, MseSourceQuotaGovernor, MseStreamBoundsValidator,
    MseSwitchStateRegistry, PlaybackErrorClass, PlaybackErrorContext, RebufferCause,
    RecoveryAction, SanitizedFormat, SeekSnapMode, SegmentFetchPolicy, SegmentRetryDecision,
    SegmentRetryStateMachine, StreamingHealthJson, StreamingHealthReport, StreamingHealthStatus,
    StreamingResilienceError, StreamingSessionConfig, StreamingSessionCoordinator,
    ThroughputEwmaTracker, ThroughputSample,
};

// ============================================================================
// Binary Fixture Builders (ISO-BMFF/fMP4, WebM/EBML, H.264 Annex-B/AVCC)
// ============================================================================

fn make_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn make_full_box(fourcc: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.push(version);
    payload.push(((flags >> 16) & 0xFF) as u8);
    payload.push(((flags >> 8) & 0xFF) as u8);
    payload.push((flags & 0xFF) as u8);
    payload.extend_from_slice(body);
    make_box(fourcc, &payload)
}

fn make_valid_fmp4_fragment(track_id: u32, cts_offsets: &[i32]) -> Vec<u8> {
    let ftyp = make_box(b"ftyp", b"isom\x00\x00\x02\x00isomiso6");
    let mfhd = make_full_box(b"mfhd", 0, 0, &1u32.to_be_bytes());

    let mut tfhd_body = Vec::new();
    tfhd_body.extend_from_slice(&track_id.to_be_bytes());
    let tfhd = make_full_box(b"tfhd", 0, 0x020000, &tfhd_body);

    // trun version 1 with sample_duration (0x100) + sample_size (0x200) + cts_offset (0x800)
    let flags = 0x0001 | 0x0100 | 0x0200 | 0x0800;
    let mut trun_body = Vec::new();
    trun_body.extend_from_slice(&(cts_offsets.len() as u32).to_be_bytes());
    trun_body.extend_from_slice(&128i32.to_be_bytes()); // data_offset
    for &cts in cts_offsets {
        trun_body.extend_from_slice(&3000u32.to_be_bytes()); // duration
        trun_body.extend_from_slice(&16u32.to_be_bytes()); // size
        trun_body.extend_from_slice(&cts.to_be_bytes()); // signed CTS offset (v1)
    }
    let trun = make_full_box(b"trun", 1, flags, &trun_body);

    let mut traf_payload = Vec::new();
    traf_payload.extend_from_slice(&tfhd);
    traf_payload.extend_from_slice(&trun);
    let traf = make_box(b"traf", &traf_payload);

    let mut moof_payload = Vec::new();
    moof_payload.extend_from_slice(&mfhd);
    moof_payload.extend_from_slice(&traf);
    let moof = make_box(b"moof", &moof_payload);

    let mdat_payload = vec![0xAAu8; cts_offsets.len() * 16];
    let mdat = make_box(b"mdat", &mdat_payload);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moof);
    out.extend_from_slice(&mdat);
    out
}

fn encode_ebml_size_1byte(len: usize) -> u8 {
    debug_assert!(len < 127);
    0x80 | (len as u8)
}

fn make_ebml_elem(id_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id_bytes.len() + 1 + payload.len());
    out.extend_from_slice(id_bytes);
    out.push(encode_ebml_size_1byte(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn sample_abr_rungs() -> Vec<AbrRungSpec> {
    vec![
        AbrRungSpec::audio_only("audio_64k", 64_000, "mp4a.40.2"),
        AbrRungSpec::video("240p", 400_000, 426, 240, 30.0, "avc1.4d4015", false),
        AbrRungSpec::video("480p", 1_000_000, 854, 480, 30.0, "avc1.4d401f", false),
        AbrRungSpec::video("720p", 2_500_000, 1280, 720, 30.0, "avc1.4d401f", false),
        AbrRungSpec::video("1080p", 5_000_000, 1920, 1080, 60.0, "avc1.64002a", false),
        AbrRungSpec::video("4k_hdr10", 14_000_000, 3840, 2160, 60.0, "hvc1.2.4.L150", true),
    ]
}

fn sample_mirrors() -> Vec<MirrorEndpoint> {
    vec![
        MirrorEndpoint::new("cdn_primary", "https://cdn1.example.com/vod/", 0).unwrap(),
        MirrorEndpoint::new("cdn_backup", "https://cdn2.example.com/vod/", 1).unwrap(),
        MirrorEndpoint::new("cdn_edge", "https://edge3.example.net/vod/", 2).unwrap(),
    ]
}

// ============================================================================
// Tests 1-7: MSE Bounds Validation, Switch Registry & 48 MiB Quota Governor
// ============================================================================

#[test]
fn test_mse_bounds_open_reader_validation_and_clamping() {
    let v = MseStreamBoundsValidator::default();

    // Valid open params
    let ok = v.validate_open_params(42, 1, 12.5).unwrap();
    assert_eq!(ok.source_id, 42);
    assert_eq!(ok.track_index, 1);
    assert_eq!(ok.start_time_us, 12_500_000);
    assert!(!ok.was_clamped);

    // Negative source_id or track rejected in both strict and clamping mode
    assert!(matches!(
        v.validate_open_params(-1, 0, 0.0),
        Err(StreamingResilienceError::InvalidIdentifier { .. })
    ));
    assert!(matches!(
        v.clamp_open_params(1, -3, 0.0),
        Err(StreamingResilienceError::InvalidIdentifier { .. })
    ));

    // Track exceeding max_track_index rejected
    assert!(matches!(
        v.validate_open_params(1, 500, 0.0),
        Err(StreamingResilienceError::InvalidBounds { .. })
    ));

    // NaN / Inf rejected
    assert!(matches!(
        v.clamp_open_params(1, 0, f64::NAN),
        Err(StreamingResilienceError::InvalidTimestamp { .. })
    ));
    assert!(matches!(
        v.clamp_open_params(1, 0, f64::INFINITY),
        Err(StreamingResilienceError::InvalidTimestamp { .. })
    ));

    // Negative finite start time rejected in strict mode, clamped to 0.0 in clamp mode
    assert!(v.validate_open_params(1, 0, -2.5).is_err());
    let clamped = v.clamp_open_params(1, 0, -2.5).unwrap();
    assert!(clamped.was_clamped);
    assert_eq!(clamped.start_time_secs, 0.0);
    assert_eq!(clamped.start_time_us, 0);
}

#[test]
fn test_mse_bounds_read_span_overflow_and_negative_guards() {
    let v = MseStreamBoundsValidator::new(16, 1024, 64 * 1024).unwrap();

    // Negative offset & negative len rejected
    assert!(matches!(
        v.validate_read_span(100, -1, 10),
        Err(StreamingResilienceError::InvalidBounds { .. })
    ));
    assert!(matches!(
        v.validate_read_span(100, 0, -5),
        Err(StreamingResilienceError::InvalidBounds { .. })
    ));

    // Integer overflow offset + len rejected cleanly
    assert!(matches!(
        v.validate_read_span(100, i64::MAX, i64::MAX),
        Err(StreamingResilienceError::IntegerOverflow { .. })
    ));

    // Offset past buffer capacity rejected
    assert!(matches!(
        v.validate_read_span(100, 101, 10),
        Err(StreamingResilienceError::InvalidBounds { .. })
    ));

    // Exact capacity offset returns EOF zero-len span
    let eof_span = v.validate_read_span(100, 100, 10).unwrap();
    assert!(eof_span.eof);
    assert_eq!(eof_span.len, 0);

    // Clamping to available capacity and max_single_read_bytes
    let clamped_buf = v.validate_read_span(500, 450, 200).unwrap();
    assert!(clamped_buf.clamped);
    assert_eq!(clamped_buf.offset, 450);
    assert_eq!(clamped_buf.len, 50);
    assert_eq!(clamped_buf.end(), 500);

    let clamped_chunk = v.validate_read_span(4096, 100, 3000).unwrap();
    assert!(clamped_chunk.clamped);
    assert_eq!(clamped_chunk.len, 1024);

    // Safe copy without panicking
    let mut dst = vec![0u8; 4096];
    let src = vec![0x7Au8; 2000];
    let copied = clamped_chunk.copy_from_slice_clamped(&mut dst, &src);
    assert_eq!(copied, 1024);
    assert!(dst[100..1124].iter().all(|&b| b == 0x7A));

    // Negative reader_id in validate_read_request rejected
    assert!(matches!(
        v.validate_read_request(-7, 512, 0, 64),
        Err(StreamingResilienceError::InvalidIdentifier { .. })
    ));
}

#[test]
fn test_mse_bounds_seek_target_clamping_and_seekable_ranges() {
    let v = MseStreamBoundsValidator::default();
    let ranges = vec![(5_000_000, 15_000_000), (25_000_000, 40_000_000)];

    // Inside range stays exact
    let in_range = v
        .validate_seek_target_us(10.0, Some(60.0), &ranges)
        .unwrap();
    assert_eq!(in_range, 10_000_000);

    // Gap between ranges snaps to nearest boundary (18s is closer to 15s than 25s)
    let gap_snap = v
        .validate_seek_target_us(18.0, Some(60.0), &ranges)
        .unwrap();
    assert_eq!(gap_snap, 15_000_000);

    // Past duration clamps to duration then nearest seekable end (40s)
    let past_dur = v
        .validate_seek_target_us(120.0, Some(60.0), &ranges)
        .unwrap();
    assert_eq!(past_dur, 40_000_000);

    // NaN rejected
    assert!(v.validate_seek_target_us(f64::NAN, Some(60.0), &ranges).is_err());
}

#[test]
fn test_mse_switch_registry_per_reader_isolation() {
    let mut reg = MseSwitchStateRegistry::new();
    reg.register_reader(10);
    reg.register_reader(20);

    // No pending switch initially
    assert_eq!(reg.consume_switch_time(10).unwrap(), None);
    assert!(matches!(
        reg.consume_switch_time(999),
        Err(StreamingResilienceError::UnknownReader { reader_id: 999 })
    ));

    // Record switch on reader 10 without affecting reader 20
    let gen1 = reg
        .record_switch(
            10,
            14.25,
            Some("avc1.4d401f".to_string()),
            Some("avc1.64002a".to_string()),
        )
        .unwrap();
    let gen2 = reg.record_switch(20, -1.0, None, None).unwrap();
    assert!(gen2 > gen1);

    // Reader 10 consumes its own timestamp; reader 20 still has its clamped 0.0 switch
    assert_eq!(reg.consume_switch_time(10).unwrap(), Some(14.25));
    assert_eq!(reg.consume_switch_time(10).unwrap(), None);
    assert_eq!(reg.consume_switch_time(20).unwrap(), Some(0.0));

    // Non-finite switch time rejected
    assert!(reg.record_switch(10, f64::NAN, None, None).is_err());
    assert!(reg.close_reader(10));
    assert_eq!(reg.active_reader_count(), 1);
}

#[test]
fn test_mse_quota_governor_mobile_48mib_back_buffer_gop_eviction() {
    let mut gov = MseSourceQuotaGovernor::mobile_default();
    assert_eq!(gov.config().quota_bytes, DEFAULT_MOBILE_MSE_QUOTA_BYTES);

    // Append 24 GOPs of 2 MiB each (total 48 MiB), 1 second per GOP (2 frames per GOP).
    // Playhead is at 20.5s, so GOPs 0..=17 (end <= 18.0s < 20.5s - 2.0s) are safe back-buffer.
    let mut next_frame_id = 1u64;
    let mut saw_back_eviction = false;
    for gop in 0..24i64 {
        let base_pts = gop * 1_000_000;
        let playhead = if gop >= 20 { 20_500_000 } else { base_pts + 500_000 };
        let f0 = CodedFrameRecord {
            frame_id: next_frame_id,
            track_id: 1,
            pts_us: base_pts,
            dts_us: base_pts,
            duration_us: 500_000,
            byte_size: 1_200_000,
            is_keyframe: true,
            init_segment_id: 1,
        };
        next_frame_id += 1;
        let f1 = CodedFrameRecord {
            frame_id: next_frame_id,
            track_id: 1,
            pts_us: base_pts + 500_000,
            dts_us: base_pts + 500_000,
            duration_us: 500_000,
            byte_size: 800_000,
            is_keyframe: false,
            init_segment_id: 1,
        };
        next_frame_id += 1;

        let p0 = gov.append_frame(f0, playhead).unwrap();
        let p1 = gov.append_frame(f1, playhead).unwrap();
        for ev in p0.evictions.iter().chain(p1.evictions.iter()) {
            saw_back_eviction = true;
            assert_eq!(ev.phase, EvictionPhase::BackBuffer);
            // Strictly before playhead - safety_margin (2s)
            assert!(ev.end_pts_us <= playhead - 2_000_000);
            // Every evicted range had both frames (whole GOP evicted, never partial!)
            assert_eq!(ev.frames_removed, 2);
            assert_eq!(ev.bytes_freed, 2_000_000);
        }
    }

    assert!(saw_back_eviction);
    assert!(gov.used_bytes() <= DEFAULT_MOBILE_MSE_QUOTA_BYTES);
    // Playhead GOP [20s..21s] must still be intact
    assert!(gov.playhead_gop_id(20_500_000).is_some());
    let metrics = gov.metrics();
    assert!(metrics.back_buffer_eviction_gops > 0);
    assert_eq!(metrics.quota_rejections, 0);
}

#[test]
fn test_mse_quota_governor_forward_tail_eviction_and_quota_exceeded() {
    let cfg = MseQuotaConfig {
        quota_bytes: 10_000,
        high_watermark_ratio: 0.80,
        low_watermark_ratio: 0.60,
        back_buffer_safety_margin_us: 2_000_000,
        min_forward_buffer_us: 3_000_000,
        require_keyframe_aligned_eviction: true,
    };
    let mut gov = MseSourceQuotaGovernor::new(cfg).unwrap();

    // Playhead at 0.5s. Buffer GOPs at [0..1s], [1..2s], [2..3s], [5..6s], [8..9s], each 2000B.
    // On appending [8..9s] (projected 10,000 > 8,000 high watermark), [5..6s] is evicted from forward tail;
    // then appending [2.5..3.0s] (2,000B) evicts [8..9s] from the furthest forward tail.
    for (idx, start_s) in [0i64, 1, 2, 5, 8].into_iter().enumerate() {
        let frame = CodedFrameRecord {
            frame_id: (idx + 1) as u64,
            track_id: 1,
            pts_us: start_s * 1_000_000,
            dts_us: start_s * 1_000_000,
            duration_us: 1_000_000,
            byte_size: 2_000,
            is_keyframe: true,
            init_segment_id: 1,
        };
        let _ = gov.append_frame(frame, 500_000).unwrap();
    }
    let _ = gov
        .append_frame(
            CodedFrameRecord {
                frame_id: 6,
                track_id: 1,
                pts_us: 3_000_000,
                dts_us: 3_000_000,
                duration_us: 500_000,
                byte_size: 2_000,
                is_keyframe: true,
                init_segment_id: 1,
            },
            500_000,
        )
        .unwrap();

    // Furthest forward tail ([5..6s], then [8..9s]) evicted while [0..1s]..[3..3.5s] remain
    let summaries = gov.gop_summaries();
    assert!(summaries.iter().any(|g| g.start_pts_us == 0));
    assert!(summaries.iter().all(|g| g.start_pts_us < 5_000_000));
    assert!(gov.metrics().forward_tail_eviction_gops >= 2);

    // Appending a frame larger than total quota returns QuotaExceeded gracefully
    let giant = CodedFrameRecord {
        frame_id: 99,
        track_id: 1,
        pts_us: 10_000_000,
        dts_us: 10_000_000,
        duration_us: 1_000_000,
        byte_size: 12_000,
        is_keyframe: true,
        init_segment_id: 1,
    };
    assert!(matches!(
        gov.append_frame(giant, 500_000),
        Err(StreamingResilienceError::QuotaExceeded { .. })
    ));
    assert_eq!(gov.metrics().quota_rejections, 1);
}

#[test]
fn test_mse_quota_governor_keyframe_aligned_range_removal_and_ranges() {
    let mut gov = MseSourceQuotaGovernor::new(MseQuotaConfig::mobile_low_ram_24mib()).unwrap();
    for gop in 0..4i64 {
        let f = CodedFrameRecord {
            frame_id: (gop + 1) as u64,
            track_id: 1,
            pts_us: gop * 2_000_000,
            dts_us: gop * 2_000_000,
            duration_us: 2_000_000,
            byte_size: 100_000,
            is_keyframe: true,
            init_segment_id: 1,
        };
        let _ = gov.append_frame(f, 0).unwrap();
    }
    assert_eq!(gov.buffered_ranges_us(), vec![(0, 8_000_000)]);

    // Remove [2s, 6s) -> drops GOPs [2..4s] and [4..6s]
    let freed = gov.remove_gop_aligned_range(2_000_000, 6_000_000).unwrap();
    assert_eq!(freed, 200_000);
    assert_eq!(
        gov.buffered_ranges_us(),
        vec![(0, 2_000_000), (6_000_000, 8_000_000)]
    );
    assert!(gov.remove_gop_aligned_range(5_000_000, 5_000_000).is_err());
}

// ============================================================================
// Tests 8-13: HLS/DASH Segment Retry, Jitter, Mirror Failover & Live Drift
// ============================================================================

#[test]
fn test_segment_retry_decorrelated_jitter_determinism_and_bounds() {
    let mut rng_a = DeterministicJitterRng::new(0x1234_5678);
    let mut rng_b = DeterministicJitterRng::new(0x1234_5678);

    let mut prev = 200u64;
    for _ in 0..32 {
        let d_a = rng_a.decorrelated_jitter_ms(200, prev, 8_000);
        let d_b = rng_b.decorrelated_jitter_ms(200, prev, 8_000);
        assert_eq!(d_a, d_b);
        assert!((200..=8_000).contains(&d_a));
        prev = d_a;
    }
}

#[test]
fn test_segment_retry_429_retry_after_and_long_wait_failover() {
    let mut pool = MirrorEndpointPool::new(sample_mirrors(), 3, 2_000, 20_000).unwrap();
    let policy = SegmentFetchPolicy::mobile_default();
    let mut sm =
        SegmentRetryStateMachine::new(10, "seg_010.m4s", "cdn_primary", 1_000, 77, policy);

    // Short Retry-After (1200ms) -> honors delay on same mirror
    let d1 = sm.on_failure(HttpFailureKind::TooManyRequests429, Some(1_200), &mut pool, 1_100);
    assert!(matches!(
        d1,
        SegmentRetryDecision::RetrySameMirror { delay_ms: 1_200, .. }
    ));

    // Long Retry-After (15000ms > 2000ms) -> immediately fails over to healthy backup mirror
    let d2 = sm.on_failure(HttpFailureKind::TooManyRequests429, Some(15_000), &mut pool, 2_300);
    match d2 {
        SegmentRetryDecision::FailoverToMirror {
            from_mirror_id,
            to_mirror_id,
            url,
            ..
        } => {
            assert_eq!(from_mirror_id, "cdn_primary");
            assert_ne!(to_mirror_id, "cdn_primary");
            assert!(url.ends_with("seg_010.m4s"));
        }
        other => panic!("expected FailoverToMirror, got {other:?}"),
    }
}

#[test]
fn test_segment_retry_403_referer_drop_and_410_manifest_refresh() {
    let mut pool = MirrorEndpointPool::new(sample_mirrors(), 2, 2_000, 20_000).unwrap();
    let policy = SegmentFetchPolicy::mobile_default();
    let mut sm =
        SegmentRetryStateMachine::new(55, "chunk_55.m4s", "cdn_primary", 10_000, 99, policy);

    // First 403 drops Referer and retries same mirror
    let d1 = sm.on_failure(HttpFailureKind::Forbidden403, None, &mut pool, 10_200);
    assert!(matches!(
        d1,
        SegmentRetryDecision::RetrySameMirror { drop_referer: true, .. }
    ));

    // Second 403 (with Referer already dropped) requests manifest refresh
    let d2 = sm.on_failure(HttpFailureKind::Forbidden403, None, &mut pool, 10_600);
    assert!(matches!(
        d2,
        SegmentRetryDecision::RefreshManifestAndRetry {
            reason: ManifestRefreshReason::AuthTokenExpired403,
            ..
        }
    ));

    // 410 Gone requests manifest refresh once more (within max_manifest_refreshes_per_segment=2)
    let d3 = sm.on_failure(HttpFailureKind::Gone410, None, &mut pool, 11_000);
    assert!(matches!(
        d3,
        SegmentRetryDecision::RefreshManifestAndRetry {
            reason: ManifestRefreshReason::SegmentGone410,
            ..
        }
    ));

    // Exhaustion aborts cleanly
    let _ = sm.on_failure(HttpFailureKind::ServerError5xx(502), None, &mut pool, 11_500);
    let _ = sm.on_failure(HttpFailureKind::ServerError5xx(502), None, &mut pool, 12_000);
    let d6 = sm.on_failure(HttpFailureKind::ServerError5xx(502), None, &mut pool, 12_500);
    assert!(matches!(d6, SegmentRetryDecision::Abort { attempts_made: 6, .. }));
}

#[test]
fn test_mirror_pool_circuit_breaker_open_half_open_recovery() {
    let mut pool = MirrorEndpointPool::new(sample_mirrors(), 2, 2_000, 16_000).unwrap();

    // 2 consecutive 5xx failures trip cdn_primary Open
    pool.record_failure("cdn_primary", HttpFailureKind::ServerError5xx(503), 1_000);
    pool.record_failure("cdn_primary", HttpFailureKind::Timeout, 1_500);

    let primary = pool.mirrors().iter().find(|m| m.id == "cdn_primary").unwrap();
    assert!(matches!(primary.circuit, MirrorCircuitState::Open { .. }));
    assert!(!primary.is_available_at(2_000));

    // Selecting best mirror picks cdn_backup instead
    let selected = pool.select_best_mirror(2_000, None).unwrap();
    assert_ne!(selected.id, "cdn_primary");

    // After cooldown expires (1500 + 2000 = 3500), refresh transitions to HalfOpen
    pool.refresh_circuits(3_600);
    let primary_half = pool.mirrors().iter().find(|m| m.id == "cdn_primary").unwrap();
    assert!(matches!(
        primary_half.circuit,
        MirrorCircuitState::HalfOpen { probe_in_flight: false }
    ));

    // Recording success heals circuit back to Closed
    pool.record_success("cdn_primary", 95, 512 * 1024);
    let primary_healed = pool.mirrors().iter().find(|m| m.id == "cdn_primary").unwrap();
    assert_eq!(primary_healed.circuit, MirrorCircuitState::Closed);
    assert_eq!(primary_healed.consecutive_failures, 0);
}

#[test]
fn test_mirror_pool_url_rewriting_preserves_path_and_query() {
    let pool = MirrorEndpointPool::new(sample_mirrors(), 3, 2_000, 20_000).unwrap();

    let rel = pool
        .rewrite_segment_url("cdn_backup", "live/seg_42.m4s?token=abc")
        .unwrap();
    assert_eq!(rel, "https://cdn2.example.com/vod/live/seg_42.m4s?token=abc");

    let abs = pool
        .rewrite_segment_url("cdn_edge", "https://cdn1.example.com/vod/seg_99.m4s?hd=1")
        .unwrap();
    assert_eq!(abs, "https://edge3.example.net/vod/vod/seg_99.m4s?hd=1");

    assert!(pool.rewrite_segment_url("unknown", "seg.m4s").is_err());
    assert!(pool.rewrite_segment_url("cdn_primary", "   ").is_err());
}

#[test]
fn test_manifest_stall_detector_and_live_dvr_drift_actions() {
    let mut detector = ManifestStallDetector::new(3.0, 15_000_000, 3.0, 3);

    // Normal target latency (live edge 60s, target_dur 4s -> desired = 48s)
    let snap1 = ManifestPollSnapshot {
        polled_at_ms: 10_000,
        media_sequence: 100,
        dvr_window_start_us: 20_000_000,
        live_edge_us: 60_000_000,
        target_duration_us: 4_000_000,
        has_endlist: false,
    };
    assert_eq!(
        detector.record_poll(snap1, 48_000_000),
        LiveDriftAction::HoldNormalRate
    );

    // Slightly lagging (playhead at 44s vs desired 48s -> smooth catch-up)
    let snap2 = ManifestPollSnapshot {
        polled_at_ms: 14_000,
        media_sequence: 101,
        ..snap1
    };
    match detector.record_poll(snap2, 44_000_000) {
        LiveDriftAction::CatchUpRate(rate) => assert!(rate > 1.0 && rate <= 1.08),
        other => panic!("expected CatchUpRate, got {other:?}"),
    }

    // Playhead outside DVR window -> immediate hard seek to live edge
    assert_eq!(
        detector.evaluate_live_drift(snap2, 10_000_000),
        LiveDriftAction::SeekToLiveEdge {
            target_us: 48_000_000
        }
    );

    // Too close to live edge -> gentle slowdown
    assert_eq!(
        detector.evaluate_live_drift(snap2, 52_000_000),
        LiveDriftAction::SlowDownRate(0.96)
    );

    // Repeated polls without sequence advancement trigger ManifestStaleRefresh
    for step in 1..=3 {
        let stale = ManifestPollSnapshot {
            polled_at_ms: 14_000 + step * 5_000,
            media_sequence: 101,
            ..snap2
        };
        let act = detector.record_poll(stale, 48_000_000);
        if step == 3 {
            assert_eq!(act, LiveDriftAction::ManifestStaleRefresh);
        }
    }

    // ENDLIST ends stream cleanly
    let ended = ManifestPollSnapshot {
        has_endlist: true,
        ..snap2
    };
    assert_eq!(detector.record_poll(ended, 48_000_000), LiveDriftAction::StreamEnded);
}

// ============================================================================
// Tests 14-18: ABR Stall Recovery, Hysteresis, Audio-Only & GOP Seek Index
// ============================================================================

#[test]
fn test_abr_throughput_ewma_ignores_cache_and_tracks_oscillation() {
    let mut ewma = ThroughputEwmaTracker::new(3.0, 10.0, 16 * 1024);

    // Cached or tiny samples are ignored
    ewma.add_sample(ThroughputSample {
        bytes: 500_000,
        duration_ms: 10,
        timestamp_ms: 100,
        from_cache: true,
    });
    ewma.add_sample(ThroughputSample {
        bytes: 1_024,
        duration_ms: 10,
        timestamp_ms: 200,
        from_cache: false,
    });
    assert_eq!(ewma.sample_count(), 0);
    assert_eq!(ewma.conservative_bps(), None);

    // Oscillating cellular samples (1 Mbps -> 12 Mbps -> 1.5 Mbps -> 10 Mbps)
    for (i, bytes) in [250_000usize, 3_000_000, 375_000, 2_500_000]
        .into_iter()
        .enumerate()
    {
        ewma.add_sample(ThroughputSample {
            bytes,
            duration_ms: 2_000,
            timestamp_ms: 1_000 + (i as u64) * 2_000,
            from_cache: false,
        });
    }
    assert_eq!(ewma.sample_count(), 4);
    assert!(ewma.conservative_bps().is_some());
    assert!(ewma.oscillation_index() > 0.30);
}

#[test]
fn test_abr_stall_immediate_drop_and_upgrade_hysteresis() {
    let cfg = AbrRecoveryConfig {
        min_upgrade_dwell_ms: 5_000,
        post_stall_upgrade_cooldown_ms: 10_000,
        min_upgrade_buffer_us: 8_000_000,
        stall_drop_rungs: 2,
        ..AbrRecoveryConfig::default()
    };
    let mut abr = AbrRecoveryController::new(sample_abr_rungs(), cfg).unwrap();

    // Feed high bandwidth (8 Mbps) to climb up to 1080p step-by-step
    for step in 0..4 {
        abr.record_download_sample(ThroughputSample {
            bytes: 2_000_000,
            duration_ms: 2_000,
            timestamp_ms: 10_000 + step * 6_000,
            from_cache: false,
        });
        let _ = abr.evaluate_next_segment(15_000_000, 10_000 + step * 6_000);
    }
    assert!(abr.active_rung().bitrate_bps >= 2_500_000);

    // Stall hits -> immediate drop by up to 2 rungs
    let stall_decision = abr.on_rebuffer_stall(1_800, 200_000, RebufferCause::NetworkUnderrun, 35_000);
    assert!(matches!(
        stall_decision,
        AbrSwitchDecision::Downgrade { immediate: true, .. }
    ));

    // Even with a transient 20 Mbps spike 2s later, cooldown & hysteresis block immediate ping-pong!
    abr.record_download_sample(ThroughputSample {
        bytes: 5_000_000,
        duration_ms: 2_000,
        timestamp_ms: 37_000,
        from_cache: false,
    });
    let hold_decision = abr.evaluate_next_segment(12_000_000, 37_000);
    assert!(matches!(hold_decision, AbrSwitchDecision::Hold { .. }));
}

#[test]
fn test_abr_audio_only_emergency_entry_and_recovery_dwell() {
    let cfg = AbrRecoveryConfig {
        audio_only_stall_threshold: 3,
        audio_only_recovery_dwell_ms: 15_000,
        min_upgrade_buffer_us: 8_000_000,
        ..AbrRecoveryConfig::default()
    };
    let mut abr = AbrRecoveryController::new(sample_abr_rungs(), cfg).unwrap();

    // 3 stalls inside 60s window trigger audio-only emergency fallback
    let _ = abr.on_rebuffer_stall(1_200, 100_000, RebufferCause::NetworkUnderrun, 1_000);
    let _ = abr.on_rebuffer_stall(1_400, 50_000, RebufferCause::SegmentTimeout, 8_000);
    let third = abr.on_rebuffer_stall(2_000, 0, RebufferCause::NetworkUnderrun, 15_000);

    assert!(matches!(
        third,
        AbrSwitchDecision::EnterAudioOnlyFallback { .. }
    ));
    assert!(abr.is_audio_only_emergency());
    assert!(abr.active_rung().is_audio_only);

    // During dwell (20s < 15s + 15s), stays in audio-only emergency
    abr.record_download_sample(ThroughputSample {
        bytes: 1_500_000,
        duration_ms: 2_000,
        timestamp_ms: 22_000,
        from_cache: false,
    });
    assert!(matches!(
        abr.evaluate_next_segment(12_000_000, 22_000),
        AbrSwitchDecision::Hold { .. }
    ));

    // After sliding window clears (80s) and dwell expires with healthy bandwidth, exits to lowest video
    abr.record_download_sample(ThroughputSample {
        bytes: 1_500_000,
        duration_ms: 2_000,
        timestamp_ms: 80_000,
        from_cache: false,
    });
    let exit = abr.evaluate_next_segment(12_000_000, 80_000);
    assert!(matches!(exit, AbrSwitchDecision::ExitAudioOnlyFallback { .. }));
    assert!(!abr.is_audio_only_emergency());
    assert!(!abr.active_rung().is_audio_only);
}

#[test]
fn test_abr_10bit_hdr_filtering_and_rung_blacklisting() {
    let mut rungs = sample_abr_rungs();
    // Keep only 1080p SDR and 4k HDR10 to test stepping onto and off 10-bit
    rungs.retain(|r| r.id == "1080p" || r.id == "4k_hdr10");
    let cfg = AbrRecoveryConfig {
        allow_10bit_hdr: true,
        min_upgrade_dwell_ms: 0,
        min_upgrade_buffer_us: 0,
        ..AbrRecoveryConfig::default()
    };
    let mut abr = AbrRecoveryController::new(rungs, cfg).unwrap();

    // Upgrade to 4k_hdr10
    abr.record_download_sample(ThroughputSample {
        bytes: 6_000_000,
        duration_ms: 1_000,
        timestamp_ms: 1_000,
        from_cache: false,
    });
    let up = abr.evaluate_next_segment(20_000_000, 1_000);
    assert!(matches!(up, AbrSwitchDecision::Upgrade { .. }));
    assert!(abr.active_rung().hdr_10bit);

    // Disabling 10-bit HDR immediately drops back to 1080p SDR
    let filter_drop = abr.set_allow_10bit_hdr(false, 2_000).unwrap();
    assert!(matches!(
        filter_drop,
        AbrSwitchDecision::Downgrade { to_id, .. } if to_id == "1080p"
    ));

    // Blacklisting active rung when no lower SDR exists leaves Hold/None cleanly
    assert!(abr.blacklist_rung("1080p", 3_000).is_none());
}

#[test]
fn test_gop_seek_index_snap_modes_and_prune() {
    let mut index = GopSeekIndex::new();
    for (i, pts_s) in [0i64, 4, 8, 12].into_iter().enumerate() {
        index.insert(KeyframeIndexEntry {
            pts_us: pts_s * 1_000_000,
            dts_us: pts_s * 1_000_000,
            byte_offset: (i as u64) * 100_000,
            byte_size: 50_000,
            segment_seq: i as u64,
        });
    }

    assert_eq!(
        index
            .snap_seek(6_800_000, SeekSnapMode::PreviousKeyframe)
            .unwrap()
            .pts_us,
        4_000_000
    );
    assert_eq!(
        index
            .snap_seek(6_800_000, SeekSnapMode::NearestKeyframe)
            .unwrap()
            .pts_us,
        8_000_000
    );
    assert_eq!(
        index
            .snap_seek(
                7_500_000,
                SeekSnapMode::PreferForwardWithin {
                    max_forward_us: 600_000
                }
            )
            .unwrap()
            .pts_us,
        8_000_000
    );
    assert_eq!(
        index
            .snap_seek(
                5_000_000,
                SeekSnapMode::PreferForwardWithin {
                    max_forward_us: 600_000
                }
            )
            .unwrap()
            .pts_us,
        4_000_000
    );

    assert_eq!(index.prune_before(8_000_000), 2);
    assert_eq!(index.len(), 2);
}

// ============================================================================
// Tests 19-23: Corrupt fMP4, WebM & H.264 Box/NAL Sanitizing Scanners
// ============================================================================

#[test]
fn test_fmp4_scanner_valid_moof_traf_trun_mdat() {
    let valid = make_valid_fmp4_fragment(1, &[0, 1500, 3000]);
    let sanitizer = ContainerSanitizer::default();
    let report = sanitizer.scan_fmp4(&valid);

    assert_eq!(report.format, SanitizedFormat::Fmp4);
    assert!(report.is_clean(), "unexpected anomalies: {:?}", report.anomalies);
    assert!(report.recoverable);
    assert_eq!(report.samples_inspected, 3);
    assert_eq!(report.valid_spans.len(), 3); // ftyp, moof, mdat
    assert!((report.healthy_byte_ratio() - 1.0).abs() < 1e-9);
}

#[test]
fn test_fmp4_scanner_oom_guard_and_oversized_box_recovery() {
    let mut data = make_valid_fmp4_fragment(1, &[0, 3000]);
    let clean_len = data.len();

    // Append an adversarial trun claiming 0x7FFF_FFFF samples (OOM trap if unchecked!)
    let mut bad_trun_body = Vec::new();
    bad_trun_body.extend_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
    bad_trun_body.extend_from_slice(&0u32.to_be_bytes());
    let bad_trun = make_full_box(b"trun", 0, 0x0300, &bad_trun_body);
    let bad_traf = make_box(b"traf", &bad_trun);
    let bad_moof = make_box(b"moof", &bad_traf);
    data.extend_from_slice(&bad_moof);

    // Append an oversized mdat box claiming 2 GiB
    data.extend_from_slice(&0x8000_0000u32.to_be_bytes());
    data.extend_from_slice(b"mdat");
    data.extend_from_slice(&[0x11, 0x22, 0x33]);

    let sanitizer = ContainerSanitizer::default();
    let (sanitized_bytes, report) = sanitizer.sanitize_fmp4_copy(&data);

    assert!(!report.is_clean());
    assert!(report.recoverable);
    assert!(report.anomalies.iter().any(|a| matches!(
        a.kind,
        ContainerAnomalyKind::OomAllocationGuardTriggered { .. }
    )));
    assert!(report.anomalies.iter().any(|a| matches!(
        a.kind,
        ContainerAnomalyKind::TruncatedMdatPayload { .. }
    )));
    // Oversized trailing mdat was stripped while clean prefix boxes survived
    assert!(sanitized_bytes.len() >= clean_len);
    assert!(sanitized_bytes.len() < data.len());

    // Also test box header with size < 8 (invalid size) and extended 64-bit box header
    let invalid_hdr = [0x00, 0x00, 0x00, 0x04, b'm', b'd', b'a', b't'];
    assert!(sanitizer.parse_fmp4_box_header(&invalid_hdr, 0).is_err());

    let mut ext64 = Vec::new();
    ext64.extend_from_slice(&1u32.to_be_bytes());
    ext64.extend_from_slice(b"mdat");
    ext64.extend_from_slice(&20u64.to_be_bytes());
    ext64.extend_from_slice(&[1, 2, 3, 4]);
    let parsed_ext = sanitizer.parse_fmp4_box_header(&ext64, 0).unwrap();
    assert_eq!(parsed_ext.size_kind, BoxSizeKind::Extended64(20));
    assert_eq!(parsed_ext.payload_size, 4);
}

#[test]
fn test_fmp4_sanitizer_fixes_negative_v1_cts_offsets() {
    let with_neg_cts = make_valid_fmp4_fragment(7, &[0, -1500, 3000, -500]);
    let sanitizer = ContainerSanitizer::default();
    let (fixed_bytes, report) = sanitizer.sanitize_fmp4_copy(&with_neg_cts);

    assert_eq!(report.negative_cts_fixed, 2);
    assert_eq!(
        report
            .anomalies
            .iter()
            .filter(|a| matches!(
                a.kind,
                ContainerAnomalyKind::NegativeCtsOffset { track_id: 7, .. }
            ))
            .count(),
        2
    );

    // Re-scanning the sanitized copy should report zero anomalies!
    let recheck = sanitizer.scan_fmp4(&fixed_bytes);
    assert!(recheck.is_clean());
    assert_eq!(recheck.samples_inspected, 4);
}

#[test]
fn test_webm_scanner_ebml_vint_cluster_simpleblock_and_lacing_guards() {
    // Build valid EBML header + Segment containing a Cluster with Timecode + SimpleBlock (keyframe)
    let ebml = make_ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &[0x42, 0x86, 0x81, 0x01]);

    // SimpleBlock: track 1 (0x81), timecode +120 (0x00, 0x78), keyframe flag (0x80), 4 bytes payload
    let simple_block_payload = vec![0x81, 0x00, 0x78, 0x80, 0xDE, 0xAD, 0xBE, 0xEF];
    let simple_block = make_ebml_elem(&[0xA3], &simple_block_payload);
    let timecode = make_ebml_elem(&[0xE7], &[0x00, 0x00]);
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&timecode);
    cluster_body.extend_from_slice(&simple_block);
    let cluster = make_ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);
    let segment = make_ebml_elem(&[0x18, 0x53, 0x80, 0x67], &cluster);

    let mut webm = Vec::new();
    webm.extend_from_slice(&ebml);
    webm.extend_from_slice(&segment);

    let sanitizer = ContainerSanitizer::default();
    let clean_report = sanitizer.scan_webm(&webm);
    assert_eq!(clean_report.format, SanitizedFormat::WebM);
    assert!(clean_report.is_clean(), "anomalies: {:?}", clean_report.anomalies);
    assert_eq!(clean_report.samples_inspected, 1);

    // Validate SimpleBlock fixed lacing vs corrupt Xiph lacing
    let fixed_laced = vec![0x81, 0x00, 0x00, 0x84, 0x01, 1, 2, 3, 4]; // 2 frames * 2 bytes each
    let hdr = ContainerSanitizer::parse_webm_block_header(&fixed_laced).unwrap();
    assert!(hdr.keyframe);
    assert_eq!(hdr.lacing, 2);

    let bad_xiph = vec![0x81, 0x00, 0x00, 0x82, 0x01, 0xFE, 0x01]; // claims 254B in 1B remaining
    assert!(matches!(
        ContainerSanitizer::parse_webm_block_header(&bad_xiph),
        Err(ContainerAnomaly {
            kind: ContainerAnomalyKind::InvalidWebmLacing { lacing_mode: 1 },
            ..
        })
    ));

    // Append truncated trailing EBML element claiming 100 bytes
    webm.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0xE4]); // 0xE4 => size 100
    webm.extend_from_slice(&[0x00, 0x01]);
    let corrupt_report = sanitizer.scan_webm(&webm);
    assert!(!corrupt_report.is_clean());
    assert!(corrupt_report.recoverable);
    assert!(corrupt_report.anomalies.iter().any(|a| matches!(
        a.kind,
        ContainerAnomalyKind::OversizedEbmlElement { .. }
    )));
}

#[test]
fn test_h264_nal_sanitizer_annex_b_and_avcc_and_config() {
    let nal = H264NalSanitizer::default();

    // Annex-B stream with junk prefix, valid SPS (0x67), PPS (0x68), forbidden_bit=1 corrupt NAL (0x85), IDR (0x65)
    let mut annex_b = Vec::new();
    annex_b.extend_from_slice(&[0xFF, 0xEE]); // leading junk
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x4D, 0x40, 0x1F]); // SPS
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01, 0x68, 0xEE, 0x3C, 0x80]); // PPS
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01, 0x85, 0x99, 0x88]); // forbidden_zero_bit=1
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21]); // IDR

    let (clean_bytes, report) = nal.extract_clean_annex_b(&annex_b);
    assert!(report.recoverable);
    assert_eq!(report.nal_units_inspected, 4);
    assert_eq!(report.valid_spans.len(), 3);
    assert_eq!(report.skipped_spans.len(), 1);
    assert!(!clean_bytes.is_empty());

    // AVCC 4-byte length prefix OOM trap (declared 0x7FFF_FFFF bytes)
    let avcc_oom = [0x7F, 0xFF, 0xFF, 0xFF, 0x65, 0x01];
    let (_, avcc_anoms) = nal.scan_avcc_samples(&avcc_oom, 4);
    assert!(avcc_anoms.iter().any(|a| matches!(
        a.kind,
        ContainerAnomalyKind::OomAllocationGuardTriggered { .. }
    )));

    // AVCDecoderConfigurationRecord validation (truncated SPS length)
    let bad_avcc_cfg = [1, 0x4D, 0x40, 0x1F, 0xFF, 0xE1, 0x00, 0x50, 0x67, 0x4D];
    let cfg_anoms = nal.validate_avcc_decoder_config(&bad_avcc_cfg);
    assert!(cfg_anoms.iter().any(|a| matches!(
        a.kind,
        ContainerAnomalyKind::InvalidSpsPpsLength { kind: "SPS", .. }
    )));
}

// ============================================================================
// Tests 24-26: Decoder Fallback Planner, RFC-8259 JSON & Full Coordinator
// ============================================================================

#[test]
fn test_playback_error_classification_and_fallback_planner() {
    assert_eq!(
        PlaybackErrorClass::classify(None, "MediaCodec decoder initialization failed: c2.qti.avc.decoder"),
        PlaybackErrorClass::HardwareCodecInitFail
    );
    assert_eq!(
        PlaybackErrorClass::classify(None, "Unsupported Main10 10-bit profile on OMX"),
        PlaybackErrorClass::UnsupportedProfile10Bit
    );
    assert_eq!(
        PlaybackErrorClass::classify(Some(403), "HTTP 403 Forbidden denied"),
        PlaybackErrorClass::HttpRefererBlocked
    );
    assert_eq!(
        PlaybackErrorClass::classify(None, "Widevine MediaDrm license timeout"),
        PlaybackErrorClass::DrmLicenseTimeout
    );

    let mut planner = MediaDecoderFallbackPlanner::new();
    let ctx = PlaybackErrorContext {
        url: "https://media.example.org/video/seg1.m4s".to_string(),
        codec: Some("hvc1.2.4.L150".to_string()),
        http_status: None,
        playhead_us: 12_000_000,
        needed_mse_bytes: 2 * 1024 * 1024,
        is_10bit: true,
        detail: "c2.android.hevc.decoder configure failed".to_string(),
    };

    // 1. Hardware -> Software
    let a1 = planner.plan_recovery(PlaybackErrorClass::HardwareCodecInitFail, &ctx, None);
    assert!(matches!(a1, RecoveryAction::SwitchToSoftwareDecoder { .. }));
    assert_eq!(planner.active_decoder(), DecoderImplementation::SoftwareMediaCodec);

    // 2. 10-bit unsupported -> filter 10-bit HDR
    let a2 = planner.plan_recovery(PlaybackErrorClass::UnsupportedProfile10Bit, &ctx, None);
    assert!(matches!(a2, RecoveryAction::DowngradeAbrAndFilter10Bit { .. }));
    assert!(planner.is_10bit_disabled());

    // 3. HTTP Referer blocked -> strips Referer for host once, then mirror failover
    let ref_ctx = PlaybackErrorContext {
        http_status: Some(403),
        detail: "hotlink referer denied".to_string(),
        ..ctx.clone()
    };
    let a3 = planner.plan_recovery(PlaybackErrorClass::HttpRefererBlocked, &ref_ctx, None);
    assert!(matches!(a3, RecoveryAction::RetryWithoutReferer { .. }));
    assert!(planner.should_drop_referer_for_url(&ref_ctx.url));
    let a4 = planner.plan_recovery(PlaybackErrorClass::HttpRefererBlocked, &ref_ctx, None);
    assert!(matches!(a4, RecoveryAction::FailoverMirror { .. }));
}

#[test]
fn test_streaming_health_json_rfc8259_escaping_and_non_finite_safety() {
    let report = StreamingHealthReport {
        session_id: "sess-\"alpha\"\\beta\n\t\u{0007}".to_string(),
        timestamp_ms: 99_999,
        status: StreamingHealthStatus::Recovering,
        resilience_score: 82,
        active_decoder: DecoderImplementation::SoftwareMediaCodec,
        active_abr_rung_id: "720p".to_string(),
        active_abr_bitrate_bps: 2_500_000,
        estimated_throughput_bps: Some(f64::NAN), // must serialize as null!
        in_audio_only_emergency: false,
        ten_bit_disabled: true,
        mse_used_bytes: 12_000_000,
        mse_quota_bytes: DEFAULT_MOBILE_MSE_QUOTA_BYTES,
        mse_evicted_bytes: 4_000_000,
        mse_evicted_gops: 2,
        mse_quota_rejections: 0,
        healthy_mirrors: 2,
        total_mirrors: 3,
        total_rebuffer_count: 1,
        total_rebuffer_ms: 850,
        container_anomalies_detected: 3,
        negative_cts_fixed: 1,
        recoveries_attempted: 2,
        fatal_error_code: None,
        recent_events: Vec::new(),
    };

    let compact = StreamingHealthJson::to_json_string(&report);
    assert!(compact.contains(r#"sess-\"alpha\"\\beta\n\t\u0007"#));
    assert!(compact.contains(r#""estimated_throughput_bps":null"#));
    assert!(compact.contains(r#""status":"recovering""#));
    assert!(compact.contains(r#""fatal_error_code":null"#));
    assert!(!compact.contains("NaN"));

    let pretty = StreamingHealthJson::to_pretty_json_string(&report);
    assert!(pretty.contains('\n'));
    assert!(pretty.contains(r#"  "resilience_score": 82"#));
}

#[test]
fn test_streaming_session_coordinator_end_to_end_resilience_flow() {
    let mut coord = StreamingSessionCoordinator::new(
        "mobile-session-1",
        sample_mirrors(),
        sample_abr_rungs(),
        StreamingSessionConfig::default(),
    )
    .unwrap();

    // 1. Reader open / read validation / per-reader switch
    let open = coord.open_mse_reader(1, 100, 0, -0.5).unwrap();
    assert_eq!(open.start_time_us, 0);
    let read_req = coord.validate_mse_read(1, 1024, 900, 500).unwrap();
    assert_eq!(read_req.span.len, 124);
    coord
        .record_reader_switch(1, 4.5, Some("avc1.4d4015".into()), Some("avc1.4d401f".into()))
        .unwrap();
    assert_eq!(coord.consume_reader_switch(1).unwrap(), Some(4.5));

    // 2. Sanitize fMP4 chunk with negative CTS offset
    let dirty_fmp4 = make_valid_fmp4_fragment(1, &[0, -2000]);
    let (clean_fmp4, chunk_rep) =
        coord.sanitize_container_chunk(ContainerFormatKind::Fmp4, &dirty_fmp4, 1_000);
    assert_eq!(chunk_rep.negative_cts_fixed, 1);
    assert!(!clean_fmp4.is_empty());

    // 3. Append coded keyframes and verify GOP seek snapping
    for i in 0..4i64 {
        let frame = CodedFrameRecord {
            frame_id: (i + 1) as u64,
            track_id: 1,
            pts_us: i * 2_000_000,
            dts_us: i * 2_000_000,
            duration_us: 2_000_000,
            byte_size: 256_000,
            is_keyframe: true,
            init_segment_id: 1,
        };
        let _ = coord
            .append_coded_frame(frame, 2_500_000, i as u64, (i as u64) * 256_000, 1_500)
            .unwrap();
    }
    let snapped = coord
        .snap_seek_target(5.4, Some(10.0), SeekSnapMode::PreviousKeyframe)
        .unwrap();
    assert_eq!(snapped, 4_000_000);

    // 4. Segment fetch + failover + success throughput update
    let (mut sm, url) = coord.start_segment_fetch(4, "seg_004.m4s", 2_000, 42).unwrap();
    assert!(url.starts_with("https://cdn1.example.com/"));
    let _ = coord.record_segment_download_success(&mut sm, 1_500_000, 1_200, 12_000_000, 3_200);

    // 5. Handle MediaCodec init failure -> switches to SoftwareMediaCodec
    let act = coord.handle_playback_error(
        &PlaybackErrorContext {
            url,
            codec: Some("avc1.64002a".to_string()),
            http_status: None,
            playhead_us: 4_000_000,
            needed_mse_bytes: 0,
            is_10bit: false,
            detail: "MediaCodec configure failed".to_string(),
        },
        4_000,
    );
    assert!(matches!(act, RecoveryAction::SwitchToSoftwareDecoder { .. }));

    // 6. Live edge poll + JSON diagnostics
    let drift = coord.poll_live_edge_drift(
        ManifestPollSnapshot {
            polled_at_ms: 4_500,
            media_sequence: 10,
            dvr_window_start_us: 0,
            live_edge_us: 16_000_000,
            target_duration_us: 4_000_000,
            has_endlist: false,
        },
        4_000_000,
    );
    assert_eq!(drift, LiveDriftAction::HoldNormalRate);

    let report = coord.health_report();
    assert_eq!(report.status, StreamingHealthStatus::Degraded);
    assert_eq!(report.negative_cts_fixed, 1);
    assert!(report.resilience_score < 100);
    let json = coord.health_json();
    assert!(json.contains("\"session_id\":\"mobile-session-1\""));
    assert!(json.contains("\"active_decoder\":\"software_mediacodec\""));
}
