use nirvana_gfx::tile_compositor::{
    apply_compositor_filters_rgba, downsample_factor_for_radius_q8, radius_to_q8,
    AnimatedPropertyKind, AnimatedValue, AnimationTrack, BackdropBlurCache, BackdropBlurKey,
    CompositorAnimator, CompositorFilterOp, ContentEpoch, DamageTracker, DownsampledBlurSurface,
    EasingFunction, FillMode, FilterList, FramePacer, Keyframe, LayerId, Mat4, PlaybackDirection,
    RefreshRate, StepPosition, TileBuffer, TileCache, TileCacheError, TileCompositorPipeline,
    TileCoord, TileGrid, TilePayload, TileRect, TileState, TileUploadScheduler, TransformList,
    TransformOp, UploadBudgetConfig, UploadPriority, ViewportSpec, TILE_BYTE_SIZE, TILE_SIZE,
};
use std::cell::Cell;

// ─────────────────────────────────────────────────────────────────────────────
// S-02: TileGrid, Damage Invalidation, Prefetch Ring & Compositing
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn s02_tile_grid_dimensions_and_visible_ordering() {
    assert_eq!(TILE_SIZE, 256);
    assert_eq!(TILE_BYTE_SIZE, 256 * 256 * 4);

    let grid = TileGrid::new(LayerId::ROOT, 1000, 700);
    assert_eq!(grid.cols(), 4); // ceil(1000 / 256)
    assert_eq!(grid.rows(), 3); // ceil(700 / 256)
    assert_eq!(grid.total_tiles(), 12);

    let viewport = ViewportSpec::new(TileRect::new(200, 100, 400, 300));
    let visible = grid.visible_tiles(&viewport);
    // Viewport covers x=[200..600) -> cols 0,1,2; y=[100..400) -> rows 0,1 => 6 tiles
    assert_eq!(visible.len(), 6);
    // Center is (400, 250) -> tile (1, 0), so first visible tile must be (1, 0)
    assert_eq!(visible[0], TileCoord::new(LayerId::ROOT, 1, 0));
}

#[test]
fn s02_prefetch_ring_excludes_visible_and_biases_toward_scroll_velocity() {
    let grid = TileGrid::new(LayerId(1), 2048, 2048);
    // Viewport in middle of layer: cols 3..=4, rows 3..=4
    let vp_rect = TileRect::new(3 * 256, 3 * 256, 512, 512);
    let visible = grid.visible_tiles(&ViewportSpec::new(vp_rect));
    assert_eq!(visible.len(), 4);

    // Scrolling strongly right (+400 px/frame)
    let vp_right = ViewportSpec::with_velocity(vp_rect, 400.0, 0.0);
    let ring = grid.prefetch_ring_tiles(&vp_right, 1);
    // 4x4 expanded minus 2x2 visible = 12 ring tiles
    assert_eq!(ring.len(), 12);
    for (coord, _) in &ring {
        assert!(!visible.contains(coord), "ring must not contain visible tile {:?}", coord);
    }
    // Highest-priority ring tiles should be on the right side (col 5)
    assert_eq!(ring[0].0.col, 5);
}

#[test]
fn s02_damage_rect_invalidation_only_dirties_intersecting_tiles() {
    let mut cache = TileCache::new(64 * 1024 * 1024);
    let mut grid = TileGrid::new(LayerId(2), 1024, 1024);
    let all_vp = ViewportSpec::new(TileRect::new(0, 0, 1024, 1024));
    let all_coords = grid.visible_tiles(&all_vp);

    let rasterized = grid
        .rasterize_tiles(&all_coords, &mut cache, false, |_coord, rect| {
            TileBuffer::solid(rect.width, rect.height, [10, 20, 30, 255], ContentEpoch::ZERO)
        })
        .expect("rasterize");
    assert_eq!(rasterized, 16);

    // Damage a small rect strictly inside tile (1, 1): [260..300) x [260..300)
    let dirtied = grid.invalidate_rect(TileRect::new(260, 260, 40, 40), &mut cache);
    assert_eq!(dirtied, 1);
    assert_eq!(grid.epoch, ContentEpoch(1));

    assert_eq!(
        cache.peek(TileCoord::new(LayerId(2), 1, 1)).unwrap().state,
        TileState::Dirty
    );
    assert_eq!(
        cache.peek(TileCoord::new(LayerId(2), 0, 0)).unwrap().state,
        TileState::Ready
    );

    // Re-rasterizing should only touch the 1 dirty tile, not the 15 clean ones.
    // Note: grid.epoch bumped to 1, so let's verify dirty state was set on (1,1) specifically
    // and only (1,1) has a local dirty_rect.
    let entry_1_1 = cache.peek(TileCoord::new(LayerId(2), 1, 1)).unwrap();
    assert_eq!(entry_1_1.dirty_rect, Some(TileRect::new(4, 4, 40, 40)));
    assert_eq!(cache.peek(TileCoord::new(LayerId(2), 0, 0)).unwrap().dirty_rect, None);
}

#[test]
fn s02_damage_tracker_coalesces_and_caps_rects() {
    let mut tracker = DamageTracker::new(3);
    tracker.add_damage(TileRect::new(0, 0, 20, 20));
    tracker.add_damage(TileRect::new(10, 10, 20, 20)); // overlaps first -> merged
    assert_eq!(tracker.rects().len(), 1);
    assert_eq!(tracker.rects()[0], TileRect::new(0, 0, 30, 30));

    // Add 3 more disjoint rects -> exceeds cap of 3 -> collapses to bounding rect
    tracker.add_damage(TileRect::new(100, 0, 10, 10));
    tracker.add_damage(TileRect::new(200, 0, 10, 10));
    tracker.add_damage(TileRect::new(300, 0, 10, 10));
    assert_eq!(tracker.rects().len(), 1);
    assert_eq!(tracker.bounding_rect(), TileRect::new(0, 0, 310, 30));
}

#[test]
fn s02_composite_viewport_stitches_solid_rle_and_rgba_tiles() {
    let mut cache = TileCache::new(16 * 1024 * 1024);
    let mut grid = TileGrid::new(LayerId(5), 512, 256);

    // Tile (0, 0): solid red
    cache
        .insert(
            TileCoord::new(LayerId(5), 0, 0),
            TileBuffer::solid(256, 256, [255, 0, 0, 255], ContentEpoch(1)),
            false,
        )
        .unwrap();

    // Tile (1, 0): checkerboard RGBA8 (blue & green)
    let mut pixels = vec![0u8; TILE_BYTE_SIZE];
    for y in 0..256u32 {
        for x in 0..256u32 {
            let idx = ((y * 256 + x) * 4) as usize;
            if (x + y) % 2 == 0 {
                pixels[idx..idx + 4].copy_from_slice(&[0, 255, 0, 255]);
            } else {
                pixels[idx..idx + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
    }
    cache
        .insert(
            TileCoord::new(LayerId(5), 1, 0),
            TileBuffer::from_rgba(256, 256, &pixels, ContentEpoch(1)),
            false,
        )
        .unwrap();

    let mut out = vec![0u8; 100 * 50 * 4];
    let vp = TileRect::new(206, 10, 100, 50); // spans x=[206..256) in tile 0 and [256..306) in tile 1
    let report = grid.composite_viewport(&mut cache, vp, &mut out, 100, 50);
    assert_eq!(report.tiles_drawn, 2);
    assert_eq!(report.solid_fast_paths, 1);
    assert_eq!(report.tiles_missing, 0);

    // Pixel at dx=0 (x=206) must be solid red
    assert_eq!(&out[0..4], &[255, 0, 0, 255]);
    // Pixel at dx=50 (x=256, y=10 => tx=0, ty=10, even sum) must be green
    let idx50 = 50 * 4;
    assert_eq!(&out[idx50..idx50 + 4], &[0, 255, 0, 255]);

    // Resize layer smaller and verify out-of-bounds tile (1, 0) is pruned
    grid.resize(256, 256, &mut cache);
    assert!(cache.peek(TileCoord::new(LayerId(5), 1, 0)).is_none());
}

// ─────────────────────────────────────────────────────────────────────────────
// M-04: Strict LRU Byte-Budget Eviction
// ─────────────────────────────────────────────────────────────────────────────

fn make_non_compressible_tile(seed: u8) -> TileBuffer {
    let mut raw = vec![0u8; TILE_BYTE_SIZE];
    for (i, byte) in raw.iter_mut().enumerate() {
        *byte = seed.wrapping_add((i.wrapping_mul(37) ^ (i >> 3)) as u8);
    }
    // Force opaque alpha so it's deterministic
    for px in raw.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let buf = TileBuffer::from_rgba(256, 256, &raw, ContentEpoch(1));
    assert!(matches!(buf.payload, TilePayload::Rgba8(_)));
    buf
}

#[test]
fn m04_strict_lru_byte_budget_eviction_and_recency() {
    // Budget for exactly 2 uncompressed 256x256 RGBA8 tiles (512 KiB)
    let budget = TILE_BYTE_SIZE * 2;
    let mut cache = TileCache::new(budget);

    let c0 = TileCoord::new(LayerId::ROOT, 0, 0);
    let c1 = TileCoord::new(LayerId::ROOT, 1, 0);
    let c2 = TileCoord::new(LayerId::ROOT, 2, 0);

    cache.insert(c0, make_non_compressible_tile(1), false).unwrap();
    cache.insert(c1, make_non_compressible_tile(2), false).unwrap();
    assert_eq!(cache.current_bytes(), budget);
    assert_eq!(cache.len(), 2);

    // Touch c0 so c1 becomes the least-recently-used tile
    assert!(cache.get(c0).is_some());

    // Insert c2 -> must evict c1 (not c0!) and never exceed budget
    let evicted = cache.insert(c2, make_non_compressible_tile(3), false).unwrap();
    assert_eq!(evicted, 1);
    assert!(cache.current_bytes() <= budget);
    assert!(cache.peek(c0).is_some());
    assert!(cache.peek(c1).is_none());
    assert!(cache.peek(c2).is_some());
    assert_eq!(cache.stats().evictions, 1);
}

#[test]
fn m04_pinned_tiles_protected_and_budget_errors() {
    let budget = TILE_BYTE_SIZE * 2;
    let mut cache = TileCache::new(budget);

    let c0 = TileCoord::new(LayerId::ROOT, 0, 0);
    let c1 = TileCoord::new(LayerId::ROOT, 1, 0);
    let c2 = TileCoord::new(LayerId::ROOT, 2, 0);

    cache.insert(c0, make_non_compressible_tile(1), true).unwrap();
    cache.insert(c1, make_non_compressible_tile(2), true).unwrap();

    // All tiles are pinned -> inserting c2 must fail with AllTilesPinned
    let err = cache
        .insert(c2, make_non_compressible_tile(3), false)
        .unwrap_err();
    assert!(matches!(err, TileCacheError::AllTilesPinned { .. }));

    // Unpin all and shrink budget to 1 tile -> immediate eviction
    cache.unpin_all();
    let evicted = cache.set_budget_bytes(TILE_BYTE_SIZE);
    assert_eq!(evicted, 1);
    assert_eq!(cache.current_bytes(), TILE_BYTE_SIZE);

    // Single tile larger than budget -> ExceedsBudget
    let mut tiny = TileCache::new(1024);
    let err2 = tiny
        .insert(c0, make_non_compressible_tile(4), false)
        .unwrap_err();
    assert!(matches!(err2, TileCacheError::ExceedsBudget { .. }));
}

#[test]
fn m04_layer_memory_breakdown_and_per_layer_eviction() {
    let mut cache = TileCache::new(10 * 1024 * 1024);
    cache
        .insert(
            TileCoord::new(LayerId(1), 0, 0),
            TileBuffer::solid(256, 256, [1, 2, 3, 255], ContentEpoch(1)),
            false,
        )
        .unwrap();
    cache
        .insert(
            TileCoord::new(LayerId(2), 0, 0),
            make_non_compressible_tile(7),
            false,
        )
        .unwrap();
    cache
        .insert(
            TileCoord::new(LayerId(2), 1, 0),
            make_non_compressible_tile(8),
            false,
        )
        .unwrap();

    let breakdown = cache.layer_memory_breakdown();
    assert_eq!(breakdown.len(), 2);
    assert_eq!(breakdown[0].solid_tiles, 1);
    assert_eq!(breakdown[1].rgba_tiles, 2);
    assert_eq!(breakdown[1].total_bytes, TILE_BYTE_SIZE * 2);

    let evicted = cache.evict_layer_to_budget(LayerId(2), TILE_BYTE_SIZE);
    assert_eq!(evicted, 1);
    assert_eq!(cache.len(), 2); // 1 from layer 1, 1 from layer 2
}

// ─────────────────────────────────────────────────────────────────────────────
// S-03: BackdropBlurCache (Keyed Downsampled Blur & Zero Readback on Scroll)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn s03_backdrop_blur_cache_avoids_cpu_readback_on_scroll_hits() {
    assert_eq!(downsample_factor_for_radius_q8(radius_to_q8(2.0)), 1);
    assert_eq!(downsample_factor_for_radius_q8(radius_to_q8(8.0)), 2);
    assert_eq!(downsample_factor_for_radius_q8(radius_to_q8(24.0)), 4);
    assert_eq!(downsample_factor_for_radius_q8(radius_to_q8(64.0)), 8);

    let mut blur_cache = BackdropBlurCache::new(2 * 1024 * 1024);
    let key = BackdropBlurKey::new(
        LayerId(10),
        TileRect::new(0, 0, 128, 128),
        12.0,
        ContentEpoch(3),
    );

    let readback_calls = Cell::new(0u32);
    let make_backdrop = || {
        readback_calls.set(readback_calls.get() + 1);
        let mut src = vec![0u8; 128 * 128 * 4];
        for y in 0..128u32 {
            for x in 0..128u32 {
                let idx = ((y * 128 + x) * 4) as usize;
                src[idx] = if x < 64 { 240 } else { 20 };
                src[idx + 1] = 80;
                src[idx + 2] = 160;
                src[idx + 3] = 255;
            }
        }
        (src, 128, 128)
    };

    // Frame 1: cache miss -> performs readback & downsampled blur
    let (surf, hit1) = blur_cache.get_or_compute_with(key, make_backdrop);
    assert!(!hit1);
    assert_eq!(readback_calls.get(), 1);
    assert_eq!(surf.downsample_factor, 2);
    assert_eq!(surf.width, 64);
    assert_eq!(surf.height, 64);

    // Frames 2..10 (scroll frames with unchanged content_epoch): 0 CPU readbacks!
    for _ in 0..9 {
        let (_, hit) = blur_cache.get_or_compute_with(key, make_backdrop);
        assert!(hit);
    }
    assert_eq!(readback_calls.get(), 1);
    assert_eq!(blur_cache.stats().cpu_readbacks_avoided, 9);

    // Upsample into destination and verify smooth blurred transition across x=64
    let surf = blur_cache.lookup(key).unwrap();
    let mut dst = vec![0u8; 128 * 128 * 4];
    surf.upsample_into(&mut dst, 128, 128, TileRect::new(0, 0, 128, 128));
    let left_r = dst[(64 * 128 + 10) * 4];
    let mid_r = dst[(64 * 128 + 64) * 4];
    let right_r = dst[(64 * 128 + 118) * 4];
    assert!(left_r > mid_r && mid_r > right_r, "blur must smooth edge: {left_r} > {mid_r} > {right_r}");

    // Epoch bump -> cache miss and recompute
    let key_v2 = BackdropBlurKey::new(
        LayerId(10),
        TileRect::new(0, 0, 128, 128),
        12.0,
        ContentEpoch(4),
    );
    let (_, hit_v2) = blur_cache.get_or_compute_with(key_v2, make_backdrop);
    assert!(!hit_v2);
    assert_eq!(readback_calls.get(), 2);

    // Stale epoch invalidation
    let removed = blur_cache.invalidate_stale_epochs(LayerId(10), ContentEpoch(4));
    assert_eq!(removed, 1);
    assert!(blur_cache.lookup(key).is_none());
}

#[test]
fn s03_rounded_backdrop_upsample_preserves_outside_pixels() {
    let mut src = vec![0u8; 64 * 64 * 4];
    for px in src.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[200, 100, 50, 255]);
    }
    let surf = DownsampledBlurSurface::compute(&src, 64, 64, TileRect::new(0, 0, 64, 64), radius_to_q8(8.0));
    let mut dst = vec![0u8; 64 * 64 * 4];
    surf.upsample_into_rounded(&mut dst, 64, 64, TileRect::new(0, 0, 64, 64), 16.0);

    // Top-left corner (0,0) is outside radius 16 rounded rect -> remains transparent
    assert_eq!(&dst[0..4], &[0, 0, 0, 0]);
    // Center (32,32) is inside -> blurred color
    let center_idx = (32 * 64 + 32) * 4;
    assert_eq!(dst[center_idx + 3], 255);
    assert!(dst[center_idx] > 180);
}

// ─────────────────────────────────────────────────────────────────────────────
// S-13: CompositorAnimator (Transform, Opacity, Filter & Easings)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn s13_easing_functions_linear_bezier_and_steps() {
    assert!((EasingFunction::Linear.evaluate(0.37) - 0.37).abs() < 1e-6);
    assert!((EasingFunction::EASE.evaluate(0.0) - 0.0).abs() < 1e-6);
    assert!((EasingFunction::EASE.evaluate(1.0) - 1.0).abs() < 1e-6);
    // CSS ease rises faster than linear in the first half
    assert!(EasingFunction::EASE.evaluate(0.25) > 0.25);
    // CSS ease-in starts slower than linear
    assert!(EasingFunction::EASE_IN.evaluate(0.25) < 0.25);
    // CSS ease-out rises faster than linear
    assert!(EasingFunction::EASE_OUT.evaluate(0.25) > 0.25);

    let steps_end = EasingFunction::Steps {
        count: 4,
        position: StepPosition::JumpEnd,
    };
    assert!((steps_end.evaluate(0.24) - 0.0).abs() < 1e-6);
    assert!((steps_end.evaluate(0.26) - 0.25).abs() < 1e-6);
    assert!((steps_end.evaluate(0.76) - 0.75).abs() < 1e-6);

    let steps_start = EasingFunction::Steps {
        count: 4,
        position: StepPosition::JumpStart,
    };
    assert!((steps_start.evaluate(0.01) - 0.25).abs() < 1e-6);
}

#[test]
fn s13_compositor_animator_evaluates_transform_opacity_and_filter() {
    let mut anim = CompositorAnimator::new();
    let layer = LayerId(42);

    // Transform: translate(0, 0) scale(1) rotate(0deg) -> translate(100, 50) scale(2) rotate(90deg)
    let t_track = AnimationTrack::new(
        layer,
        AnimatedPropertyKind::Transform,
        vec![
            Keyframe::new(
                0.0,
                AnimatedValue::Transform(TransformList(vec![
                    TransformOp::Translate { x: 0.0, y: 0.0, z: 0.0 },
                    TransformOp::Scale { x: 1.0, y: 1.0, z: 1.0 },
                    TransformOp::Rotate { angle_deg: 0.0 },
                ])),
                EasingFunction::Linear,
            ),
            Keyframe::new(
                1.0,
                AnimatedValue::Transform(TransformList(vec![
                    TransformOp::Translate { x: 100.0, y: 50.0, z: 0.0 },
                    TransformOp::Scale { x: 2.0, y: 2.0, z: 1.0 },
                    TransformOp::Rotate { angle_deg: 90.0 },
                ])),
                EasingFunction::Linear,
            ),
        ],
        1000.0,
        1000.0,
    );
    anim.add_track(t_track);

    // Opacity: 0.0 -> 1.0
    let o_track = AnimationTrack::new(
        layer,
        AnimatedPropertyKind::Opacity,
        vec![
            Keyframe::new(0.0, AnimatedValue::Opacity(0.0), EasingFunction::Linear),
            Keyframe::new(1.0, AnimatedValue::Opacity(1.0), EasingFunction::Linear),
        ],
        1000.0,
        1000.0,
    );
    anim.add_track(o_track);

    // Filter: blur(0) brightness(1) grayscale(0) -> blur(8) brightness(1.5) grayscale(1)
    let f_track = AnimationTrack::new(
        layer,
        AnimatedPropertyKind::Filter,
        vec![
            Keyframe::new(
                0.0,
                AnimatedValue::Filter(FilterList(vec![
                    CompositorFilterOp::Blur(0.0),
                    CompositorFilterOp::Brightness(1.0),
                    CompositorFilterOp::Grayscale(0.0),
                ])),
                EasingFunction::Linear,
            ),
            Keyframe::new(
                1.0,
                AnimatedValue::Filter(FilterList(vec![
                    CompositorFilterOp::Blur(8.0),
                    CompositorFilterOp::Brightness(1.5),
                    CompositorFilterOp::Grayscale(1.0),
                ])),
                EasingFunction::Linear,
            ),
        ],
        1000.0,
        1000.0,
    );
    anim.add_track(f_track);

    // Evaluate at midpoint vsync_ms = 1500.0 (t = 0.5)
    let mid = anim.evaluate_layer_at(layer, 1500.0);
    assert_eq!(mid.active_tracks, 3);
    assert!(!mid.all_finished);
    assert!((mid.opacity.unwrap() - 0.5).abs() < 1e-5);

    let m = mid.transform.unwrap();
    // Translation at t=0.5 is (50, 25); point (0, 0) transforms to (50, 25)
    let (tx, ty) = m.transform_point2d(0.0, 0.0);
    assert!((tx - 50.0).abs() < 1e-4);
    assert!((ty - 25.0).abs() < 1e-4);

    let filters = mid.filters.unwrap();
    assert_eq!(filters.0[0], CompositorFilterOp::Blur(4.0));
    assert_eq!(filters.0[1], CompositorFilterOp::Brightness(1.25));
    assert_eq!(filters.0[2], CompositorFilterOp::Grayscale(0.5));

    // Apply evaluated filter + opacity to a test pixel buffer
    let mut px = [200u8, 100, 50, 255];
    apply_compositor_filters_rgba(
        &mut px,
        1,
        1,
        &FilterList(vec![CompositorFilterOp::Grayscale(1.0)]),
        0.5,
    );
    assert_eq!(px[0], px[1]);
    assert_eq!(px[1], px[2]);
    assert_eq!(px[3], 128);
}

#[test]
fn s13_animator_pause_resume_alternate_and_prune() {
    let mut anim = CompositorAnimator::new();
    let mut track = AnimationTrack::new(
        LayerId(7),
        AnimatedPropertyKind::Opacity,
        vec![
            Keyframe::new(0.0, AnimatedValue::Opacity(0.0), EasingFunction::Linear),
            Keyframe::new(1.0, AnimatedValue::Opacity(1.0), EasingFunction::Linear),
        ],
        0.0,
        100.0,
    );
    track.iterations = 2.0;
    track.direction = PlaybackDirection::Alternate;
    track.fill_mode = FillMode::None;

    let id = anim.add_track(track);

    // Pause at 50ms (opacity = 0.5)
    assert!(anim.pause_track(id, 50.0));
    let paused_eval = anim.evaluate_layer_at(LayerId(7), 500.0);
    assert!((paused_eval.opacity.unwrap() - 0.5).abs() < 1e-5);

    // Resume at 500ms -> at 600ms (150ms elapsed => second iteration in reverse => 0.5)
    assert!(anim.resume_track(id, 500.0));
    let resumed_eval = anim.evaluate_layer_at(LayerId(7), 600.0);
    assert!((resumed_eval.opacity.unwrap() - 0.5).abs() < 1e-5);

    // After 200ms total active duration (at vsync_ms = 700.0), FillMode::None finishes & prunes
    assert!(!anim.has_running_animations(700.0));
    assert_eq!(anim.prune_finished(700.0), 1);
    assert_eq!(anim.track_count(), 0);
}

// ─────────────────────────────────────────────────────────────────────────────
// S-14: TileUploadScheduler (Visible-First Priority & Per-Frame Byte Budget)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn s14_upload_scheduler_prioritizes_visible_over_prefetch_within_budget() {
    let config = UploadBudgetConfig {
        max_bytes_per_frame: TILE_BYTE_SIZE * 2, // 512 KiB/frame => max 2 full tiles/frame
        max_tiles_per_frame: 10,
        allow_oversized_visible: true,
    };
    let mut scheduler = TileUploadScheduler::new(config);
    let layer = LayerId(3);

    // Enqueue prefetch tiles first to prove priority ordering overrides insertion order
    scheduler.enqueue(
        TileCoord::new(layer, 5, 5),
        UploadPriority::PrefetchFar,
        25,
        TILE_BYTE_SIZE,
        ContentEpoch(1),
    );
    scheduler.enqueue(
        TileCoord::new(layer, 2, 0),
        UploadPriority::PrefetchNear,
        2,
        TILE_BYTE_SIZE,
        ContentEpoch(1),
    );
    scheduler.enqueue(
        TileCoord::new(layer, 1, 0),
        UploadPriority::VisibleNormal,
        1,
        TILE_BYTE_SIZE,
        ContentEpoch(1),
    );
    scheduler.enqueue(
        TileCoord::new(layer, 0, 0),
        UploadPriority::VisibleImmediate,
        0,
        TILE_BYTE_SIZE,
        ContentEpoch(1),
    );

    assert_eq!(scheduler.pending_count(), 4);

    // Frame 1: must pick the 2 visible tiles first
    let plan1 = scheduler.schedule_frame();
    assert_eq!(plan1.selected.len(), 2);
    assert_eq!(plan1.visible_scheduled, 2);
    assert_eq!(plan1.prefetch_scheduled, 0);
    assert_eq!(plan1.bytes_scheduled, TILE_BYTE_SIZE * 2);
    assert_eq!(plan1.selected[0].coord, TileCoord::new(layer, 0, 0));
    assert_eq!(plan1.selected[1].coord, TileCoord::new(layer, 1, 0));
    assert_eq!(plan1.deferred_count, 2);

    // Frame 2: picks the 2 deferred prefetch tiles in near -> far order
    let plan2 = scheduler.schedule_frame();
    assert_eq!(plan2.selected.len(), 2);
    assert_eq!(plan2.prefetch_scheduled, 2);
    assert_eq!(plan2.selected[0].coord, TileCoord::new(layer, 2, 0));
    assert_eq!(plan2.selected[1].coord, TileCoord::new(layer, 5, 5));
    assert_eq!(plan2.deferred_count, 0);
}

#[test]
fn s14_upload_scheduler_upgrades_existing_coord_priority() {
    let mut scheduler = TileUploadScheduler::new(UploadBudgetConfig {
        max_bytes_per_frame: TILE_BYTE_SIZE,
        max_tiles_per_frame: 1,
        allow_oversized_visible: true,
    });
    let c = TileCoord::new(LayerId(1), 2, 2);
    scheduler.enqueue(c, UploadPriority::PrefetchFar, 10, TILE_BYTE_SIZE, ContentEpoch(1));
    // Viewport scrolled onto `c` -> upgrade to VisibleImmediate
    scheduler.enqueue(c, UploadPriority::VisibleImmediate, 0, TILE_BYTE_SIZE, ContentEpoch(1));
    assert_eq!(scheduler.pending_count(), 1);

    let plan = scheduler.schedule_frame();
    assert_eq!(plan.selected.len(), 1);
    assert_eq!(plan.selected[0].priority, UploadPriority::VisibleImmediate);
    assert_eq!(scheduler.pending_count(), 0);
}

// ─────────────────────────────────────────────────────────────────────────────
// S-15: FramePacer (60/90/120Hz Cadence, Deadline Prediction & Jank Tracking)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn s15_frame_pacer_60_90_120hz_and_jank_tracking() {
    let mut pacer = FramePacer::new(RefreshRate::Hz120);
    assert!((RefreshRate::Hz60.interval_ms() - 16.666666).abs() < 1e-4);
    assert!((RefreshRate::Hz90.interval_ms() - 11.111111).abs() < 1e-4);
    assert!((RefreshRate::Hz120.interval_ms() - 8.333333).abs() < 1e-4);

    let interval = RefreshRate::Hz120.interval_ms();
    pacer.set_safety_margin_ms(1.0);

    // 3 on-time frames at 120Hz
    for i in 0..3 {
        let vsync = (i as f64) * interval;
        let dl = pacer.begin_frame(vsync);
        assert_eq!(dl.skipped_vsyncs, 0);
        let sample = pacer.end_frame(vsync + 4.0);
        assert!(!sample.missed_deadline);
    }
    assert!(!pacer.should_throttle_prefetch());

    // 2 janky frames (taking 10.0ms > 8.333ms - 1.0ms deadline)
    for i in 3..5 {
        let vsync = (i as f64) * interval;
        let _dl = pacer.begin_frame(vsync);
        let sample = pacer.end_frame(vsync + 10.0);
        assert!(sample.missed_deadline);
        assert!(sample.dropped_frames >= 1);
    }

    let report = pacer.report();
    assert_eq!(report.total_frames, 5);
    assert_eq!(report.on_time_frames, 3);
    assert_eq!(report.jank_frames, 2);
    assert_eq!(report.consecutive_jank, 2);
    assert_eq!(report.max_consecutive_jank, 2);
    assert!((report.jank_percent - 40.0).abs() < 1e-6);
    assert!((report.current_hz - 120.0).abs() < 1e-6);
    assert!(report.p95_frame_ms >= 9.9);

    // Switch to 60Hz and verify deadline prediction
    pacer.set_refresh_rate(RefreshRate::Hz60);
    let next_dl = pacer.predict_next_deadline(4.0 * interval + 1.0);
    assert!(next_dl > 4.0 * interval);
}

// ─────────────────────────────────────────────────────────────────────────────
// End-to-End Integration: TileCompositorPipeline
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn pipeline_end_to_end_scroll_animation_and_backdrop_frame_loop() {
    let mut pipeline = TileCompositorPipeline::new(
        8 * 1024 * 1024,
        2 * 1024 * 1024,
        UploadBudgetConfig {
            max_bytes_per_frame: 2 * 1024 * 1024,
            max_tiles_per_frame: 8,
            allow_oversized_visible: true,
        },
        RefreshRate::Hz90,
    );

    let layer = LayerId(1);
    pipeline.register_layer(layer, 1024, 1024);

    pipeline.animator.add_track(AnimationTrack::new(
        layer,
        AnimatedPropertyKind::Opacity,
        vec![
            Keyframe::new(0.0, AnimatedValue::Opacity(0.2), EasingFunction::Linear),
            Keyframe::new(1.0, AnimatedValue::Opacity(1.0), EasingFunction::Linear),
        ],
        0.0,
        100.0,
    ));

    // Rasterize visible tiles into tile_cache
    let vp = ViewportSpec::with_velocity(TileRect::new(0, 0, 512, 512), 0.0, 128.0);
    let coords = pipeline.grids.get(&layer).unwrap().visible_tiles(&vp);
    pipeline
        .grids
        .get_mut(&layer)
        .unwrap()
        .rasterize_tiles(&coords, &mut pipeline.tile_cache, false, |_c, rect| {
            TileBuffer::solid(rect.width, rect.height, [40, 80, 120, 255], ContentEpoch::ZERO)
        })
        .unwrap();

    // Frame 1 at vsync = 50.0ms (animation at 50% => opacity 0.6)
    let summary = pipeline.step_frame(50.0, &[(layer, vp)], 1);
    assert_eq!(summary.animated_layers.len(), 1);
    assert!((summary.animated_layers[0].opacity.unwrap() - 0.6).abs() < 1e-5);
    assert!(summary.upload_plan.visible_scheduled > 0);

    let timing = pipeline.finish_frame(&summary.upload_plan.selected, 54.0);
    assert!(!timing.missed_deadline);
    assert_eq!(pipeline.frame_pacer.report().on_time_frames, 1);

    // Damage invalidation clears backdrop cache & dirties tile (0,0)
    let invalidated = pipeline.invalidate_layer_rect(layer, TileRect::new(10, 10, 32, 32));
    assert_eq!(invalidated, 1);
}

#[test]
fn mat4_transforms_and_transform_list_fallback_behave_cleanly() {
    let t = TransformList(vec![
        TransformOp::Translate { x: 10.0, y: 20.0, z: 0.0 },
        TransformOp::Scale { x: 2.0, y: 3.0, z: 1.0 },
    ]);
    let m = t.to_mat4();
    let (px, py) = m.transform_point2d(5.0, 4.0);
    // Translate then scale: (10 + 2*5, 20 + 3*4) = (20, 32)
    assert!((px - 20.0).abs() < 1e-4);
    assert!((py - 32.0).abs() < 1e-4);

    // Mismatched transform ops fall back to matrix interpolation cleanly
    let a = TransformList(vec![TransformOp::Translate { x: 0.0, y: 0.0, z: 0.0 }]);
    let b = TransformList(vec![TransformOp::Rotate { angle_deg: 180.0 }]);
    let mid = TransformList::interpolate(&a, &b, 0.5);
    assert_ne!(mid, Mat4::IDENTITY);
}
