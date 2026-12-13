//! Integration tests for `nirvana_gfx::avif_decode` (ISO-BMFF/HEIF/AVIF + YCbCr->RGBA8)
//! and `nirvana_gfx::filters` (W3C Filter Effects Level 1 + CSS `filter` parser).

use nirvana_gfx::avif_decode::*;
use nirvana_gfx::filters::*;

// ─────────────────────────────────────────────────────────────────────────────
// AVIF / ISO-BMFF Container Tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn avif_container_still_with_alpha_colr_transforms_and_iloc_v0_v1_v2() {
    for iloc_ver in [0u8, 1u8, 2u8] {
        let mut builder = AvifBuilder::new(64, 48, vec![0x12, 0x34, 0x56, 0x78, 0x9A]);
        builder.iloc_version = iloc_ver;
        builder.alpha_payload = Some(vec![0xAA, 0xBB, 0xCC]);
        builder.av1c.seq_profile = 0;
        builder.av1c.high_bitdepth = true; // 10-bit
        builder.color = Some(ColorInfo::Nclx {
            colour_primaries: 9,         // BT.2020
            transfer_characteristics: 16, // PQ
            matrix_coefficients: 9,      // BT.2020 NCL
            full_range: false,
        });
        builder.channel_bits = vec![10, 10, 10];
        builder.irot = Some(ImageRotation::Deg90Ccw);
        builder.imir = Some(ImageMirror::LeftRight);
        builder.clap = Some(CleanAperture {
            width_n: 60,
            width_d: 1,
            height_n: 44,
            height_d: 1,
            horiz_off_n: 0,
            horiz_off_d: 1,
            vert_off_n: 0,
            vert_off_d: 1,
        });

        let bytes = builder.build();
        let parsed = AvifContainer::parse(&bytes).expect("AVIF container must parse");
        assert!(parsed.ftyp.is_avif());
        assert!(parsed.ftyp.is_heif_mif1());
        assert_eq!(parsed.meta.handler_type, Some(FourCC(*b"pict")));
        assert_eq!(parsed.meta.primary_item_id, Some(1));
        assert_eq!(parsed.item_dimensions(1), Some((64, 48)));

        let av1c = parsed.item_av1c(1).expect("av1C property must exist");
        assert_eq!(av1c.bit_depth(), BitDepth::Bits10);
        assert_eq!(av1c.subsampling(), ChromaSubsampling::Yuv420);

        assert_eq!(
            parsed.item_color_info(1),
            Some(&ColorInfo::Nclx {
                colour_primaries: 9,
                transfer_characteristics: 16,
                matrix_coefficients: 9,
                full_range: false,
            })
        );

        let (clap, irot, imir) = parsed.item_transforms(1);
        assert_eq!(irot, Some(ImageRotation::Deg90Ccw));
        assert_eq!(imir, Some(ImageMirror::LeftRight));
        assert_eq!(clap.unwrap().crop_rect(64, 48), Some((2, 2, 60, 44)));

        // Resolve primary & alpha payloads from `iloc`
        let prim_data = parsed.resolve_item_data(1, &bytes).unwrap();
        assert_eq!(prim_data, vec![0x12, 0x34, 0x56, 0x78, 0x9A]);

        let alpha_id = parsed.alpha_item_id_for(1).expect("alpha item must be linked");
        assert_eq!(alpha_id, 2);
        let alpha_data = parsed.resolve_item_data(alpha_id, &bytes).unwrap();
        assert_eq!(alpha_data, vec![0xAA, 0xBB, 0xCC]);
    }
}

#[test]
fn avif_animated_avis_moov_trak_frame_index() {
    let mut builder = AvifBuilder::new(320, 240, vec![0x01, 0x02]);
    builder.major_brand = FourCC::AVIS;
    builder.compatible_brands = vec![FourCC::AVIS, FourCC::AVIF, FourCC::MSF1, FourCC::MIAF];
    builder.avis_timescale = 1000;
    builder.avis_frames = vec![
        (vec![0x11, 0x22, 0x33, 0x44], 33, true),
        (vec![0x55, 0x66], 33, false),
        (vec![0x77, 0x88, 0x99], 34, false),
        (vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE], 50, true),
    ];

    let bytes = builder.build();
    let parsed = AvifContainer::parse(&bytes).expect("AVIS must parse");
    assert!(parsed.ftyp.is_animated_avis());
    assert_eq!(parsed.animation_tracks.len(), 1);

    let track = &parsed.animation_tracks[0];
    assert_eq!(track.width, 320);
    assert_eq!(track.height, 240);
    assert_eq!(track.timescale, 1000);
    assert_eq!(track.codec, Some(FourCC::AV01));
    assert_eq!(track.frames.len(), 4);

    assert!(track.frames[0].is_keyframe);
    assert!(!track.frames[1].is_keyframe);
    assert!(!track.frames[2].is_keyframe);
    assert!(track.frames[3].is_keyframe);
    assert!((track.frames[3].pts_ms - 100.0).abs() < 1e-3);
    assert!((track.frames[3].duration_ms - 50.0).abs() < 1e-3);

    assert_eq!(
        parsed.read_avis_frame(&track.frames[0], &bytes).unwrap(),
        &[0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(
        parsed.read_avis_frame(&track.frames[3], &bytes).unwrap(),
        &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE]
    );
}

#[test]
fn ycbcr_to_rgba8_matrices_ranges_subsampling_and_bit_depths() {
    // Solid 8x8 test image with vivid non-trivial color + alpha
    let w = 8u32;
    let h = 8u32;
    let src_color = [210u8, 85, 45, 220];
    let mut src_rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        src_rgba.extend_from_slice(&src_color);
    }

    let matrices = [
        ColorMatrix::Bt601,
        ColorMatrix::Bt709,
        ColorMatrix::Bt2020,
        ColorMatrix::IdentityGbr,
        ColorMatrix::YCgCo,
    ];
    let ranges = [ColorRange::Limited, ColorRange::Full];
    let subsamplings = [
        ChromaSubsampling::Yuv444,
        ChromaSubsampling::Yuv422,
        ChromaSubsampling::Yuv420,
    ];
    let bit_depths = [BitDepth::Bits8, BitDepth::Bits10, BitDepth::Bits12];

    for &matrix in &matrices {
        for &range in &ranges {
            for &ss in &subsamplings {
                for &bd in &bit_depths {
                    let yuv = rgba8_to_yuv_frame(&src_rgba, w, h, matrix, range, ss, bd)
                        .expect("encode YUV");
                    let out = yuv.to_rgba8().expect("decode YUV");
                    assert_eq!(out.len(), src_rgba.len());
                    // Check center pixel matches within ±3 (quantization tolerance for 8-bit limited)
                    let idx = ((4 * w + 4) * 4) as usize;
                    for c in 0..4 {
                        let diff = (out[idx + c] as i32 - src_color[c] as i32).abs();
                        assert!(
                            diff <= 3,
                            "matrix={matrix:?} range={range:?} ss={ss:?} bd={bd:?} ch={c}: got {} expected {}",
                            out[idx + c],
                            src_color[c]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn avif_transforms_rotation_mirror_clap_and_grid_composition() {
    // 4x2 image: top row red, bottom row blue
    let mut rgba = Vec::new();
    for y in 0..2 {
        for x in 0..4 {
            if y == 0 {
                rgba.extend_from_slice(&[255, x as u8 * 40, 0, 255]);
            } else {
                rgba.extend_from_slice(&[0, 0, 255, 255]);
            }
        }
    }
    let (rot, rw, rh) =
        apply_avif_transforms(&rgba, 4, 2, None, Some(ImageRotation::Deg90Ccw), None);
    assert_eq!((rw, rh), (2, 4));
    // Pixel (0, 0) (red) rotated 90 deg CCW -> (x=0, y=w-1=3)
    let p = ((3 * rw + 0) * 4) as usize;
    assert_eq!(&rot[p..p + 4], &[255, 0, 0, 255]);

    // Grid composition (2x2 tiles of 2x2 each, cropped to 3x3)
    let grid = ImageGrid {
        rows: 2,
        columns: 2,
        output_width: 3,
        output_height: 3,
    };
    let t0 = [255u8, 0, 0, 255].repeat(4);
    let t1 = [0u8, 255, 0, 255].repeat(4);
    let t2 = [0u8, 0, 255, 255].repeat(4);
    let t3 = [255u8, 255, 0, 255].repeat(4);
    let composed = compose_avif_grid(grid, 2, 2, &[&t0, &t1, &t2, &t3]).unwrap();
    assert_eq!(composed.len(), 3 * 3 * 4);
    // (0,0) red, (2,0) green, (0,2) blue, (2,2) yellow
    assert_eq!(&composed[0..4], &[255, 0, 0, 255]);
    assert_eq!(&composed[2 * 4..2 * 4 + 4], &[0, 255, 0, 255]);
    assert_eq!(&composed[(2 * 3) * 4..(2 * 3) * 4 + 4], &[0, 0, 255, 255]);
    assert_eq!(
        &composed[(2 * 3 + 2) * 4..(2 * 3 + 2) * 4 + 4],
        &[255, 255, 0, 255]
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// W3C Filter Effects Level 1 & CSS `filter` Chain Tests
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn css_filter_chain_parser_and_color_matrix_fusion() {
    let ops = parse_filter_chain(
        "brightness(150%) contrast(1.2) grayscale(50%) sepia(0.25) saturate(1.1) hue-rotate(90deg) invert(0.1) opacity(80%) blur(2.5px) drop-shadow(4px 6px 3px rgba(10, 20, 30, 0.5))",
    )
    .expect("valid CSS filter chain must parse");
    assert_eq!(ops.len(), 10);
    assert_eq!(ops[0], FilterOp::Brightness(1.5));
    assert_eq!(ops[1], FilterOp::Contrast(1.2));
    assert_eq!(ops[2], FilterOp::Grayscale(0.5));
    assert_eq!(ops[3], FilterOp::Sepia(0.25));
    assert_eq!(ops[4], FilterOp::Saturate(1.1));
    assert_eq!(ops[5], FilterOp::HueRotate(90.0));
    assert_eq!(ops[6], FilterOp::Invert(0.1));
    assert_eq!(ops[7], FilterOp::Opacity(0.8));
    assert_eq!(ops[8], FilterOp::Blur(2.5));
    assert_eq!(
        ops[9],
        FilterOp::DropShadow {
            offset_x: 4.0,
            offset_y: 6.0,
            blur_radius: 3.0,
            color: [10, 20, 30, 128],
        }
    );

    assert!(parse_filter_chain("none").unwrap().is_empty());

    // Verify brightness(0.5) + invert(1.0) on (200, 100, 0, 255) -> (100, 50, 0) -> (155, 205, 255)
    let mut buf = RgbaBuffer::filled(4, 4, [200, 100, 0, 255]);
    apply_css_filter_string(&mut buf, "brightness(50%) invert(100%)").unwrap();
    let px = buf.get_pixel(2, 2);
    assert!((px[0] as i32 - 155).abs() <= 1);
    assert!((px[1] as i32 - 205).abs() <= 1);
    assert_eq!(px[2], 255);
    assert_eq!(px[3], 255);
}

#[test]
fn svg_convolve_morphology_component_transfer_and_drop_shadow() {
    // 1. feMorphology: single bright pixel in dark 7x7 image -> dilate(1, 1) expands to 3x3 block
    let mut morph_buf = RgbaBuffer::filled(7, 7, [0, 0, 0, 255]);
    morph_buf.set_pixel(3, 3, [255, 255, 255, 255]);
    FeMorphology {
        op: MorphologyOp::Dilate,
        radius_x: 1,
        radius_y: 1,
    }
    .apply(&mut morph_buf);
    assert_eq!(morph_buf.get_pixel(2, 2)[0], 255);
    assert_eq!(morph_buf.get_pixel(4, 4)[0], 255);
    assert_eq!(morph_buf.get_pixel(1, 1)[0], 0);

    // Erode(1, 1) shrinks the 3x3 block back to the center pixel (3, 3)
    FeMorphology {
        op: MorphologyOp::Erode,
        radius_x: 1,
        radius_y: 1,
    }
    .apply(&mut morph_buf);
    assert_eq!(morph_buf.get_pixel(3, 3)[0], 255);
    assert_eq!(morph_buf.get_pixel(2, 2)[0], 0);

    // 2. feComponentTransfer: linear invert R, gamma G, table B
    let mut ct_buf = RgbaBuffer::filled(2, 2, [50, 128, 255, 255]);
    FeComponentTransfer {
        r: TransferFunc::Linear {
            slope: -1.0,
            intercept: 1.0,
        },
        g: TransferFunc::Gamma {
            amplitude: 1.0,
            exponent: 2.0,
            offset: 0.0,
        },
        b: TransferFunc::Table(vec![0.0, 0.5, 0.25]),
        a: TransferFunc::Identity,
    }
    .apply(&mut ct_buf);
    let p = ct_buf.get_pixel(0, 0);
    assert!((p[0] as i32 - 205).abs() <= 1);
    assert!((p[1] as i32 - 64).abs() <= 2);
    assert!((p[2] as i32 - 64).abs() <= 1);
    assert_eq!(p[3], 255);

    // 3. feConvolveMatrix: 3x3 box blur on uniform image preserves color
    let mut conv_buf = RgbaBuffer::filled(5, 5, [120, 180, 60, 255]);
    FeConvolveMatrix::box_blur_3x3().apply(&mut conv_buf);
    assert_eq!(conv_buf.get_pixel(2, 2), [120, 180, 60, 255]);

    // 4. drop-shadow: opaque 4x4 square centered in 16x16 transparent canvas casts shadow at (+3, +3)
    let mut sh_buf = RgbaBuffer::new(16, 16);
    for y in 4..8 {
        for x in 4..8 {
            sh_buf.set_pixel(x, y, [255, 0, 0, 255]);
        }
    }
    apply_drop_shadow(&mut sh_buf, 3.0, 3.0, 1.0, [0, 0, 0, 200]);
    // Inside original square: still red
    assert_eq!(sh_buf.get_pixel(5, 5), [255, 0, 0, 255]);
    // At shadow-only location (9, 9): non-zero black shadow alpha
    let sp = sh_buf.get_pixel(9, 9);
    assert_eq!(sp[0], 0);
    assert!(sp[3] > 50, "expected visible drop-shadow alpha, got {}", sp[3]);
}
