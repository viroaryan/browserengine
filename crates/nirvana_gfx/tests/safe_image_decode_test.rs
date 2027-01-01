//! Comprehensive integration tests for `nirvana_gfx::safe_image_decode`.
//!
//! Covers zero-allocation container sniffing across 10+ formats, EXIF orientation parsing &
//! pixel transforms, decompression-bomb / 50-MP pre-decode blocking, mobile 96 MiB RAM &
//! animated frame byte governance, LRU eviction, separable fixed-point/gamma-aware RGBA8
//! downscaling without alpha halos, corrupt container recovery, BlurHash-style 3x3 swatch
//! generation, and infinite-scroll mobile tab memory bounding.

use nirvana_gfx::safe_image_decode::{
    ABSOLUTE_MAX_IMAGE_DIMENSION_PX, AnimationCapReason, ColorSpaceHint, CorruptRecoveryAction,
    DEFAULT_MAX_ANIMATED_TOTAL_BYTES, DEFAULT_MOBILE_GLOBAL_BUDGET_BYTES, DecodeRejectionReason,
    DecodedAssetRecord, DecodedAssetRegistry, DomPlaceholderSwatch, DownscaleColorMode,
    DownscaleKernelKind, ExifOrientation, HeaderSniffError, ImageContainerFormat,
    ImageMemoryBudgetConfig, ImagePriority, JpegScanMode, MemoryPressureLevel, PlaceholderSource,
    PngColorType, RgbaDownscaleKernel, SafeDecodeError, SafeDecodeOptions, SniffOptions,
    SniffWarning, TabImageMemoryGovernor, TargetDisplaySpec, apply_exif_orientation_rgba8,
    build_corrupt_fallback_image, recover_corrupt_image_bytes, safe_decode_bounded,
    safe_decode_with_animation_bounded, safe_decode_with_animation_shared,
    safe_prepare_animated_frames, select_best_ico_entry,
    sniff_image_header, sniff_image_header_with_options,
};
use nirvana_gfx::codec;
use tiny_skia::{Color, Paint, Pixmap, Rect, Transform};

const CODEC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codec");
const FORMATS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/formats");

fn codec_fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{CODEC_DIR}/{name}")).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

fn formats_fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{FORMATS_DIR}/{name}")).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut pixmap = Pixmap::new(w, h).unwrap();
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    pixmap.fill_rect(
        Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(),
        &paint,
        Transform::identity(),
        None,
    );
    pixmap.encode_png().unwrap()
}

fn make_quadrant_png(w: u32, h: u32) -> Vec<u8> {
    let mut pixmap = Pixmap::new(w, h).unwrap();
    let hw = (w / 2).max(1) as f32;
    let hh = (h / 2).max(1) as f32;
    let quads = [
        (0.0, 0.0, Color::from_rgba8(240, 30, 30, 255)),
        (hw, 0.0, Color::from_rgba8(30, 230, 30, 255)),
        (0.0, hh, Color::from_rgba8(30, 30, 240, 255)),
        (hw, hh, Color::from_rgba8(240, 230, 30, 255)),
    ];
    for (x, y, col) in quads {
        let mut paint = Paint::default();
        paint.set_color(col);
        pixmap.fill_rect(
            Rect::from_xywh(x, y, w as f32 - x, h as f32 - y).unwrap(),
            &paint,
            Transform::identity(),
            None,
        );
    }
    pixmap.encode_png().unwrap()
}

fn make_jpeg_rgb(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    use image::ColorType;
    use image::codecs::jpeg::JpegEncoder;
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, 85);
    enc.encode(rgb, w, h, ColorType::Rgb8.into()).unwrap();
    buf
}

fn build_app1_exif_orientation_segment(orientation: u16, little_endian: bool) -> Vec<u8> {
    let mut seg = Vec::new();
    seg.extend_from_slice(&[0xFF, 0xE1]);
    // Length placeholder (2 bytes), filled at end.
    seg.extend_from_slice(&[0x00, 0x00]);
    seg.extend_from_slice(b"Exif\0\0");

    // TIFF header (8 bytes)
    if little_endian {
        seg.extend_from_slice(b"II");
        seg.extend_from_slice(&42u16.to_le_bytes());
        seg.extend_from_slice(&8u32.to_le_bytes());
        // IFD0 count = 1
        seg.extend_from_slice(&1u16.to_le_bytes());
        // Tag 0x0112 (Orientation), type SHORT (3), count 1, value in low 2 bytes
        seg.extend_from_slice(&0x0112u16.to_le_bytes());
        seg.extend_from_slice(&3u16.to_le_bytes());
        seg.extend_from_slice(&1u32.to_le_bytes());
        seg.extend_from_slice(&orientation.to_le_bytes());
        seg.extend_from_slice(&[0, 0]);
        // Next IFD = 0
        seg.extend_from_slice(&0u32.to_le_bytes());
    } else {
        seg.extend_from_slice(b"MM");
        seg.extend_from_slice(&42u16.to_be_bytes());
        seg.extend_from_slice(&8u32.to_be_bytes());
        // IFD0 count = 1
        seg.extend_from_slice(&1u16.to_be_bytes());
        seg.extend_from_slice(&0x0112u16.to_be_bytes());
        seg.extend_from_slice(&3u16.to_be_bytes());
        seg.extend_from_slice(&1u32.to_be_bytes());
        seg.extend_from_slice(&orientation.to_be_bytes());
        seg.extend_from_slice(&[0, 0]);
        seg.extend_from_slice(&0u32.to_be_bytes());
    }

    let len = (seg.len() - 2) as u16;
    seg[2..4].copy_from_slice(&len.to_be_bytes());
    seg
}

fn inject_jpeg_segment_after_soi(jpeg: &[u8], segment: &[u8]) -> Vec<u8> {
    assert!(jpeg.len() >= 2 && jpeg[0] == 0xFF && jpeg[1] == 0xD8);
    let mut out = Vec::with_capacity(jpeg.len() + segment.len());
    out.extend_from_slice(&jpeg[0..2]);
    out.extend_from_slice(segment);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn make_synthetic_png_header(w: u32, h: u32, bit_depth: u8, color_type: u8, apng_frames: Option<(u32, u32)>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    // IHDR
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.push(bit_depth);
    out.push(color_type);
    out.push(0); // compression
    out.push(0); // filter
    out.push(1); // interlaced
    out.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC

    if let Some((num_frames, num_plays)) = apng_frames {
        out.extend_from_slice(&8u32.to_be_bytes());
        out.extend_from_slice(b"acTL");
        out.extend_from_slice(&num_frames.to_be_bytes());
        out.extend_from_slice(&num_plays.to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
    }
    // tRNS
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(b"tRNS");
    out.push(0);
    out.extend_from_slice(&[0, 0, 0, 0]);
    // IEND
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
    out
}

fn make_synthetic_gif(w: u16, h: u16, frames: usize, loops: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    // GCT flag (0x80), color res = 7 (8-bit), GCT size = 1 (4 colors = 12 bytes)
    out.push(0x80 | 0x70 | 0x01);
    out.push(0); // bg
    out.push(0); // aspect
    out.extend_from_slice(&[0u8; 12]); // 4 RGB entries

    // NETSCAPE2.0 Application Extension
    out.extend_from_slice(&[0x21, 0xFF, 11]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.push(3);
    out.push(1);
    out.extend_from_slice(&loops.to_le_bytes());
    out.push(0); // sub-block terminator

    for _ in 0..frames {
        // GCE with transparency bit
        out.extend_from_slice(&[0x21, 0xF9, 4, 0x05, 10, 0, 0, 0]);
        // Image Descriptor
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.push(0); // no LCT
        out.push(2); // LZW min code size
        out.push(2); // sub-block len
        out.extend_from_slice(&[0x44, 0x01]);
        out.push(0); // sub-block terminator
    }
    out.push(0x3B); // trailer
    out
}

fn make_synthetic_ico(entries: &[(u32, u32, u16, bool)]) -> Vec<u8> {
    let mut payloads: Vec<(usize, Vec<u8>)> = Vec::new();
    let dir_size = 6 + entries.len() * 16;
    let mut cursor = dir_size;

    for &(w, h, bpp, as_png) in entries {
        let data = if as_png {
            make_solid_png(w, h, [20, 120, 220, 255])
        } else {
            // Minimal headerless DIB (BITMAPINFOHEADER 40 bytes) with 2*h height for XOR+AND.
            let mut dib = vec![0u8; 40 + (w as usize * h as usize * 4)];
            dib[0..4].copy_from_slice(&40u32.to_le_bytes());
            dib[4..8].copy_from_slice(&(w as i32).to_le_bytes());
            dib[8..12].copy_from_slice(&((h * 2) as i32).to_le_bytes());
            dib[12..14].copy_from_slice(&1u16.to_le_bytes());
            dib[14..16].copy_from_slice(&bpp.to_le_bytes());
            dib
        };
        payloads.push((cursor, data));
        cursor += payloads.last().unwrap().1.len();
    }

    let mut ico = Vec::with_capacity(cursor);
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(entries.len() as u16).to_le_bytes());

    for (idx, &(w, h, bpp, _)) in entries.iter().enumerate() {
        let (offset, ref data) = payloads[idx];
        ico.push(if w >= 256 { 0 } else { w as u8 });
        ico.push(if h >= 256 { 0 } else { h as u8 });
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&bpp.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&(offset as u32).to_le_bytes());
    }
    for (_, data) in payloads {
        ico.extend_from_slice(&data);
    }
    ico
}

fn make_isobmff_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + payload.len());
    b.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    b.extend_from_slice(box_type);
    b.extend_from_slice(payload);
    b
}

fn make_synthetic_heif_or_avif(brand: &[u8; 4], w: u32, h: u32, with_alpha: bool) -> Vec<u8> {
    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(brand);
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"mif1");
    let ftyp = make_isobmff_box(b"ftyp", &ftyp_payload);

    // ispe FullBox: version/flags (4) + width (4) + height (4)
    let mut ispe_payload = vec![0u8; 4];
    ispe_payload.extend_from_slice(&w.to_be_bytes());
    ispe_payload.extend_from_slice(&h.to_be_bytes());
    let ispe = make_isobmff_box(b"ispe", &ispe_payload);

    // pixi FullBox: version/flags (4) + num_channels (1) + depths...
    let mut pixi_payload = vec![0, 0, 0, 0, 3, 10, 10, 10];
    if with_alpha {
        pixi_payload[4] = 4;
        pixi_payload.push(10);
    }
    let pixi = make_isobmff_box(b"pixi", &pixi_payload);

    let mut ipco_payload = Vec::new();
    ipco_payload.extend_from_slice(&ispe);
    ipco_payload.extend_from_slice(&pixi);
    if with_alpha {
        let mut aux_payload = vec![0u8; 4];
        aux_payload.extend_from_slice(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0");
        ipco_payload.extend_from_slice(&make_isobmff_box(b"auxC", &aux_payload));
    }
    let ipco = make_isobmff_box(b"ipco", &ipco_payload);

    // pitm FullBox: version 0 + item_id = 1
    let pitm = make_isobmff_box(b"pitm", &[0, 0, 0, 0, 0, 1]);
    // ipma associating item 1 -> property 1 (ispe)
    let ipma = make_isobmff_box(
        b"ipma",
        &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 1],
    );
    let mut iprp_payload = Vec::new();
    iprp_payload.extend_from_slice(&ipco);
    iprp_payload.extend_from_slice(&ipma);
    let iprp = make_isobmff_box(b"iprp", &iprp_payload);

    let mut meta_payload = vec![0u8; 4]; // FullBox header
    meta_payload.extend_from_slice(&pitm);
    meta_payload.extend_from_slice(&iprp);
    let meta = make_isobmff_box(b"meta", &meta_payload);

    // Append an enormous fake `mdat` size header (1 GiB) with 16 trailing bytes to prove
    // the ISO-BMFF box walker skips `mdat` without reading or allocating it.
    let mut mdat = Vec::new();
    mdat.extend_from_slice(&(1u32 << 30).to_be_bytes());
    mdat.extend_from_slice(b"mdat");
    mdat.extend_from_slice(&[0xAA; 16]);

    let mut file = Vec::new();
    file.extend_from_slice(&ftyp);
    file.extend_from_slice(&meta);
    file.extend_from_slice(&mdat);
    file
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn sniff_png_ihdr_apng_actl_and_trns_metadata() {
    let png = make_synthetic_png_header(1920, 1080, 8, 2, None);
    let hdr = sniff_image_header(&png).unwrap();
    assert_eq!(hdr.format, ImageContainerFormat::Png);
    assert_eq!((hdr.width, hdr.height), (1920, 1080));
    assert_eq!(hdr.png_color_type, Some(PngColorType::Rgb));
    assert!(hdr.has_alpha, "tRNS chunk should mark alpha present");
    assert!(hdr.is_interlaced);
    assert!(!hdr.is_animated);

    let apng = make_synthetic_png_header(640, 480, 8, 6, Some((24, 3)));
    let ahdr = sniff_image_header(&apng).unwrap();
    assert_eq!(ahdr.format, ImageContainerFormat::Apng);
    assert!(ahdr.is_animated);
    assert_eq!(ahdr.frame_count_hint, Some(24));
    assert_eq!(ahdr.loop_count_hint, Some(3));
    assert_eq!(ahdr.format.mime_type(), "image/png");
    assert_eq!(ahdr.format.extension(), "apng");
}

#[test]
fn sniff_real_codec_fixtures_across_formats() {
    let samples = [
        ("rgba8.png", ImageContainerFormat::Png),
        ("q420.jpg", ImageContainerFormat::Jpeg),
        ("prog420.jpg", ImageContainerFormat::Jpeg),
        ("plain.gif", ImageContainerFormat::Gif87a),
        ("lossy_q90.webp", ImageContainerFormat::WebPVp8),
        ("lossless_rgba.webp", ImageContainerFormat::WebPVp8L),
        ("anim.webp", ImageContainerFormat::WebPVp8X),
        ("rgba32.bmp", ImageContainerFormat::Bmp),
        ("bmp32.ico", ImageContainerFormat::Ico),
    ];

    for (name, expected_fmt) in samples {
        let bytes = codec_fixture(name);
        let sniffed = sniff_image_header(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(sniffed.format, expected_fmt, "{name} format mismatch");

        let decoded = codec::decode(&bytes, 16_000_000)
            .unwrap_or_else(|| panic!("{name} not decoded"))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            (sniffed.width, sniffed.height),
            (decoded.width, decoded.height),
            "{name} sniffed dimensions mismatch decoded"
        );
    }

    for (name, expected_fmt) in [
        ("yuv444.avif", ImageContainerFormat::Avif),
        ("alpha.avif", ImageContainerFormat::Avif),
        ("lossless.jxl", ImageContainerFormat::Jxl),
        ("lzw.tiff", ImageContainerFormat::TiffLittleEndian),
    ] {
        let bytes = formats_fixture(name);
        let sniffed = sniff_image_header(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(sniffed.format, expected_fmt, "{name} format mismatch");
        let decoded = codec::decode(&bytes, 16_000_000).unwrap().unwrap();
        assert_eq!(
            (sniffed.width, sniffed.height),
            (decoded.width, decoded.height),
            "{name} dimensions"
        );
    }
}

#[test]
fn sniff_jpeg_baseline_progressive_and_cmyk() {
    let base = sniff_image_header(&codec_fixture("q444.jpg")).unwrap();
    assert_eq!(base.jpeg_mode, Some(JpegScanMode::BaselineDct));
    assert!(!base.is_interlaced);
    assert_eq!(base.channels, 3);

    let prog = sniff_image_header(&codec_fixture("prog444.jpg")).unwrap();
    assert_eq!(prog.jpeg_mode, Some(JpegScanMode::ProgressiveDct));
    assert!(prog.is_interlaced);

    let cmyk = sniff_image_header(&codec_fixture("cmyk.jpg")).unwrap();
    assert_eq!(cmyk.channels, 4);
    assert_eq!(cmyk.color_space_hint, ColorSpaceHint::Cmyk);
}

#[test]
fn sniff_jpeg_app1_exif_orientation_little_and_big_endian() {
    let raw_rgb = vec![120u8; 40 * 20 * 3];
    let base_jpg = make_jpeg_rgb(40, 20, &raw_rgb);

    // Orientation 6 (RightTop: 90 CW) in little-endian TIFF
    let app1_le = build_app1_exif_orientation_segment(6, true);
    let jpg_le = inject_jpeg_segment_after_soi(&base_jpg, &app1_le);
    let hdr_le = sniff_image_header(&jpg_le).unwrap();
    assert_eq!(hdr_le.exif_orientation, Some(ExifOrientation::RightTop));
    assert_eq!((hdr_le.width, hdr_le.height), (40, 20));
    assert_eq!((hdr_le.oriented_width, hdr_le.oriented_height), (20, 40));

    // Orientation 8 (LeftBottom: 270 CW) in big-endian TIFF
    let app1_be = build_app1_exif_orientation_segment(8, false);
    let jpg_be = inject_jpeg_segment_after_soi(&base_jpg, &app1_be);
    let hdr_be = sniff_image_header(&jpg_be).unwrap();
    assert_eq!(hdr_be.exif_orientation, Some(ExifOrientation::LeftBottom));
    assert_eq!((hdr_be.oriented_width, hdr_be.oriented_height), (20, 40));

    // Malformed orientation 99 should emit warning without failing
    let app1_bad = build_app1_exif_orientation_segment(99, true);
    let jpg_bad = inject_jpeg_segment_after_soi(&base_jpg, &app1_bad);
    let hdr_bad = sniff_image_header(&jpg_bad).unwrap();
    assert_eq!(hdr_bad.exif_orientation, None);
    assert!(hdr_bad
        .warnings
        .contains(&SniffWarning::MalformedExifOrientation));
}

#[test]
fn apply_exif_orientation_rgba8_transforms_all_eight_orientations() {
    // 3x2 grid with unique colors at each cell (0..6)
    let mut px = Vec::new();
    for i in 0u8..6 {
        px.extend_from_slice(&[i * 40, 10, 20, 255]);
    }

    for raw in 1u16..=8 {
        let orient = ExifOrientation::from_u16(raw).unwrap();
        let (ow, oh, out) = apply_exif_orientation_rgba8(&px, 3, 2, orient);
        if orient.swaps_axes() {
            assert_eq!((ow, oh), (2, 3), "orient {raw}");
        } else {
            assert_eq!((ow, oh), (3, 2), "orient {raw}");
        }
        assert_eq!(out.len(), 24);
    }

    // Verify 180-deg flip (BottomRight = 3): pixel (0,0) becomes old (2,1) = index 5 (200)
    let (w3, h3, out3) = apply_exif_orientation_rgba8(&px, 3, 2, ExifOrientation::BottomRight);
    assert_eq!((w3, h3), (3, 2));
    assert_eq!(out3[0], 200);
    assert_eq!(out3[20], 0);
}

#[test]
fn sniff_gif87a_and_gif89a_screen_gct_and_frame_count() {
    let gif_bytes = make_synthetic_gif(320, 240, 7, 0);
    let hdr = sniff_image_header(&gif_bytes).unwrap();
    assert_eq!(hdr.format, ImageContainerFormat::Gif89a);
    assert_eq!((hdr.width, hdr.height), (320, 240));
    assert!(hdr.is_animated);
    assert_eq!(hdr.frame_count_hint, Some(7));
    assert_eq!(hdr.loop_count_hint, Some(0));
    assert!(hdr.has_alpha);

    let transparent = sniff_image_header(&codec_fixture("transparent.gif")).unwrap();
    assert!(transparent.has_alpha);
    let interlaced = sniff_image_header(&codec_fixture("interlaced.gif")).unwrap();
    assert!(interlaced.is_interlaced);
}

#[test]
fn sniff_webp_vp8_vp8l_and_vp8x_animated() {
    let anim = sniff_image_header(&codec_fixture("anim.webp")).unwrap();
    assert_eq!(anim.format, ImageContainerFormat::WebPVp8X);
    assert!(anim.is_animated);
    assert!(anim.frame_count_hint.unwrap_or(0) >= 2);
    assert!(anim.has_alpha);

    let vp8l = sniff_image_header(&codec_fixture("lossless_palette.webp")).unwrap();
    assert_eq!(vp8l.format, ImageContainerFormat::WebPVp8L);
    assert!(!vp8l.is_animated);

    let vp8 = sniff_image_header(&codec_fixture("lossy_big.webp")).unwrap();
    assert_eq!(vp8.format, ImageContainerFormat::WebPVp8);
    assert!(!vp8.is_animated);
}

#[test]
fn sniff_bmp_all_dib_variants_and_top_down_negative_height() {
    // 40-byte BITMAPINFOHEADER with negative height (-128 => top-down 64x128)
    let mut bmp = vec![0u8; 54];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&54u32.to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&64i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&(-128i32).to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&32u16.to_le_bytes());

    let hdr = sniff_image_header(&bmp).unwrap();
    assert_eq!(hdr.format, ImageContainerFormat::Bmp);
    assert_eq!((hdr.width, hdr.height), (64, 128));
    assert_eq!(hdr.bit_depth, 32);
    assert!(hdr.has_alpha);

    let mono = sniff_image_header(&codec_fixture("mono1.bmp")).unwrap();
    assert_eq!(mono.bit_depth, 1);
    let rgb24 = sniff_image_header(&codec_fixture("rgb24.bmp")).unwrap();
    assert_eq!(rgb24.bit_depth, 24);
}

#[test]
fn select_best_ico_entry_picks_sharpest_for_display_target() {
    let ico = make_synthetic_ico(&[
        (16, 16, 8, false),
        (32, 32, 32, false),
        (48, 48, 32, true),
        (64, 64, 32, false),
        (128, 128, 32, true),
    ]);

    let exact_48 = select_best_ico_entry(&ico, 48).unwrap();
    assert_eq!(exact_48.entry.width, 48);
    assert!(exact_48.entry.is_png_payload);

    let within_50 = select_best_ico_entry(&ico, 50).unwrap();
    assert_eq!(within_50.entry.width, 48);

    let smallest_above = select_best_ico_entry(&ico, 12).unwrap();
    assert_eq!(smallest_above.entry.width, 16);

    let opts = SniffOptions {
        target_icon_size: 32,
        ..SniffOptions::default()
    };
    let hdr = sniff_image_header_with_options(&ico, &opts).unwrap();
    assert_eq!((hdr.width, hdr.height), (32, 32));
    assert_eq!(hdr.ico_selected.as_ref().unwrap().all_entries_count, 5);

    // Verify real multi.ico fixture works seamlessly too.
    let multi_hdr = sniff_image_header_with_options(&codec_fixture("multi.ico"), &opts).unwrap();
    assert_eq!(multi_hdr.format, ImageContainerFormat::Ico);
    assert!(multi_hdr.ico_selected.as_ref().unwrap().all_entries_count >= 2);
}

#[test]
fn sniff_avif_and_heif_isobmff_without_reading_mdat() {
    let heic = make_synthetic_heif_or_avif(b"heic", 4032, 3024, true);
    let hdr = sniff_image_header(&heic).unwrap();
    assert_eq!(hdr.format, ImageContainerFormat::Heif);
    assert_eq!((hdr.width, hdr.height), (4032, 3024));
    assert!(hdr.has_alpha);
    assert_eq!(hdr.bit_depth, 10);
    assert_eq!(hdr.channels, 4);

    let avif = make_synthetic_heif_or_avif(b"avif", 1280, 720, false);
    let ahdr = sniff_image_header(&avif).unwrap();
    assert_eq!(ahdr.format, ImageContainerFormat::Avif);
    assert_eq!((ahdr.width, ahdr.height), (1280, 720));
    assert!(!ahdr.has_alpha);
}

#[test]
fn sniff_tiff_and_bigtiff_little_and_big_endian() {
    // Big-endian MM\0* classic TIFF
    let mut tiff_be = Vec::new();
    tiff_be.extend_from_slice(b"MM\0*");
    tiff_be.extend_from_slice(&8u32.to_be_bytes());
    tiff_be.extend_from_slice(&3u16.to_be_bytes()); // 3 entries
    // ImageWidth (256), LONG (4), count 1, 2048
    tiff_be.extend_from_slice(&256u16.to_be_bytes());
    tiff_be.extend_from_slice(&4u16.to_be_bytes());
    tiff_be.extend_from_slice(&1u32.to_be_bytes());
    tiff_be.extend_from_slice(&2048u32.to_be_bytes());
    // ImageLength (257), LONG (4), count 1, 1024
    tiff_be.extend_from_slice(&257u16.to_be_bytes());
    tiff_be.extend_from_slice(&4u16.to_be_bytes());
    tiff_be.extend_from_slice(&1u32.to_be_bytes());
    tiff_be.extend_from_slice(&1024u32.to_be_bytes());
    // Orientation (274), SHORT (3), count 1, 3
    tiff_be.extend_from_slice(&274u16.to_be_bytes());
    tiff_be.extend_from_slice(&3u16.to_be_bytes());
    tiff_be.extend_from_slice(&1u32.to_be_bytes());
    tiff_be.extend_from_slice(&3u16.to_be_bytes());
    tiff_be.extend_from_slice(&[0, 0]);
    tiff_be.extend_from_slice(&0u32.to_be_bytes());

    let hdr = sniff_image_header(&tiff_be).unwrap();
    assert_eq!(hdr.format, ImageContainerFormat::TiffBigEndian);
    assert_eq!((hdr.width, hdr.height), (2048, 1024));
    assert_eq!(hdr.exif_orientation, Some(ExifOrientation::BottomRight));

    // Little-endian BigTIFF II+\0
    let mut bigtiff = Vec::new();
    bigtiff.extend_from_slice(b"II+\0");
    bigtiff.extend_from_slice(&8u16.to_le_bytes()); // offset byte size
    bigtiff.extend_from_slice(&0u16.to_le_bytes());
    bigtiff.extend_from_slice(&16u64.to_le_bytes()); // IFD0 offset
    bigtiff.extend_from_slice(&2u64.to_le_bytes()); // 2 entries
    // ImageWidth
    bigtiff.extend_from_slice(&256u16.to_le_bytes());
    bigtiff.extend_from_slice(&4u16.to_le_bytes());
    bigtiff.extend_from_slice(&1u64.to_le_bytes());
    bigtiff.extend_from_slice(&4096u64.to_le_bytes());
    // ImageLength
    bigtiff.extend_from_slice(&257u16.to_le_bytes());
    bigtiff.extend_from_slice(&4u16.to_le_bytes());
    bigtiff.extend_from_slice(&1u64.to_le_bytes());
    bigtiff.extend_from_slice(&2160u64.to_le_bytes());

    let bhdr = sniff_image_header(&bigtiff).unwrap();
    assert_eq!(bhdr.format, ImageContainerFormat::TiffLittleEndian);
    assert_eq!((bhdr.width, bhdr.height), (4096, 2160));
}

#[test]
fn sniff_jxl_and_svg_lightweight_headers() {
    let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="10cm" viewBox="0 0 200 100"><animate attributeName="x"/></svg>"#;
    let shdr = sniff_image_header(svg).unwrap();
    assert_eq!(shdr.format, ImageContainerFormat::Svg);
    assert!(shdr.is_animated);
    assert!(shdr.width > 350 && shdr.height > 170);
    assert!((shdr.aspect_ratio() - 2.0).abs() < 0.05);

    let jxl = formats_fixture("lossy.jxl");
    let jhdr = sniff_image_header(&jxl).unwrap();
    assert_eq!(jhdr.format, ImageContainerFormat::Jxl);
    assert!(jhdr.width > 0 && jhdr.height > 0);
}

#[test]
fn sniff_rejects_empty_too_short_and_unrecognized_magic() {
    assert_eq!(sniff_image_header(&[]), Err(HeaderSniffError::EmptyInput));
    assert_eq!(sniff_image_header(&[1, 2, 3]), Err(HeaderSniffError::TooShort));
    assert_eq!(
        sniff_image_header(b"NOT_AN_IMAGE_MAGIC_HEADER"),
        Err(HeaderSniffError::UnrecognizedMagic)
    );

    // Truncated prefixes of real fixtures must never panic.
    for name in ["rgba8.png", "q420.jpg", "plain.gif", "anim.webp", "rgb24.bmp", "multi.ico"] {
        let bytes = codec_fixture(name);
        for cut in 0..bytes.len().min(64) {
            let _ = sniff_image_header(&bytes[..cut]);
        }
    }
}

#[test]
fn predecode_blocks_50mp_jpeg_and_png_decompression_bombs() {
    // 51 MP PNG bomb in < 100 bytes!
    let bomb_png = make_synthetic_png_header(10_000, 5_100, 8, 6, None);
    let header = sniff_image_header(&bomb_png).unwrap();
    assert!(header.is_bomb_suspect);
    assert!(header.warnings.contains(&SniffWarning::DecompressionBombRisk));
    assert!(header.megapixels() > 50.0);

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions::default();
    let err = safe_decode_bounded(&bomb_png, &mut gov, &opts).unwrap_err();
    match err {
        SafeDecodeError::BudgetRejected { reason, .. } => {
            assert_eq!(reason, DecodeRejectionReason::DecompressionBombSuspect);
        }
        other => panic!("expected BudgetRejected, got {other:?}"),
    }

    // Also test dimension > ABSOLUTE_MAX_IMAGE_DIMENSION_PX (65536)
    let absurd_png = make_synthetic_png_header(ABSOLUTE_MAX_IMAGE_DIMENSION_PX + 100, 64, 8, 6, None);
    let err2 = safe_decode_bounded(&absurd_png, &mut gov, &opts).unwrap_err();
    assert!(matches!(
        err2,
        SafeDecodeError::BudgetRejected {
            reason: DecodeRejectionReason::ExceedsAbsoluteDimensionLimit,
            ..
        }
    ));
    assert_eq!(gov.stats().bombs_blocked_count, 2);
}

#[test]
fn governor_computes_display_size_plan_and_memory_savings() {
    // 4000x3000 photo (48 MB raw RGBA8) displayed in 300x225 CSS box @ 2x DPR -> 600x450 (~1.08 MB)
    let huge_but_real_header = make_synthetic_png_header(4000, 3000, 8, 2, None);
    let sniff_opts = SniffOptions {
        // isolate display-size planning from ratio heuristic
        bomb_ratio_threshold: 10_000_000.0,
        ..Default::default()
    };
    let hdr = sniff_image_header_with_options(&huge_but_real_header, &sniff_opts).unwrap();

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let display = TargetDisplaySpec::new(1, 42, 300.0, 225.0, 2.0);
    let plan = gov.plan_decode(&hdr, &display);

    assert!(!plan.should_reject_before_decode);
    assert_eq!((plan.target_width, plan.target_height), (600, 450));
    assert_eq!(plan.box_sample_stride, 6);
    assert_eq!(plan.recommended_kernel, DownscaleKernelKind::Box2xTo16x);
    assert!(plan.memory_savings_ratio() > 0.97);
}

#[test]
fn governor_pressure_levels_and_tab_soft_hard_caps() {
    let mut cfg = ImageMemoryBudgetConfig::mobile_standard();
    cfg.global_budget_bytes = 10 * 1024 * 1024; // 10 MiB for fast deterministic test
    cfg.per_tab_soft_cap_bytes = 4 * 1024 * 1024;
    cfg.per_tab_hard_cap_bytes = 6 * 1024 * 1024;
    let mut gov = TabImageMemoryGovernor::new(cfg);

    assert_eq!(gov.pressure_level(), MemoryPressureLevel::Normal);

    // Insert 7 MiB on tab 1 (70% global -> Elevated, >= 6 MiB tab hard cap -> Critical for tab 1!)
    for i in 0..7u64 {
        gov.registry_mut().upsert(DecodedAssetRecord {
            asset_id: i + 1,
            tab_id: 1,
            url_hash: i + 1,
            format: ImageContainerFormat::Jpeg,
            width: 512,
            height: 512,
            byte_size: 1024 * 1024,
            is_animated: false,
            frame_count: 1,
            priority: ImagePriority::Offscreen,
            last_used_tick: i + 1,
            visible_in_viewport: false,
            pinned: false,
        });
    }

    assert_eq!(gov.pressure_level(), MemoryPressureLevel::Elevated);
    assert_eq!(gov.tab_pressure_level(1), MemoryPressureLevel::Critical);
    assert_eq!(gov.tab_pressure_level(2), MemoryPressureLevel::Elevated);

    // Push to 9.6 MiB -> EmergencyEvict
    for i in 7..10u64 {
        gov.registry_mut().upsert(DecodedAssetRecord {
            asset_id: i + 1,
            tab_id: 2,
            url_hash: i + 1,
            format: ImageContainerFormat::Png,
            width: 512,
            height: 512,
            byte_size: 900 * 1024,
            is_animated: false,
            frame_count: 1,
            priority: ImagePriority::Background,
            last_used_tick: i + 1,
            visible_in_viewport: false,
            pinned: false,
        });
    }
    assert_eq!(gov.pressure_level(), MemoryPressureLevel::EmergencyEvict);

    let report = gov.on_memory_pressure_signal(MemoryPressureLevel::Critical, Some(1));
    assert!(report.bytes_freed > 0);
    assert!(gov.live_global_bytes() <= (cfg.global_budget_bytes * 40) / 100);
}

#[test]
fn lru_registry_evicts_offscreen_and_background_before_hero_and_pinned() {
    let mut reg = DecodedAssetRegistry::new();
    let records = [
        (1, 10, ImagePriority::CriticalHero, true, true, 100),
        (2, 10, ImagePriority::AboveFold, true, false, 90),
        (3, 10, ImagePriority::Offscreen, false, false, 80),
        (4, 20, ImagePriority::Background, false, false, 70),
        (5, 20, ImagePriority::Offscreen, false, false, 60),
    ];
    for (id, tab, prio, vis, pinned, tick) in records {
        reg.upsert(DecodedAssetRecord {
            asset_id: id,
            tab_id: tab,
            url_hash: id,
            format: ImageContainerFormat::WebPVp8,
            width: 256,
            height: 256,
            byte_size: 256 * 1024,
            is_animated: false,
            frame_count: 1,
            priority: prio,
            last_used_tick: tick,
            visible_in_viewport: vis,
            pinned,
        });
    }

    let report = reg.evict_bytes(512 * 1024, Some(10), false);
    assert!(report.target_satisfied);
    assert_eq!(report.evicted.len(), 2);
    // Background / Offscreen from inactive tab 20 should go before active tab 10 Hero/AboveFold.
    assert!(reg.get(1).is_some(), "pinned CriticalHero must survive");
    assert!(reg.get(2).is_some(), "active AboveFold must survive");
    assert!(reg.get(4).is_none(), "background asset should be evicted");
}

#[test]
fn animated_frame_byte_governor_caps_budget_decimates_and_clamps_delay() {
    let anim_webp = codec_fixture("anim.webp");
    // anim.webp is 32x32 with multiple frames (each 32x32x4 = 4096 bytes).
    // Cap max_animated_total_bytes at 12 KiB so only <= 3 frames fit -> forces stride decimation!
    let mut cfg = ImageMemoryBudgetConfig::mobile_standard();
    cfg.max_animated_total_bytes = 12 * 1024;
    cfg.min_frame_delay_ms = 16;
    let mut gov = TabImageMemoryGovernor::new(cfg);

    let opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 99, 32.0, 32.0, 1.0),
        ..Default::default()
    };
    let res = safe_prepare_animated_frames(&anim_webp, &mut gov, &opts).unwrap();

    assert!(res.original_frame_count > 1);
    assert!(res.kept_frame_count <= 3);
    assert!(res.total_frame_bytes <= 12 * 1024);
    assert!(res.decimation_stride >= 1);
    for frame in &res.frames {
        assert!(
            frame.duration_ms >= 16,
            "animation frame delay must clamp >= 16ms, got {}",
            frame.duration_ms
        );
    }

    // Verify EmergencyEvict downgrades animation to static single frame!
    let mut cfg2 = ImageMemoryBudgetConfig::mobile_standard();
    cfg2.global_budget_bytes = 2 * 1024 * 1024;
    let mut gov2 = TabImageMemoryGovernor::new(cfg2);
    gov2.registry_mut().upsert(DecodedAssetRecord {
        asset_id: 500,
        tab_id: 2,
        url_hash: 500,
        format: ImageContainerFormat::Png,
        width: 512,
        height: 512,
        byte_size: 2_010_000, // > 95% -> EmergencyEvict
        is_animated: false,
        frame_count: 1,
        priority: ImagePriority::CriticalHero,
        last_used_tick: 1,
        visible_in_viewport: true,
        pinned: true,
    });
    let plan = gov2.plan_decode(&res.header, &opts.display);
    assert_eq!(
        plan.animation_plan.unwrap().reason,
        AnimationCapReason::EmergencyStaticDowngrade
    );
    let static_fallback = safe_prepare_animated_frames(&anim_webp, &mut gov2, &opts).unwrap();
    assert!(static_fallback.downgraded_to_static);
    assert_eq!(static_fallback.frames.len(), 1);
}

#[test]
fn downscale_integer_box_2x_4x_8x_and_premultiplied_alpha_no_dark_halo() {
    // Opaque red [255, 0, 0, 255] next to fully transparent black [0, 0, 0, 0] in 4x4 -> 2x2.
    let mut src = vec![0u8; 4 * 4 * 4];
    for y in 0..4 {
        for x in 0..2 {
            let i = (y * 4 + x) * 4;
            src[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
        }
    }
    let kernel = RgbaDownscaleKernel::mobile_fast(DownscaleKernelKind::Box2xTo16x);
    let out = kernel.downscale_rgba8(&src, 4, 4, 2, 2).unwrap();
    // Left column is solid red
    assert_eq!(&out[0..4], &[255, 0, 0, 255]);
    // Right column is transparent
    assert_eq!(&out[4..8], &[0, 0, 0, 0]);

    // 2x1 boundary pixel: red + transparent black -> 1x1 must be [255, 0, 0, 128] (NO dark fringe!)
    let edge = [255u8, 0, 0, 255, 0, 0, 0, 0];
    let out_edge = kernel.downscale_rgba8(&edge, 2, 1, 1, 1).unwrap();
    assert_eq!(out_edge, vec![255, 0, 0, 128]);

    // 8x8 -> 1x1 exact integer 8x box downscale
    let mut block8 = Vec::with_capacity(8 * 8 * 4);
    for _ in 0..64 {
        block8.extend_from_slice(&[40, 120, 200, 255]);
    }
    let out8 = kernel.downscale_rgba8(&block8, 8, 8, 1, 1).unwrap();
    assert_eq!(out8, vec![40, 120, 200, 255]);
}

#[test]
fn downscale_separable_bilinear_lanczos2_lanczos3_and_linear_light_luts() {
    // Black [0,0,0,255] + White [255,255,255,255] in linear light averages to ~0.5 linear (~188 sRGB),
    // whereas naive sRGB averaging gives ~128.
    let bw = [0u8, 0, 0, 255, 255, 255, 255, 255];
    let linear_kernel = RgbaDownscaleKernel::linear_premultiplied(DownscaleKernelKind::Bilinear);
    let lin_out = linear_kernel.downscale_rgba8(&bw, 2, 1, 1, 1).unwrap();
    assert!(
        lin_out[0] >= 180 && lin_out[0] <= 195,
        "expected perceptual linear-light midpoint ~188, got {}",
        lin_out[0]
    );

    // Exercise Lanczos2, Lanczos3, Nearest, and ProgressiveBoxThenLanczos2 on a 32x32 gradient.
    let mut grad = vec![0u8; 32 * 32 * 4];
    for y in 0..32u32 {
        for x in 0..32u32 {
            let i = ((y * 32 + x) * 4) as usize;
            grad[i] = (x * 8).min(255) as u8;
            grad[i + 1] = (y * 8).min(255) as u8;
            grad[i + 2] = 160;
            grad[i + 3] = 255;
        }
    }

    for kind in [
        DownscaleKernelKind::Nearest,
        DownscaleKernelKind::Box2xTo16x,
        DownscaleKernelKind::Bilinear,
        DownscaleKernelKind::Lanczos2,
        DownscaleKernelKind::Lanczos3,
        DownscaleKernelKind::ProgressiveBoxThenLanczos2,
    ] {
        let k = RgbaDownscaleKernel {
            kind,
            color_mode: DownscaleColorMode::PremultipliedSrgb,
            fast_integer_box_path: false,
        };
        let res = k.downscale_rgba8(&grad, 32, 32, 7, 7).unwrap();
        assert_eq!(res.len(), 7 * 7 * 4);
        assert_eq!(res[3], 255);
    }
}

#[test]
fn safe_decode_bounded_end_to_end_downscales_and_preserves_natural_size() {
    let png = make_quadrant_png(640, 480);
    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 777, 160.0, 120.0, 1.0),
        ..Default::default()
    };

    let res = safe_decode_bounded(&png, &mut gov, &opts).unwrap();
    assert!(res.was_downscaled);
    assert_eq!((res.image.width, res.image.height), (160, 120));
    assert_eq!(res.image.natural_size(), (640.0, 480.0));
    assert!(res.memory_saved_bytes > 1_000_000);
    assert_eq!(res.placeholder.source, PlaceholderSource::SampledPixels);
    assert_eq!(gov.live_global_bytes(), 160 * 120 * 4);
}

#[test]
fn safe_decode_bounded_applies_exif_orientation_and_resizes_correctly() {
    // 16x8 image: left half bright red, right half bright blue.
    let mut rgb = Vec::with_capacity(16 * 8 * 3);
    for _y in 0..8 {
        for x in 0..16 {
            if x < 8 {
                rgb.extend_from_slice(&[250, 10, 10]);
            } else {
                rgb.extend_from_slice(&[10, 10, 250]);
            }
        }
    }
    let jpg = make_jpeg_rgb(16, 8, &rgb);
    let app1 = build_app1_exif_orientation_segment(6, true); // 90 deg CW -> 8x16
    let oriented_jpg = inject_jpeg_segment_after_soi(&jpg, &app1);

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 888, 32.0, 32.0, 1.0),
        ..Default::default()
    };

    let res = safe_decode_bounded(&oriented_jpg, &mut gov, &opts).unwrap();
    assert!(res.was_oriented);
    assert_eq!((res.image.width, res.image.height), (8, 16));
}

#[test]
fn corrupt_container_recovery_repairs_truncated_jpeg_png_gif_webp_bmp() {
    // 1. Truncated JPEG missing EOI (0xFF 0xD9)
    let jpg = codec_fixture("q420.jpg");
    let trunc_jpg = &jpg[..jpg.len() - 2];
    let rep_jpg = recover_corrupt_image_bytes(trunc_jpg);
    assert!(rep_jpg.actions.contains(&CorruptRecoveryAction::AppendedJpegEoi));
    assert!(rep_jpg.recovered_bytes.ends_with(&[0xFF, 0xD9]));

    // 2. Truncated PNG missing IEND
    let png = make_solid_png(32, 32, [10, 200, 100, 255]);
    let trunc_png = &png[..png.len() - 12];
    let rep_png = recover_corrupt_image_bytes(trunc_png);
    assert!(rep_png
        .actions
        .contains(&CorruptRecoveryAction::TrimmedTruncatedPngChunkAndAppendedIend));

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 303, 32.0, 32.0, 1.0),
        ..Default::default()
    };
    let decoded = safe_decode_bounded(trunc_png, &mut gov, &opts).unwrap();
    assert!(decoded.was_corrupt_recovered);
    assert_eq!((decoded.image.width, decoded.image.height), (32, 32));

    // 3. Truncated GIF missing trailer 0x3B
    let gif = codec_fixture("plain.gif");
    let trunc_gif = &gif[..gif.len() - 1];
    let rep_gif = recover_corrupt_image_bytes(trunc_gif);
    assert!(rep_gif.actions.contains(&CorruptRecoveryAction::AppendedGifTrailer));
    assert_eq!(rep_gif.recovered_bytes.last(), Some(&0x3B));

    // 4. WebP with inflated RIFF length
    let mut webp = codec_fixture("lossy_q50.webp");
    webp[4..8].copy_from_slice(&9_999_999u32.to_le_bytes());
    let rep_webp = recover_corrupt_image_bytes(&webp);
    assert!(rep_webp.actions.contains(&CorruptRecoveryAction::ClampedWebpRiffSize));

    // 5. BMP with inflated file size header
    let mut bmp = codec_fixture("rgb24.bmp");
    bmp[2..6].copy_from_slice(&9_999_999u32.to_le_bytes());
    let rep_bmp = recover_corrupt_image_bytes(&bmp);
    assert!(rep_bmp
        .actions
        .contains(&CorruptRecoveryAction::ClampedBmpFileSizeHeader));
}

#[test]
fn corrupt_unrecoverable_payload_can_fallback_to_swatch_image() {
    // Valid PNG IHDR (80x40) followed by completely bogus compressed IDAT bytes.
    let mut bad_png = Vec::new();
    bad_png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    bad_png.extend_from_slice(&13u32.to_be_bytes());
    bad_png.extend_from_slice(b"IHDR");
    bad_png.extend_from_slice(&80u32.to_be_bytes());
    bad_png.extend_from_slice(&40u32.to_be_bytes());
    bad_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bad_png.extend_from_slice(&8u32.to_be_bytes());
    bad_png.extend_from_slice(b"IDAT");
    bad_png.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33]);
    bad_png.extend_from_slice(&[0, 0, 0, 0]);

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 404, 80.0, 40.0, 1.0),
        fallback_to_swatch_on_decode_error: true,
        ..Default::default()
    };

    let res = safe_decode_bounded(&bad_png, &mut gov, &opts).unwrap();
    assert!(res.was_corrupt_recovered);
    assert_eq!(res.image.width, 80);
    assert_eq!(res.image.height, 40);
    assert_eq!(res.image.natural_size(), (80.0, 40.0));

    let direct_fallback = build_corrupt_fallback_image(&DomPlaceholderSwatch::neutral(100, 50), 32, 16);
    assert_eq!((direct_fallback.width, direct_fallback.height), (32, 16));
}

#[test]
fn dom_placeholder_swatch_3x3_grid_dominant_color_and_css_gradient() {
    let png = make_quadrant_png(60, 60);
    let decoded = nirvana_gfx::decode_image(&png).unwrap();
    let swatch = DomPlaceholderSwatch::from_rgba8(&decoded.rgba_pixels, 60, 60);

    assert_eq!(swatch.source, PlaceholderSource::SampledPixels);
    assert!((swatch.css_aspect_ratio - 1.0).abs() < 1e-4);
    assert!(!swatch.has_transparency);
    // Top-left quadrant is red, bottom-right quadrant is yellow.
    assert!(swatch.grid_3x3_rgba[0][0] > 200 && swatch.grid_3x3_rgba[0][1] < 60);
    assert!(swatch.grid_3x3_rgba[8][0] > 200 && swatch.grid_3x3_rgba[8][1] > 200);

    let preview = swatch.to_tiny_rgba_preview(12, 12);
    assert_eq!(preview.len(), 12 * 12 * 4);
    let css = swatch.to_css_linear_gradient();
    assert!(css.starts_with("linear-gradient(180deg, rgb("));

    // Header-only CLS=0 placeholder
    let hdr = sniff_image_header(&png).unwrap();
    let hdr_swatch = DomPlaceholderSwatch::from_header_only(&hdr);
    assert_eq!(hdr_swatch.source, PlaceholderSource::HeaderFallback);
    assert_eq!((hdr_swatch.intrinsic_width, hdr_swatch.intrinsic_height), (60, 60));
}

#[test]
fn telemetry_stats_report_tracks_formats_savings_blocks_and_evictions() {
    let png = make_solid_png(128, 128, [30, 140, 220, 255]);
    let anim = codec_fixture("anim.webp");
    let bomb = make_synthetic_png_header(12_000, 10_000, 8, 6, None);

    let mut gov = TabImageMemoryGovernor::mobile_default();
    let mut opts = SafeDecodeOptions {
        display: TargetDisplaySpec::new(1, 1, 64.0, 64.0, 1.0),
        ..Default::default()
    };
    let _ = safe_decode_bounded(&png, &mut gov, &opts).unwrap();

    opts.display = TargetDisplaySpec::new(1, 2, 32.0, 32.0, 1.0);
    let _ = safe_decode_with_animation_bounded(&anim, &mut gov, &opts).unwrap();

    let _ = safe_decode_bounded(&bomb, &mut gov, &opts);
    let _ = gov.release_tab(1);

    let stats = gov.stats();
    assert_eq!(stats.total_decoded_static, 1);
    assert_eq!(stats.total_decoded_animated, 1);
    assert_eq!(stats.bombs_blocked_count, 1);
    assert!(stats.total_bytes_saved() > 0);
    assert_eq!(stats.current_global_bytes, 0);
    assert!(stats.format_histogram.total() >= 3);
    let kv = stats.to_telemetry_kv();
    assert!(kv.iter().any(|(k, _)| *k == "gfx.img.bombs_blocked"));
    assert!(stats.format_summary().contains("blocked=1"));
}

#[test]
fn infinite_scroll_feed_simulation_stays_under_mobile_budget_cap() {
    // Simulate a 4 MiB mobile test cap while scrolling 60 distinct 256x256 images
    // (each raw 256x256 = 256 KiB; 60 images = 15 MiB raw -> would exceed 4 MiB without
    // display-size downscaling + LRU eviction!).
    let mut cfg = ImageMemoryBudgetConfig::mobile_standard();
    cfg.global_budget_bytes = 4 * 1024 * 1024;
    cfg.per_tab_soft_cap_bytes = 2 * 1024 * 1024;
    cfg.per_tab_hard_cap_bytes = 3 * 1024 * 1024;
    assert_eq!(
        ImageMemoryBudgetConfig::mobile_standard().global_budget_bytes,
        DEFAULT_MOBILE_GLOBAL_BUDGET_BYTES
    );
    assert_eq!(
        ImageMemoryBudgetConfig::mobile_standard().max_animated_total_bytes,
        DEFAULT_MAX_ANIMATED_TOTAL_BYTES
    );

    let mut gov = TabImageMemoryGovernor::new(cfg);
    let feed_png = make_quadrant_png(256, 256);

    for idx in 0..60u64 {
        // Mark items scrolled far above the viewport as Offscreen so LRU evicts them cleanly.
        if idx >= 8 {
            gov.registry_mut()
                .set_visibility(idx - 8, false, ImagePriority::Offscreen);
        }
        let opts = SafeDecodeOptions {
            display: TargetDisplaySpec::new(1, idx + 1, 96.0, 96.0, 2.0)
                .with_priority(ImagePriority::AboveFold),
            ..Default::default()
        };

        let res = safe_decode_bounded(&feed_png, &mut gov, &opts).unwrap();
        assert!(res.image.width <= 192 && res.image.height <= 192);
        assert!(
            gov.live_global_bytes() <= cfg.global_budget_bytes,
            "live bytes {} exceeded budget {} at item {}",
            gov.live_global_bytes(),
            cfg.global_budget_bytes,
            idx
        );
    }
    assert!(gov.stats().total_decoded_static == 60);
    assert!(gov.stats().bytes_saved_by_display_downscale > 0);
}

#[test]
fn shared_governor_decodes_in_parallel_with_the_same_results() {
    // A page's images: JPEGs and PNGs of a few sizes, one too big to keep at full size.
    let mut images = Vec::new();
    for i in 0..24u32 {
        let (w, h) = (64 + i * 7, 48 + i * 5);
        let rgb: Vec<u8> = (0..w * h * 3).map(|k| ((k * 31 + i * 17) % 251) as u8).collect();
        images.push(make_jpeg_rgb(w, h, &rgb));
        images.push(make_quadrant_png(32 + i, 32 + i));
    }
    images.push(make_quadrant_png(3000, 2000));
    let mut opts = SafeDecodeOptions::default();
    opts.display.viewport_width_px = 512;
    opts.display.viewport_height_px = 640;

    let mut exclusive = TabImageMemoryGovernor::mobile_default();
    let expected: Vec<_> = images
        .iter()
        .map(|b| safe_decode_with_animation_bounded(b, &mut exclusive, &opts).expect("decodes").0)
        .collect();

    let shared = std::sync::Mutex::new(TabImageMemoryGovernor::mobile_default());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(vec![None; images.len()]);
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(bytes) = images.get(i) else { break };
                let img = safe_decode_with_animation_shared(bytes, &shared, &opts).expect("decodes").0;
                results.lock().unwrap()[i] = Some(img);
            });
        }
    });
    let results = results.into_inner().unwrap();
    for (i, (got, want)) in results.iter().zip(&expected).enumerate() {
        let got = got.as_ref().expect("every image decoded");
        assert_eq!((got.width, got.height), (want.width, want.height), "image {i}");
        assert_eq!(got.rgba_pixels, want.rgba_pixels, "image {i}");
    }
    // The big one was scaled to the viewport, as in the exclusive path.
    assert!(expected.last().unwrap().width <= 1024);
    // Every decode went through the governor's bookkeeping.
    let a = exclusive.stats();
    let b = shared.into_inner().unwrap().stats();
    assert_eq!(a.total_sniffed, b.total_sniffed);
    assert_eq!(a.total_decoded_static, b.total_decoded_static);
    assert_eq!(b.total_decoded_static, images.len() as u64);
}

#[test]
fn shared_governor_still_rejects_bombs() {
    let bomb_png = make_synthetic_png_header(10_000, 5_100, 8, 6, None);
    let shared = std::sync::Mutex::new(TabImageMemoryGovernor::mobile_default());
    let err = safe_decode_with_animation_shared(&bomb_png, &shared, &SafeDecodeOptions::default()).unwrap_err();
    assert!(matches!(
        err,
        SafeDecodeError::BudgetRejected { reason: DecodeRejectionReason::DecompressionBombSuspect, .. }
    ));
    assert_eq!(shared.into_inner().unwrap().stats().bombs_blocked_count, 1);
}

/// A smooth 3-colour gradient, so a reduced JPEG decode and a full decode plus downscale
/// land close together.
fn gradient_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            rgb.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) * 127 / (w + h)) as u8 + 64]);
        }
    }
    rgb
}

fn decode_for_viewport(bytes: &[u8], vw: u32, vh: u32) -> nirvana_gfx::image::DecodedImage {
    let gov = std::sync::Mutex::new(TabImageMemoryGovernor::mobile_default());
    let mut opts = SafeDecodeOptions::default();
    opts.display.css_width = 0.0;
    opts.display.css_height = 0.0;
    opts.display.allow_upscale = false;
    opts.display.viewport_width_px = vw;
    opts.display.viewport_height_px = vh;
    safe_decode_with_animation_shared(bytes, &gov, &opts).expect("decodes").0
}

#[test]
fn big_jpeg_decodes_reduced_at_its_real_aspect_and_natural_size() {
    // 1600x1200 shown on a 256x256 viewport plans 512x384: decoded at half size (800x600)
    // straight from the DCT, then downscaled. The image keeps its layout size.
    let (w, h) = (1600, 1200);
    let rgb = gradient_rgb(w, h);
    let jpeg = make_jpeg_rgb(w, h, &rgb);
    let img = decode_for_viewport(&jpeg, 256, 256);
    assert_eq!((img.width, img.height), (512, 384));
    assert_eq!(img.natural_size(), (1600.0, 1200.0));
    // Against the source, point-sampled at the output size.
    let (mut sum, mut n) = (0u64, 0u64);
    for y in (0..384).step_by(7) {
        for x in (0..512).step_by(7) {
            let (sx, sy) = (x * w / 512, y * h / 384);
            let s = ((sy * w + sx) * 3) as usize;
            let o = ((y * 512 + x) * 4) as usize;
            for c in 0..3 {
                sum += u64::from(img.rgba_pixels[o + c].abs_diff(rgb[s + c]));
                n += 1;
            }
        }
    }
    let mean = sum as f64 / n as f64;
    assert!(mean < 3.0, "mean diff {mean}");
}

#[test]
fn tall_photos_keep_their_aspect_under_the_side_cap() {
    // A 3:4 portrait past the side cap was squashed square (3024x4032 came out 2048x2048
    // on phones); now both sides scale together. Here the cap is 512.
    let (w, h) = (600, 800);
    let jpeg = make_jpeg_rgb(w, h, &gradient_rgb(w, h));
    let config = ImageMemoryBudgetConfig { max_decoded_dimension_px: 512, ..ImageMemoryBudgetConfig::mobile_standard() };
    let gov = std::sync::Mutex::new(TabImageMemoryGovernor::new(config));
    let mut opts = SafeDecodeOptions::default();
    opts.display.css_width = 0.0;
    opts.display.css_height = 0.0;
    opts.display.allow_upscale = false;
    opts.display.viewport_width_px = 1080;
    opts.display.viewport_height_px = 2400;
    let img = safe_decode_with_animation_shared(&jpeg, &gov, &opts).expect("decodes").0;
    assert_eq!((img.width, img.height), (384, 512));
    assert_eq!(img.natural_size(), (600.0, 800.0));
}

#[test]
fn rotated_big_jpeg_decodes_reduced_with_the_rotated_natural_size() {
    // Stored 1600x1200 with EXIF orientation 6 (shown 1200x1600): the reduced decode is
    // planned in the file's axes, and the natural size turns with the pixels.
    let (w, h) = (1600, 1200);
    let jpeg = make_jpeg_rgb(w, h, &gradient_rgb(w, h));
    let jpeg = inject_jpeg_segment_after_soi(&jpeg, &build_app1_exif_orientation_segment(6, false));
    let img = decode_for_viewport(&jpeg, 256, 256);
    assert_eq!((img.width, img.height), (384, 512));
    assert_eq!(img.natural_size(), (1200.0, 1600.0));
}
