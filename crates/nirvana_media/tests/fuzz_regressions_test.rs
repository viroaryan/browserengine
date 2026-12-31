//! Inputs that crashed a media parser under `cargo fuzz` (see `fuzz/`).

use nirvana_media::av_codecs_pipeline::parse_codec_string;

#[test]
fn non_ascii_avc_codec_string_is_an_error_not_a_panic() {
    // Found by the fuzzer: a multi-byte character inside the six hex digits made the
    // byte slicing land mid-character.
    assert!(parse_codec_string("avc1.\r\u{4dc}\u{390}\u{5}").is_err());
    assert!(parse_codec_string("avc1.4\u{e9}001f").is_err());
}

#[test]
fn non_ascii_av1_level_is_an_error_not_a_panic() {
    assert!(parse_codec_string("av01.0.\u{e9}M.08").is_err());
}

#[test]
fn valid_codec_strings_still_parse() {
    assert!(parse_codec_string("avc1.64001f").is_ok());
    assert!(parse_codec_string("av01.0.08M.08").is_ok());
}
