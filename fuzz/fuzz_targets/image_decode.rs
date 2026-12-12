#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 262_144 {
        return;
    }
    let _ = nirvana_gfx::image::decode_image_with_animation(data);
});
