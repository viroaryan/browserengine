#![no_main]
use libfuzzer_sys::fuzz_target;

// MP4 / fragmented MP4 boxes and WebM (EBML) segments fed to Media Source Extensions.
fuzz_target!(|data: &[u8]| {
    if data.len() > 262_144 {
        return;
    }
    let _ = nirvana_media::mse::parse_box_headers(data);
    let _ = nirvana_media::mse::parse_webm(data);
});
