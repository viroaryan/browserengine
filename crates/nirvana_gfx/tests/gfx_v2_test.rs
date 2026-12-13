//! Integration tests for Phase 9 Graphics: Animated WebP multi-frame demux/compositing,
//! `Path2D` SVG parser & hit testing, `ConicGradient`, and separable Gaussian backdrop blur.

use nirvana_gfx::path2d_conic::{
    Affine2D, ConicGradient, FillRule, GradientStop, Path2D, VULKAN_BACKDROP_BLUR_FRAG_GLSL450,
    gaussian_blur_rgba8, gaussian_kernel_1d,
};
use nirvana_gfx::webp_anim::{
    AnmfHeader, build_animated_webp, decode_animated_webp, is_animated_webp, parse_anmf_header,
};

#[test]
fn path2d_svg_hit_test_conic_gradient_and_gaussian_blur() {
    // 1. Path2D SVG `d` parsing + EvenOdd hole test (donut: outer square + inner square)
    let donut = Path2D::from_svg_d("M 0 0 L 100 0 L 100 100 L 0 100 Z M 25 25 L 75 25 L 75 75 L 25 75 Z");
    assert!(donut.contains_point(10.0, 10.0, FillRule::EvenOdd));
    assert!(!donut.contains_point(50.0, 50.0, FillRule::EvenOdd));
    assert!(donut.contains_point(50.0, 50.0, FillRule::NonZero));

    // roundRect + addPath affine transform
    let mut r = Path2D::new();
    r.round_rect(0.0, 0.0, 40.0, 40.0, 10.0);
    assert!(r.contains_point(20.0, 20.0, FillRule::NonZero));
    assert!(!r.contains_point(1.0, 1.0, FillRule::NonZero)); // clipped corner!

    let mut translated = Path2D::new();
    translated.add_path(&r, Affine2D::translate(100.0, 50.0));
    assert!(translated.contains_point(120.0, 70.0, FillRule::NonZero));

    // 2. ConicGradient sampling (0deg=top red, 180deg=bottom blue)
    let cg = ConicGradient {
        cx: 50.0,
        cy: 50.0,
        start_angle_rad: 0.0,
        repeating: false,
        stops: vec![
            GradientStop { offset: 0.0, rgba: [255, 0, 0, 255] },
            GradientStop { offset: 0.5, rgba: [0, 0, 255, 255] },
            GradientStop { offset: 1.0, rgba: [255, 0, 0, 255] },
        ],
    };
    let top = cg.sample(50.0, 10.0);
    let bottom = cg.sample(50.0, 90.0);
    assert!(top[0] > 240 && top[2] < 15, "top={top:?}");
    assert!(bottom[2] > 240 && bottom[0] < 15, "bottom={bottom:?}");

    // 3. Separable Gaussian blur spreads a single bright center pixel smoothly
    let k = gaussian_kernel_1d(2.0);
    let ksum: f32 = k.iter().sum();
    assert!((ksum - 1.0).abs() < 1e-4);

    let mut img = vec![0u8; 9 * 9 * 4];
    let center = (4 * 9 + 4) * 4;
    img[center..center + 4].copy_from_slice(&[255, 255, 255, 255]);
    let blurred = gaussian_blur_rgba8(&img, 9, 9, 1.5);
    let neighbor = (4 * 9 + 5) * 4;
    assert!(blurred[center] > blurred[neighbor] && blurred[neighbor] > 0);
    assert!(VULKAN_BACKDROP_BLUR_FRAG_GLSL450.contains("#version 450"));
}

#[test]
fn animated_webp_container_header_and_multi_frame_decoding() {
    // Build a minimal valid 1x1 lossless WebP (`VP8L`) sub-chunk (opaque solid green)
    // VP8L bitstream: sig=0x2F, 14-bit (w-1)=0, 14-bit (h-1)=0, alpha=0, version=0
    // Followed by: no transforms (0), no color cache (0), single-symbol trees (G=255, R=0, B=0, A=255, dist=0).
    let mut vp8l_payload: Vec<u8> = vec![0x2F, 0x00, 0x00, 0x00, 0x00];
    // Push minimal 1-symbol VP8L huffman payload via bit writer:
    let mut bits: u64 = 0;
    let mut nbits = 0u32;
    let mut push_bits = |val: u32, count: u32, out: &mut Vec<u8>| {
        bits |= (val as u64) << nbits;
        nbits += count;
        while nbits >= 8 {
            out.push((bits & 0xFF) as u8);
            bits >>= 8;
            nbits -= 8;
        }
    };
    push_bits(0, 1, &mut vp8l_payload); // no transform
    push_bits(0, 1, &mut vp8l_payload); // no color cache
    push_bits(0, 1, &mut vp8l_payload); // no meta-prefix
    // 5 prefix code groups: simple 1-symbol (is_simple=1, num_symbols_minus_1=0, is_first_8bits=1, sym)
    for sym in [255u32, 0u32, 0u32, 255u32, 0u32] {
        push_bits(1, 1, &mut vp8l_payload); // simple code
        push_bits(0, 1, &mut vp8l_payload); // 1 symbol
        push_bits(1, 1, &mut vp8l_payload); // 8-bit symbol
        push_bits(sym, 8, &mut vp8l_payload);
    }
    if nbits > 0 {
        vp8l_payload.push((bits & 0xFF) as u8);
    }

    let mut sub_chunk = Vec::new();
    sub_chunk.extend_from_slice(b"VP8L");
    sub_chunk.extend_from_slice(&(vp8l_payload.len() as u32).to_le_bytes());
    sub_chunk.extend_from_slice(&vp8l_payload);
    if vp8l_payload.len() % 2 == 1 {
        sub_chunk.push(0);
    }

    let hdr1 = AnmfHeader {
        frame_x: 0,
        frame_y: 0,
        frame_width: 1,
        frame_height: 1,
        duration_ms: 100,
        no_blend: true,
        dispose_to_bg: false,
    };
    let hdr2 = AnmfHeader {
        frame_x: 2,
        frame_y: 0,
        frame_width: 1,
        frame_height: 1,
        duration_ms: 150,
        no_blend: true,
        dispose_to_bg: true,
    };

    let anim_bytes = build_animated_webp(4, 2, [0, 0, 0, 255], 0, &[
        (hdr1.clone(), &sub_chunk),
        (hdr2.clone(), &sub_chunk),
    ]);
    assert!(is_animated_webp(&anim_bytes));

    // Verify ANMF header roundtrip
    let decoded = decode_animated_webp(&anim_bytes).expect("decode animated webp");
    assert_eq!(decoded.canvas_width, 4);
    assert_eq!(decoded.canvas_height, 2);
    assert_eq!(decoded.frames.len(), 2);
    assert_eq!(decoded.frames[0].duration_ms, 100);
    assert_eq!(decoded.frames[1].duration_ms, 150);

    // Frame 0 painted pixel (0, 0) green, pixel (2, 0) still background black.
    assert_eq!(&decoded.frames[0].rgba[0..4], &[0, 255, 0, 255]);
    assert_eq!(&decoded.frames[0].rgba[8..12], &[0, 0, 0, 255]);
    // Frame 1 preserved pixel (0, 0) green (dispose_to_bg=false on frame 0) AND painted pixel (2, 0) green!
    assert_eq!(&decoded.frames[1].rgba[0..4], &[0, 255, 0, 255]);
    assert_eq!(&decoded.frames[1].rgba[8..12], &[0, 255, 0, 255]);

    // Sanity check parse_anmf_header directly
    let raw_hdr = [1, 0, 0, 2, 0, 0, 3, 0, 0, 4, 0, 0, 50, 0, 0, 0x03];
    let parsed = parse_anmf_header(&raw_hdr);
    assert_eq!(parsed.frame_x, 2);
    assert_eq!(parsed.frame_y, 4);
    assert_eq!(parsed.frame_width, 4);
    assert_eq!(parsed.frame_height, 5);
    assert!(parsed.dispose_to_bg && parsed.no_blend);
}
