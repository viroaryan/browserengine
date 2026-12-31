#![no_main]
use libfuzzer_sys::fuzz_target;

// Streaming manifests, subtitle files and codec strings, all page-supplied text.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    use nirvana_media::{av_codecs_pipeline, hls_dash, subtitles};
    let _ = hls_dash::parse_hls_playlist(text, Some("https://example.com/live/index.m3u8"));
    let _ = hls_dash::parse_dash_mpd(text);
    let _ = subtitles::parse_webvtt(text);
    let _ = subtitles::parse_vtt_cue_text(text);
    let _ = subtitles::parse_srt(text);
    let _ = subtitles::parse_ttml(text);
    let _ = av_codecs_pipeline::parse_codec_string(text);
});
