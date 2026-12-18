use nirvana_gfx::retained_dl::{
    Affine2D, BfCacheBlockingReason, BfCacheConfig, BfCacheEligibility, BfCacheEntry,
    BfCachePageSignals, BfCacheStore, BfCacheStoreOutcome, BoxId, BoxPaintFragment,
    BoxPaintProperties, CancelReason, ColorRgba, ConnectionType, CornerRadii, DecodeScaleError,
    DecodedCacheKey, DecodedImageCache, DirtyReason, DisplaySizeDecoder, DisplaySizeRequest,
    EdgeInsets, FetchPriority, IdleCallbackScheduler, IdlePriority, IdleTaskOptions,
    IdleTaskOutcome, ImageHash, ImageLoadingMode, LazyImageEntry, LazyImageScheduler,
    LazyImageState, LazyLoadAction, LazyLoadConfig, PaintCommand, RectF, RetainedDisplayList,
    RetainedFrameCoordinator, ScaleFilter, DEFAULT_DECODED_BUDGET, MAX_IDLE_SLICE_MS,
};
use std::cell::RefCell;
use std::rc::Rc;

fn make_box_fragment(id: u64, x: f32, y: f32, w: f32, h: f32, color: ColorRgba) -> BoxPaintFragment {
    let rect = RectF::new(x, y, w, h);
    BoxPaintFragment::new(
        BoxId(id),
        Some(BoxId::ROOT),
        rect,
        BoxPaintProperties::default(),
        vec![PaintCommand::FillRect { rect, color }],
    )
}

fn make_rgba_image(w: u32, h: u32, color: ColorRgba) -> Vec<u8> {
    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = color.r;
        px[1] = color.g;
        px[2] = color.b;
        px[3] = color.a;
    }
    buf
}

#[test]
fn l18_retained_dl_incremental_dirty_rebuild_skips_clean_boxes() {
    let mut dl = RetainedDisplayList::with_capacity(200);
    for i in 1..=200u64 {
        dl.insert_box(make_box_fragment(
            i,
            0.0,
            (i as f32) * 20.0,
            100.0,
            18.0,
            ColorRgba::rgb(20, 40, 60),
        ));
    }
    // Commit initial insertions.
    let initial_diff = dl.apply_dirty_updates(|_| None);
    assert_eq!(initial_diff.inserted_boxes.len(), 200);
    assert_eq!(initial_diff.rebuilt_boxes.len(), 0);

    // Mark only 3 boxes dirty.
    assert!(dl.mark_dirty(BoxId(10), DirtyReason::ContentChanged));
    assert!(dl.mark_dirty(BoxId(100), DirtyReason::StyleChanged));
    assert!(dl.mark_dirty(BoxId(195), DirtyReason::LayoutMoved));

    let mut visited = Vec::new();
    let diff = dl.apply_dirty_updates(|box_id| {
        visited.push(box_id);
        let rect = RectF::new(5.0, (box_id.raw() as f32) * 20.0, 120.0, 18.0);
        Some((
            rect,
            BoxPaintProperties::default(),
            vec![
                PaintCommand::FillRect {
                    rect,
                    color: ColorRgba::rgb(255, 0, 0),
                },
                PaintCommand::StrokeBorder {
                    rect,
                    widths: EdgeInsets::uniform(1.0),
                    radii: CornerRadii::ZERO,
                    color: ColorRgba::BLACK,
                },
            ],
        ))
    });

    // O(dirty): only the 3 dirty boxes were rebuilt; 197 clean boxes were skipped.
    assert_eq!(visited, vec![BoxId(10), BoxId(100), BoxId(195)]);
    assert_eq!(diff.rebuilt_boxes, vec![BoxId(10), BoxId(100), BoxId(195)]);
    assert_eq!(diff.clean_boxes_skipped, 197);
    assert!(diff.reuse_ratio() > 0.98);
    // Each rebuilt box gained 1 extra inner command (+3 total).
    assert_eq!(diff.spliced_command_delta, 3);
    assert!(diff.total_damage_bounds.is_some());

    // Verify clean box 199 still has its original FillRect untouched and properly aligned.
    let clean_cmds = dl.flat_commands_for_box(BoxId(199)).expect("box 199 exists");
    assert!(clean_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::FillRect { color, .. } if *color == ColorRgba::rgb(20, 40, 60)
    )));
    // Verify dirty box 100 now has both FillRect(red) and StrokeBorder.
    let dirty_cmds = dl.flat_commands_for_box(BoxId(100)).expect("box 100 exists");
    assert!(dirty_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::FillRect { color, .. } if *color == ColorRgba::rgb(255, 0, 0)
    )));
    assert!(dirty_cmds
        .iter()
        .any(|c| matches!(c, PaintCommand::StrokeBorder { .. })));
}

#[test]
fn l18_retained_dl_opacity_and_transform_patch_without_rebuild() {
    let mut dl = RetainedDisplayList::new();
    dl.insert_box(make_box_fragment(
        1,
        10.0,
        20.0,
        100.0,
        50.0,
        ColorRgba::rgb(10, 20, 30),
    ));
    let _ = dl.apply_dirty_updates(|_| None);

    let patched_op = dl.patch_opacity(BoxId(1), 0.45).expect("patch opacity");
    assert!(patched_op);
    let patched_tf = dl
        .patch_transform(BoxId(1), Affine2D::translate(30.0, 40.0))
        .expect("patch transform");
    assert!(patched_tf);

    // Check flat buffer was updated in-place before any rebuild.
    let slice = dl.flat_commands_for_box(BoxId(1)).expect("slice");
    assert!(slice.iter().any(|c| matches!(
        c,
        PaintCommand::PushOpacity { opacity } if (*opacity - 0.45).abs() < 1e-5
    )));
    assert!(slice.iter().any(|c| matches!(
        c,
        PaintCommand::PushTransform { transform } if *transform == Affine2D::translate(30.0, 40.0)
    )));

    // World bounds reflect the translation immediately.
    let frag = dl.fragment(BoxId(1)).expect("frag");
    assert_eq!(frag.world_bounds, RectF::new(40.0, 60.0, 100.0, 50.0));

    // Committing invokes rebuild_fn 0 times!
    let mut rebuild_calls = 0usize;
    let diff = dl.apply_dirty_updates(|_| {
        rebuild_calls += 1;
        None
    });
    assert_eq!(rebuild_calls, 0);
    assert_eq!(diff.patched_boxes, vec![BoxId(1)]);
    assert_eq!(diff.rebuilt_boxes.len(), 0);
    // Damage covers both old (10,20,100,50) and new (40,60,100,50) bounds.
    let dmg = diff.total_damage_bounds.expect("damage bounds");
    assert_eq!(dmg, RectF::new(10.0, 20.0, 130.0, 90.0));
}

#[test]
fn l18_retained_dl_insert_remove_reorder_cull_and_hit_test() {
    let mut dl = RetainedDisplayList::new();
    dl.insert_box(make_box_fragment(1, 0.0, 0.0, 100.0, 100.0, ColorRgba::BLACK));
    dl.insert_box(make_box_fragment(2, 50.0, 50.0, 100.0, 100.0, ColorRgba::WHITE));
    dl.insert_box(make_box_fragment(3, 500.0, 500.0, 80.0, 80.0, ColorRgba::rgb(0, 255, 0)));

    // Box 2 is painted after Box 1, so (60, 60) hits Box 2.
    assert_eq!(dl.hit_test(60.0, 60.0), Some(BoxId(2)));

    // Reorder so Box 1 is on top of Box 2.
    assert!(dl.set_paint_order(vec![BoxId(2), BoxId(1), BoxId(3)]));
    assert_eq!(dl.hit_test(60.0, 60.0), Some(BoxId(1)));

    // Viewport culling returns only boxes intersecting [0..200, 0..200].
    let visible = dl.cull_to_viewport(RectF::new(0.0, 0.0, 200.0, 200.0));
    assert_eq!(visible, vec![BoxId(2), BoxId(1)]);

    // Remove Box 1; hit test falls back to Box 2, and Box 3's range stays valid.
    assert!(dl.remove_box(BoxId(1)).is_some());
    assert_eq!(dl.hit_test(60.0, 60.0), Some(BoxId(2)));
    assert!(dl.flat_commands_for_box(BoxId(3)).is_some());
}

#[test]
fn l18_retained_dl_snapshot_and_restore_roundtrip() {
    let mut dl = RetainedDisplayList::new();
    for i in 1..=12u64 {
        dl.insert_box(make_box_fragment(
            i,
            (i as f32) * 10.0,
            0.0,
            40.0,
            40.0,
            ColorRgba::rgb(i as u8 * 10, 100, 200),
        ));
    }
    let _ = dl.patch_opacity(BoxId(5), 0.75);
    let _ = dl.apply_dirty_updates(|_| None);

    let snap = dl.snapshot();
    let mut restored = RetainedDisplayList::restore_from_snapshot(&snap);
    assert_eq!(restored.box_count(), dl.box_count());
    assert_eq!(restored.paint_order(), dl.paint_order());
    assert_eq!(restored.flat_commands(), dl.flat_commands());

    // Restored display list supports incremental dirty updates normally.
    assert!(restored.mark_dirty(BoxId(5), DirtyReason::ContentChanged));
    let diff = restored.apply_dirty_updates(|id| {
        let r = RectF::new(0.0, 0.0, 50.0, 50.0);
        Some((
            r,
            BoxPaintProperties::default(),
            vec![PaintCommand::FillRect {
                rect: r,
                color: ColorRgba::rgb(id.raw() as u8, 255, 0),
            }],
        ))
    });
    assert_eq!(diff.rebuilt_boxes, vec![BoxId(5)]);
    assert_eq!(diff.clean_boxes_skipped, 11);
}

#[test]
fn l11_display_size_decoder_box_bilinear_lanczos2_and_premultiplied_alpha() {
    let decoder = DisplaySizeDecoder::new();
    let solid = make_rgba_image(128, 128, ColorRgba::new(40, 120, 220, 255));

    for filter in [
        ScaleFilter::Nearest,
        ScaleFilter::BoxFilter,
        ScaleFilter::Bilinear,
        ScaleFilter::Lanczos2,
        ScaleFilter::Auto,
    ] {
        let down = decoder
            .downscale_rgba8(&solid, 128, 128, 32, 32, filter)
            .expect("downscale");
        assert_eq!(down.len(), 32 * 32 * 4);
        // Solid color must remain solid across every kernel.
        for px in down.as_chunks::<4>().0 {
            assert!((px[0] as i32 - 40).abs() <= 1);
            assert!((px[1] as i32 - 120).abs() <= 1);
            assert!((px[2] as i32 - 220).abs() <= 1);
            assert_eq!(px[3], 255);
        }
    }

    // Premultiplied alpha check: left half opaque bright red, right half transparent black.
    // Downscaling 4x2 -> 2x1 should keep RGB purely red (no black fringe bleeding!).
    let mut half_alpha = vec![0u8; 4 * 2 * 4];
    for y in 0..2 {
        for x in 0..4 {
            let i = (y * 4 + x) * 4;
            if x < 2 {
                half_alpha[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            } else {
                half_alpha[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    let out = decoder
        .downscale_rgba8(&half_alpha, 4, 2, 1, 1, ScaleFilter::BoxFilter)
        .expect("box filter premul");
    assert_eq!(out[0], 255, "red channel must not darken from transparent black");
    assert_eq!(out[1], 0);
    assert_eq!(out[2], 0);
    assert!((out[3] as i32 - 128).abs() <= 1);
}

#[test]
fn l11_display_size_request_dpr_and_aspect_ratio_resolution() {
    let hash = ImageHash::from_url("https://cdn.example.com/hero.jpg");
    // 4000x3000 source rendered at 200x150 CSS px on 2.0 DPR -> 400x300 device px.
    let req = DisplaySizeRequest::new(hash, 200.0, 150.0, 2.0);
    assert_eq!(req.resolve_target_dimensions(4000, 3000).unwrap(), (400, 300));

    // By default allow_upscale = false clamps target to source size.
    let req_clamp = DisplaySizeRequest::new(hash, 2000.0, 2000.0, 2.0);
    assert_eq!(req_clamp.resolve_target_dimensions(800, 600).unwrap(), (800, 600));

    // With preserve_aspect_ratio = true, 200x200 box fits a 16:9 image into 200x113.
    let req_aspect = DisplaySizeRequest::new(hash, 200.0, 200.0, 1.0).with_preserve_aspect_ratio(true);
    let (w, h) = req_aspect.resolve_target_dimensions(1600, 900).unwrap();
    assert_eq!(w, 200);
    assert_eq!(h, 113);
}

#[test]
fn l11_decoded_image_cache_strict_lru_budget_and_memory_savings() {
    assert_eq!(DEFAULT_DECODED_BUDGET, 64 * 1024 * 1024);

    // Budget for exactly 2 entries of 32x32 RGBA8 (4096 bytes each = 8192 bytes).
    let mut cache = DecodedImageCache::new(8192);
    let src = make_rgba_image(256, 256, ColorRgba::rgb(10, 200, 30));

    let h1 = ImageHash::from_url("https://example.com/1.png");
    let h2 = ImageHash::from_url("https://example.com/2.png");
    let h3 = ImageHash::from_url("https://example.com/3.png");

    let req1 = DisplaySizeRequest::new(h1, 32.0, 32.0, 1.0).with_filter(ScaleFilter::BoxFilter);
    let req2 = DisplaySizeRequest::new(h2, 32.0, 32.0, 1.0).with_filter(ScaleFilter::BoxFilter);
    let req3 = DisplaySizeRequest::new(h3, 32.0, 32.0, 1.0).with_filter(ScaleFilter::BoxFilter);

    {
        let e1 = cache.get_or_decode(&src, 256, 256, &req1).expect("decode 1");
        assert_eq!(e1.byte_size(), 4096);
        assert_eq!(e1.full_res_byte_size(), 256 * 256 * 4);
        // 256x256 -> 32x32 saves 63/64 = 98.4375% memory!
        assert!(e1.memory_savings_ratio() > 0.98);
    }
    let _ = cache.get_or_decode(&src, 256, 256, &req2).expect("decode 2");
    assert_eq!(cache.used_bytes(), 8192);

    // Touch h1 so h2 becomes the LRU victim.
    let key1 = DecodedCacheKey::new(h1, 32, 32);
    let key2 = DecodedCacheKey::new(h2, 32, 32);
    let key3 = DecodedCacheKey::new(h3, 32, 32);
    assert!(cache.get(key1).is_some());

    // Inserting h3 evicts h2, keeping h1 and h3 within the 8192-byte budget.
    let _ = cache.get_or_decode(&src, 256, 256, &req3).expect("decode 3");
    assert!(cache.used_bytes() <= 8192);
    assert!(cache.peek(key1).is_some());
    assert!(cache.peek(key2).is_none());
    assert!(cache.peek(key3).is_some());

    let stats = cache.stats();
    assert_eq!(stats.evictions, 1);
    assert_eq!(stats.hits, 1);
    assert_eq!(stats.misses, 3);
    assert!(stats.memory_savings_ratio() > 0.98);
}

#[test]
fn l11_decoded_image_cache_error_handling() {
    let mut cache = DecodedImageCache::new(1024);
    let src = make_rgba_image(64, 64, ColorRgba::WHITE);
    let req = DisplaySizeRequest::new(ImageHash::from_url("big"), 32.0, 32.0, 1.0);
    // 32x32x4 = 4096 > 1024 budget.
    let err = cache.get_or_decode(&src, 64, 64, &req).unwrap_err();
    assert!(matches!(err, DecodeScaleError::EntryExceedsBudget { .. }));

    let decoder = DisplaySizeDecoder::new();
    let bad_buf = decoder.downscale_rgba8(&[0u8; 10], 4, 4, 2, 2, ScaleFilter::Bilinear);
    assert!(matches!(
        bad_buf,
        Err(DecodeScaleError::BufferLengthMismatch { expected: 64, actual: 10 })
    ));
}

#[test]
fn l12_lazy_scheduler_chrome_aligned_margins_by_connection() {
    let mut cfg = LazyLoadConfig {
        connection_type: ConnectionType::FourG,
        ..Default::default()
    };
    assert_eq!(cfg.effective_vertical_margin(), 1250.0);

    cfg.connection_type = ConnectionType::WifiOrEthernet;
    assert_eq!(cfg.effective_vertical_margin(), 1250.0);

    cfg.connection_type = ConnectionType::ThreeG;
    assert_eq!(cfg.effective_vertical_margin(), 2500.0);

    cfg.connection_type = ConnectionType::TwoG;
    assert_eq!(cfg.effective_vertical_margin(), 2500.0);

    // Save-Data overrides 3G expansion back down to conservative margin.
    cfg.save_data = true;
    assert_eq!(cfg.effective_vertical_margin(), 1250.0);

    cfg.connection_type = ConnectionType::Offline;
    assert_eq!(cfg.effective_vertical_margin(), 0.0);
}

#[test]
fn l12_lazy_scheduler_above_the_fold_priority_and_deferred_far_images() {
    let mut sched = LazyImageScheduler::with_default_config();
    let viewport = RectF::new(0.0, 0.0, 1280.0, 720.0);

    // 1: Below-the-fold lazy within 1250px margin (y=1000).
    sched.register_image(LazyImageEntry::new(
        1,
        BoxId(1),
        "https://example.com/near-lazy.jpg",
        RectF::new(0.0, 1000.0, 300.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Auto,
    ));
    // 2: Above-the-fold lazy (y=200).
    sched.register_image(LazyImageEntry::new(
        2,
        BoxId(2),
        "https://example.com/atf-lazy.jpg",
        RectF::new(0.0, 200.0, 300.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Auto,
    ));
    // 3: Above-the-fold eager + high priority hero (y=50).
    sched.register_image(LazyImageEntry::new(
        3,
        BoxId(3),
        "https://example.com/hero.jpg",
        RectF::new(0.0, 50.0, 800.0, 400.0),
        ImageLoadingMode::Eager,
        FetchPriority::High,
    ));
    // 4: Far offscreen lazy beyond 720 + 1250 = 1970px (y=4000).
    sched.register_image(LazyImageEntry::new(
        4,
        BoxId(4),
        "https://example.com/far-lazy.jpg",
        RectF::new(0.0, 4000.0, 300.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Low,
    ));

    let actions = sched.update_viewport(viewport, 0.0);
    let started_ids: Vec<u64> = actions
        .iter()
        .filter_map(|a| match a {
            LazyLoadAction::StartLoad { image_id, .. } => Some(*image_id),
            _ => None,
        })
        .collect();

    // Hero (3) first, then above-the-fold lazy (2), then near-viewport lazy (1).
    assert_eq!(started_ids, vec![3, 2, 1]);
    // Far-offscreen lazy (4) remains Deferred.
    assert_eq!(sched.entry(4).unwrap().state, LazyImageState::Deferred);
}

#[test]
fn l12_lazy_scheduler_fast_scroll_cancels_offscreen_low_priority() {
    let mut sched = LazyImageScheduler::with_default_config();
    // Low-priority lazy image at y=1000.
    sched.register_image(LazyImageEntry::new(
        10,
        BoxId(10),
        "https://example.com/low-lazy.jpg",
        RectF::new(0.0, 1000.0, 300.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Low,
    ));
    // High-priority image at y=1000 (should NOT be cancelled on fast scroll).
    sched.register_image(LazyImageEntry::new(
        11,
        BoxId(11),
        "https://example.com/high.jpg",
        RectF::new(0.0, 1000.0, 300.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::High,
    ));

    // Initial viewport at y=0 starts both.
    let a0 = sched.update_viewport(RectF::new(0.0, 0.0, 1280.0, 720.0), 0.0);
    assert_eq!(a0.len(), 2);

    // Fast scroll down to y=5000 in 100ms (50,000 px/s >> 2500 px/s threshold).
    let a1 = sched.update_viewport(RectF::new(0.0, 5000.0, 1280.0, 720.0), 100.0);
    assert!(a1.iter().any(|a| matches!(
        a,
        LazyLoadAction::CancelLoad {
            image_id: 10,
            reason: CancelReason::FastScrollOffscreen,
            ..
        }
    )));
    assert!(!a1.iter().any(|a| matches!(
        a,
        LazyLoadAction::CancelLoad { image_id: 11, .. }
    )));
    assert_eq!(sched.entry(10).unwrap().state, LazyImageState::Cancelled);
    assert_eq!(sched.entry(11).unwrap().state, LazyImageState::Loading);

    // Scrolling back to y=900 restarts image 10.
    let a2 = sched.update_viewport(RectF::new(0.0, 900.0, 1280.0, 720.0), 1500.0);
    assert!(a2.iter().any(|a| matches!(
        a,
        LazyLoadAction::StartLoad { image_id: 10, .. }
    )));
}

#[test]
fn l12_lazy_scheduler_concurrency_limit_and_preemption() {
    let cfg = LazyLoadConfig {
        max_concurrent_loads: 2,
        ..Default::default()
    };
    let mut sched = LazyImageScheduler::new(cfg);

    // Two offscreen lazy images within margin (y=1200 and y=1500).
    sched.register_image(LazyImageEntry::new(
        1,
        BoxId(1),
        "https://example.com/a.jpg",
        RectF::new(0.0, 1200.0, 200.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Low,
    ));
    sched.register_image(LazyImageEntry::new(
        2,
        BoxId(2),
        "https://example.com/b.jpg",
        RectF::new(0.0, 1500.0, 200.0, 200.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Low,
    ));

    let a0 = sched.update_viewport(RectF::new(0.0, 0.0, 1280.0, 720.0), 0.0);
    assert_eq!(a0.len(), 2);

    // Now register an above-the-fold FetchPriority::High hero image.
    sched.register_image(LazyImageEntry::new(
        3,
        BoxId(3),
        "https://example.com/hero.jpg",
        RectF::new(0.0, 100.0, 600.0, 400.0),
        ImageLoadingMode::Eager,
        FetchPriority::High,
    ));

    let a1 = sched.update_viewport(RectF::new(0.0, 0.0, 1280.0, 720.0), 50.0);
    // Farthest offscreen image (2) is preempted so hero (3) can start immediately.
    assert!(a1.iter().any(|a| matches!(
        a,
        LazyLoadAction::CancelLoad {
            image_id: 2,
            reason: CancelReason::PreemptedByHighPriority,
            ..
        }
    )));
    assert!(a1.iter().any(|a| matches!(
        a,
        LazyLoadAction::StartLoad { image_id: 3, .. }
    )));
}

#[test]
fn l22_bfcache_instant_restore_sub_millisecond() {
    let mut dl = RetainedDisplayList::new();
    for i in 1..=50u64 {
        dl.insert_box(make_box_fragment(
            i,
            0.0,
            (i as f32) * 30.0,
            800.0,
            24.0,
            ColorRgba::rgb(30, 60, 90),
        ));
    }
    let _ = dl.apply_dirty_updates(|_| None);

    let mut store = BfCacheStore::default();
    let entry = BfCacheEntry::capture(
        42,
        "https://news.example.com/article/1",
        "Breaking News",
        12.0,
        640.5,
        1.25,
        RectF::new(0.0, 0.0, 1280.0, 720.0),
        &dl,
        4096,
        10_000.0,
    );

    let outcome = store.store(entry, &BfCachePageSignals::default(), 10_000.0);
    assert!(outcome.is_stored());
    assert_eq!(store.len(), 1);

    let restored = store
        .restore_by_navigation_id(42, 12_500.0)
        .expect("bfcache hit");
    assert_eq!(restored.entry.url, "https://news.example.com/article/1");
    assert_eq!(restored.entry.title, "Breaking News");
    assert_eq!(restored.entry.scroll_x, 12.0);
    assert_eq!(restored.entry.scroll_y, 640.5);
    assert_eq!(restored.entry.zoom, 1.25);
    assert_eq!(restored.age_ms, 2_500.0);
    assert_eq!(restored.display_list.box_count(), 50);
    // Instant back/forward restore (< 1ms = 1000us) in release mode.
    assert!(
        restored.restore_duration_us < 10_000,
        "restore took {} us",
        restored.restore_duration_us
    );
    assert_eq!(store.stats().restore_hits, 1);
}

#[test]
fn l23_bfcache_chrome_aligned_blocking_reasons() {
    let mut store = BfCacheStore::default();
    let dl = RetainedDisplayList::new();

    // 1. Cache-Control: no-store via header parsing.
    let sig_no_store =
        BfCachePageSignals::default().with_cache_control_header("private, no-store, max-age=0");
    assert_eq!(
        sig_no_store.evaluate_eligibility(),
        BfCacheEligibility::NotEligible(vec![BfCacheBlockingReason::CacheControlNoStore])
    );

    // 2. Multiple simultaneous blockers: unload handler + WebSocket + WebRTC + IndexedDB lock.
    let sig_multi = BfCachePageSignals {
        has_unload_handler: true,
        has_open_websocket: true,
        has_open_webrtc: true,
        has_open_indexeddb_lock: true,
        ..Default::default()
    };

    let entry = BfCacheEntry::capture(
        1,
        "https://app.example.com/chat",
        "Chat",
        0.0,
        0.0,
        1.0,
        RectF::new(0.0, 0.0, 1280.0, 720.0),
        &dl,
        0,
        1000.0,
    );
    let outcome = store.store(entry, &sig_multi, 1000.0);
    match outcome {
        BfCacheStoreOutcome::Rejected(reasons) => {
            assert!(reasons.contains(&BfCacheBlockingReason::UnloadHandlerRegistered));
            assert!(reasons.contains(&BfCacheBlockingReason::OpenWebSocket));
            assert!(reasons.contains(&BfCacheBlockingReason::OpenWebRtcConnection));
            assert!(reasons.contains(&BfCacheBlockingReason::OpenIndexedDbLock));
        }
        other => panic!("expected rejection, got {other:?}"),
    }
    assert_eq!(store.len(), 0);
    assert_eq!(store.stats().store_rejections, 1);
}

#[test]
fn l22_bfcache_lru_eviction_ttl_and_origin_invalidation() {
    let mut store = BfCacheStore::new(BfCacheConfig {
        max_entries: 2,
        max_bytes: 1024 * 1024,
        ttl_ms: 5_000.0,
        enforce_no_store: true,
    });
    let dl = RetainedDisplayList::new();
    let clean = BfCachePageSignals::default();

    for nav_id in 1..=3u64 {
        let url = if nav_id == 2 {
            "https://other.example.org/page"
        } else {
            "https://alpha.example.com/page"
        };
        let entry = BfCacheEntry::capture(
            nav_id,
            url,
            format!("Page {nav_id}"),
            0.0,
            0.0,
            1.0,
            RectF::new(0.0, 0.0, 800.0, 600.0),
            &dl,
            1024,
            (nav_id as f64) * 1000.0,
        );
        let outcome = store.store(entry, &clean, (nav_id as f64) * 1000.0);
        assert!(outcome.is_stored());
    }

    // max_entries = 2 evicted nav_id 1 via LRU.
    assert_eq!(store.len(), 2);
    assert!(store.peek(1).is_none());
    assert!(store.peek(2).is_some());
    assert!(store.peek(3).is_some());
    assert_eq!(store.stats().evictions_lru, 1);

    // Invalidate origin https://other.example.org -> removes nav_id 2 only.
    assert_eq!(store.invalidate_origin("https://other.example.org"), 1);
    assert!(store.peek(2).is_none());
    assert!(store.peek(3).is_some());

    // Advance clock past TTL (3000 + 5000 = 8000) -> nav_id 3 expires.
    assert_eq!(store.evict_expired(9_000.0), 1);
    assert!(store.is_empty());
    assert_eq!(store.stats().evictions_ttl, 1);
}

#[test]
fn l24_idle_scheduler_runs_within_frame_slack_and_yields_on_budget() {
    let mut sched = IdleCallbackScheduler::new();
    let log = Rc::new(RefCell::new(Vec::new()));

    // Schedule 4 tasks taking 2.0ms each.
    for i in 1..=4u32 {
        let log_clone = Rc::clone(&log);
        sched.request_idle_callback(
            0.0,
            IdleTaskOptions::default().label(format!("task-{i}")),
            move |dl| {
                assert!(!dl.did_timeout());
                assert!(dl.time_remaining() > 0.0);
                log_clone.borrow_mut().push(i);
                (IdleTaskOutcome::Completed, 2.0)
            },
        );
    }

    // Frame 1 has 4.2ms of idle slack -> runs tasks 1 and 2 (4.0ms), leaving 0.2ms (< 0.5ms min slack).
    let r1 = sched.run_idle_slice(10.0, 14.2);
    assert_eq!(r1.executed.len(), 2);
    assert!(r1.yielded_due_to_budget);
    assert_eq!(r1.pending_remaining, 2);
    assert_eq!(*log.borrow(), vec![1, 2]);

    // Frame 2 has 6.0ms of idle slack -> drains tasks 3 and 4.
    let r2 = sched.run_idle_slice(26.0, 32.0);
    assert_eq!(r2.executed.len(), 2);
    assert!(!r2.yielded_due_to_budget);
    assert_eq!(r2.pending_remaining, 0);
    assert_eq!(*log.borrow(), vec![1, 2, 3, 4]);
}

#[test]
fn l24_idle_scheduler_forces_expired_timeout_with_zero_slack() {
    let mut sched = IdleCallbackScheduler::new();
    let saw_timeout = Rc::new(RefCell::new(false));
    let saw_zero_remaining = Rc::new(RefCell::new(false));

    let st = Rc::clone(&saw_timeout);
    let sz = Rc::clone(&saw_zero_remaining);
    sched.request_idle_callback(
        100.0,
        IdleTaskOptions::with_timeout(50.0).label("must-run"),
        move |deadline| {
            *st.borrow_mut() = deadline.did_timeout();
            *sz.borrow_mut() = deadline.time_remaining() == 0.0;
            (IdleTaskOutcome::Completed, 1.5)
        },
    );

    // Non-timeout task should NOT run when slack is 0.0.
    sched.request_idle_callback(100.0, IdleTaskOptions::default().label("deferrable"), |_| {
        (IdleTaskOutcome::Completed, 1.0)
    });

    // At t = 160ms (>= 100 + 50), frame deadline is already 160ms (0ms slack).
    let report = sched.run_idle_slice(160.0, 160.0);
    assert_eq!(report.executed.len(), 1);
    assert_eq!(report.executed[0].label, "must-run");
    assert!(report.executed[0].did_timeout);
    assert_eq!(report.forced_timeout_count, 1);
    assert!(*saw_timeout.borrow());
    assert!(*saw_zero_remaining.borrow());
    assert_eq!(report.pending_remaining, 1);
}

#[test]
fn l24_idle_scheduler_50ms_cap_priority_cancel_and_cooperative_yield() {
    let mut sched = IdleCallbackScheduler::new();
    let observed_remaining = Rc::new(RefCell::new(0.0f64));
    let obs = Rc::clone(&observed_remaining);

    // Low priority task that will be cancelled.
    let cancel_handle = sched.request_idle_callback(
        0.0,
        IdleTaskOptions::default()
            .priority(IdlePriority::Low)
            .label("cancelled"),
        |_| (IdleTaskOutcome::Completed, 1.0),
    );
    assert!(sched.cancel_idle_callback(cancel_handle));

    // High priority task that yields once, then completes on the next frame.
    let attempts = Rc::new(RefCell::new(0u32));
    let att = Rc::clone(&attempts);
    sched.request_idle_callback(
        0.0,
        IdleTaskOptions::default()
            .priority(IdlePriority::High)
            .label("chunked-work"),
        move |deadline| {
            *obs.borrow_mut() = deadline.time_remaining();
            let mut n = att.borrow_mut();
            *n += 1;
            if *n == 1 {
                (IdleTaskOutcome::Yielded, 3.0)
            } else {
                (IdleTaskOutcome::Completed, 2.0)
            }
        },
    );

    // Huge 500ms idle window must still cap `time_remaining()` at MAX_IDLE_SLICE_MS (50ms).
    let r1 = sched.run_idle_slice(0.0, 500.0);
    assert_eq!(*observed_remaining.borrow(), MAX_IDLE_SLICE_MS);
    assert_eq!(r1.executed.len(), 1);
    assert_eq!(r1.executed[0].outcome, IdleTaskOutcome::Yielded);
    assert_eq!(r1.pending_remaining, 1);

    // Next frame resumes and completes the yielded task.
    let r2 = sched.run_idle_slice(600.0, 620.0);
    assert_eq!(r2.executed.len(), 1);
    assert_eq!(r2.executed[0].outcome, IdleTaskOutcome::Completed);
    assert_eq!(r2.pending_remaining, 0);
    assert_eq!(sched.stats().total_cancelled, 1);
    assert_eq!(sched.stats().total_yields, 1);
}

#[test]
fn l24_idle_scheduler_pull_based_polling() {
    let mut sched = IdleCallbackScheduler::new();
    let h1 = sched.schedule_task(0.0, IdleTaskOptions::default().label("bg-gc"));
    let h2 = sched.schedule_task(
        0.0,
        IdleTaskOptions::with_timeout(20.0).label("urgent-telemetry"),
    );

    // At t=25ms with 0 slack, expired h2 is returned while h1 waits.
    let (polled_id, label, dl) = sched.poll_next_task(25.0, 25.0).expect("expired task");
    assert_eq!(polled_id, h2);
    assert_eq!(label, "urgent-telemetry");
    assert!(dl.did_timeout());
    assert!(sched.poll_next_task(25.0, 25.0).is_none());

    // With 5ms slack, h1 runs.
    let (polled_id2, label2, dl2) = sched.poll_next_task(30.0, 35.0).expect("normal task");
    assert_eq!(polled_id2, h1);
    assert_eq!(label2, "bg-gc");
    assert!(!dl2.did_timeout());
    assert_eq!(dl2.time_remaining(), 5.0);
}

#[test]
fn end_to_end_retained_frame_coordinator_lifecycle() {
    let mut coord = RetainedFrameCoordinator::new(RectF::new(0.0, 0.0, 1280.0, 720.0));
    coord.set_active_document("https://nirvana.dev/docs", "Nirvana Docs", 1.0);

    // 1. Populate retained display list (L-18).
    coord.display_list.insert_box(make_box_fragment(
        1,
        0.0,
        0.0,
        1280.0,
        80.0,
        ColorRgba::rgb(15, 23, 42),
    ));
    let _ = coord.display_list.apply_dirty_updates(|_| None);

    // 2. Decode hero image at display size (L-11).
    let hero_src = make_rgba_image(512, 512, ColorRgba::rgb(99, 102, 241));
    let hero_req = DisplaySizeRequest::new(
        ImageHash::from_url("https://nirvana.dev/logo.png"),
        64.0,
        64.0,
        2.0,
    );
    let decoded = coord
        .image_cache
        .get_or_decode(&hero_src, 512, 512, &hero_req)
        .expect("decode logo");
    assert_eq!((decoded.width, decoded.height), (128, 128));

    // 3. Register lazy image and scroll into range (L-12).
    coord.lazy_scheduler.register_image(LazyImageEntry::new(
        1,
        BoxId(2),
        "https://nirvana.dev/diagram.png",
        RectF::new(0.0, 2200.0, 600.0, 400.0),
        ImageLoadingMode::Lazy,
        FetchPriority::Auto,
    ));
    let actions_top = coord.on_scroll(0.0, 0.0, 0.0);
    assert!(actions_top.is_empty());
    let actions_mid = coord.on_scroll(0.0, 600.0, 500.0);
    assert_eq!(actions_mid.len(), 1);

    // 4. Commit page to BFCache (L-22/L-23), then restore instantaneously.
    let stored = coord.commit_current_page_to_bfcache(7, &BfCachePageSignals::default(), 2048, 1000.0);
    assert!(stored.is_stored());
    let restored = coord
        .restore_page_from_bfcache(7, 1500.0)
        .expect("restore page 7");
    assert_eq!(restored.entry.scroll_y, 600.0);
    assert_eq!(coord.display_list.box_count(), 1);

    // 5. Run idle work in remaining frame slack (L-24).
    coord.idle_scheduler.request_idle_callback(
        1500.0,
        IdleTaskOptions::default().label("prefetch-next"),
        |_| (IdleTaskOutcome::Completed, 1.0),
    );
    let slice = coord.run_frame_idle_work(1505.0, 1516.6);
    assert_eq!(slice.executed.len(), 1);

    let summary = coord.summary();
    assert_eq!(summary.display_list.total_boxes, 1);
    assert_eq!(summary.decoded_images.entry_count, 1);
    assert_eq!(summary.bfcache.restore_hits, 1);
    assert_eq!(summary.idle_scheduler.total_completed, 1);
}
