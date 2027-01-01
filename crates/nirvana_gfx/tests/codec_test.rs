//! The engine's own image decoders, checked against the `image` crate on a fixture set
//! that covers every PNG colour type, bit depth, filter and interlacing, GIF interlacing
//! and transparency, JPEG subsampling, progressive scans, restarts, grayscale and CMYK,
//! WebP lossy (qualities, methods, odd sizes, alpha), lossless (every transform, palettes
//! of 2/12/200 colours) and animation, and BMP / ICO variants.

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
    for ext in ["png", "gif", "jpg", "webp", "bmp", "ico"] {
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
        // The top rows arrived: exact for PNG/GIF; a progressive JPEG that lost its last
        // refinement scans shows a slightly coarser first pass. A cut JPEG goes to the
        // engine's own decoder and a whole one to zune-jpeg, which round a few values
        // differently (up to 3 levels).
        let row = img.width as usize * 4;
        let diff: u32 = img.pixels[..row].iter().zip(&full.pixels[..row]).map(|(&a, &b)| u32::from(a.abs_diff(b))).sum();
        let mean = f64::from(diff) / row as f64;
        if name.starts_with("prog") {
            assert!(mean < 8.0, "{name}: first row mean diff {mean:.2}");
        } else if name.ends_with(".jpg") {
            assert!(mean < 1.0, "{name}: first row mean diff {mean:.2}");
        } else {
            assert_eq!(diff, 0, "{name}: first row");
        }
    }
}

fn diff_stats(a: &[u8], b: &[u8]) -> (f64, u8) {
    let mut sum = 0u64;
    let mut max = 0u8;
    for (&x, &y) in a.iter().zip(b) {
        let d = x.abs_diff(y);
        sum += u64::from(d);
        max = max.max(d);
    }
    (sum as f64 / a.len().max(1) as f64, max)
}

#[test]
fn webp_matches_reference() {
    for (name, bytes) in fixtures("webp") {
        let ours = codec::webp::decode(&bytes, MAX_PIXELS).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (w, h, px) = reference(&bytes);
        assert_eq!((ours.width, ours.height), (w, h), "{name} size");
        let (mean, max) = diff_stats(&ours.pixels, &px);
        eprintln!("{name}: mean {mean:.4} max {max}");
        // Same integer maths as libwebp (IDCT, loop filter, fancy upsampling): exact.
        assert_eq!(max, 0, "{name}: mean {mean:.3} max {max}");
    }
}

/// `CODEC_EXTRA_DIR=<dir>`: also check every WebP/BMP/ICO file found there (recursively)
/// against the reference, e.g. real-world assets that cannot be committed.
#[test]
fn extra_files_match_reference() {
    let Some(dir) = std::env::var_os("CODEC_EXTRA_DIR") else { return };
    let mut stack = vec![std::path::PathBuf::from(dir)];
    let mut checked = 0;
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !["webp", "bmp", "ico"].contains(&ext.as_str()) {
                continue;
            }
            let bytes = std::fs::read(&p).unwrap();
            let Ok(reference) = image::load_from_memory(&bytes) else { continue };
            let reference = reference.to_rgba8();
            let ours = codec::decode(&bytes, MAX_PIXELS).unwrap_or_else(|| panic!("{}: not sniffed", p.display())).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert_eq!((ours.width, ours.height), reference.dimensions(), "{}", p.display());
            let (mean, max) = diff_stats(&ours.pixels, reference.as_raw());
            assert!(max == 0 || ext == "bmp", "{}: mean {mean:.3} max {max}", p.display());
            checked += 1;
        }
    }
    eprintln!("checked {checked} extra files");
}

#[test]
fn bmp_and_ico_match_reference() {
    for ext in ["bmp", "ico"] {
        for (name, bytes) in fixtures(ext) {
            let ours = codec::decode(&bytes, MAX_PIXELS).unwrap_or_else(|| panic!("{name}: not sniffed")).unwrap_or_else(|e| panic!("{name}: {e}"));
            let (w, h, px) = reference(&bytes);
            assert_eq!((ours.width, ours.height), (w, h), "{name} size");
            if name == "rgba32.bmp" {
                // BI_RGB 32-bit with alpha bytes: like Chrome we honour non-zero alpha; the
                // reference ignores it. Colour must match and alpha must come from the file.
                let rgb_same = ours.pixels.chunks(4).zip(px.chunks(4)).all(|(a, b)| a[..3] == b[..3]);
                assert!(rgb_same, "{name}: colour differs");
                assert!(ours.pixels.chunks(4).any(|p| p[3] < 255), "{name}: alpha ignored");
                continue;
            }
            let same = ours.pixels.chunks(4).zip(px.chunks(4)).all(|(a, b)| a == b || (a[3] == 0 && b[3] == 0));
            assert!(same, "{name}: pixels differ");
        }
    }
}

/// Builds a bottom-up BMP from parts, for variants Pillow does not write.
fn bmp(header: &[u8], extra: &[u8], pixels: &[u8]) -> Vec<u8> {
    let off = 14 + header.len() + extra.len();
    let mut v = b"BM".to_vec();
    v.extend_from_slice(&((off + pixels.len()) as u32).to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&(off as u32).to_le_bytes());
    v.extend_from_slice(header);
    v.extend_from_slice(extra);
    v.extend_from_slice(pixels);
    v
}

fn info_header(w: i32, h: i32, bpp: u16, compression: u32, colors: u32) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&w.to_le_bytes());
    v.extend_from_slice(&h.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&bpp.to_le_bytes());
    v.extend_from_slice(&compression.to_le_bytes());
    v.extend_from_slice(&[0; 12]);
    v.extend_from_slice(&colors.to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v
}

#[test]
fn bmp_bitfields_rle_and_top_down() {
    // 16-bit RGB565 bit fields, 2x1, top-down.
    let masks: Vec<u8> = [0xf800u32, 0x07e0, 0x001f].iter().flat_map(|m| m.to_le_bytes()).collect();
    let b = bmp(&info_header(2, -1, 16, 3, 0), &masks, &[0x00, 0xf8, 0x1f, 0x00]);
    let img = codec::bmp::decode(&b, MAX_PIXELS).unwrap();
    assert_eq!(img.pixels, vec![255, 0, 0, 255, 0, 0, 255, 255]);

    // RLE8, 4x2: bottom row "run of 3 x colour 1, end of line", top row "delta skip, 1 x colour 2".
    let palette = [0, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0];
    let rle = [3, 1, 0, 0, 0, 2, 2, 0, 1, 2, 0, 1];
    let b = bmp(&info_header(4, 2, 8, 1, 3), &palette, &rle);
    let img = codec::bmp::decode(&b, MAX_PIXELS).unwrap();
    let px = |x: usize, y: usize| img.pixels[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].to_vec();
    assert_eq!(px(0, 1), vec![255, 0, 0, 255], "bottom row is red");
    assert_eq!(px(3, 1), vec![0, 0, 0, 0], "skipped pixel is transparent");
    assert_eq!(px(2, 0), vec![0, 255, 0, 255], "delta moved to (2, top)");
    assert_eq!(px(0, 0), vec![0, 0, 0, 0]);

    // 32-bit with all-zero alpha bytes is opaque.
    let b = bmp(&info_header(1, 1, 32, 0, 0), &[], &[10, 20, 30, 0]);
    assert_eq!(codec::bmp::decode(&b, MAX_PIXELS).unwrap().pixels, vec![30, 20, 10, 255]);
}

#[test]
fn animated_webp_decodes_all_frames_and_matches_reference() {
    use image::AnimationDecoder;
    use nirvana_gfx::image::decode_animated_image;

    let bytes = std::fs::read(format!("{DIR}/anim.webp")).unwrap();
    let ours = codec::webp::decode_animated(&bytes, MAX_PIXELS).expect("decode_animated");
    let dec = image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(&bytes)).expect("ref webp");
    let ref_frames: Vec<_> = dec.into_frames().collect::<Result<Vec<_>, _>>().expect("ref frames");
    assert!(ours.frames.len() > 1, "expected multi-frame anim.webp, got {}", ours.frames.len());
    assert_eq!(ours.frames.len(), ref_frames.len(), "frame count mismatch");

    for (idx, (mine, rf)) in ours.frames.iter().zip(&ref_frames).enumerate() {
        let rbuf = rf.buffer();
        assert_eq!((mine.image.width, mine.image.height), rbuf.dimensions(), "frame {idx} size");
        let (mean, max) = diff_stats(&mine.image.pixels, rbuf.as_raw());
        eprintln!("anim.webp frame {idx} ({}ms): mean {mean:.4} max {max}", mine.duration_ms);
        assert!(max <= 1, "frame {idx}: mean {mean:.3} max {max}");
    }

    let api_anim = decode_animated_image(&bytes).expect("decode_animated_image");
    assert_eq!(api_anim.frames.len(), ours.frames.len());
}

#[test]
fn truncated_webp_fails_cleanly() {
    for (name, bytes) in fixtures("webp") {
        for cut in [bytes.len() / 2, bytes.len() - 1] {
            let _ = codec::webp::decode(&bytes[..cut], MAX_PIXELS);
        }
        let _ = name;
    }
}
