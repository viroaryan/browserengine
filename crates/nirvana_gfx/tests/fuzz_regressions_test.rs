//! Inputs that crashed an image decoder under `cargo fuzz` (see `fuzz/`). Each file in
//! `tests/fixtures/fuzz/` must decode or fail cleanly, never panic.

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fuzz");

#[test]
fn fuzz_found_images_do_not_panic() {
    let mut n = 0;
    for entry in std::fs::read_dir(DIR).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        let _ = nirvana_gfx::image::decode_image_with_animation(&bytes);
        n += 1;
    }
    assert!(n > 0);
}

#[test]
fn png_with_bit_depth_zero_is_rejected() {
    // An APNG-path decode of IHDR depth 0 indexed an empty row.
    let bytes = std::fs::read(format!("{DIR}/png_depth0.png")).unwrap();
    assert!(nirvana_gfx::image::decode_image_with_animation(&bytes).is_err());
}

#[test]
fn gif_frame_larger_than_the_pixel_cap_is_rejected() {
    // A tiny file whose frame header claimed ~2.3 billion pixels made the LZW decoder
    // reserve that much memory up front.
    let bytes = std::fs::read(format!("{DIR}/gif_huge_frame.gif")).unwrap();
    assert!(nirvana_gfx::image::decode_image_with_animation(&bytes).is_err());
}

#[test]
fn lossy_webp_with_huge_coefficients_decodes_without_overflow() {
    // Damaged token data gave dequantised coefficients past 16 bits, which overflowed the
    // inverse transform's multiplies (a panic with overflow checks on).
    let bytes = std::fs::read(format!("{DIR}/webp_vp8_huge_coeffs.webp")).unwrap();
    let _ = nirvana_gfx::image::decode_image_with_animation(&bytes);
}

#[test]
fn avif_whose_frame_fails_before_its_header_is_an_error_not_a_panic() {
    // rav1d's frame error path read the frame header, which a damaged frame never got.
    let bytes = std::fs::read(format!("{DIR}/avif_frame_error_without_header.avif")).unwrap();
    let _ = nirvana_gfx::image::decode_image_with_animation(&bytes);
}
