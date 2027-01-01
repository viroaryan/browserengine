//! AVIF, JPEG XL and TIFF decoding compared with reference decoders (fixtures made with
//! Pillow/libavif and ffmpeg/libjxl).

use nirvana_gfx::codec::{self, Format};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/formats/{name}", env!("CARGO_MANIFEST_DIR"))).expect(name)
}

fn reference(name: &str) -> image::RgbaImage {
    image::load_from_memory(&fixture(name)).expect(name).to_rgba8()
}

/// (mean, max) absolute channel difference.
fn diff(name: &str) -> (f64, u8) {
    let bytes = fixture(&format!("{name}.avif"));
    assert_eq!(codec::sniff(&bytes), Some(Format::Avif));
    let got = codec::decode(&bytes, 1 << 24).unwrap().expect("decodes");
    let want = reference(&format!("{name}.ref.png"));
    assert_eq!((got.width, got.height), want.dimensions(), "{name} size");
    let (mut sum, mut max) = (0u64, 0u8);
    for (a, b) in got.pixels.iter().zip(want.as_raw().iter()) {
        let d = a.abs_diff(*b);
        sum += d as u64;
        max = max.max(d);
    }
    let mean = sum as f64 / got.pixels.len() as f64;
    eprintln!("{name}: mean {mean:.3} max {max}");
    (mean, max)
}

#[test]
fn yuv444_8bit_matches_libavif() {
    let (mean, max) = diff("yuv444");
    assert!(mean < 1.0 && max <= 6, "mean {mean} max {max}");
}

#[test]
fn yuv420_8bit_matches_libavif() {
    let (mean, max) = diff("yuv420");
    assert!(mean < 1.0 && max <= 8, "mean {mean} max {max}");
}

#[test]
fn rgb_coded_444_matches_libavif() {
    // Identity matrix (the planes hold G, B, R), as ffmpeg writes from RGB input; this
    // goes through the engine's lookup-table path.
    let (mean, max) = diff("rgb444");
    assert!(mean < 0.5 && max <= 1, "mean {mean} max {max}");
}

#[test]
fn ten_bit_matches_libavif() {
    let (mean, max) = diff("tenbit");
    assert!(mean < 1.5 && max <= 12, "mean {mean} max {max}");
}

#[test]
fn alpha_item_is_applied() {
    let (mean, max) = diff("alpha");
    assert!(mean < 1.0 && max <= 8, "mean {mean} max {max}");
    let img = codec::decode(&fixture("alpha.avif"), 1 << 24).unwrap().unwrap();
    // Left third is opaque, the bottom-right corner nearly transparent.
    assert_eq!(img.pixels[3], 255);
    let last = img.pixels.len() - 1;
    assert!(img.pixels[last] < 20, "{}", img.pixels[last]);
}

#[test]
fn grid_of_tiles_is_stitched_and_cropped() {
    let (mean, max) = diff("grid");
    assert!(mean < 1.0 && max <= 6, "mean {mean} max {max}");
}

#[test]
fn garbage_is_an_error_not_a_panic() {
    let mut bytes = fixture("yuv444.avif");
    for b in bytes.iter_mut().skip(200) {
        *b ^= 0x5A;
    }
    let _ = codec::decode(&bytes, 1 << 24);
    let _ = codec::decode(&bytes[..40], 1 << 24);
}

/// Decodes `name` and compares it with `src.png`, returning the mean channel difference.
fn vs_source(name: &str, alpha: bool) -> f64 {
    let bytes = fixture(name);
    let got = codec::decode(&bytes, 1 << 24).unwrap_or_else(|| panic!("{name} not sniffed")).expect(name);
    let want = reference("src.png");
    assert_eq!((got.width, got.height), want.dimensions(), "{name}");
    let mut sum = 0u64;
    for (a, b) in got.pixels.as_chunks::<4>().0.iter().zip(want.as_raw().as_chunks::<4>().0.iter()) {
        for c in 0..3 {
            sum += a[c].abs_diff(b[c]) as u64;
        }
        if !alpha {
            assert_eq!(a[3], 255);
        }
    }
    let mean = sum as f64 / (got.pixels.len() / 4 * 3) as f64;
    eprintln!("{name}: mean {mean:.3}");
    mean
}

#[test]
fn jpeg_xl_lossless_is_exact_and_lossy_is_close() {
    assert_eq!(codec::sniff(&fixture("lossless.jxl")), Some(Format::Jxl));
    assert!(vs_source("lossless.jxl", false) < 0.01);
    assert!(vs_source("lossy.jxl", false) < 3.0);
}

#[test]
fn tiff_lzw_and_deflate_decode_exactly() {
    assert_eq!(codec::sniff(&fixture("lzw.tiff")), Some(Format::Tiff));
    assert!(vs_source("lzw.tiff", false) < 0.01);
    assert!(vs_source("rgba_deflate.tiff", true) < 0.01);
}
