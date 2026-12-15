use nirvana_media::{
    AdaptiveJitterBuffer, AudioData, AudioDataCopyToOptions, AudioDecoder, AudioDecoderConfig,
    AudioEncoder, AudioEncoderConfig, AudioResampler, AudioSampleFormat, Av1FrameType,
    Av1ObuParser, Av1ObuType, AvSyncClock, AvSyncConfig, BitReader, BitWriter, ChannelLayout,
    ChannelMixer, CodecFamily, CodecState, ColorPrimaries, ColorRange, EncodedAudioChunk,
    EncodedChunkType, EncodedVideoChunk, H264AvccConfig, H264ChromaFormat, H264NalParser,
    H264NalUnitType, JitterBufferConfig, MatrixCoefficients, MediaCodecError, OpusBandwidth,
    OpusFrameCode, OpusHead, OpusMode, OpusPacketParser, ParsedCodecString, PlaneLayout,
    PlayoutAction, Rational, Rect, ResampleQuality, RtpPacket, SyncDecision,
    TransferCharacteristics, VideoColorSpace, VideoDecoder, VideoDecoderConfig, VideoEncoder,
    VideoEncoderConfig, VideoFrame, VideoFrameCopyToOptions, VideoPixelFormat, Vp9ColorSpace,
    Vp9FrameHeaderParser, Vp9FrameType, parse_codec_string,
};
use nirvana_media::av_codecs_pipeline::{
    rgb_to_yuv_pixel, rtp_seq_diff, rtp_seq_gt, rtp_seq_lt, rtp_ts_diff, yuv_to_rgba_pixel,
};
use std::f64::consts::PI;

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn make_gradient_rgba(width: u32, height: u32, ts_us: i64) -> VideoFrame {
    let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255) / width.max(1)) as u8;
            let g = ((y * 255) / height.max(1)) as u8;
            let b = (((x + y) * 127) / (width + height).max(1)) as u8;
            let a = 200u8.wrapping_add(((x ^ y) & 0x1F) as u8);
            data.extend_from_slice(&[r, g, b, a]);
        }
    }
    VideoFrame::new_rgba(width, height, data, ts_us, Some(33_333)).unwrap()
}

fn make_sine_wave(freq_hz: f64, sample_rate: u32, frames: usize, amp: f32) -> Vec<f32> {
    (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(sample_rate);
            (2.0 * PI * freq_hz * t).sin() as f32 * amp
        })
        .collect()
}

// ===========================================================================
// 1. RFC 6381 Codec String Parsing & Normalization
// ===========================================================================

#[test]
fn test_rfc6381_parse_codec_string_valid_and_invalid() {
    // H.264 / AVC
    let avc_high = parse_codec_string("avc1.640028").unwrap();
    assert!(avc_high.is_video());
    assert!(!avc_high.is_audio());
    assert_eq!(avc_high.family(), CodecFamily::Avc);
    if let ParsedCodecString::Avc(p) = avc_high {
        assert_eq!(p.profile_idc, 100);
        assert_eq!(p.constraint_flags, 0x00);
        assert_eq!(p.level_idc, 40);
        assert!(!p.in_band_parameter_sets);
        assert_eq!(p.profile_name(), "High");
        assert_eq!(p.max_frame_macroblocks(), 8_192);
        assert_eq!(p.to_codec_string(), "avc1.640028");
    } else {
        panic!("expected Avc");
    }

    let avc3 = parse_codec_string("avc3.42e01e").unwrap();
    if let ParsedCodecString::Avc(p) = avc3 {
        assert_eq!(p.profile_idc, 66);
        assert_eq!(p.constraint_flags, 0xE0);
        assert_eq!(p.level_idc, 30);
        assert!(p.in_band_parameter_sets);
        assert_eq!(p.profile_name(), "Constrained Baseline");
        assert_eq!(p.to_codec_string(), "avc3.42e01e");
    } else {
        panic!("expected Avc3");
    }

    // AV1 short & 10-field full
    let av1_short = parse_codec_string("av01.0.08M.08").unwrap();
    if let ParsedCodecString::Av1(p) = av1_short {
        assert_eq!(p.profile, 0);
        assert_eq!(p.level, 8);
        assert!(!p.high_tier);
        assert_eq!(p.bit_depth, 8);
        assert_eq!(p.to_codec_string(), "av01.0.08M.08");
    } else {
        panic!("expected Av1");
    }

    let av1_hdr = parse_codec_string("av01.2.15H.12.0.110.09.16.09.1").unwrap();
    if let ParsedCodecString::Av1(p) = av1_hdr {
        assert_eq!(p.profile, 2);
        assert_eq!(p.level, 15);
        assert!(p.high_tier);
        assert_eq!(p.bit_depth, 12);
        assert!(!p.monochrome);
        assert_eq!(p.chroma_subsampling, 110);
        assert_eq!(p.color_primaries, ColorPrimaries::Bt2020);
        assert_eq!(p.transfer_characteristics, TransferCharacteristics::Pq);
        assert_eq!(p.matrix_coefficients, MatrixCoefficients::Bt2020Ncl);
        assert!(p.full_range);
    } else {
        panic!("expected Av1 full");
    }

    // VP9 short & 9-field full
    let vp9_short = parse_codec_string("vp09.00.41.08").unwrap();
    if let ParsedCodecString::Vp9(p) = vp9_short {
        assert_eq!(p.profile, 0);
        assert_eq!(p.level, 41);
        assert_eq!(p.bit_depth, 8);
        assert_eq!(p.to_codec_string(), "vp09.00.41.08");
    } else {
        panic!("expected Vp9");
    }

    let vp9_full = parse_codec_string("vp09.02.51.10.01.09.16.09.00").unwrap();
    if let ParsedCodecString::Vp9(p) = vp9_full {
        assert_eq!(p.profile, 2);
        assert_eq!(p.level, 51);
        assert_eq!(p.bit_depth, 10);
        assert_eq!(p.color_primaries, ColorPrimaries::Bt2020);
        assert_eq!(p.transfer_characteristics, TransferCharacteristics::Pq);
        assert!(!p.full_range);
    } else {
        panic!("expected Vp9 full");
    }

    // Audio codecs
    assert_eq!(parse_codec_string("opus").unwrap(), ParsedCodecString::Opus);
    assert_eq!(parse_codec_string("OPUS").unwrap(), ParsedCodecString::Opus);
    assert_eq!(parse_codec_string("flac").unwrap(), ParsedCodecString::Flac);
    assert_eq!(parse_codec_string("vorbis").unwrap(), ParsedCodecString::Vorbis);
    assert_eq!(parse_codec_string("vp8").unwrap(), ParsedCodecString::Vp8);
    assert_eq!(
        parse_codec_string("pcm-s16").unwrap(),
        ParsedCodecString::Pcm { sample_format: AudioSampleFormat::S16 }
    );
    assert_eq!(
        parse_codec_string("pcm-f32").unwrap(),
        ParsedCodecString::Pcm { sample_format: AudioSampleFormat::F32 }
    );

    let aac_lc = parse_codec_string("mp4a.40.2").unwrap();
    if let ParsedCodecString::Aac(p) = aac_lc {
        assert_eq!(p.object_type_indication, 0x40);
        assert_eq!(p.audio_object_type, 2);
        assert_eq!(p.profile_name(), "AAC-LC");
    } else {
        panic!("expected Aac");
    }
    assert!(parse_codec_string("mp4a.40.5").is_ok());

    // Invalid codec strings
    let invalids = [
        "",
        "   ",
        "avc1.123",
        "avc1.ff0028",
        "avc1.640005",
        "av01.3.08M.08",
        "av01.0.08X.08",
        "av01.0.08M.12",
        "av01.0.08M",
        "vp09.04.41.08",
        "vp09.00.41.10",
        "vp09.00.99.08",
        "mp4a.41.2",
        "mp4a.40.99",
        "pcm-f64",
        "h265.1.2.3",
    ];
    for bad in invalids {
        assert!(
            matches!(parse_codec_string(bad), Err(MediaCodecError::InvalidCodecString(_))),
            "expected InvalidCodecString for '{bad}'"
        );
    }
}

// ===========================================================================
// 2. W3C WebCodecs isConfigSupported Matrix
// ===========================================================================

#[test]
fn test_webcodecs_is_config_supported_matrix() {
    // VideoDecoder
    let mut vdec = VideoDecoderConfig::new("av01.0.08M.08");
    vdec.coded_width = Some(1920);
    vdec.coded_height = Some(1080);
    assert!(VideoDecoder::is_config_supported(&vdec).supported);

    let vdec_audio = VideoDecoderConfig::new("opus");
    let sup = VideoDecoder::is_config_supported(&vdec_audio);
    assert!(!sup.supported);
    assert!(sup.reason.unwrap().contains("audio codec"));

    let mut vdec_huge = VideoDecoderConfig::new("avc1.640028");
    vdec_huge.coded_width = Some(8193);
    vdec_huge.coded_height = Some(1080);
    assert!(!VideoDecoder::is_config_supported(&vdec_huge).supported);

    // VideoEncoder
    let venc_ok = VideoEncoderConfig::new("vp09.00.41.08", 1280, 720);
    assert!(VideoEncoder::is_config_supported(&venc_ok).supported);
    let venc_zero = VideoEncoderConfig::new("vp09.00.41.08", 0, 720);
    assert!(!VideoEncoder::is_config_supported(&venc_zero).supported);
    let venc_audio = VideoEncoderConfig::new("mp4a.40.2", 1280, 720);
    assert!(!VideoEncoder::is_config_supported(&venc_audio).supported);

    // AudioDecoder
    let adec_ok = AudioDecoderConfig::new("opus", 48_000, 2);
    assert!(AudioDecoder::is_config_supported(&adec_ok).supported);
    let adec_aac = AudioDecoderConfig::new("mp4a.40.2", 44_100, 6);
    assert!(AudioDecoder::is_config_supported(&adec_aac).supported);
    assert!(!AudioDecoder::is_config_supported(&AudioDecoderConfig::new("avc1.640028", 48_000, 2)).supported);
    assert!(!AudioDecoder::is_config_supported(&AudioDecoderConfig::new("opus", 4_000, 2)).supported);
    assert!(!AudioDecoder::is_config_supported(&AudioDecoderConfig::new("opus", 48_000, 0)).supported);
    assert!(!AudioDecoder::is_config_supported(&AudioDecoderConfig::new("opus", 48_000, 9)).supported);

    // AudioEncoder
    assert!(AudioEncoder::is_config_supported(&AudioEncoderConfig::new("opus", 48_000, 2)).supported);
    assert!(!AudioEncoder::is_config_supported(&AudioEncoderConfig::new("av01.0.04M.08", 48_000, 2)).supported);
    assert!(!AudioEncoder::is_config_supported(&AudioEncoderConfig::new("opus", 200_000, 2)).supported);
}

// ===========================================================================
// 3. VideoDecoder State Machine, Keyframe-First & decodeQueueSize Backpressure
// ===========================================================================

#[test]
fn test_video_decoder_state_machine_keyframe_first_and_backpressure() {
    let mut dec = VideoDecoder::new(3);
    assert_eq!(dec.state(), CodecState::Unconfigured);
    assert!(dec.keyframe_required());

    let seq_obu = Av1ObuParser::build_sequence_header_obu(
        0,
        4,
        320,
        180,
        8,
        VideoColorSpace::bt709(),
    );
    let mut key_payload = seq_obu.clone();
    key_payload.extend_from_slice(&Av1ObuParser::build_frame_obu(true, b"key0"));
    let delta_payload = Av1ObuParser::build_frame_obu(false, b"delta1");

    // Unconfigured rejects decode/flush/process_queue
    assert!(matches!(
        dec.decode(EncodedVideoChunk::new(EncodedChunkType::Key, 0, Some(33_333), key_payload.clone())),
        Err(MediaCodecError::InvalidState { .. })
    ));
    assert!(matches!(dec.flush(), Err(MediaCodecError::InvalidState { .. })));
    assert!(matches!(dec.process_queue(1), Err(MediaCodecError::InvalidState { .. })));

    // Configure -> Configured
    dec.configure(VideoDecoderConfig::new("av01.0.04M.08")).unwrap();
    assert_eq!(dec.state(), CodecState::Configured);
    assert!(dec.keyframe_required());

    // Keyframe-first enforcement after configure()
    let err = dec
        .decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 0, None, delta_payload.clone()))
        .unwrap_err();
    assert_eq!(err, MediaCodecError::KeyframeRequired);

    // Enqueue 1 keyframe, process it so keyframe_required clears, then test queue backpressure
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Key, 1_000, Some(33_333), key_payload.clone()))
        .unwrap();
    assert_eq!(dec.process_queue(1).unwrap(), 1);
    assert_eq!(dec.decode_queue_size(), 0);
    assert_eq!(dec.output_queue_len(), 1);
    assert!(!dec.keyframe_required());

    // Now fill queue to max_queue_size = 3 with delta chunks
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 34_333, Some(33_333), delta_payload.clone()))
        .unwrap();
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 67_666, Some(33_333), delta_payload.clone()))
        .unwrap();
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 101_000, Some(33_333), delta_payload.clone()))
        .unwrap();
    assert_eq!(dec.decode_queue_size(), 3);

    // 4th chunk hits backpressure QueueFull
    let full_err = dec
        .decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 134_333, None, delta_payload.clone()))
        .unwrap_err();
    assert_eq!(full_err, MediaCodecError::QueueFull { current: 3, max: 3 });

    // Partial process_queue(1) frees slot
    assert_eq!(dec.process_queue(1).unwrap(), 1);
    assert_eq!(dec.decode_queue_size(), 2);
    assert_eq!(dec.output_queue_len(), 2);

    // Another delta fits into queue
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 134_333, Some(33_333), delta_payload.clone()))
        .unwrap();
    assert_eq!(dec.decode_queue_size(), 3);

    // Flush returns all 5 frames (2 already in output + 3 pending) and re-arms keyframe_required = true
    let frames = dec.flush().unwrap();
    assert_eq!(frames.len(), 5);
    assert_eq!(dec.decode_queue_size(), 0);
    assert_eq!(dec.output_queue_len(), 0);
    assert!(dec.keyframe_required());
    assert_eq!(frames[0].coded_width(), 320);
    assert_eq!(frames[0].coded_height(), 180);

    // After flush(), delta is rejected again until keyframe arrives
    assert_eq!(
        dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 134_333, None, delta_payload.clone()))
            .unwrap_err(),
        MediaCodecError::KeyframeRequired
    );

    // Reset -> Unconfigured, re-configure requires keyframe
    dec.reset().unwrap();
    assert_eq!(dec.state(), CodecState::Unconfigured);
    dec.configure(VideoDecoderConfig::new("av01.0.04M.08")).unwrap();
    assert!(dec.keyframe_required());
    assert_eq!(
        dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 0, None, delta_payload))
            .unwrap_err(),
        MediaCodecError::KeyframeRequired
    );

    // Close -> Closed, all operations fail
    dec.close();
    assert_eq!(dec.state(), CodecState::Closed);
    assert!(matches!(
        dec.configure(VideoDecoderConfig::new("av01.0.04M.08")),
        Err(MediaCodecError::InvalidState { .. })
    ));
    assert!(matches!(dec.reset(), Err(MediaCodecError::InvalidState { .. })));
    assert!(matches!(dec.flush(), Err(MediaCodecError::InvalidState { .. })));
}

// ===========================================================================
// 4. VideoEncoder <-> VideoDecoder Round-trip (AV1, H.264 Annex-B, VP9)
// ===========================================================================

#[test]
fn test_video_encoder_decoder_roundtrip_av1_avc_vp9() {
    let codecs = ["av01.0.04M.08", "avc1.640028", "vp09.00.31.08"];
    for codec in codecs {
        let mut enc = VideoEncoder::new(8);
        let mut enc_cfg = VideoEncoderConfig::new(codec, 640, 360);
        enc_cfg.keyframe_interval = 3;
        enc_cfg.framerate = Some(30.0);
        enc.configure(enc_cfg).unwrap();

        for i in 0..5u32 {
            let f = make_gradient_rgba(640, 360, i64::from(i) * 33_333);
            enc.encode(&f, false).unwrap();
        }
        assert_eq!(enc.encode_queue_size(), 5);
        let chunks = enc.flush().unwrap();
        assert_eq!(chunks.len(), 5);
        assert_eq!(enc.total_frames_encoded(), 5);
        // Frame 0 (first) and Frame 3 (keyframe_interval=3) must be Key, others Delta
        assert_eq!(chunks[0].chunk_type, EncodedChunkType::Key);
        assert_eq!(chunks[1].chunk_type, EncodedChunkType::Delta);
        assert_eq!(chunks[2].chunk_type, EncodedChunkType::Delta);
        assert_eq!(chunks[3].chunk_type, EncodedChunkType::Key);
        assert_eq!(chunks[4].chunk_type, EncodedChunkType::Delta);

        let mut dec = VideoDecoder::new(8);
        let mut dec_cfg = VideoDecoderConfig::new(codec);
        dec_cfg.preferred_pixel_format = VideoPixelFormat::RGBA;
        dec.configure(dec_cfg).unwrap();
        for c in chunks {
            let is_key = c.chunk_type == EncodedChunkType::Key;
            dec.decode(c).unwrap();
            if is_key && dec.keyframe_required() {
                dec.process_queue(1).unwrap();
            }
        }
        let decoded = dec.flush().unwrap();
        assert_eq!(decoded.len(), 5);
        for (i, frame) in decoded.iter().enumerate() {
            assert_eq!(frame.coded_width(), 640);
            assert_eq!(frame.coded_height(), 360);
            assert_eq!(frame.format(), VideoPixelFormat::RGBA);
            assert_eq!(frame.timestamp_us(), (i as i64) * 33_333);
        }
        assert_eq!(dec.stats().keyframes_decoded, 2);
        assert_eq!(dec.stats().delta_frames_decoded, 3);
        if codec.starts_with("avc1") {
            let sps = dec.active_h264_sps().expect("H264 SPS parsed");
            assert_eq!(sps.cropped_width(), 640);
            assert_eq!(sps.cropped_height(), 360);
            assert!(dec.active_h264_pps().is_some());
        } else if codec.starts_with("av01") {
            let seq = dec.active_av1_sequence_header().expect("AV1 seq parsed");
            assert_eq!(seq.max_frame_width, 640);
            assert_eq!(seq.max_frame_height, 360);
        }
    }

    // Closed VideoFrame rejected by VideoEncoder::encode & queue backpressure
    let mut enc = VideoEncoder::new(1);
    enc.configure(VideoEncoderConfig::new("av01.0.04M.08", 64, 64)).unwrap();
    let mut closed_frame = make_gradient_rgba(64, 64, 0);
    closed_frame.close();
    assert_eq!(enc.encode(&closed_frame, true), Err(MediaCodecError::ResourceClosed("VideoFrame")));

    let open_frame = make_gradient_rgba(64, 64, 0);
    enc.encode(&open_frame, true).unwrap();
    assert_eq!(
        enc.encode(&open_frame, false),
        Err(MediaCodecError::QueueFull { current: 1, max: 1 })
    );
    enc.reset().unwrap();
    assert_eq!(enc.state(), CodecState::Unconfigured);
    enc.close();
    assert_eq!(enc.state(), CodecState::Closed);
}

// ===========================================================================
// 5. AudioEncoder / AudioDecoder State Machine & Opus/PCM Round-trip
// ===========================================================================

#[test]
fn test_audio_decoder_encoder_state_machine_and_opus_pcm() {
    // AudioEncoder with 44.1kHz stereo -> 48kHz mono Opus (exercises mixer + resampler)
    let mut aenc = AudioEncoder::new(2);
    assert_eq!(aenc.state(), CodecState::Unconfigured);
    let mut aenc_cfg = AudioEncoderConfig::new("opus", 48_000, 1);
    aenc_cfg.opus_frame_duration_us = 20_000;
    aenc.configure(aenc_cfg).unwrap();

    let s_l = make_sine_wave(440.0, 44_100, 882, 0.5);
    let s_r = make_sine_wave(440.0, 44_100, 882, 0.5);
    let ad = AudioData::from_f32_planar(44_100, &[s_l, s_r], 10_000).unwrap();

    // Closed AudioData rejected
    let mut closed_ad = ad.clone();
    closed_ad.close();
    assert_eq!(aenc.encode(&closed_ad), Err(MediaCodecError::ResourceClosed("AudioData")));

    aenc.encode(&ad).unwrap();
    aenc.encode(&ad).unwrap();
    assert_eq!(aenc.encode_queue_size(), 2);
    assert_eq!(
        aenc.encode(&ad),
        Err(MediaCodecError::QueueFull { current: 2, max: 2 })
    );
    let opus_chunks = aenc.flush().unwrap();
    assert_eq!(opus_chunks.len(), 2);
    assert_eq!(aenc.chunks_encoded(), 2);

    // AudioDecoder with OpusHead description
    let head = OpusHead {
        version: 1,
        channel_count: 1,
        pre_skip: 312,
        input_sample_rate: 48_000,
        output_gain_q78: 0,
        channel_mapping_family: 0,
    };
    let mut adec = AudioDecoder::new(2);
    assert_eq!(adec.state(), CodecState::Unconfigured);
    let mut adec_cfg = AudioDecoderConfig::new("opus", 48_000, 1);
    adec_cfg.description = Some(head.to_bytes());
    adec.configure(adec_cfg).unwrap();
    assert_eq!(adec.opus_head().unwrap().pre_skip, 312);

    // Keyframe-first enforcement on AudioDecoder
    assert_eq!(
        adec.decode(EncodedAudioChunk::new(EncodedChunkType::Delta, 0, None, opus_chunks[0].data.clone())),
        Err(MediaCodecError::KeyframeRequired)
    );

    for c in opus_chunks {
        adec.decode(c).unwrap();
    }
    let decoded_audio = adec.flush().unwrap();
    assert_eq!(decoded_audio.len(), 2);
    assert_eq!(decoded_audio[0].sample_rate(), 48_000);
    assert_eq!(decoded_audio[0].number_of_frames(), 960); // 20ms @ 48kHz

    // PCM round-trip through AudioEncoder + AudioDecoder
    aenc.reset().unwrap();
    aenc.configure(AudioEncoderConfig::new("pcm-s16", 16_000, 2)).unwrap();
    let pcm_in = AudioData::from_i16_interleaved(16_000, 2, &[1000, -1000, 2000, -2000], 500).unwrap();
    aenc.encode(&pcm_in).unwrap();
    let pcm_chunks = aenc.flush().unwrap();
    adec.reset().unwrap();
    adec.configure(AudioDecoderConfig::new("pcm-s16", 16_000, 2)).unwrap();
    adec.decode(pcm_chunks.into_iter().next().unwrap()).unwrap();
    let pcm_out = adec.flush().unwrap();
    assert_eq!(pcm_out[0].to_i16_interleaved().unwrap(), vec![1000, -1000, 2000, -2000]);

    aenc.close();
    adec.close();
    assert_eq!(aenc.state(), CodecState::Closed);
    assert_eq!(adec.state(), CodecState::Closed);
}

// ===========================================================================
// 6. VideoFrame Planar/Packed Conversions (I420/I420A/NV12 <-> RGBA/BGRA)
// ===========================================================================

#[test]
fn test_video_frame_i420_i420a_nv12_rgba_bgra_bt601_bt709_roundtrip() {
    let src = make_gradient_rgba(64, 48, 42_000);

    // RGBA -> BGRA -> RGBA must be bit-identical (PSNR == INFINITY)
    let bgra = src.convert_to(VideoPixelFormat::BGRA, None, None).unwrap();
    assert_eq!(bgra.format(), VideoPixelFormat::BGRA);
    let back_rgba = bgra.convert_to(VideoPixelFormat::RGBA, None, None).unwrap();
    assert!(src.compute_psnr(&back_rgba).unwrap().is_infinite());

    // RGBA -> I420 (BT.709) -> NV12 -> I420 -> RGBA
    let i420_709 = src
        .convert_to(VideoPixelFormat::I420, Some(VideoColorSpace::bt709()), None)
        .unwrap();
    assert_eq!(i420_709.plane_stride(0).unwrap(), 64);
    assert_eq!(i420_709.plane_stride(1).unwrap(), 32);
    let nv12_709 = i420_709.convert_to(VideoPixelFormat::NV12, None, None).unwrap();
    let i420_back = nv12_709.convert_to(VideoPixelFormat::I420, None, None).unwrap();
    assert_eq!(i420_709.plane_data(0).unwrap(), i420_back.plane_data(0).unwrap());
    assert_eq!(i420_709.plane_data(1).unwrap(), i420_back.plane_data(1).unwrap());
    assert_eq!(i420_709.plane_data(2).unwrap(), i420_back.plane_data(2).unwrap());

    let rgba_709 = nv12_709
        .convert_to(VideoPixelFormat::RGBA, Some(VideoColorSpace::srgb()), None)
        .unwrap();
    let psnr_709 = src.compute_psnr(&rgba_709).unwrap();
    assert!(psnr_709 > 35.0, "BT.709 roundtrip PSNR too low: {psnr_709}");

    // RGBA -> I420 (BT.601) -> RGBA
    let i420_601 = src
        .convert_to(VideoPixelFormat::I420, Some(VideoColorSpace::bt601()), None)
        .unwrap();
    let rgba_601 = i420_601
        .convert_to(VideoPixelFormat::RGBA, Some(VideoColorSpace::srgb()), None)
        .unwrap();
    let psnr_601 = src.compute_psnr(&rgba_601).unwrap();
    assert!(psnr_601 > 35.0, "BT.601 roundtrip PSNR too low: {psnr_601}");

    // BT.601 vs BT.709 produce distinct luma for pure green (0, 255, 0)
    let (y601, _, _) = rgb_to_yuv_pixel(0, 255, 0, VideoColorSpace::bt601());
    let (y709, _, _) = rgb_to_yuv_pixel(0, 255, 0, VideoColorSpace::bt709());
    assert_ne!(y601, y709);
    let px = yuv_to_rgba_pixel(y709, 128, 128, 255, VideoColorSpace::bt709());
    assert_eq!(px[3], 255);

    // I420A preserves alpha plane
    let i420a = src
        .convert_to(VideoPixelFormat::I420A, Some(VideoColorSpace::bt709()), None)
        .unwrap();
    assert_eq!(i420a.format(), VideoPixelFormat::I420A);
    assert!(i420a.format().has_alpha());
    assert_eq!(i420a.sample_rgba(10, 12).unwrap()[3], src.sample_rgba(10, 12).unwrap()[3]);

    // Scaling preserves format and sets target dims
    let scaled = i420_709.scale_to(32, 24).unwrap();
    assert_eq!(scaled.coded_width(), 32);
    assert_eq!(scaled.coded_height(), 24);
    assert_eq!(scaled.format(), VideoPixelFormat::I420);
}

// ===========================================================================
// 7. VideoFrame copy_to with Crop Rect & Custom PlaneLayout
// ===========================================================================

#[test]
fn test_video_frame_copy_to_crop_rect_and_custom_layout() {
    let mut frame = make_gradient_rgba(32, 24, 1_000);
    let crop = Rect::new(5, 3, 12, 10);
    frame.set_visible_rect(crop).unwrap();
    frame.set_display_size(24, 20).unwrap();
    assert_eq!(frame.display_width(), 24);

    // Copy cropped region directly into RGBA with custom padded stride
    let padded_stride = 64usize; // 12*4 = 48 bytes row + 16 pad
    let opts = VideoFrameCopyToOptions {
        rect: Some(crop),
        layout: Some(vec![PlaneLayout { offset: 16, stride: padded_stride }]),
        format: Some(VideoPixelFormat::RGBA),
        color_space: None,
    };
    let req = frame.allocation_size(&opts).unwrap();
    assert_eq!(req, 16 + padded_stride * 10);

    let mut dst = vec![0xAAu8; req];
    let layouts = frame.copy_to(&mut dst, &opts).unwrap();
    assert_eq!(layouts[0].stride, padded_stride);
    // Verify pixel (0,0) of cropped buffer equals pixel (5,3) of source
    let expected_px = frame.sample_rgba(5, 3).unwrap();
    assert_eq!(&dst[16..20], &expected_px);
    // Padding byte untouched
    assert_eq!(dst[0], 0xAA);

    // Copy cropped region converted to I420 with default tight layout
    let i420_opts = VideoFrameCopyToOptions {
        rect: Some(Rect::new(4, 4, 16, 12)),
        layout: None,
        format: Some(VideoPixelFormat::I420),
        color_space: Some(VideoColorSpace::bt709()),
    };
    let i420_req = frame.allocation_size(&i420_opts).unwrap();
    assert_eq!(i420_req, 16 * 12 + 8 * 6 * 2);
    let mut i420_buf = vec![0u8; i420_req];
    let i420_layouts = frame.copy_to(&mut i420_buf, &i420_opts).unwrap();
    assert_eq!(i420_layouts.len(), 3);

    // Error cases: out-of-bounds rect, buffer too small, closed frame
    let oob_opts = VideoFrameCopyToOptions {
        rect: Some(Rect::new(25, 0, 10, 10)),
        ..Default::default()
    };
    assert!(matches!(frame.allocation_size(&oob_opts), Err(MediaCodecError::OutOfBounds(_))));
    let mut tiny = vec![0u8; 4];
    assert!(matches!(
        frame.copy_to(&mut tiny, &opts),
        Err(MediaCodecError::BufferTooSmall { .. })
    ));
    frame.close();
    assert!(frame.is_closed());
    assert_eq!(frame.sample_rgba(0, 0), Err(MediaCodecError::ResourceClosed("VideoFrame")));
}

// ===========================================================================
// 8. AudioData Planar / Interleaved & Bit-Depth Conversions
// ===========================================================================

#[test]
fn test_audio_data_planar_interleaved_and_bitdepth_conversions() {
    let ch0 = make_sine_wave(1000.0, 48_000, 480, 1.0);
    let ch1: Vec<f32> = ch0.iter().map(|&s| -s).collect();
    let ad = AudioData::from_f32_planar(48_000, &[ch0.clone(), ch1.clone()], 25_000).unwrap();
    assert_eq!(ad.format(), AudioSampleFormat::F32Planar);
    assert_eq!(ad.duration_us(), 10_000);

    // RMS of unit-amplitude sine wave is -3.0103 dBFS
    let rms = ad.rms_db().unwrap();
    assert!((rms - (-3.0103)).abs() < 0.1, "unexpected rms_db: {rms}");

    // Convert planar -> interleaved S16 slice with frame_offset & frame_count
    let s16_opts = AudioDataCopyToOptions {
        plane_index: 0,
        frame_offset: 100,
        frame_count: Some(120),
        format: Some(AudioSampleFormat::S16),
    };
    let sz = ad.allocation_size(&s16_opts).unwrap();
    assert_eq!(sz, 120 * 2 * 2);
    let mut s16_bytes = vec![0u8; sz];
    let written = ad.copy_to(&mut s16_bytes, &s16_opts).unwrap();
    assert_eq!(written, sz);

    let s16_samples: Vec<i16> = s16_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let ad_s16 = AudioData::from_i16_interleaved(48_000, 2, &s16_samples, 0).unwrap();
    let back_planar = ad_s16.to_f32_planar().unwrap();
    assert_eq!(back_planar[0].len(), 120);
    for i in 0..120 {
        assert!((back_planar[0][i] - ch0[100 + i]).abs() < 2e-4);
        assert!((back_planar[1][i] - ch1[100 + i]).abs() < 2e-4);
    }

    // Copy single plane to S32Planar
    let plane1_opts = AudioDataCopyToOptions {
        plane_index: 1,
        frame_offset: 0,
        frame_count: Some(64),
        format: Some(AudioSampleFormat::S32Planar),
    };
    let mut p1_buf = vec![0u8; ad.allocation_size(&plane1_opts).unwrap()];
    assert_eq!(ad.copy_to(&mut p1_buf, &plane1_opts).unwrap(), 64 * 4);

    // Invalid plane index for interleaved vs planar
    let bad_plane = AudioDataCopyToOptions { plane_index: 2, ..Default::default() };
    assert!(matches!(ad.allocation_size(&bad_plane), Err(MediaCodecError::OutOfBounds(_))));
    let bad_interleaved = AudioDataCopyToOptions {
        plane_index: 1,
        format: Some(AudioSampleFormat::F32),
        ..Default::default()
    };
    assert!(matches!(ad.allocation_size(&bad_interleaved), Err(MediaCodecError::OutOfBounds(_))));
}

// ===========================================================================
// 9. BitReader / BitWriter Exp-Golomb, LEB128, UVLC, Signed
// ===========================================================================

#[test]
fn test_bit_reader_writer_exp_golomb_leb128_uvlc() {
    let mut bw = BitWriter::new();
    bw.write_bits(0b10110, 5);
    bw.write_bit(true);
    for v in [0u32, 1, 2, 7, 15, 63, 255, 1023] {
        bw.write_ue(v);
    }
    for v in [-500i32, -13, -1, 0, 1, 14, 500] {
        bw.write_se(v);
    }
    bw.byte_align();
    for v in [0u64, 1, 127, 128, 16_383, 16_384, u64::from(u32::MAX)] {
        bw.write_leb128(v);
    }
    let bytes = bw.into_bytes();

    let mut br = BitReader::new(&bytes);
    assert_eq!(br.read_bits(5).unwrap(), 0b10110);
    assert!(br.read_bit().unwrap());
    for v in [0u32, 1, 2, 7, 15, 63, 255, 1023] {
        assert_eq!(br.read_ue().unwrap(), v);
    }
    for v in [-500i32, -13, -1, 0, 1, 14, 500] {
        assert_eq!(br.read_se().unwrap(), v);
    }
    br.byte_align();
    for v in [0u64, 1, 127, 128, 16_383, 16_384, u64::from(u32::MAX)] {
        let (decoded, _) = br.read_leb128().unwrap();
        assert_eq!(decoded, v);
    }

    // AV1 LEB128 > u32::MAX must error
    let mut big_bw = BitWriter::new();
    big_bw.write_leb128((1u64 << 35) + 77);
    let big_bytes = big_bw.into_bytes();
    assert!(matches!(BitReader::new(&big_bytes).read_leb128(), Err(MediaCodecError::InvalidObu(_))));

    // Overflow / EOF checks
    let mut empty = BitReader::new(&[]);
    assert_eq!(
        empty.read_bit(),
        Err(MediaCodecError::BitReaderEof { requested_bits: 1, remaining_bits: 0 })
    );
    let mut bad_ue = BitReader::new(&[0, 0, 0, 0, 0]);
    assert!(bad_ue.read_ue().is_err());
}

// ===========================================================================
// 10. AV1 OBU Parser (LEB128, Sequence Header, Frame Header)
// ===========================================================================

#[test]
fn test_av1_obu_parser_leb128_seq_header_and_frame_detection() {
    let td = Av1ObuParser::wrap_obu(Av1ObuType::TemporalDelimiter, &[], None);
    let seq = Av1ObuParser::build_sequence_header_obu(
        0,
        12,
        1920,
        1080,
        10,
        VideoColorSpace::bt2020_hdr10(),
    );
    let key_frame = Av1ObuParser::build_frame_obu(true, b"av1-key-payload");
    let inter_frame = Av1ObuParser::build_frame_obu(false, b"av1-inter-payload");

    let mut stream = Vec::new();
    stream.extend_from_slice(&td);
    stream.extend_from_slice(&seq);
    stream.extend_from_slice(&key_frame);
    stream.extend_from_slice(&inter_frame);

    let mut parser = Av1ObuParser::new();
    let units = parser.parse_obus(&stream).unwrap();
    assert_eq!(units.len(), 4);
    assert_eq!(units[0].header.obu_type, Av1ObuType::TemporalDelimiter);
    assert_eq!(units[1].header.obu_type, Av1ObuType::SequenceHeader);
    let parsed_seq = units[1].sequence_header.as_ref().unwrap();
    assert_eq!(parsed_seq.seq_profile, 0);
    assert_eq!(parsed_seq.operating_points[0].seq_level_idx, 12);
    assert_eq!(parsed_seq.max_frame_width, 1920);
    assert_eq!(parsed_seq.max_frame_height, 1080);
    assert_eq!(parsed_seq.color_config.bit_depth, 10);
    assert_eq!(parsed_seq.color_config.color_primaries, ColorPrimaries::Bt2020);
    assert_eq!(parsed_seq.codec_string(), "av01.0.12M.10");

    let fh_key = units[2].frame_header.unwrap();
    assert!(fh_key.is_keyframe());
    assert_eq!(fh_key.frame_type, Av1FrameType::KeyFrame);
    assert_eq!(fh_key.frame_width, 1920);
    assert_eq!(fh_key.frame_height, 1080);

    let fh_inter = units[3].frame_header.unwrap();
    assert!(!fh_inter.is_keyframe());
    assert_eq!(fh_inter.frame_type, Av1FrameType::InterFrame);

    // Extension header test (temporal_id=3, spatial_id=2) + multi-byte LEB128 payload (>128 bytes)
    let large_payload = vec![0x5Au8; 300];
    let ext_obu = Av1ObuParser::wrap_obu(Av1ObuType::Metadata, &large_payload, Some((3, 2)));
    let hdr = Av1ObuParser::parse_obu_header(&ext_obu, 0).unwrap();
    assert!(hdr.has_extension);
    assert!(hdr.has_size_field);
    assert_eq!(hdr.temporal_id, 3);
    assert_eq!(hdr.spatial_id, 2);
    assert_eq!(hdr.payload_size, 300);
    assert_eq!(hdr.header_bytes, 4); // 1 header + 1 ext + 2 LEB128
}

// ===========================================================================
// 11. H.264 Annex-B / AVCC, EPB Removal, SPS/PPS Exp-Golomb & Cropping
// ===========================================================================

#[test]
fn test_h264_annex_b_avcc_epb_and_sps_pps_cropping() {
    // Emulation prevention byte round-trip on pathological byte patterns
    let raw_rbsp = vec![
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x02, 0x00, 0x00, 0x03, 0x11, 0x00, 0x00, 0x03,
        0x03, 0xFF,
    ];
    let ebsp = H264NalParser::insert_emulation_prevention_bytes(&raw_rbsp);
    // Ensure no unescaped 0x00 0x00 0x00/0x01/0x02/0x03 remains in ebsp
    assert!(!ebsp.windows(3).any(|w| w[0] == 0x00 && w[1] == 0x00 && w[2] <= 0x02));
    let recovered = H264NalParser::remove_emulation_prevention_bytes(&ebsp);
    assert_eq!(recovered, raw_rbsp);

    // Build 1920x1080 High-profile SPS (requires 1920x1088 macroblocks + bottom crop=4)
    let sps_nal = H264NalParser::build_sps_nal(100, 0x00, 40, 1920, 1080, Some(60));
    let pps_nal = H264NalParser::build_pps_nal(1, 0, true, 22);
    let idr_nal = vec![0x65u8, 0x88, 0x84, 0x21];
    let non_idr_nal = vec![0x41u8, 0x9A, 0x01];

    // Mixed 3-byte and 4-byte Annex-B start codes
    let mut annex_b = Vec::new();
    annex_b.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&sps_nal);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&pps_nal);
    annex_b.extend_from_slice(&[0x00, 0x00, 0x01]);
    annex_b.extend_from_slice(&idr_nal);

    assert!(H264NalParser::is_keyframe_annex_b(&annex_b));
    let nals = H264NalParser::split_annex_b(&annex_b).unwrap();
    assert_eq!(nals.len(), 3);
    assert_eq!(nals[0].nal_unit_type, H264NalUnitType::Sps);
    assert_eq!(nals[1].nal_unit_type, H264NalUnitType::Pps);
    assert_eq!(nals[2].nal_unit_type, H264NalUnitType::SliceIdr);

    let sps = H264NalParser::parse_sps(&nals[0].rbsp).unwrap();
    assert_eq!(sps.profile_idc, 100);
    assert_eq!(sps.level_idc, 40);
    assert_eq!(sps.chroma_format, H264ChromaFormat::Yuv420);
    assert_eq!(sps.coded_width(), 1920);
    assert_eq!(sps.coded_height(), 1088);
    assert!(sps.frame_cropping_flag);
    assert_eq!(sps.crop_bottom, 4);
    assert_eq!(sps.cropped_width(), 1920);
    assert_eq!(sps.cropped_height(), 1080);
    assert_eq!(sps.codec_string(), "avc1.640028");
    let vui = sps.vui.as_ref().unwrap();
    assert!((vui.fps().unwrap() - 60.0).abs() < 1e-6);

    let pps = H264NalParser::parse_pps(&nals[1].rbsp).unwrap();
    assert_eq!(pps.pps_id, 1);
    assert_eq!(pps.sps_id, 0);
    assert!(pps.entropy_coding_mode_flag);
    assert_eq!(pps.pic_init_qp, 22);

    // AVCC config + 2-byte and 4-byte AVCC NAL splitting
    let avcc_cfg = H264AvccConfig {
        configuration_version: 1,
        avc_profile_indication: 100,
        profile_compatibility: 0,
        avc_level_indication: 40,
        nal_length_size: 4,
        sps_nals: vec![sps_nal],
        pps_nals: vec![pps_nal],
    };
    let avcc_bytes = avcc_cfg.to_bytes();
    let parsed_avcc = H264AvccConfig::parse(&avcc_bytes).unwrap();
    assert_eq!(parsed_avcc, avcc_cfg);

    let mut avcc_frame = Vec::new();
    avcc_frame.extend_from_slice(&(idr_nal.len() as u32).to_be_bytes());
    avcc_frame.extend_from_slice(&idr_nal);
    assert!(H264NalParser::is_keyframe_avcc(&avcc_frame, 4));
    let avcc_nals = H264NalParser::split_avcc(&avcc_frame, 4).unwrap();
    assert_eq!(avcc_nals[0].nal_unit_type, H264NalUnitType::SliceIdr);

    let mut avcc_delta = Vec::new();
    avcc_delta.extend_from_slice(&(non_idr_nal.len() as u16).to_be_bytes());
    avcc_delta.extend_from_slice(&non_idr_nal);
    assert!(!H264NalParser::is_keyframe_avcc(&avcc_delta, 2));
}

// ===========================================================================
// 12. H.264 VideoDecoder with AVCC Description
// ===========================================================================

#[test]
fn test_h264_video_decoder_with_avcc_description() {
    let sps_nal = H264NalParser::build_sps_nal(100, 0x00, 40, 1920, 1080, Some(30));
    let pps_nal = H264NalParser::build_pps_nal(0, 0, true, 26);
    let avcc_cfg = H264AvccConfig {
        configuration_version: 1,
        avc_profile_indication: 100,
        profile_compatibility: 0,
        avc_level_indication: 40,
        nal_length_size: 4,
        sps_nals: vec![sps_nal],
        pps_nals: vec![pps_nal],
    };

    let mut dec = VideoDecoder::new(4);
    let mut cfg = VideoDecoderConfig::new("avc1.640028");
    cfg.description = Some(avcc_cfg.to_bytes());
    dec.configure(cfg).unwrap();

    assert_eq!(dec.active_h264_sps().unwrap().cropped_width(), 1920);
    assert_eq!(dec.active_h264_sps().unwrap().cropped_height(), 1080);

    let idr = vec![0x65u8, 0x01, 0x02, 0x03];
    let mut idr_avcc = (idr.len() as u32).to_be_bytes().to_vec();
    idr_avcc.extend_from_slice(&idr);

    let slice = vec![0x41u8, 0x04, 0x05, 0x06];
    let mut slice_avcc = (slice.len() as u32).to_be_bytes().to_vec();
    slice_avcc.extend_from_slice(&slice);

    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Key, 0, Some(33_333), idr_avcc))
        .unwrap();
    dec.process_queue(1).unwrap();
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 33_333, Some(33_333), slice_avcc))
        .unwrap();

    let frames = dec.flush().unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].coded_width(), 1920);
    assert_eq!(frames[0].coded_height(), 1080);
    assert_eq!(dec.stats().keyframes_decoded, 1);
    assert_eq!(dec.stats().delta_frames_decoded, 1);
}

// ===========================================================================
// 13. VP9 Uncompressed Frame Header Sync Code & Superframe Splitting
// ===========================================================================

#[test]
fn test_vp9_frame_header_sync_code_and_superframe() {
    assert_eq!(Vp9FrameHeaderParser::SYNC_CODE, [0x49, 0x83, 0x42]);

    let key = Vp9FrameHeaderParser::build_keyframe_header(
        0,
        1280,
        720,
        Vp9ColorSpace::Bt709,
        ColorRange::Limited,
        b"vp9-kf-payload",
    );
    let key_hdr = Vp9FrameHeaderParser::parse_frame_header(&key).unwrap();
    assert!(key_hdr.is_keyframe());
    assert!(key_hdr.is_intra_only());
    assert_eq!(key_hdr.frame_type, Vp9FrameType::KeyFrame);
    assert_eq!(key_hdr.profile, 0);
    assert_eq!(key_hdr.bit_depth, 8);
    assert_eq!(key_hdr.frame_width, 1280);
    assert_eq!(key_hdr.frame_height, 720);
    assert_eq!(key_hdr.color_space, Vp9ColorSpace::Bt709);

    let inter = Vp9FrameHeaderParser::build_inter_header(2, 1280, 720, b"vp9-inter");
    let inter_hdr = Vp9FrameHeaderParser::parse_frame_header(&inter).unwrap();
    assert!(!inter_hdr.is_keyframe());
    assert_eq!(inter_hdr.frame_type, Vp9FrameType::InterFrame);
    assert_eq!(inter_hdr.profile, 2);
    assert_eq!(inter_hdr.frame_width, 1280);
    assert_eq!(inter_hdr.frame_height, 720);

    // Corrupt sync code must fail
    let mut bad_sync = key.clone();
    bad_sync[1] = 0x00;
    bad_sync[2] = 0x00;
    assert!(matches!(
        Vp9FrameHeaderParser::parse_frame_header(&bad_sync),
        Err(MediaCodecError::InvalidVp9Header(_))
    ));

    // Construct valid 2-frame VP9 superframe (2-byte sizes, count=2 -> marker = 0b110_01_001 = 0xC9)
    let f0 = inter.clone();
    let f1 = key.clone();
    let marker = 0xC0u8 | (1 << 3) | 1; // bytes_per_framesize = 2, frames = 2
    let mut superframe = Vec::new();
    superframe.extend_from_slice(&f0);
    superframe.extend_from_slice(&f1);
    superframe.push(marker);
    superframe.extend_from_slice(&(f0.len() as u16).to_le_bytes());
    superframe.extend_from_slice(&(f1.len() as u16).to_le_bytes());
    superframe.push(marker);

    let parts = Vp9FrameHeaderParser::split_superframe(&superframe).unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], f0.as_slice());
    assert_eq!(parts[1], f1.as_slice());
}

// ===========================================================================
// 14. Opus RFC 6716 TOC Byte & Codes 0/1/2/3 Multi-Frame Parsing
// ===========================================================================

#[test]
fn test_opus_rfc6716_toc_all_configs_and_codes_0_1_2_3() {
    // Verify all 32 configs * 2 stereo * 4 frame codes = 256 TOC byte round-trips
    for byte in 0..=255u8 {
        let toc = OpusPacketParser::parse_toc(byte);
        assert_eq!(toc.to_byte(), byte);
        assert!(matches!(
            toc.frame_duration_us,
            2_500 | 5_000 | 10_000 | 20_000 | 40_000 | 60_000
        ));
    }

    // Spot check SILK NB 60ms, Hybrid FB 10ms, CELT FB 2.5ms
    let silk_nb_60 = OpusPacketParser::parse_toc(3 << 3);
    assert_eq!(silk_nb_60.mode, OpusMode::SilkOnly);
    assert_eq!(silk_nb_60.bandwidth, OpusBandwidth::Narrowband);
    assert_eq!(silk_nb_60.frame_duration_us, 60_000);
    assert_eq!(silk_nb_60.samples_per_frame_48k(), 2880);

    let hybrid_fb_10 = OpusPacketParser::parse_toc((14 << 3) | 0x04);
    assert_eq!(hybrid_fb_10.mode, OpusMode::Hybrid);
    assert_eq!(hybrid_fb_10.bandwidth, OpusBandwidth::Fullband);
    assert_eq!(hybrid_fb_10.bandwidth.bandwidth_hz(), 20_000);
    assert!(hybrid_fb_10.stereo);

    let celt_fb_2_5 = OpusPacketParser::parse_toc(28 << 3);
    assert_eq!(celt_fb_2_5.mode, OpusMode::CeltOnly);
    assert_eq!(celt_fb_2_5.frame_duration_us, 2_500);
    assert_eq!(celt_fb_2_5.samples_per_frame_48k(), 120);

    // Code 0: 1 frame
    let p0 = OpusPacketParser::build_packet(31, true, &[b"hello-opus"], 0).unwrap();
    let d0 = OpusPacketParser::parse_packet(&p0).unwrap();
    assert_eq!(d0.toc.frame_code, OpusFrameCode::SingleFrame);
    assert_eq!(d0.frames, vec![b"hello-opus".to_vec()]);
    assert_eq!(d0.total_duration_us(), 20_000);

    // Code 1: 2 equal frames
    let p1 = OpusPacketParser::build_packet(31, false, &[b"abcd", b"wxyz"], 0).unwrap();
    let d1 = OpusPacketParser::parse_packet(&p1).unwrap();
    assert_eq!(d1.toc.frame_code, OpusFrameCode::TwoEqualFrames);
    assert_eq!(d1.frames, vec![b"abcd".to_vec(), b"wxyz".to_vec()]);
    assert_eq!(d1.total_samples_48k(), 1920);

    // Code 2: 2 unequal frames (including >251-byte 2-byte length encoding)
    let big_f1 = vec![0x77u8; 300];
    let p2 = OpusPacketParser::build_packet(31, true, &[&big_f1, b"small"], 0).unwrap();
    let d2 = OpusPacketParser::parse_packet(&p2).unwrap();
    assert_eq!(d2.toc.frame_code, OpusFrameCode::TwoDifferentFrames);
    assert!(d2.vbr);
    assert_eq!(d2.frames[0], big_f1);
    assert_eq!(d2.frames[1], b"small");

    // Code 3 CBR (5 equal frames)
    let cbr_frames = vec![&b"111"[..], &b"222"[..], &b"333"[..], &b"444"[..], &b"555"[..]];
    let p3_cbr = OpusPacketParser::build_packet(30, false, &cbr_frames, 0).unwrap();
    let d3_cbr = OpusPacketParser::parse_packet(&p3_cbr).unwrap();
    assert_eq!(d3_cbr.toc.frame_code, OpusFrameCode::ArbitraryFrames);
    assert!(!d3_cbr.vbr);
    assert_eq!(d3_cbr.frames.len(), 5);
    assert_eq!(d3_cbr.total_duration_us(), 50_000);

    // Code 3 VBR with 300 bytes of multi-byte padding
    let vbr_frames = vec![&b"a"[..], &b"bb"[..], &b"ccc"[..], &b"dddd"[..]];
    let p3_vbr_pad = OpusPacketParser::build_packet(29, true, &vbr_frames, 300).unwrap();
    let d3_vbr = OpusPacketParser::parse_packet(&p3_vbr_pad).unwrap();
    assert!(d3_vbr.vbr);
    assert_eq!(d3_vbr.padding_bytes, 300);
    assert_eq!(d3_vbr.frames.len(), 4);
    assert_eq!(d3_vbr.frames[3], b"dddd");

    // RFC 6716 120ms max packet limit enforced (e.g., 3 * 60ms = 180ms rejected)
    let too_long = OpusPacketParser::build_packet(3, false, &[b"a", b"b", b"c"], 0).unwrap();
    assert!(matches!(
        OpusPacketParser::parse_packet(&too_long),
        Err(MediaCodecError::InvalidOpusPacket(_))
    ));

    // OpusHead roundtrip
    let head = OpusHead {
        version: 1,
        channel_count: 2,
        pre_skip: 3840,
        input_sample_rate: 48_000,
        output_gain_q78: 512,
        channel_mapping_family: 0,
    };
    let parsed_head = OpusHead::parse(&head.to_bytes()).unwrap();
    assert_eq!(parsed_head, head);
    assert!((parsed_head.output_gain_db() - 2.0).abs() < 1e-9);
}

// ===========================================================================
// 15. Malformed / Fuzzed Bitstream Non-Panic Safety
// ===========================================================================

#[test]
fn test_malformed_and_fuzzed_bitstreams_never_panic() {
    let mut rng = 0xDEAD_BEEF_CAFE_BABEu64;
    let mut av1 = Av1ObuParser::new();

    // Empty & 1-byte inputs
    assert!(av1.parse_obus(&[]).is_err());
    assert!(H264NalParser::split_annex_b(&[]).is_err());
    assert!(H264NalParser::parse_sps(&[]).is_err());
    assert!(H264NalParser::parse_pps(&[]).is_err());
    assert!(H264AvccConfig::parse(&[]).is_err());
    assert!(Vp9FrameHeaderParser::parse_frame_header(&[]).is_err());
    assert!(Vp9FrameHeaderParser::split_superframe(&[]).is_err());
    assert!(OpusPacketParser::parse_packet(&[]).is_err());
    assert!(OpusHead::parse(&[]).is_err());

    // 2,000 deterministic fuzzed payloads across all parsers
    for iter in 0..2_000usize {
        let len = (xorshift64(&mut rng) as usize) % 96;
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = (xorshift64(&mut rng) & 0xFF) as u8;
        }
        // Inject occasional semi-valid prefixes so deeper parser branches execute
        if iter % 5 == 0 && len >= 4 {
            buf[0] = 0x00;
            buf[1] = 0x00;
            buf[2] = 0x01;
        }
        if iter % 7 == 0 && len >= 4 {
            buf[0] = 0x82; // VP9 marker 0b10
        }

        let _ = av1.parse_obus(&buf);
        let _ = Av1ObuParser::parse_sequence_header(&buf);
        let _ = H264NalParser::split_annex_b(&buf);
        let _ = H264NalParser::split_avcc(&buf, 1);
        let _ = H264NalParser::split_avcc(&buf, 2);
        let _ = H264NalParser::split_avcc(&buf, 4);
        let _ = H264NalParser::parse_sps(&buf);
        let _ = H264NalParser::parse_pps(&buf);
        let _ = H264AvccConfig::parse(&buf);
        let _ = Vp9FrameHeaderParser::parse_frame_header(&buf);
        let _ = Vp9FrameHeaderParser::split_superframe(&buf);
        let _ = OpusPacketParser::parse_packet(&buf);
        let _ = OpusHead::parse(&buf);
        if let Ok(s) = std::str::from_utf8(&buf) {
            let _ = parse_codec_string(s);
        }
    }
}

// ===========================================================================
// 16. AudioResampler Sine-Wave Accuracy (44.1kHz <-> 48kHz <-> 16kHz)
// ===========================================================================

fn measure_sine_error(
    in_rate: u32,
    out_rate: u32,
    freq_hz: f64,
    quality: ResampleQuality,
) -> (usize, f64) {
    let duration_sec = 0.5;
    let in_frames = (f64::from(in_rate) * duration_sec).round() as usize;
    let input = make_sine_wave(freq_hz, in_rate, in_frames, 0.9);
    let mut resampler = AudioResampler::new(in_rate, out_rate, 1, quality).unwrap();
    let mut out = resampler.process_planar(&[input]).unwrap()[0].clone();
    let tail = resampler.flush().unwrap();
    out.extend_from_slice(&tail[0]);

    // Compare interior (skipping filter edge transients) against ideal sine wave at out_rate
    let skip = 128usize.min(out.len() / 4);
    let end = out.len().saturating_sub(skip);
    let mut sq_err = 0.0f64;
    let mut sq_ref = 0.0f64;
    for (idx, &sample) in out.iter().enumerate().take(end).skip(skip) {
        let t = idx as f64 / f64::from(out_rate);
        let expected = (2.0 * PI * freq_hz * t).sin() * 0.9;
        let d = f64::from(sample) - expected;
        sq_err += d * d;
        sq_ref += expected * expected;
    }
    let rmse = (sq_err / (end - skip).max(1) as f64).sqrt();
    let snr_db = 10.0 * (sq_ref / sq_err.max(1e-18)).log10();
    let _ = rmse;
    (out.len(), snr_db)
}

#[test]
fn test_audio_resampler_sine_wave_accuracy_44100_48000_16000() {
    // 44.1 kHz -> 48 kHz
    let (n_lin, snr_lin) = measure_sine_error(44_100, 48_000, 1_000.0, ResampleQuality::Linear);
    let (n_high, snr_high) = measure_sine_error(44_100, 48_000, 1_000.0, ResampleQuality::SincHigh);
    assert!((n_high as isize - 24_000).abs() <= 40, "unexpected sample count {n_high}");
    assert!((n_lin as isize - 24_000).abs() <= 40);
    assert!(snr_lin > 35.0, "Linear 44.1->48 SNR too low: {snr_lin} dB");
    assert!(snr_high > 60.0, "SincHigh 44.1->48 SNR too low: {snr_high} dB");
    assert!(snr_high > snr_lin, "SincHigh ({snr_high}) should beat Linear ({snr_lin})");

    // 48 kHz -> 44.1 kHz
    let (n_44, snr_44) = measure_sine_error(48_000, 44_100, 1_000.0, ResampleQuality::SincMedium);
    assert!((n_44 as isize - 22_050).abs() <= 40, "unexpected 44.1k count {n_44}");
    assert!(snr_44 > 55.0, "SincMedium 48->44.1 SNR too low: {snr_44} dB");

    // 48 kHz -> 16 kHz -> 48 kHz
    let (n_16, snr_16) = measure_sine_error(48_000, 16_000, 500.0, ResampleQuality::SincHigh);
    assert!((n_16 as isize - 8_000).abs() <= 40, "unexpected 16k count {n_16}");
    assert!(snr_16 > 55.0, "SincHigh 48->16 SNR too low: {snr_16} dB");

    let (n_up, snr_up) = measure_sine_error(16_000, 48_000, 500.0, ResampleQuality::SincHigh);
    assert!((n_up as isize - 24_000).abs() <= 40, "unexpected 16->48 count {n_up}");
    assert!(snr_up > 60.0, "SincHigh 16->48 SNR too low: {snr_up} dB");
}

// ===========================================================================
// 17. AudioResampler Streaming Chunking & Error Validation
// ===========================================================================

#[test]
fn test_audio_resampler_streaming_vs_bulk_and_all_rates() {
    let ch0 = make_sine_wave(440.0, 44_100, 4_410, 0.7);
    let ch1 = make_sine_wave(880.0, 44_100, 4_410, 0.5);

    let mut bulk = AudioResampler::new(44_100, 48_000, 2, ResampleQuality::SincFast).unwrap();
    assert_eq!(bulk.input_rate(), 44_100);
    assert_eq!(bulk.output_rate(), 48_000);
    assert_eq!(bulk.channels(), 2);
    assert_eq!(bulk.quality(), ResampleQuality::SincFast);
    assert_eq!(bulk.latency_frames(), 8);

    let mut bulk_out = bulk.process_planar(&[ch0.clone(), ch1.clone()]).unwrap();
    let bulk_tail = bulk.flush().unwrap();
    bulk_out[0].extend_from_slice(&bulk_tail[0]);
    bulk_out[1].extend_from_slice(&bulk_tail[1]);

    // Chunked streaming (441 frames per chunk) must match bulk sample-for-sample!
    let mut stream = AudioResampler::new(44_100, 48_000, 2, ResampleQuality::SincFast).unwrap();
    let mut stream_out = [Vec::new(), Vec::new()];
    for pos in (0..4_410).step_by(441) {
        let part = stream
            .process_planar(&[ch0[pos..pos + 441].to_vec(), ch1[pos..pos + 441].to_vec()])
            .unwrap();
        stream_out[0].extend_from_slice(&part[0]);
        stream_out[1].extend_from_slice(&part[1]);
    }
    let st_tail = stream.flush().unwrap();
    stream_out[0].extend_from_slice(&st_tail[0]);
    stream_out[1].extend_from_slice(&st_tail[1]);

    assert_eq!(bulk_out[0].len(), stream_out[0].len());
    for (idx, (a, b)) in bulk_out[0].iter().zip(stream_out[0].iter()).enumerate() {
        assert!(
            (a - b).abs() < 1e-3,
            "streaming divergence at {idx}/{}: {a} vs {b}",
            bulk_out[0].len()
        );
    }

    // Interleaved passthrough & validation errors
    let mut same = AudioResampler::new(48_000, 48_000, 2, ResampleQuality::SincFast).unwrap();
    let inter = vec![0.1f32, -0.1, 0.2, -0.2];
    assert_eq!(same.process_interleaved(&inter).unwrap(), inter);
    assert!(AudioResampler::new(0, 48_000, 2, ResampleQuality::Linear).is_err());
    assert!(AudioResampler::new(48_000, 48_000, 0, ResampleQuality::Linear).is_err());
    assert!(AudioResampler::new(48_000, 48_000, 17, ResampleQuality::Linear).is_err());
    assert!(same.process_interleaved(&[0.1, 0.2, 0.3]).is_err());
}

// ===========================================================================
// 18. ChannelMixer Mono / Stereo / Quad / 5.1 Downmix & Upmix
// ===========================================================================

#[test]
fn test_channel_mixer_mono_stereo_quad_51_downmix_upmix() {
    // 5.1 [FL, FR, FC, LFE, BL, BR] -> Stereo unnormalized BS.775
    let m51_to_st = ChannelMixer::new(
        ChannelLayout::Surround51,
        ChannelLayout::Stereo,
        false,
        false,
    );
    assert_eq!(m51_to_st.input_layout(), ChannelLayout::Surround51);
    assert_eq!(m51_to_st.output_layout(), ChannelLayout::Stereo);
    assert!(!m51_to_st.is_normalized());

    // Pure center channel (FC = 0.8) -> equal in L & R at 0.8 * FRAC_1_SQRT_2
    let in_51 = vec![
        vec![0.0f32, 0.5], // FL
        vec![0.0f32, 0.0], // FR
        vec![0.8f32, 0.0], // FC
        vec![0.9f32, 0.9], // LFE (ignored when include_lfe=false)
        vec![0.0f32, 0.0], // BL
        vec![0.0f32, 0.4], // BR
    ];
    let st = m51_to_st.mix_planar(&in_51).unwrap();
    let expected_c = 0.8 * std::f32::consts::FRAC_1_SQRT_2;
    assert!((st[0][0] - expected_c).abs() < 1e-5);
    assert!((st[1][0] - expected_c).abs() < 1e-5);
    assert!((st[0][1] - 0.5).abs() < 1e-5);
    assert!((st[1][1] - 0.4 * std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);

    // Normalized 5.1 -> Mono with LFE included never exceeds [-1.0, 1.0]
    let m51_to_mono = ChannelMixer::new(
        ChannelLayout::Surround51,
        ChannelLayout::Mono,
        true,
        true,
    );
    let max_in = vec![vec![1.0f32]; 6];
    let mono = m51_to_mono.mix_planar(&max_in).unwrap();
    assert_eq!(mono.len(), 1);
    assert!((mono[0][0] - 1.0).abs() < 1e-5);

    // Mono -> Stereo upmix duplicates channel
    let mono_to_st = ChannelMixer::new(ChannelLayout::Mono, ChannelLayout::Stereo, false, true);
    let up = mono_to_st.mix_interleaved(&[0.25, -0.5]).unwrap();
    assert_eq!(up, vec![0.25, 0.25, -0.5, -0.5]);

    // Stereo -> 5.1 upmix routes to FL/FR
    let st_to_51 = ChannelMixer::new(ChannelLayout::Stereo, ChannelLayout::Surround51, false, true);
    let up51 = st_to_51.mix_interleaved(&[0.3, -0.7]).unwrap();
    assert_eq!(up51, vec![0.3, -0.7, 0.0, 0.0, 0.0, 0.0]);

    // Channel count mismatch error
    assert!(ChannelLayout::from_channel_count(3).is_err());
    assert!(m51_to_st.mix_planar(&[vec![0.0], vec![0.0]]).is_err());
}

// ===========================================================================
// 19. AdaptiveJitterBuffer 16-Bit Sequence Wrap-Around & Reordering
// ===========================================================================

#[test]
fn test_adaptive_jitter_buffer_wraparound_and_reordering() {
    // Verify RFC 1982 / RTP modular helpers
    assert_eq!(rtp_seq_diff(0, 65535), 1);
    assert_eq!(rtp_seq_diff(65535, 0), -1);
    assert!(rtp_seq_lt(65534, 1));
    assert!(rtp_seq_gt(2, 65534));
    assert_eq!(rtp_ts_diff(100, u32::MAX - 99), 200);

    let cfg = JitterBufferConfig {
        clock_rate_hz: 48_000,
        min_delay_ms: 20.0,
        max_delay_ms: 200.0,
        max_packets: 64,
        enable_fec_signaling: true,
        max_reorder_wait_packets: 8,
    };
    let mut jb = AdaptiveJitterBuffer::new(cfg).unwrap();

    // Push packets out-of-order across 65535 -> 0 wrap: [65534, 0, 65535, 2, 1]
    let seqs = [65534u16, 0, 65535, 2, 1];
    for (idx, &seq) in seqs.iter().enumerate() {
        let logical_idx = rtp_seq_diff(seq, 65534) as u32;
        jb.push(RtpPacket {
            sequence_number: seq,
            timestamp: 1_000_000u32.wrapping_add(logical_idx * 960),
            ssrc: 0x1234_5678,
            payload_type: 111,
            marker: false,
            arrival_time_us: (idx as i64) * 20_000,
            payload: vec![seq as u8, (seq >> 8) as u8],
        });
    }

    // Pop in exact ordered unwrapped sequence [65534, 65535, 0, 1, 2]
    let mut delivered_seqs = Vec::new();
    for step in 0..5 {
        let action = jb.pop_next_playout(200_000 + step * 20_000);
        match action {
            PlayoutAction::Deliver(pkt) => delivered_seqs.push(pkt.sequence_number),
            other => panic!("expected Deliver, got {other:?}"),
        }
    }
    assert_eq!(delivered_seqs, vec![65534, 65535, 0, 1, 2]);
    let stats = jb.stats();
    assert_eq!(stats.packets_delivered, 5);
    assert_eq!(stats.packets_reordered, 2); // 65535 (< 0) and 1 (< 2)
    assert_eq!(jb.pop_next_playout(500_000), PlayoutAction::BufferEmpty);
}

// ===========================================================================
// 20. AdaptiveJitterBuffer RFC 3550 Jitter, FEC/PLC, Dup/Late/Overflow
// ===========================================================================

#[test]
fn test_adaptive_jitter_buffer_rfc3550_jitter_fec_and_plc() {
    let cfg = JitterBufferConfig {
        clock_rate_hz: 48_000,
        min_delay_ms: 20.0,
        max_delay_ms: 250.0,
        max_packets: 8,
        enable_fec_signaling: true,
        max_reorder_wait_packets: 4,
    };
    let mut jb = AdaptiveJitterBuffer::new(cfg).unwrap();

    // Inject packets with alternating +/-15ms arrival jitter and a gap at seq=2
    let schedule = [
        (0u16, 0u32, 0i64),
        (1, 960, 35_000),   // +15ms late
        (3, 2880, 60_000),  // seq=2 missing!
        (4, 3840, 95_000),  // +15ms late
        (4, 3840, 96_000),  // duplicate seq=4
    ];
    for &(seq, ts, arr) in &schedule {
        jb.push(RtpPacket {
            sequence_number: seq,
            timestamp: ts,
            ssrc: 1,
            payload_type: 111,
            marker: false,
            arrival_time_us: arr,
            payload: vec![seq as u8],
        });
    }

    let s = jb.stats();
    assert!(s.rfc3550_jitter_ms > 0.0, "RFC 3550 jitter should be > 0");
    assert!(jb.target_delay_ms() >= 20.0);
    assert_eq!(s.packets_dropped_duplicate, 1);

    // Deliver seq 0 and 1
    assert!(matches!(jb.pop_next_playout(200_000), PlayoutAction::Deliver(p) if p.sequence_number == 0));
    assert!(matches!(jb.pop_next_playout(220_000), PlayoutAction::Deliver(p) if p.sequence_number == 1));

    // Late packet for seq 1 arrives after playout cursor advanced -> dropped_late
    jb.push(RtpPacket {
        sequence_number: 1,
        timestamp: 960,
        ssrc: 1,
        payload_type: 111,
        marker: false,
        arrival_time_us: 225_000,
        payload: vec![1],
    });
    assert_eq!(jb.stats().packets_dropped_late, 1);

    // Gap at seq=2: first pop triggers FecRecover, second triggers PacketLossConcealment
    assert_eq!(jb.pop_next_playout(240_000), PlayoutAction::FecRecover { expected_seq: 2 });
    assert_eq!(
        jb.pop_next_playout(240_000),
        PlayoutAction::PacketLossConcealment { expected_seq: 2, consecutive_losses: 1 }
    );
    // Next pop delivers seq 3
    assert!(matches!(jb.pop_next_playout(260_000), PlayoutAction::Deliver(p) if p.sequence_number == 3));

    // Test overflow eviction when pushing > max_packets=8
    jb.reset();
    for seq in 0..12u16 {
        jb.push(RtpPacket {
            sequence_number: seq,
            timestamp: u32::from(seq) * 960,
            ssrc: 1,
            payload_type: 111,
            marker: false,
            arrival_time_us: i64::from(seq) * 20_000,
            payload: vec![seq as u8],
        });
    }
    assert_eq!(jb.stats().packets_dropped_overflow, 4);
    assert_eq!(jb.stats().current_buffer_depth, 8);
}

// ===========================================================================
// 21. AvSyncClock Master-Audio Drift Compensation & SyncDecision Policy
// ===========================================================================

#[test]
fn test_av_sync_clock_drift_compensation_and_decisions() {
    let mut clock = AvSyncClock::new(AvSyncConfig::default()).unwrap();

    // Before audio anchor, video renders immediately
    assert_eq!(clock.current_media_time_us(0), None);
    assert_eq!(clock.evaluate_video_frame(0, 0, 33_333), SyncDecision::RenderNow);

    // Simulate +2000 ppm audio clock running faster than wall clock over 5 seconds (20ms ticks)
    for tick in 0..=250i64 {
        let wall_us = tick * 20_000;
        let audio_pts_us = (wall_us as f64 * 1.002).round() as i64;
        clock.update_audio_clock(audio_pts_us, wall_us);
    }
    let drift = clock.stats().estimated_drift_ppm;
    assert!(
        (drift - 2000.0).abs() < 150.0,
        "PLL should converge near +2000 ppm, got {drift}"
    );
    assert!((clock.stats().clock_rate_scale - 1.002).abs() < 0.0005);

    // Seek to 10_000_000 us at wall 6_000_000 us and test all 4 SyncDecisions
    clock.seek(10_000_000, 6_000_000);
    assert_eq!(clock.evaluate_video_frame(10_000_000, 6_000_000, 33_333), SyncDecision::RenderNow);
    assert!(matches!(
        clock.evaluate_video_frame(10_030_000, 6_000_000, 33_333),
        SyncDecision::WaitMs(ms) if ms > 15.0 && ms < 40.0
    ));
    assert!(matches!(
        clock.evaluate_video_frame(9_900_000, 6_000_000, 33_333),
        SyncDecision::DropLate { late_by_ms } if late_by_ms > 90.0
    ));
    assert!(matches!(
        clock.evaluate_video_frame(10_120_000, 6_000_000, 33_333),
        SyncDecision::DuplicateFrame { early_by_ms } if early_by_ms > 100.0
    ));

    // Pause holds media time constant; resume advances again
    clock.pause(6_010_000);
    let paused_t1 = clock.current_media_time_us(6_010_000).unwrap();
    let paused_t2 = clock.current_media_time_us(8_000_000).unwrap();
    assert_eq!(paused_t1, paused_t2);
    clock.resume(8_000_000);
    let resumed_t = clock.current_media_time_us(8_100_000).unwrap();
    assert!(resumed_t > paused_t1 + 90_000);

    // Playback rate 2.0x and bounds checking
    clock.set_playback_rate(2.0, 8_100_000).unwrap();
    assert_eq!(clock.playback_rate(), 2.0);
    let fast_t = clock.current_media_time_us(8_200_000).unwrap();
    assert!(fast_t - resumed_t > 190_000);
    assert!(clock.set_playback_rate(0.1, 8_200_000).is_err());
    assert!(clock.set_playback_rate(5.0, 8_200_000).is_err());
}

// ===========================================================================
// 22. End-to-End Jitter Buffer + A/V Sync Stress (5,000 Packets, 1,500 Frames)
// ===========================================================================

#[test]
fn test_av_sync_and_jitter_buffer_end_to_end_stress() {
    let mut jb = AdaptiveJitterBuffer::new(JitterBufferConfig {
        clock_rate_hz: 48_000,
        min_delay_ms: 20.0,
        max_delay_ms: 300.0,
        max_packets: 128,
        enable_fec_signaling: false, // immediate PLC on missing packets
        max_reorder_wait_packets: 4,
    })
    .unwrap();
    let mut clock = AvSyncClock::new(AvSyncConfig::default()).unwrap();
    let mut rng = 0x1357_2468_ABCD_EF01u64;

    let mut base_seq = 65_000u16;
    for i in 0..5_000u32 {
        // Drop ~3% of packets
        if xorshift64(&mut rng).is_multiple_of(33) {
            base_seq = base_seq.wrapping_add(1);
            continue;
        }
        let jitter_us = ((xorshift64(&mut rng) % 24_000) as i64) - 12_000;
        let arrival_us = i64::from(i) * 20_000 + jitter_us.max(0);
        jb.push(RtpPacket {
            sequence_number: base_seq,
            timestamp: i * 960,
            ssrc: 99,
            payload_type: 111,
            marker: false,
            arrival_time_us: arrival_us,
            payload: vec![(i & 0xFF) as u8; 16],
        });
        base_seq = base_seq.wrapping_add(1);

        // Drain playout & drive audio clock
        let now_us = i64::from(i) * 20_000 + 60_000;
        loop {
            match jb.pop_next_playout(now_us) {
                PlayoutAction::Deliver(pkt) => {
                    let audio_pts = i64::from(pkt.timestamp) * 1_000_000 / 48_000;
                    clock.update_audio_clock(audio_pts, now_us);
                }
                PlayoutAction::PacketLossConcealment { .. } => {}
                PlayoutAction::BufferEmpty | PlayoutAction::FecRecover { .. } => break,
            }
        }
    }

    // Re-anchor clock at 0 before driving 1,500 video frames at ~30fps with scheduling hiccups
    clock.seek(0, 0);
    for f in 0..1_500i64 {
        let v_pts = f * 33_333;
        let hiccup = if f % 97 == 0 { 70_000 } else { 0 };
        let _ = clock.evaluate_video_frame(v_pts, v_pts + hiccup, 33_333);
    }

    let jb_stats = jb.stats();
    assert!(jb_stats.packets_received > 4_700);
    assert!(jb_stats.packets_delivered > 4_000);
    assert!(jb_stats.packet_loss_rate < 0.15);
    let sync_stats = clock.stats();
    assert_eq!(
        sync_stats.frames_rendered
            + sync_stats.frames_dropped
            + sync_stats.frames_duplicated
            + sync_stats.frames_waited,
        1_500
    );
    assert!(sync_stats.frames_dropped > 0);
}

// ===========================================================================
// 23. Rational & Rect Math Edge Cases
// ===========================================================================

#[test]
fn test_rational_and_rect_math_edge_cases() {
    assert_eq!(Rational::new(10, 0), None);
    let r = Rational::new(-6, -12).unwrap();
    assert_eq!((r.num, r.den), (1, 2));
    assert!((r.to_f64() - 0.5).abs() < 1e-12);
    assert_eq!(r.invert().unwrap(), Rational::new(2, 1).unwrap());
    assert_eq!(Rational::new(0, 5).unwrap().invert(), None);
    assert_eq!(
        Rational::new(2, 3).unwrap().mul(Rational::new(9, 4).unwrap()).unwrap(),
        Rational::new(3, 2).unwrap()
    );

    // Rescale 90kHz PTS -> microseconds
    let tb_90k = Rational::new(1, 90_000).unwrap();
    let tb_us = Rational::new(1, 1_000_000).unwrap();
    assert_eq!(tb_90k.rescale_timestamp(90_000, tb_us), Some(1_000_000));
    assert_eq!(tb_90k.rescale_timestamp(3_000, tb_us), Some(33_333));

    // Rect operations
    let a = Rect::new(10, 20, 100, 80);
    let b = Rect::new(50, 60, 100, 80);
    let inter = a.intersect(b);
    assert_eq!(inter, Rect::new(50, 60, 60, 40));
    assert_eq!(inter.area(), 2400);
    assert!(a.fits_within(110, 100));
    assert!(!a.fits_within(109, 100));
    assert!(a.intersect(Rect::new(500, 500, 10, 10)).is_empty());
}

// ===========================================================================
// 24. VideoDecoder AV1 In-Band Dynamic Resolution Change
// ===========================================================================

#[test]
fn test_videodecoder_av1_inband_temporal_unit_and_resolution_change() {
    let mut dec = VideoDecoder::new(4);
    dec.configure(VideoDecoderConfig::new("av01.0.04M.08")).unwrap();

    // First GOP: 640x360
    let mut gop1 = Av1ObuParser::build_sequence_header_obu(
        0,
        4,
        640,
        360,
        8,
        VideoColorSpace::bt709(),
    );
    gop1.extend_from_slice(&Av1ObuParser::build_frame_obu(true, b"gop1-kf"));
    let gop1_delta = Av1ObuParser::build_frame_obu(false, b"gop1-p1");

    // Second GOP: dynamic switch to 1280x720
    let mut gop2 = Av1ObuParser::build_sequence_header_obu(
        0,
        8,
        1280,
        720,
        8,
        VideoColorSpace::bt709(),
    );
    gop2.extend_from_slice(&Av1ObuParser::build_frame_obu(true, b"gop2-kf"));

    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Key, 0, None, gop1)).unwrap();
    dec.process_queue(1).unwrap();
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Delta, 33_333, None, gop1_delta))
        .unwrap();
    dec.decode(EncodedVideoChunk::new(EncodedChunkType::Key, 66_666, None, gop2)).unwrap();

    let frames = dec.flush().unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!((frames[0].coded_width(), frames[0].coded_height()), (640, 360));
    assert_eq!((frames[1].coded_width(), frames[1].coded_height()), (640, 360));
    assert_eq!((frames[2].coded_width(), frames[2].coded_height()), (1280, 720));
    assert_eq!(dec.active_av1_sequence_header().unwrap().max_frame_width, 1280);
}

// ===========================================================================
// 25. H.264 SPS Non-16-Aligned Cropping & VUI Timing
// ===========================================================================

#[test]
fn test_h264_sps_odd_dimensions_and_vui_timing() {
    for (w, h, fps) in [(854u32, 480u32, 24u32), (1366, 768, 60), (640, 360, 30)] {
        let sps_nal = H264NalParser::build_sps_nal(66, 0xC0, 31, w, h, Some(fps));
        let rbsp = H264NalParser::remove_emulation_prevention_bytes(&sps_nal[1..]);
        let sps = H264NalParser::parse_sps(&rbsp).unwrap();
        assert_eq!(sps.cropped_width(), w);
        assert_eq!(sps.cropped_height(), h);
        let parsed_fps = sps.vui.as_ref().unwrap().fps().unwrap();
        assert!((parsed_fps - f64::from(fps)).abs() < 1e-6);
        assert_eq!(sps.vui.as_ref().unwrap().to_video_color_space(), VideoColorSpace::bt709());
    }
}

// ===========================================================================
// 26. VideoColorSpace CICP & HDR Detection
// ===========================================================================

#[test]
fn test_video_color_space_cicp_and_hdr() {
    assert!(!VideoColorSpace::bt709().is_hdr());
    assert!(!VideoColorSpace::bt601().is_hdr());
    assert!(!VideoColorSpace::srgb().is_hdr());
    assert!(VideoColorSpace::bt2020_hdr10().is_hdr());

    for code in [1u8, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12] {
        assert_eq!(ColorPrimaries::from_cicp(code).to_cicp(), code);
    }
    for code in [1u8, 2, 6, 8, 13, 16, 18] {
        assert_eq!(TransferCharacteristics::from_cicp(code).to_cicp(), code);
    }
    for code in [0u8, 1, 2, 5, 6, 9, 10] {
        assert_eq!(MatrixCoefficients::from_cicp(code).to_cicp(), code);
    }

    let (kr601, kb601) = VideoColorSpace::bt601().luma_coefficients();
    assert!((kr601 - 0.299).abs() < 1e-6);
    assert!((kb601 - 0.114).abs() < 1e-6);
    let (kr709, kb709) = VideoColorSpace::bt709().luma_coefficients();
    assert!((kr709 - 0.2126).abs() < 1e-6);
    assert!((kb709 - 0.0722).abs() < 1e-6);
}
