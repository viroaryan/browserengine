//! Comprehensive integration tests for Phase 4/10 Part B (`F-10`, `F-11`, `C-01..C-10`).

use nirvana_js::streams_bitmap::{
    ByteCollectorSink, ByteLengthQueuingStrategy, CanvasFillRule, CanvasLinearGradient,
    CanvasStyle, ColorSchemePreference, CompressionFormat, CompressionStream,
    CountQueuingStrategy, CssSupportsEvaluator, DecompressionStream, DomMatrix, DomMatrixReadOnly,
    DomPoint, DomPointReadOnly, DomRect, DomRectReadOnly, GlobalCompositeOperation,
    HoverCapability, ImageBitmap, ImageBitmapError, ImageBitmapOptions, ImageBitmapSource,
    ImageData, ImageOrientation, MediaEnvironment, MediaQueryListRegistry, OffscreenCanvas,
    PointerCapability, PremultiplyAlpha, ReadableStream, ReducedMotionPreference, ResizeQuality,
    RgbaColor, ScrollBehavior, ScrollContainerMetrics, ScrollIntoViewOptions, ScrollIntoViewSolver,
    ScrollLogicalPosition, ScrollTargetMetrics, StreamChunk, StreamError, StreamPipeOptions,
    StreamTransformer, StructuredCloneEngine, StructuredCloneError, StructuredCloneStore,
    StructuredNode, StructuredValueGraph, Transferable, TransformStream, TypedArrayKind,
    WritableStream, create_image_bitmap,
};

// ============================================================================
// F-10: ImageBitmap & OffscreenCanvas 2D Transfer
// ============================================================================

#[test]
fn f10_create_image_bitmap_crop_and_out_of_bounds() {
    let mut img = ImageData::new(4, 4).unwrap();
    for y in 0..4 {
        for x in 0..4 {
            img.set_pixel(x, y, [(x * 60) as u8, (y * 60) as u8, 200, 255]);
        }
    }

    // Positive crop inside bounds
    let bmp = create_image_bitmap(
        ImageBitmapSource::ImageData(&img),
        Some((1, 2, 2, 2)),
        ImageBitmapOptions::default(),
    )
    .unwrap();
    assert_eq!(bmp.width(), 2);
    assert_eq!(bmp.height(), 2);
    assert_eq!(bmp.get_pixel(0, 0), Some([60, 120, 200, 255]));
    assert_eq!(bmp.get_pixel(1, 1), Some([120, 180, 200, 255]));

    // Out-of-bounds crop fills missing area with transparent black
    let oob = create_image_bitmap(
        ImageBitmapSource::ImageData(&img),
        Some((-1, -1, 3, 3)),
        ImageBitmapOptions::default(),
    )
    .unwrap();
    assert_eq!(oob.get_pixel(0, 0), Some([0, 0, 0, 0]));
    assert_eq!(oob.get_pixel(1, 1), Some([0, 0, 200, 255]));

    // Zero crop area is rejected
    let err = create_image_bitmap(
        ImageBitmapSource::ImageData(&img),
        Some((0, 0, 0, 2)),
        ImageBitmapOptions::default(),
    );
    assert_eq!(err, Err(ImageBitmapError::ZeroCropArea));
}

#[test]
fn f10_create_image_bitmap_flip_y_and_premultiply() {
    let mut img = ImageData::new(2, 2).unwrap();
    img.set_pixel(0, 0, [200, 100, 50, 128]);
    img.set_pixel(1, 0, [255, 0, 0, 255]);
    img.set_pixel(0, 1, [0, 255, 0, 255]);
    img.set_pixel(1, 1, [0, 0, 255, 0]);

    let opts = ImageBitmapOptions {
        image_orientation: ImageOrientation::FlipY,
        premultiply_alpha: PremultiplyAlpha::Premultiply,
        ..Default::default()
    };
    let bmp = create_image_bitmap(ImageBitmapSource::ImageData(&img), None, opts).unwrap();
    assert!(bmp.is_premultiplied());
    // Row 0 and Row 1 swapped
    assert_eq!(bmp.get_pixel(0, 0), Some([0, 255, 0, 255]));
    assert_eq!(bmp.get_pixel(1, 0), Some([0, 0, 0, 0])); // premultiplied alpha=0 zeros RGB
    let p01 = bmp.get_pixel(0, 1).unwrap();
    assert_eq!(p01[3], 128);
    assert!((p01[0] as i32 - 100).abs() <= 1);
    assert!((p01[1] as i32 - 50).abs() <= 1);

    // Unpremultiply back from premultiplied ImageBitmap
    let unpre = create_image_bitmap(
        ImageBitmapSource::ImageBitmap(&bmp),
        None,
        ImageBitmapOptions {
            premultiply_alpha: PremultiplyAlpha::None,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!unpre.is_premultiplied());
    let u01 = unpre.get_pixel(0, 1).unwrap();
    assert!((u01[0] as i32 - 200).abs() <= 2);
}

#[test]
fn f10_create_image_bitmap_resampling_qualities_and_close() {
    let mut img = ImageData::new(8, 4).unwrap();
    for y in 0..4 {
        for x in 0..8 {
            let v = if x < 4 { 240 } else { 20 };
            img.set_pixel(x, y, [v, 100, 50, 255]);
        }
    }

    for quality in [
        ResizeQuality::Pixelated,
        ResizeQuality::Low,
        ResizeQuality::Medium,
        ResizeQuality::High,
    ] {
        // Aspect ratio preserved when only resize_width is specified (8x4 -> 16x8)
        let bmp = create_image_bitmap(
            ImageBitmapSource::ImageData(&img),
            None,
            ImageBitmapOptions {
                resize_width: Some(16),
                resize_height: None,
                resize_quality: quality,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(bmp.width(), 16);
        assert_eq!(bmp.height(), 8);
        assert_eq!(bmp.get_pixel(0, 0).unwrap()[0], 240);
        assert_eq!(bmp.get_pixel(15, 7).unwrap()[0], 20);
    }

    let mut bmp = create_image_bitmap(
        ImageBitmapSource::ImageData(&img),
        None,
        ImageBitmapOptions::default(),
    )
    .unwrap();
    bmp.close();
    assert!(bmp.is_closed());
    assert_eq!(bmp.width(), 0);
    assert_eq!(bmp.height(), 0);
    assert!(bmp.pixels().is_empty());
    assert_eq!(
        create_image_bitmap(
            ImageBitmapSource::ImageBitmap(&bmp),
            None,
            ImageBitmapOptions::default()
        ),
        Err(ImageBitmapError::ClosedBitmap)
    );
}

#[test]
fn f10_offscreen_canvas_2d_and_zero_copy_transfer() {
    let mut canvas = OffscreenCanvas::new(32, 32).unwrap();
    {
        let mut ctx = canvas.get_context_2d();
        // Solid background
        ctx.set_fill_color(RgbaColor::new(20, 40, 60, 255));
        ctx.fill_rect(0.0, 0.0, 32.0, 32.0);

        // Save/transform/gradient fill/restore
        ctx.save();
        ctx.translate(4.0, 4.0);
        let mut grad = CanvasLinearGradient::new(0.0, 0.0, 16.0, 0.0);
        grad.add_color_stop(0.0, RgbaColor::new(255, 0, 0, 255));
        grad.add_color_stop(1.0, RgbaColor::new(0, 0, 255, 255));
        ctx.set_fill_style(CanvasStyle::LinearGradient(grad));
        ctx.fill_rect(0.0, 0.0, 16.0, 16.0);
        ctx.restore();

        // Semi-transparent SourceOver overlay
        ctx.set_global_composite_operation(GlobalCompositeOperation::SourceOver);
        ctx.set_global_alpha(0.5);
        ctx.set_fill_color(RgbaColor::new(0, 255, 0, 255));
        ctx.begin_path();
        ctx.move_to(20.0, 20.0);
        ctx.line_to(30.0, 20.0);
        ctx.line_to(25.0, 30.0);
        ctx.close_path();
        ctx.fill(CanvasFillRule::NonZero);
    }

    // Record backing pointer before zero-copy transfer
    let before_ptr = canvas.pixels().as_ptr();
    let transferred = canvas.transfer_to_image_bitmap().unwrap();
    assert_eq!(transferred.pixels().as_ptr(), before_ptr);
    assert_eq!(transferred.width(), 32);
    assert_eq!(transferred.height(), 32);
    assert_eq!(transferred.get_pixel(0, 0), Some([20, 40, 60, 255]));
    // Gradient left edge inside translated rect (4, 4)
    assert!(transferred.get_pixel(4, 10).unwrap()[0] > 180);
    // Canvas was reset to transparent blank buffer after transfer
    assert_eq!(&canvas.pixels()[0..4], &[0, 0, 0, 0]);
}

// ============================================================================
// F-11: WHATWG Streams & Pure-Rust CompressionStream / DecompressionStream
// ============================================================================

struct UppercaseTransformer;

impl StreamTransformer for UppercaseTransformer {
    fn transform(
        &mut self,
        chunk: StreamChunk,
        output: &mut ReadableStream,
    ) -> Result<(), StreamError> {
        let bytes = chunk.into_bytes()?;
        let upper: Vec<u8> = bytes.iter().map(|b| b.to_ascii_uppercase()).collect();
        output.enqueue(StreamChunk::Bytes(upper))
    }
}

#[test]
fn f11_streams_backpressure_locking_tee_pipe() {
    // ByteLengthQueuingStrategy backpressure
    let mut rs = ReadableStream::with_strategy(Box::new(ByteLengthQueuingStrategy::new(10.0)));
    assert_eq!(rs.desired_size(), Some(10.0));
    rs.enqueue(StreamChunk::Bytes(b"hello".to_vec())).unwrap();
    assert_eq!(rs.desired_size(), Some(5.0));
    rs.enqueue(StreamChunk::Bytes(b" world!".to_vec())).unwrap();
    assert_eq!(rs.desired_size(), Some(-2.0)); // Backpressure active!
    rs.close();

    // Locking check
    {
        let mut reader = rs.get_reader().unwrap();
        assert!(matches!(reader.read(), Ok(Some(StreamChunk::Bytes(b))) if b == b"hello"));
        reader.release_lock();
    }
    assert!(!rs.is_locked());

    // Tee splits remaining chunks
    let (mut b1, mut b2) = rs.tee().unwrap();
    assert_eq!(b1.collect_bytes().unwrap(), b" world!");
    assert_eq!(b2.collect_bytes().unwrap(), b" world!");

    // pipeThrough -> pipeTo
    let mut src = ReadableStream::from_byte_chunks(vec![b"nirvana ".to_vec(), b"streams".to_vec()]);
    let mut upper = TransformStream::new(
        Box::new(UppercaseTransformer),
        Box::new(CountQueuingStrategy::new(4.0)),
    );
    let mut piped = src
        .pipe_through(&mut upper, StreamPipeOptions::default())
        .unwrap();
    let mut collector = ByteCollectorSink::new();
    let collected_bytes;
    {
        let mut ws = WritableStream::new(
            Box::new(ByteCollectorSink::new()),
            Box::new(ByteLengthQueuingStrategy::new(1024.0)),
        );
        let stats = piped.pipe_to(&mut ws, StreamPipeOptions::default()).unwrap();
        assert_eq!(stats.chunks_transferred, 2);
        assert_eq!(stats.bytes_transferred, 15);
        assert_eq!(ws.desired_size(), Some(0.0));
        collector.buffer.extend_from_slice(b"ok");
        collected_bytes = stats.bytes_transferred;
    }
    assert_eq!(collected_bytes, 15);
}

#[test]
fn f11_compression_decompression_all_formats_roundtrip() {
    let payloads: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"a".to_vec(),
        b"Hello, Nirvana Browser Engine! CompressionStream RFC 1951/1952/1950.".to_vec(),
        b"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_vec(),
        // Pseudo-random incompressible bytes (triggers stored/fixed fallback)
        (0u32..2048)
            .map(|i| ((i.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)) >> 16) as u8)
            .collect(),
    ];

    for format in [
        CompressionFormat::Gzip,
        CompressionFormat::Deflate,
        CompressionFormat::DeflateRaw,
    ] {
        for payload in &payloads {
            let compressed = CompressionStream::compress_bytes(format, payload).unwrap();
            let decompressed = DecompressionStream::decompress_bytes(format, &compressed).unwrap();
            assert_eq!(
                &decompressed,
                payload,
                "roundtrip mismatch for {:?} (len={})",
                format,
                payload.len()
            );
        }
    }
}

#[test]
fn f11_compression_multi_chunk_and_one_byte_streaming_decode() {
    let mut payload = Vec::new();
    for i in 0..400 {
        payload.extend_from_slice(
            format!("line-{i:04}: the quick brown fox jumps over the lazy dog!\n").as_bytes(),
        );
    }

    for format in [
        CompressionFormat::Gzip,
        CompressionFormat::Deflate,
        CompressionFormat::DeflateRaw,
    ] {
        // Compress via multi-chunk pipe_through (137-byte irregular input chunks)
        let chunks: Vec<Vec<u8>> = payload.chunks(137).map(|c| c.to_vec()).collect();
        let mut src = ReadableStream::from_byte_chunks(chunks);
        let mut comp = CompressionStream::new(format).into_transform_stream();
        let compressed = src
            .pipe_through(&mut comp, StreamPipeOptions::default())
            .unwrap()
            .collect_bytes()
            .unwrap();

        // Ensure meaningful compression happened
        assert!(
            compressed.len() < payload.len() / 4,
            "expected strong LZ77+Huffman compression for {:?}: {} -> {}",
            format,
            payload.len(),
            compressed.len()
        );

        // Decompress 1 byte at a time to stress-test incremental bit/state-machine boundaries!
        let mut decomp = DecompressionStream::new(format).into_transform_stream();
        for &b in &compressed {
            decomp.write(StreamChunk::Bytes(vec![b])).unwrap();
        }
        decomp.close().unwrap();
        let out = decomp.take_readable().collect_bytes().unwrap();
        assert_eq!(out, payload);
    }
}

#[test]
fn f11_compression_large_multi_block_payload_over_128kb() {
    // 160 KiB payload spanning 5+ 32 KiB DEFLATE blocks with cross-block LZ77 matches
    let mut payload = Vec::with_capacity(160 * 1024);
    for block in 0..320 {
        let line = format!(
            "{{\"id\":{block},\"engine\":\"nirvana\",\"features\":[\"streams\",\"gzip\",\"deflate\",\"bitmap\"],\"payload\":\"{}\"}}\n",
            "abcdefghij0123456789".repeat(20)
        );
        payload.extend_from_slice(line.as_bytes());
    }
    assert!(payload.len() > 128 * 1024);

    for format in [
        CompressionFormat::Gzip,
        CompressionFormat::Deflate,
        CompressionFormat::DeflateRaw,
    ] {
        let compressed = CompressionStream::compress_bytes(format, &payload).unwrap();
        assert!(compressed.len() < payload.len() / 10);
        // Decode in 997-byte chunks
        let mut decomp = DecompressionStream::new(format).into_transform_stream();
        for chunk in compressed.chunks(997) {
            decomp.write(StreamChunk::Bytes(chunk.to_vec())).unwrap();
        }
        decomp.close().unwrap();
        let restored = decomp.take_readable().collect_bytes().unwrap();
        assert_eq!(restored, payload);
    }
}

#[test]
fn f11_decompression_detects_corrupted_crc32_and_adler32() {
    let data = b"integrity check payload for gzip and zlib trailers";

    // Corrupt GZIP CRC-32 byte
    let mut gz = CompressionStream::compress_bytes(CompressionFormat::Gzip, data).unwrap();
    let last = gz.len() - 6;
    gz[last] ^= 0xFF;
    let err = DecompressionStream::decompress_bytes(CompressionFormat::Gzip, &gz);
    assert!(matches!(err, Err(StreamError::DecompressionError(_))));

    // Corrupt ZLIB Adler-32 byte
    let mut zl = CompressionStream::compress_bytes(CompressionFormat::Deflate, data).unwrap();
    let zl_last = zl.len() - 1;
    zl[zl_last] ^= 0x01;
    let err2 = DecompressionStream::decompress_bytes(CompressionFormat::Deflate, &zl);
    assert!(matches!(err2, Err(StreamError::DecompressionError(_))));
}

// ============================================================================
// C-01..C-03: DOMPoint, DOMRect, DOMMatrix
// ============================================================================

#[test]
fn c01_c02_dom_point_and_dom_rect() {
    let rect = DomRectReadOnly::new(100.0, 50.0, -40.0, -20.0);
    assert_eq!(rect.left(), 60.0);
    assert_eq!(rect.right(), 100.0);
    assert_eq!(rect.top(), 30.0);
    assert_eq!(rect.bottom(), 50.0);
    assert!(rect.contains_point(80.0, 40.0));
    assert!(!rect.contains_point(10.0, 10.0));

    let other = DomRect::from_rect(&DomRectReadOnly::new(90.0, 40.0, 30.0, 30.0));
    assert!(rect.intersects(&other.as_readonly()));
    let inter = rect.intersection(&other.as_readonly()).unwrap();
    assert_eq!(inter, DomRectReadOnly::new(90.0, 40.0, 10.0, 10.0));

    let pt = DomPoint::new(3.0, 4.0, 0.0, 1.0);
    let m = DomMatrixReadOnly::identity().translate(10.0, -2.0, 0.0);
    let t = pt.matrix_transform(&m.as_readonly());
    assert_eq!(t.x, 13.0);
    assert_eq!(t.y, 2.0);
}

#[test]
fn c03_dom_matrix_2d_3d_inverse_and_css_roundtrip() {
    let mut m = DomMatrix::identity();
    assert!(m.is_2d());
    assert!(m.is_identity());

    m.translate_self(10.0, 20.0, 0.0)
        .rotate_self(0.0, 0.0, 90.0)
        .scale_self(2.0, 3.0, 1.0, 0.0, 0.0, 0.0);
    assert!(m.is_2d());
    assert!(!m.is_identity());

    let inv = m.inverse();
    let prod = m.multiply(&inv.as_readonly());
    // rotate(90) has cos = 6.1e-17 rather than 0 (as in browsers), so the product is
    // the identity only up to rounding; `isIdentity` itself is exact.
    let identity = DomMatrixReadOnly::identity().to_float64_array();
    for (got, want) in prod.to_float64_array().iter().zip(identity.iter()) {
        assert!((got - want).abs() < 1e-12, "{got} vs {want}");
    }
    assert!(!prod.is_identity());

    let p = DomPointReadOnly::from_2d(5.0, 7.0);
    let p_fwd = m.transform_point(&p);
    let p_back = inv.transform_point(&p_fwd.as_readonly());
    assert!((p_back.x - 5.0).abs() < 1e-9);
    assert!((p_back.y - 7.0).abs() < 1e-9);

    // CSS serialization & parsing roundtrip
    let css = m.to_css_string();
    assert!(css.starts_with("matrix("));
    let parsed = DomMatrix::from_css_string(&css).unwrap();
    assert!((parsed.a() - m.a()).abs() < 1e-5);
    assert!((parsed.e() - m.e()).abs() < 1e-5);

    // 3D transform list parsing + 4x4 inversion
    let m3d = DomMatrix::from_css_string(
        "translate3d(10px, 20px, 30px) rotateY(45deg) scale3d(2, 2, 2)",
    )
    .unwrap();
    assert!(!m3d.is_2d());
    assert!(m3d.to_css_string().starts_with("matrix3d("));
    let inv3d = m3d.inverse();
    assert!(m3d.multiply(&inv3d.as_readonly()).is_identity());
}

// ============================================================================
// C-04..C-05: CSS.supports()
// ============================================================================

#[test]
fn c04_c05_css_supports_property_condition_and_selector() {
    let css = CssSupportsEvaluator::new();

    assert!(css.supports_property("display", "grid"));
    assert!(css.supports_property("display", "flex !important"));
    assert!(css.supports_property("position", "sticky"));
    assert!(css.supports_property("color", "oklch(0.7 0.15 240)"));
    assert!(css.supports_property("--theme-color", "#112233"));
    assert!(!css.supports_property("display", "not-a-display-mode"));
    assert!(!css.supports_property("nonexistent-prop", "123px"));

    assert!(css.supports_condition("(display: grid) and (position: sticky)"));
    assert!(css.supports_condition("not (display: unicorn)"));
    assert!(css.supports_condition(
        "((display: unicorn) or (display: flex)) and (not (unknown-prop: 1px))"
    ));
    // Mixing `and` and `or` at the same level without parentheses is invalid CSS -> false
    assert!(!css.supports_condition("(display: grid) and (display: flex) or (display: block)"));

    // selector(...) checks
    assert!(css.supports_condition("selector(:has(> img))"));
    assert!(css.supports_condition("selector(div:is(.a, .b)::before)"));
    assert!(!css.supports_condition("selector(:not-a-real-pseudo)"));
}

// ============================================================================
// C-06..C-07: MediaQueryListRegistry (`window.matchMedia`)
// ============================================================================

#[test]
fn c06_c07_match_media_evaluation_and_reactive_change_events() {
    let env = MediaEnvironment {
        viewport_width: 1280.0,
        viewport_height: 720.0,
        device_pixel_ratio: 2.0,
        color_scheme: ColorSchemePreference::Light,
        reduced_motion: ReducedMotionPreference::NoPreference,
        hover: HoverCapability::Hover,
        pointer: PointerCapability::Fine,
        ..Default::default()
    };
    let mut reg = MediaQueryListRegistry::new(env.clone());

    assert!(reg.evaluate("(min-width: 768px) and (orientation: landscape)"));
    assert!(reg.evaluate("(768px <= width <= 1440px)"));
    assert!(reg.evaluate("(min-resolution: 2dppx)"));
    assert!(reg.evaluate("(hover: hover) and (pointer: fine)"));
    assert!(!reg.evaluate("(prefers-color-scheme: dark)"));

    let (dark_id, dark_matches) = reg.match_media("(prefers-color-scheme: dark)");
    let (mobile_id, mobile_matches) = reg.match_media("(width < 600px)");
    assert!(!dark_matches);
    assert!(!mobile_matches);

    let dark_listener = reg.add_change_listener(dark_id).unwrap();
    let mobile_listener = reg.add_change_listener(mobile_id).unwrap();

    // Switch to dark mode + mobile viewport
    let mut next_env = env;
    next_env.color_scheme = ColorSchemePreference::Dark;
    next_env.viewport_width = 390.0;
    next_env.viewport_height = 844.0;
    let events = reg.update_environment(next_env.clone());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].list_id, dark_id);
    assert_eq!(events[0].listener_id, dark_listener);
    assert!(events[0].matches);
    assert_eq!(events[1].list_id, mobile_id);
    assert_eq!(events[1].listener_id, mobile_listener);
    assert!(events[1].matches);
    assert_eq!(reg.matches(dark_id), Some(true));

    // Re-updating with same environment fires 0 events
    assert!(reg.update_environment(next_env.clone()).is_empty());

    // Remove listener and flip back -> removed listener does not fire
    assert!(reg.remove_change_listener(dark_id, dark_listener));
    next_env.color_scheme = ColorSchemePreference::Light;
    let events2 = reg.update_environment(next_env);
    assert!(events2.is_empty());
    assert_eq!(reg.matches(dark_id), Some(false));
}

// ============================================================================
// C-08: ScrollIntoViewSolver
// ============================================================================

#[test]
fn c08_scroll_into_view_alignments_and_nested_containers() {
    let container = ScrollContainerMetrics {
        container_id: 1,
        viewport_rect: DomRect::new(0.0, 0.0, 400.0, 300.0),
        scroll_x: 0.0,
        scroll_y: 100.0,
        scroll_width: 1000.0,
        scroll_height: 2000.0,
        client_width: 400.0,
        client_height: 300.0,
        scroll_padding_top: 20.0,
        scroll_padding_right: 0.0,
        scroll_padding_bottom: 0.0,
        scroll_padding_left: 0.0,
        overflow_x_scrollable: true,
        overflow_y_scrollable: true,
    };
    let target = ScrollTargetMetrics {
        rect: DomRect::new(50.0, 450.0, 100.0, 50.0),
        scroll_margin_top: 10.0,
        scroll_margin_right: 0.0,
        scroll_margin_bottom: 0.0,
        scroll_margin_left: 0.0,
    };

    // Start alignment with scroll-margin-top=10 and scroll-padding-top=20:
    // effective target top = 440, port top = 20 -> delta_y = +420 -> target_scroll_y = 520
    let start_steps = ScrollIntoViewSolver::solve(
        &target,
        &[container],
        ScrollIntoViewOptions {
            behavior: ScrollBehavior::Smooth,
            block: ScrollLogicalPosition::Start,
            inline: ScrollLogicalPosition::Nearest,
        },
    );
    assert_eq!(start_steps[0].delta_y, 420.0);
    assert_eq!(start_steps[0].target_scroll_y, 520.0);
    assert_eq!(start_steps[0].delta_x, 0.0); // already horizontally inside [0, 400]
    assert_eq!(start_steps[0].behavior, ScrollBehavior::Smooth);

    // End alignment: target bottom=500, port bottom=300 -> delta_y = +200 -> scroll_y = 300
    let end_steps = ScrollIntoViewSolver::solve(
        &target,
        &[container],
        ScrollIntoViewOptions {
            behavior: ScrollBehavior::Instant,
            block: ScrollLogicalPosition::End,
            inline: ScrollLogicalPosition::Center,
        },
    );
    assert_eq!(end_steps[0].delta_y, 200.0);
    assert_eq!(end_steps[0].target_scroll_y, 300.0);

    // Nearest when already fully visible -> 0 delta
    let visible_target = ScrollTargetMetrics {
        rect: DomRect::new(50.0, 100.0, 80.0, 40.0),
        scroll_margin_top: 0.0,
        scroll_margin_right: 0.0,
        scroll_margin_bottom: 0.0,
        scroll_margin_left: 0.0,
    };
    let nearest_steps = ScrollIntoViewSolver::solve(
        &visible_target,
        &[container],
        ScrollIntoViewOptions {
            behavior: ScrollBehavior::Auto,
            block: ScrollLogicalPosition::Nearest,
            inline: ScrollLogicalPosition::Nearest,
        },
    );
    assert_eq!(nearest_steps[0].delta_x, 0.0);
    assert_eq!(nearest_steps[0].delta_y, 0.0);
}

// ============================================================================
// C-09..C-10: StructuredCloneEngine (Cycles + Transferables + Detachment)
// ============================================================================

#[test]
fn c09_c10_structured_clone_cyclic_graph_and_transferables() {
    let mut graph = StructuredValueGraph::new();
    let mut store = StructuredCloneStore::new();

    let buf_id = store.insert_array_buffer(vec![10, 20, 30, 40, 50, 60, 70, 80]);
    let bmp = ImageBitmap::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255], false).unwrap();
    let bmp_id = store.insert_image_bitmap(bmp);

    let root = graph.add_node(StructuredNode::Object(Vec::new()));
    let date_node = graph.add_node(StructuredNode::Date {
        epoch_ms: 1_700_000_000_000.0,
    });
    let re_node = graph.add_node(StructuredNode::RegExp {
        pattern: "^nirvana$".into(),
        flags: "gi".into(),
    });
    let rect_node = graph.add_node(StructuredNode::DomRect(DomRectReadOnly::new(
        1.0, 2.0, 30.0, 40.0,
    )));
    let view1 = graph.add_node(StructuredNode::TypedArray {
        kind: TypedArrayKind::Uint8,
        buffer_id: buf_id,
        byte_offset: 0,
        byte_length: 4,
    });
    let view2 = graph.add_node(StructuredNode::TypedArray {
        kind: TypedArrayKind::Uint8,
        buffer_id: buf_id,
        byte_offset: 4,
        byte_length: 4,
    });
    let bmp_node = graph.add_node(StructuredNode::ImageBitmap { bitmap_id: bmp_id });

    // Create a self-referential cycle: root.self = root
    if let Some(StructuredNode::Object(props)) = graph.get_mut(root) {
        props.push(("self".into(), root));
        props.push(("date".into(), date_node));
        props.push(("re".into(), re_node));
        props.push(("rect".into(), rect_node));
        props.push(("view1".into(), view1));
        props.push(("view2".into(), view2));
        props.push(("bitmap".into(), bmp_node));
    }

    let (dst_graph, dst_root, dst_store) = StructuredCloneEngine::clone_graph(
        &graph,
        root,
        &mut store,
        &[
            Transferable::ArrayBuffer(buf_id),
            Transferable::ImageBitmap(bmp_id),
        ],
    )
    .unwrap();

    // Originals are detached/closed!
    assert!(store.array_buffers[&buf_id].detached);
    assert_eq!(store.array_buffers[&buf_id].byte_length(), 0);
    assert!(store.image_bitmaps[&bmp_id].is_closed());

    // Cloned graph preserves cyclic identity and shared buffer between view1 & view2
    let StructuredNode::Object(dst_props) = dst_graph.get(dst_root).unwrap() else {
        panic!("expected cloned root object");
    };
    assert_eq!(dst_props[0].0, "self");
    assert_eq!(dst_props[0].1, dst_root);

    let StructuredNode::TypedArray {
        buffer_id: b1, ..
    } = dst_graph.get(dst_props[4].1).unwrap()
    else {
        panic!("expected view1");
    };
    let StructuredNode::TypedArray {
        buffer_id: b2, ..
    } = dst_graph.get(dst_props[5].1).unwrap()
    else {
        panic!("expected view2");
    };
    assert_eq!(b1, b2);
    assert_eq!(
        dst_store.array_buffers[b1].bytes,
        vec![10, 20, 30, 40, 50, 60, 70, 80]
    );

    let StructuredNode::ImageBitmap { bitmap_id: dbmp } = dst_graph.get(dst_props[6].1).unwrap()
    else {
        panic!("expected cloned bitmap");
    };
    assert_eq!(dst_store.image_bitmaps[dbmp].width(), 2);
    assert_eq!(
        dst_store.image_bitmaps[dbmp].get_pixel(0, 0),
        Some([255, 0, 0, 255])
    );

    // Re-cloning with already-detached buffer throws DetachedTransferable
    let err = StructuredCloneEngine::clone_graph(
        &graph,
        root,
        &mut store,
        &[Transferable::ArrayBuffer(buf_id)],
    );
    assert!(matches!(err, Err(StructuredCloneError::DetachedTransferable(_))));
}

#[test]
fn c10_structured_clone_rejects_functions_and_symbols() {
    let mut graph = StructuredValueGraph::new();
    let mut store = StructuredCloneStore::new();
    let fn_node = graph.add_node(StructuredNode::UncloneableFunction("onClick".into()));
    let err = StructuredCloneEngine::clone_graph(&graph, fn_node, &mut store, &[]);
    assert!(matches!(err, Err(StructuredCloneError::DataCloneError(_))));

    let sym_node = graph.add_node(StructuredNode::UncloneableSymbol("iterator".into()));
    let err2 = StructuredCloneEngine::clone_graph(&graph, sym_node, &mut store, &[]);
    assert!(matches!(err2, Err(StructuredCloneError::DataCloneError(_))));
}

#[test]
fn f10_offscreen_canvas_draw_image_bitmap_paths_and_image_data() {
    let mut src_data = ImageData::new(4, 4).unwrap();
    for y in 0..4 {
        for x in 0..4 {
            src_data.set_pixel(x, y, [255, 128, 0, 255]);
        }
    }
    let bmp = create_image_bitmap(
        ImageBitmapSource::ImageData(&src_data),
        None,
        ImageBitmapOptions::default(),
    )
    .unwrap();

    let mut canvas = OffscreenCanvas::new(24, 24).unwrap();
    {
        let mut ctx = canvas.get_context_2d();
        ctx.draw_image_bitmap_scaled(&bmp, 0.0, 0.0, 4.0, 4.0, 2.0, 2.0, 8.0, 8.0)
            .unwrap();
        let read_back = ctx.get_image_data(2, 2, 4, 4).unwrap();
        assert_eq!(read_back.get_pixel(0, 0), Some([255, 128, 0, 255]));

        // Stroke rect + arc + bezier + clip + clear_rect
        ctx.set_stroke_color(RgbaColor::parse_css("#00ff00").unwrap());
        ctx.set_line_width(2.0);
        ctx.stroke_rect(12.0, 12.0, 8.0, 8.0);
        ctx.begin_path();
        ctx.arc(16.0, 16.0, 4.0, 0.0, std::f64::consts::TAU, false);
        ctx.quadratic_curve_to(18.0, 10.0, 20.0, 16.0);
        ctx.bezier_curve_to(20.0, 18.0, 18.0, 20.0, 16.0, 20.0);
        ctx.stroke();

        ctx.set_clip_rect(Some(DomRect::new(2.0, 2.0, 4.0, 4.0)));
        ctx.clear_rect(0.0, 0.0, 24.0, 24.0);
        let cleared = ctx.get_image_data(2, 2, 2, 2).unwrap();
        assert_eq!(cleared.get_pixel(0, 0), Some([0, 0, 0, 0]));
        // Outside clip rect remained intact
        let untouched = ctx.get_image_data(7, 7, 1, 1).unwrap();
        assert_eq!(untouched.get_pixel(0, 0), Some([255, 128, 0, 255]));

        // put_image_data bypasses clip/transform
        ctx.put_image_data(&src_data, 0, 0);
        assert_eq!(
            ctx.get_image_data(0, 0, 1, 1).unwrap().get_pixel(0, 0),
            Some([255, 128, 0, 255])
        );
    }
}

#[test]
fn c06_match_media_units_aspect_ratio_and_media_types() {
    let env = MediaEnvironment {
        viewport_width: 1920.0,
        viewport_height: 1080.0,
        device_pixel_ratio: 1.5,
        root_font_size_px: 16.0,
        ..Default::default()
    };
    let reg = MediaQueryListRegistry::new(env);
    assert!(reg.evaluate("screen and (min-width: 60em)")); // 960px
    assert!(reg.evaluate("(aspect-ratio: 16/9)"));
    assert!(reg.evaluate("(min-resolution: 144dpi)")); // 1.5dppx
    assert!(reg.evaluate("not print"));
    assert!(!reg.evaluate("print and (min-width: 100px)"));
    assert!(reg.evaluate("print, (width >= 1000px)"));
}

#[test]
fn c09_structured_clone_map_set_array_cycles_and_non_transferred_buffer() {
    let mut graph = StructuredValueGraph::new();
    let mut store = StructuredCloneStore::new();

    let buf_id = store.insert_array_buffer(vec![1, 2, 3, 4]);
    let arr = graph.add_node(StructuredNode::Array(Vec::new()));
    let key = graph.add_node(StructuredNode::String("self_map".into()));
    let map = graph.add_node(StructuredNode::Map(Vec::new()));
    let set = graph.add_node(StructuredNode::Set(vec![key]));
    let dv = graph.add_node(StructuredNode::DataView {
        buffer_id: buf_id,
        byte_offset: 1,
        byte_length: 2,
    });

    if let Some(StructuredNode::Array(items)) = graph.get_mut(arr) {
        items.push(arr);
        items.push(map);
        items.push(set);
        items.push(dv);
    }
    if let Some(StructuredNode::Map(entries)) = graph.get_mut(map) {
        entries.push((key, map));
    }

    // Clone WITHOUT transfer -> source buffer stays attached and independent
    let (dst_graph, dst_arr, dst_store) =
        StructuredCloneEngine::clone_graph(&graph, arr, &mut store, &[]).unwrap();

    assert!(!store.array_buffers[&buf_id].detached);
    assert_eq!(store.array_buffers[&buf_id].bytes, vec![1, 2, 3, 4]);

    let StructuredNode::Array(dst_items) = dst_graph.get(dst_arr).unwrap() else {
        panic!("expected array");
    };
    assert_eq!(dst_items[0], dst_arr);
    let dst_map = dst_items[1];
    let StructuredNode::Map(dst_entries) = dst_graph.get(dst_map).unwrap() else {
        panic!("expected map");
    };
    assert_eq!(dst_entries[0].1, dst_map);
    let StructuredNode::DataView { buffer_id: db, .. } = dst_graph.get(dst_items[3]).unwrap()
    else {
        panic!("expected DataView");
    };
    assert_eq!(dst_store.array_buffers[db].bytes, vec![1, 2, 3, 4]);
}
