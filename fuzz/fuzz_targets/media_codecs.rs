#![no_main]
use libfuzzer_sys::fuzz_target;

// Codec bitstreams inside a video: AV1 OBUs and their headers, H.264 NAL units with
// SPS/PPS and the avcC record, VP9 superframes and frame headers, Opus packets and
// OpusHead, and a whole Media Source Extensions append. Byte 0 picks the parser.
fuzz_target!(|data: &[u8]| {
    use nirvana_media::av_codecs_pipeline::{
        Av1ObuParser, H264AvccConfig, H264NalParser, OpusHead, OpusPacketParser,
        Vp9FrameHeaderParser,
    };
    use nirvana_media::mse::SourceBuffer;
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    if rest.len() > 262_144 {
        return;
    }
    match pick % 7 {
        0 => {
            let mut p = Av1ObuParser::new();
            if let Ok(obus) = p.parse_obus(rest) {
                let _ = obus.len();
            }
            let _ = Av1ObuParser::parse_obu_header(rest, 0);
            if let Ok(seq) = Av1ObuParser::parse_sequence_header(rest) {
                let _ = Av1ObuParser::parse_frame_header(rest, &seq);
                let half = rest.len() / 2;
                let _ = Av1ObuParser::parse_frame_header(&rest[half..], &seq);
            }
        }
        1 => {
            if let Ok(nals) = H264NalParser::split_annex_b(rest) {
                let _ = nals.len();
            }
            let rbsp = H264NalParser::remove_emulation_prevention_bytes(rest);
            let _ = H264NalParser::parse_sps(&rbsp);
            let _ = H264NalParser::parse_pps(&rbsp);
        }
        2 => {
            if let Some((&n, body)) = rest.split_first() {
                let _ = H264NalParser::split_avcc(body, usize::from(n % 5));
            }
            let _ = H264AvccConfig::parse(rest);
        }
        3 => {
            let _ = Vp9FrameHeaderParser::parse_frame_header(rest);
            if let Ok(frames) = Vp9FrameHeaderParser::split_superframe(rest) {
                for f in frames {
                    let _ = Vp9FrameHeaderParser::parse_frame_header(f);
                }
            }
        }
        4 => {
            let _ = OpusPacketParser::parse_packet(rest);
            let _ = OpusHead::parse(rest);
        }
        5 => {
            if let Ok(mut sb) = SourceBuffer::new("video/mp4; codecs=\"avc1.42E01E\"", 1 << 22) {
                for piece in rest.chunks(4096) {
                    if sb.append_buffer(piece).is_err() {
                        break;
                    }
                }
            }
        }
        _ => {
            if let Ok(mut sb) = SourceBuffer::new("video/webm; codecs=\"vp9\"", 1 << 22) {
                for piece in rest.chunks(4096) {
                    if sb.append_buffer(piece).is_err() {
                        break;
                    }
                }
            }
        }
    }
});
