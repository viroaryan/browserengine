//! The engine's own PNG / GIF / JPEG decoders, checked against the `image` crate on a fixture
//! set that covers every PNG colour type, bit depth, filter and interlacing, GIF interlacing
//! and transparency, and JPEG subsampling, progressive scans, restarts, grayscale and CMYK.

use nirvana_gfx::codec;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codec");
const MAX_PIXELS: usize = 16 * 1024 * 1024;

fn fixtures(ext: &str) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(DIR)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .map(|p| (p.file_name().unwrap().to_string_lossy().to_string(), std::fs::read(&p).unwrap()))
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no .{ext} fixtures");
    v
}

fn reference(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let img = image::load_from_memory(bytes).unwrap().to_rgba8();
    let (w, h) = img.dimensions();
    (w, h, img.into_raw())
}

#[test]
fn png_matches_reference_exactly() {
    for (name, bytes) in fixtures("png") {
        let ours = codec::png::decode(&bytes, MAX_PIXELS).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, px) = reference(&bytes);
        assert_eq!((ours.width, ours.height), (w, h), "{name} size");
        if let Some(i) = ours.pixels.iter().zip(&px).position(|(a, b)| a != b) {
            panic!("{name}: first difference at pixel {} ours={:?} ref={:?}", i / 4, &ours.pixels[i / 4 * 4..i / 4 * 4 + 4], &px[i / 4 * 4..i / 4 * 4 + 4]);
        }
    }
}

#[test]
fn gif_matches_reference_exactly() {
    for (name, bytes) in fixtures("gif") {
        let ours = codec::gif::decode(&bytes, MAX_PIXELS).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, px) = reference(&bytes);
        assert_eq!((ours.width, ours.height), (w, h), "{name} size");
        // Colour under alpha 0 is invisible; decoders legitimately differ there.
        let same = ours.pixels.chunks(4).zip(px.chunks(4)).all(|(a, b)| a == b || (a[3] == 0 && b[3] == 0));
        assert!(same, "{name}: pixels differ");
    }
}

#[test]
fn jpeg_matches_reference_closely() {
    for (name, bytes) in fixtures("jpg") {
        let ours = codec::jpeg::decode(&bytes, MAX_PIXELS).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, px) = reference(&bytes);
        assert_eq!((ours.width, ours.height), (w, h), "{name} size");
        let diffs: Vec<u32> = ours.pixels.iter().zip(&px).map(|(&a, &b)| u32::from(a.abs_diff(b))).collect();
        let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
        let max = *diffs.iter().max().unwrap();
        // Decoders differ in IDCT rounding and chroma upsampling, never in content.
        assert!(mean < 0.5 && max <= 4, "{name}: mean diff {mean:.2}, max {max}");
    }
}

#[test]
fn corrupt_and_truncated_inputs_never_panic() {
    for ext in ["png", "gif", "jpg"] {
        for (_name, bytes) in fixtures(ext) {
            for cut in (0..bytes.len()).step_by(7) {
                let _ = codec::decode(&bytes[..cut], MAX_PIXELS);
            }
            let mut seed = 0x9E37_79B9u32;
            for _ in 0..std::env::var("CODEC_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(64) {
                let mut b = bytes.clone();
                for _ in 0..4 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let i = seed as usize % b.len();
                    b[i] = (seed >> 8) as u8;
                }
                let _ = codec::decode(&b, MAX_PIXELS);
            }
        }
    }
}

#[test]
fn oversized_images_are_refused() {
    let (_, png) = fixtures("png").into_iter().find(|(n, _)| n == "rgba8.png").unwrap();
    assert!(codec::png::decode(&png, 10).is_err());
}

#[test]
fn downscale_keeps_colour_of_transparent_edges() {
    // Opaque red next to fully transparent black: the average must stay pure red.
    let img = codec::Rgba8Image { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 0, 0, 0] };
    let small = codec::downscale(&img, 1, 1);
    assert_eq!(small.pixels, vec![255, 0, 0, 128]);
}

#[test]
fn truncated_images_still_show_what_arrived() {
    // Browsers paint the part of an image that has downloaded; so do we.
    for name in ["rgb8.png", "q420.jpg", "prog420.jpg", "plain.gif"] {
        let bytes = std::fs::read(format!("{DIR}/{name}")).unwrap();
        let cut = &bytes[..bytes.len() * 2 / 3];
        let img = codec::decode(cut, MAX_PIXELS).unwrap().unwrap_or_else(|e| panic!("{name}: {e}"));
        let full = codec::decode(&bytes, MAX_PIXELS).unwrap().unwrap();
        assert_eq!((img.width, img.height), (full.width, full.height), "{name}");
        // The top rows arrived: exact for PNG/GIF/baseline JPEG; a progressive JPEG that
        // lost its last refinement scans shows a slightly coarser first pass.
        let row = img.width as usize * 4;
        let diff: u32 = img.pixels[..row].iter().zip(&full.pixels[..row]).map(|(&a, &b)| u32::from(a.abs_diff(b))).sum();
        let mean = f64::from(diff) / row as f64;
        if name.starts_with("prog") {
            assert!(mean < 8.0, "{name}: first row mean diff {mean:.2}");
        } else {
            assert_eq!(diff, 0, "{name}: first row");
        }
    }
}
