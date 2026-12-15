//! Comprehensive integration and stress tests for `nirvana_gpu::texture_atlas_glyphs`.

use nirvana_gpu::texture_atlas_glyphs::{
    AccessFlags, AtlasError, AtlasEvictionPolicy, AtlasManagerConfig, AtlasPage, AtlasPageId,
    AtlasPagePolicy, AtlasPixelFormat, AtlasRect, AtlasSize, DirtyRectTracker,
    EmojiBitmapProcessor, FrameIndex, GlyphAtlasKey, GlyphCacheConfig, GlyphFormat, GlyphMetrics,
    GlyphPlacement, GlyphRasterInput, GpuAtlasFrameOrchestrator, GpuGlyphCache,
    GuillotineAtlasAllocator, GuillotineSelectHeuristic, GuillotineSplitRule, ImageLayout,
    LcdSubpixelFilter, MultiPageAtlasManager, PassQueueType, PipelineStage, RenderGraph,
    ResourceLifetime, SdfConfig, SdfGenerator, ShelfAtlasAllocator, ShelfConfig, ShelfHeuristic,
    SkylineAtlasAllocator, SkylineConfig, SkylineHeuristic, SubpixelPhase, TransientHeapAliaser,
};

/// Deterministic fast PRNG (xorshift64*) for reproducible stress tests.
struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range_u32(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next_u64() as u32) % (hi - lo + 1)
    }
}

/// Brute-force O(N^2) pairwise overlap verification on a list of rectangles.
/// For 5,000 rects we sort by `x` and sweep-line prune so it runs in milliseconds
/// while remaining 100% mathematically equivalent to checking all pairs!
fn assert_zero_overlap_and_in_bounds(rects: &[AtlasRect], max_w: u32, max_h: u32) {
    let bounds = AtlasRect::new(0, 0, max_w, max_h);
    let mut sorted = rects.to_vec();
    sorted.sort_unstable_by_key(|r| (r.x, r.y));
    for (i, a) in sorted.iter().enumerate() {
        assert!(
            !a.is_empty(),
            "rect {i} must not be empty: {a:?}"
        );
        assert!(
            bounds.contains_rect(*a),
            "rect {i} ({a:?}) exceeds bounds {max_w}x{max_h}"
        );
        let a_right = a.right();
        for b in sorted.iter().skip(i + 1) {
            if b.x >= a_right {
                break;
            }
            assert!(
                !a.intersects(*b),
                "overlap detected between {a:?} and {b:?}"
            );
        }
    }
}

#[test]
fn test_skyline_bottom_left_5000_random_rects_zero_overlap() {
    let mut alloc = SkylineAtlasAllocator::with_config(
        4096,
        4096,
        SkylineConfig {
            heuristic: SkylineHeuristic::BottomLeft,
            use_waste_map: true,
            max_waste_rects: 4096,
        },
    );
    let mut rng = Rng64::new(0xDEAD_BEEF_CAFE_0001);
    let mut placed = Vec::with_capacity(5000);

    for _ in 0..5000 {
        let w = rng.range_u32(8, 72);
        let h = rng.range_u32(8, 72);
        let rect = alloc
            .allocate(w, h)
            .expect("5000 small rects must fit inside 4096x4096 skyline");
        assert_eq!(rect.width, w);
        assert_eq!(rect.height, h);
        placed.push(rect);
    }

    assert_zero_overlap_and_in_bounds(&placed, 4096, 4096);
    alloc.verify_invariants().expect("skyline invariants must hold");
    assert_eq!(alloc.allocation_count(), 5000);
    assert!(alloc.occupancy() > 0.45, "occupancy={}", alloc.occupancy());
}

#[test]
fn test_skyline_min_waste_fit_5000_random_rects_zero_overlap() {
    let mut alloc = SkylineAtlasAllocator::with_config(
        4096,
        4096,
        SkylineConfig {
            heuristic: SkylineHeuristic::MinWasteFit,
            use_waste_map: true,
            max_waste_rects: 4096,
        },
    );
    let mut rng = Rng64::new(0x1234_5678_9ABC_DEF0);
    let mut placed = Vec::with_capacity(5000);

    for _ in 0..5000 {
        let w = rng.range_u32(6, 68);
        let h = rng.range_u32(6, 68);
        let rect = alloc
            .allocate(w, h)
            .expect("5000 rects must fit in 4096x4096 MinWasteFit");
        placed.push(rect);
    }

    assert_zero_overlap_and_in_bounds(&placed, 4096, 4096);
    alloc.verify_invariants().expect("MinWasteFit invariants must hold");
    assert!(
        alloc.waste_map().total_reclaimed_allocations() > 0,
        "waste map should satisfy at least some allocations"
    );
}

#[test]
fn test_skyline_waste_map_reuse_and_coalescing() {
    let mut alloc = SkylineAtlasAllocator::new(512, 512);
    let mut rects = Vec::new();
    for _ in 0..64 {
        rects.push(alloc.allocate(64, 64).expect("64x64 fits"));
    }
    assert_eq!(alloc.allocation_count(), 64);

    // Free two horizontally adjacent 64x64 rects — waste map should coalesce them into 128x64!
    let r0 = rects[0];
    let r1 = rects[1];
    assert!(alloc.deallocate(r0));
    assert!(alloc.deallocate(r1));
    alloc.verify_invariants().expect("invariants after dealloc");

    // A 128x64 rect must now fit directly via waste map reuse!
    let merged = alloc
        .allocate(128, 64)
        .expect("coalesced 128x64 waste rect should satisfy allocation");
    assert_eq!(merged.width, 128);
    assert_eq!(merged.height, 64);
    assert!(alloc.waste_map().total_reclaimed_allocations() >= 1);

    // Verify no overlap with surviving rects.
    let mut live = rects[2..].to_vec();
    live.push(merged);
    assert_zero_overlap_and_in_bounds(&live, 512, 512);
}

#[test]
fn test_shelf_allocator_5000_glyph_rects_zero_overlap() {
    for heuristic in [
        ShelfHeuristic::BestHeightFit,
        ShelfHeuristic::FirstFit,
        ShelfHeuristic::NextFit,
    ] {
        let mut alloc = ShelfAtlasAllocator::with_config(
            2048,
            2048,
            ShelfConfig {
                heuristic,
                height_quantum: 4,
                max_height_waste_ratio: 1.5,
            },
        );
        let mut rng = Rng64::new(0x5555_AAAA_0001);
        let mut placed = Vec::with_capacity(5000);
        let heights = [12u32, 16, 18, 20, 24, 28, 32];

        for _ in 0..5000 {
            let w = rng.range_u32(8, 28);
            let h = heights[(rng.next_u64() as usize) % heights.len()];
            let rect = alloc
                .allocate(w, h)
                .expect("5000 glyph rects must fit inside 2048x2048 shelf atlas");
            placed.push(rect);
        }

        assert_zero_overlap_and_in_bounds(&placed, 2048, 2048);
        alloc.verify_invariants().expect("shelf invariants must hold");
        assert_eq!(alloc.allocation_count(), 5000);
    }
}

#[test]
fn test_shelf_allocator_deallocate_span_merge_and_shelf_reclaim() {
    let mut alloc = ShelfAtlasAllocator::new(256, 256);
    let a = alloc.allocate(64, 32).unwrap();
    let b = alloc.allocate(64, 32).unwrap();
    let c = alloc.allocate(64, 32).unwrap();
    let d = alloc.allocate(64, 32).unwrap();
    let second_row = alloc.allocate(128, 64).unwrap();
    assert_eq!(alloc.shelves().len(), 2);

    // Free middle two spans on first shelf -> should merge into 128-wide span.
    assert!(alloc.deallocate(b));
    assert!(alloc.deallocate(c));
    let merged = alloc
        .allocate(128, 32)
        .expect("merged 128-wide span must fit on first shelf");
    assert_eq!(merged.y, a.y);
    assert_eq!(merged.x, b.x);

    // Free the entire second shelf -> trailing empty shelf must be popped!
    assert!(alloc.deallocate(second_row));
    assert_eq!(alloc.shelves().len(), 1);
    alloc.verify_invariants().unwrap();

    assert_zero_overlap_and_in_bounds(&[a, d, merged], 256, 256);
}

#[test]
fn test_guillotine_allocator_stress_and_reclaim() {
    let mut alloc = GuillotineAtlasAllocator::new(
        1024,
        1024,
        GuillotineSplitRule::ShorterLeftoverAxis,
        GuillotineSelectHeuristic::BestShortSideFit,
    );
    let mut rng = Rng64::new(0x9988_7766_5544_3322);
    let mut live = Vec::new();
    for _ in 0..800 {
        let w = rng.range_u32(12, 48);
        let h = rng.range_u32(12, 48);
        if let Some(r) = alloc.allocate(w, h) {
            live.push(r);
        }
    }
    assert_zero_overlap_and_in_bounds(&live, 1024, 1024);
    alloc.verify_invariants().unwrap();

    // Free half and reallocate.
    let mut kept = Vec::new();
    for (idx, r) in live.into_iter().enumerate() {
        if idx % 2 == 0 {
            assert!(alloc.deallocate(r));
        } else {
            kept.push(r);
        }
    }
    for _ in 0..300 {
        let w = rng.range_u32(10, 40);
        let h = rng.range_u32(10, 40);
        if let Some(r) = alloc.allocate(w, h) {
            kept.push(r);
        }
    }
    assert_zero_overlap_and_in_bounds(&kept, 1024, 1024);
    alloc.verify_invariants().unwrap();
}

#[test]
fn test_atlas_page_pixel_upload_extrusion_and_readback() {
    let mut page = AtlasPage::new(
        AtlasPageId(0),
        128,
        128,
        AtlasPixelFormat::ColorRgba8,
        AtlasPagePolicy::default(),
        64,
        FrameIndex(1),
    )
    .unwrap();

    let alloc_id = nirvana_gpu::texture_atlas_glyphs::AllocationId(42);
    let region = page
        .allocate(alloc_id, 4, 4, 1, true, FrameIndex(1))
        .expect("4x4+pad fits");
    assert_eq!(region.allocated_rect.width, 6);
    assert_eq!(region.allocated_rect.height, 6);
    assert_eq!(region.inner_rect.width, 4);
    assert_eq!(region.inner_rect.height, 4);
    assert!(region.uv.is_valid());

    // Distinct RGBA pattern for 4x4 inner pixels.
    let mut src = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u8 {
        for x in 0..4u8 {
            src.extend_from_slice(&[x * 50 + 10, y * 50 + 20, 128, 255]);
        }
    }
    page.write_pixels(alloc_id, &src).unwrap();

    // Verify exact readback.
    let readback = page.read_pixels(alloc_id).unwrap();
    assert_eq!(readback, src);

    // Verify 1px top-left corner extrusion matches top-left inner pixel.
    let stride = 128 * 4;
    let ax = region.allocated_rect.x as usize;
    let ay = region.allocated_rect.y as usize;
    let corner_off = ay * stride + ax * 4;
    assert_eq!(&page.shadow_pixels()[corner_off..corner_off + 4], &[10, 20, 128, 255]);
}

#[test]
fn test_dirty_rect_tracker_coalescing_and_upload_batch() {
    let mut tracker = DirtyRectTracker::new(AtlasPageId(0), 512, 512, 256);
    // 40 adjacent 10x10 rects in a horizontal strip should coalesce into 1 rect!
    for i in 0..40 {
        tracker.mark_dirty(AtlasRect::new(i * 10, 20, 10, 10));
    }
    // Plus a far-away isolated rect that should stay separate.
    tracker.mark_dirty(AtlasRect::new(400, 400, 16, 16));

    let coalesced = tracker.drain_coalesced();
    assert_eq!(coalesced.len(), 2, "expected 2 coalesced dirty rects, got {coalesced:?}");
    assert_eq!(coalesced[0].rect, AtlasRect::new(0, 20, 400, 10));
    assert_eq!(coalesced[1].rect, AtlasRect::new(400, 400, 16, 16));
}

#[test]
fn test_atlas_page_compaction_preserves_pixels_and_reduces_fragmentation() {
    let mut mgr = MultiPageAtlasManager::new(AtlasManagerConfig {
        format: AtlasPixelFormat::Alpha8,
        page_width: 256,
        page_height: 256,
        max_pages: 1,
        default_padding: 1,
        extrude_borders: true,
        policy: AtlasPagePolicy::Skyline(SkylineConfig::default()),
        eviction: AtlasEvictionPolicy {
            vram_budget_bytes: 256 * 256,
            ..AtlasEvictionPolicy::default()
        },
        dirty_merge_slack_texels: 128,
    })
    .unwrap();

    let mut live_pixels = Vec::new();
    for i in 0..80u32 {
        let w = 14 + (i % 7) * 2;
        let h = 14 + ((i * 3) % 7) * 2;
        let data: Vec<u8> = (0..(w * h) as usize)
            .map(|k| ((i as usize * 31 + k * 7) & 0xFF) as u8)
            .collect();
        let region = mgr.allocate_and_upload(w, h, &data).unwrap();
        live_pixels.push((region.allocation_id, data));
    }

    // Free 60% of allocations to create fragmentation.
    let mut survivors = Vec::new();
    for (idx, (id, data)) in live_pixels.into_iter().enumerate() {
        if idx % 5 < 3 {
            mgr.deallocate(id).unwrap();
        } else {
            survivors.push((id, data));
        }
    }

    let report = mgr.compact_page(AtlasPageId(0)).unwrap();
    assert_eq!(report.relocations.len(), survivors.len());
    assert!(
        report.fragmentation_after <= report.fragmentation_before,
        "compaction must not worsen fragmentation: before={} after={}",
        report.fragmentation_before,
        report.fragmentation_after
    );

    // Every surviving allocation must read back bit-for-bit identically!
    for (id, expected) in &survivors {
        let actual = mgr.read_pixels(*id).unwrap();
        assert_eq!(&actual, expected);
    }
    mgr.verify_all_invariants().unwrap();
}

#[test]
fn test_multi_page_strict_vram_budget_and_lru_eviction() {
    // Budget allows strictly 2 pages of 128x128 Alpha8 (32,768 bytes total).
    let page_bytes = 128 * 128;
    let budget = page_bytes * 2;
    let mut mgr = MultiPageAtlasManager::new(AtlasManagerConfig {
        format: AtlasPixelFormat::Alpha8,
        page_width: 128,
        page_height: 128,
        max_pages: 8,
        default_padding: 0,
        extrude_borders: false,
        policy: AtlasPagePolicy::Skyline(SkylineConfig::default()),
        eviction: AtlasEvictionPolicy {
            vram_budget_bytes: budget,
            protect_current_frame: true,
            ..AtlasEvictionPolicy::default()
        },
        dirty_merge_slack_texels: 64,
    })
    .unwrap();

    // Frame 1: fill 2 pages with 64x64 blocks (8 blocks total).
    mgr.begin_frame(FrameIndex(1));
    let mut frame1_ids = Vec::new();
    let block = vec![0xABu8; 64 * 64];
    for _ in 0..8 {
        let r = mgr.allocate_and_upload(64, 64, &block).unwrap();
        frame1_ids.push(r.allocation_id);
    }
    assert_eq!(mgr.page_count(), 2);
    assert_eq!(mgr.current_vram_bytes(), budget);

    // Frame 2: touch the last 4 blocks so the first 4 become LRU victims.
    mgr.begin_frame(FrameIndex(2));
    for &id in &frame1_ids[4..] {
        assert!(mgr.touch(id).is_some());
    }

    // Frame 3: allocate 4 more 64x64 blocks -> must evict old Frame 1 blocks while
    // strictly staying <= budget and preserving Frame 2 touched blocks!
    mgr.begin_frame(FrameIndex(3));
    for _ in 0..4 {
        let _ = mgr.allocate_and_upload(64, 64, &block).unwrap();
        assert!(
            mgr.current_vram_bytes() <= budget,
            "VRAM budget exceeded: {} > {}",
            mgr.current_vram_bytes(),
            budget
        );
    }

    assert!(mgr.stats().total_evictions >= 4);
    for &hot_id in &frame1_ids[4..] {
        assert!(
            mgr.get(hot_id).is_some(),
            "recently touched block {hot_id} should not have been evicted before cold blocks"
        );
    }
    mgr.verify_all_invariants().unwrap();
}

#[test]
fn test_multi_page_frame_pinning_and_explicit_pin_protection() {
    let mut mgr = MultiPageAtlasManager::new(AtlasManagerConfig {
        format: AtlasPixelFormat::Alpha8,
        page_width: 128,
        page_height: 128,
        max_pages: 1,
        default_padding: 0,
        extrude_borders: false,
        policy: AtlasPagePolicy::Skyline(SkylineConfig::default()),
        eviction: AtlasEvictionPolicy {
            vram_budget_bytes: 128 * 128,
            protect_current_frame: true,
            ..AtlasEvictionPolicy::default()
        },
        dirty_merge_slack_texels: 64,
    })
    .unwrap();

    // Frame 1: fill the entire 128x128 page with 4 blocks of 64x64.
    mgr.begin_frame(FrameIndex(1));
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(mgr.allocate(64, 64).unwrap().allocation_id);
    }
    // 5th allocation in the SAME frame must fail because all 4 are frame-pinned!
    let err = mgr.allocate(64, 64).unwrap_err();
    assert!(matches!(err, AtlasError::OutOfVramBudget { .. }));

    // Explicitly pin ids[0], advance to Frame 2, and allocate 3 new blocks.
    mgr.pin(ids[0]).unwrap();
    mgr.begin_frame(FrameIndex(2));
    for _ in 0..3 {
        let _ = mgr.allocate(64, 64).unwrap();
    }
    // Pinned ids[0] must survive!
    assert!(mgr.get(ids[0]).is_some());

    // Now unpin ids[0], advance to Frame 3, and allocate — it can now be evicted.
    mgr.unpin(ids[0]).unwrap();
    mgr.begin_frame(FrameIndex(3));
    for _ in 0..4 {
        let _ = mgr.allocate(64, 64).unwrap();
    }
    assert!(mgr.get(ids[0]).is_none());
}

#[test]
fn test_sdf_edt_1d_exact_parabola_envelope() {
    let mut rng = Rng64::new(0xCAFE_BABE_0007);
    let n = 128;
    let mut f = vec![1.0e20f32; n];
    for val in &mut f {
        if rng.range_u32(0, 7) == 0 {
            *val = (rng.range_u32(0, 10) as f32) * 0.5;
        }
    }
    let mut d = vec![0.0f32; n];
    let mut v = vec![0usize; n];
    let mut z = vec![0.0f32; n + 1];
    SdfGenerator::edt_1d(&f, &mut d, &mut v, &mut z);

    // Compare against brute-force O(n^2) reference.
    for (p, &actual) in d.iter().enumerate() {
        let mut expected = 1.0e20f32;
        for (q, &fq) in f.iter().enumerate() {
            let diff = (p as f32) - (q as f32);
            expected = expected.min(diff * diff + fq);
        }
        assert!(
            (actual - expected).abs() < 1e-3,
            "1D EDT mismatch at {p}: actual={actual} expected={expected}"
        );
    }
}

#[test]
fn test_sdf_2d_circle_accuracy_against_analytical_sdf() {
    let w = 64u32;
    let h = 64u32;
    let cx = 31.5f32;
    let cy = 31.5f32;
    let radius = 20.0f32;

    let mut mask = vec![false; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32) - cx;
            let dy = (y as f32) - cy;
            mask[(y * w + x) as usize] = (dx * dx + dy * dy).sqrt() <= radius;
        }
    }

    let cfg = SdfConfig {
        spread_px: 10.0,
        padding_px: 8,
        edge_value: 128,
        alpha_threshold: 128,
        use_subpixel_aa: false,
        invert: false,
    };
    let mut sdf_gen = SdfGenerator::new();
    let sdf = sdf_gen.generate_from_binary_mask(&mask, w, h, &cfg).unwrap();
    assert_eq!(sdf.width, w + 16);
    assert_eq!(sdf.height, h + 16);

    let pad = cfg.padding_px as f32;
    let report = SdfGenerator::evaluate_accuracy(&sdf, |x, y| {
        let dx = (x - pad) - cx;
        let dy = (y - pad) - cy;
        radius - (dx * dx + dy * dy).sqrt()
    });
    assert!(report.evaluated_texels > 1000);
    assert!(
        report.max_abs_error_px < 0.85,
        "max_abs_error_px too high: {}",
        report.max_abs_error_px
    );
    assert!(
        report.rmse_px < 0.35,
        "rmse_px too high: {}",
        report.rmse_px
    );

    // Center must be deep inside (alpha = 1.0), far corner must be outside (alpha = 0.0).
    let alpha_center = sdf.reconstruct_alpha(cx + pad, cy + pad, 4.0, 0.5);
    let alpha_corner = sdf.reconstruct_alpha(1.0, 1.0, 4.0, 0.5);
    assert!((alpha_center - 1.0).abs() < 1e-4);
    assert!(alpha_corner < 1e-4);
}

#[test]
fn test_sdf_2d_box_and_antialiased_subpixel_edge() {
    let w = 32u32;
    let h = 32u32;
    let mut alpha = vec![0u8; (w * h) as usize];
    for y in 8..24 {
        for x in 8..24 {
            let is_border = x == 8 || x == 23 || y == 8 || y == 23;
            alpha[(y * w + x) as usize] = if is_border { 128 } else { 255 };
        }
    }
    let cfg = SdfConfig::default();
    let mut sdf_gen = SdfGenerator::new();
    let sdf = sdf_gen.generate_from_alpha(&alpha, w, h, &cfg).unwrap();

    let pad = cfg.padding_px;
    // Border pixel with alpha=128 should have signed distance ~0.0.
    let edge_d = sdf.sample_distance_px(8 + pad, 16 + pad);
    assert!(edge_d.abs() < 0.25, "expected ~0 at AA edge, got {edge_d}");
    // Interior center should be strongly positive.
    assert!(sdf.sample_distance_px(16 + pad, 16 + pad) > 5.0);
    // Exterior should be negative.
    assert!(sdf.sample_distance_px(2, 2) < -4.0);
}

#[test]
fn test_subpixel_phase_quantization_positive_and_negative() {
    assert_eq!(SubpixelPhase::quantize_x(10.0), (10, SubpixelPhase::P0));
    assert_eq!(SubpixelPhase::quantize_x(10.12), (10, SubpixelPhase::P0));
    assert_eq!(SubpixelPhase::quantize_x(10.24), (10, SubpixelPhase::P25));
    assert_eq!(SubpixelPhase::quantize_x(10.51), (10, SubpixelPhase::P50));
    assert_eq!(SubpixelPhase::quantize_x(10.74), (10, SubpixelPhase::P75));
    // Rounding past 0.875 carries to next integer pixel with P0.
    assert_eq!(SubpixelPhase::quantize_x(10.90), (11, SubpixelPhase::P0));
    // Negative coordinates preserve Euclidean remainder in {0, 0.25, 0.50, 0.75}.
    assert_eq!(SubpixelPhase::quantize_x(-0.25), (-1, SubpixelPhase::P75));
    assert_eq!(SubpixelPhase::quantize_x(-1.50), (-2, SubpixelPhase::P50));
    assert_eq!(SubpixelPhase::quantize_x(-1.90), (-2, SubpixelPhase::P0));
}

#[test]
fn test_gpu_glyph_cache_four_separate_pools() {
    let mut cache = GpuGlyphCache::new(GlyphCacheConfig::default()).unwrap();
    cache.begin_frame(FrameIndex(1));

    let metrics = GlyphMetrics {
        bearing_x: 1.0,
        bearing_y: 12.0,
        advance_x: 10.0,
        bitmap_width: 16,
        bitmap_height: 16,
        ..GlyphMetrics::default()
    };

    // 1. Alpha8 glyph
    let k_alpha = GlyphAtlasKey::new(1, 65, 16.0, SubpixelPhase::P25, GlyphFormat::Alpha8);
    let alpha_buf = vec![200u8; 16 * 16];
    let c_alpha = cache
        .insert_glyph(
            k_alpha,
            GlyphRasterInput {
                width: 16,
                height: 16,
                input_format: GlyphFormat::Alpha8,
                metrics,
                pixels: &alpha_buf,
            },
        )
        .unwrap();
    assert_eq!(c_alpha.format, GlyphFormat::Alpha8);
    assert_eq!(c_alpha.key.subpixel_phase, SubpixelPhase::P25);

    // 2. LcdRgb8 glyph
    let k_lcd = GlyphAtlasKey::new(1, 66, 16.0, SubpixelPhase::P50, GlyphFormat::LcdRgb8);
    let lcd_buf = vec![180u8; 16 * 16 * 4];
    let c_lcd = cache
        .insert_glyph(
            k_lcd,
            GlyphRasterInput {
                width: 16,
                height: 16,
                input_format: GlyphFormat::LcdRgb8,
                metrics,
                pixels: &lcd_buf,
            },
        )
        .unwrap();
    assert_eq!(c_lcd.format, GlyphFormat::LcdRgb8);

    // 3. ColorRgba8 emoji (forces SubpixelPhase::P0!)
    let k_emoji = GlyphAtlasKey::new(2, 0x1F600, 32.0, SubpixelPhase::P75, GlyphFormat::ColorRgba8);
    let emoji_buf = vec![255u8; 32 * 32 * 4];
    let c_emoji = cache
        .insert_glyph(
            k_emoji,
            GlyphRasterInput {
                width: 32,
                height: 32,
                input_format: GlyphFormat::ColorRgba8,
                metrics,
                pixels: &emoji_buf,
            },
        )
        .unwrap();
    assert_eq!(c_emoji.format, GlyphFormat::ColorRgba8);
    assert_eq!(c_emoji.key.subpixel_phase, SubpixelPhase::P0);

    // 4. Sdf8 auto-generated from Alpha8 input (forces SubpixelPhase::P0!)
    let k_sdf = GlyphAtlasKey::new(1, 67, 48.0, SubpixelPhase::P50, GlyphFormat::Sdf8);
    let c_sdf = cache
        .insert_glyph(
            k_sdf,
            GlyphRasterInput {
                width: 16,
                height: 16,
                input_format: GlyphFormat::Alpha8,
                metrics,
                pixels: &alpha_buf,
            },
        )
        .unwrap();
    assert_eq!(c_sdf.format, GlyphFormat::Sdf8);
    assert_eq!(c_sdf.key.subpixel_phase, SubpixelPhase::P0);
    assert!(c_sdf.atlas_rect.width > 16); // includes SDF padding

    let stats = cache.stats();
    assert_eq!(stats.alpha_glyphs, 1);
    assert_eq!(stats.lcd_glyphs, 1);
    assert_eq!(stats.emoji_glyphs, 1);
    assert_eq!(stats.sdf_glyphs, 1);

    let uploads = cache.flush_dirty_uploads();
    assert!(!uploads.alpha8.is_empty());
    assert!(!uploads.lcd_rgb8.is_empty());
    assert!(!uploads.color_rgba8.is_empty());
    assert!(!uploads.sdf8.is_empty());
    cache.verify_all_invariants().unwrap();
}

#[test]
fn test_gpu_glyph_cache_4phase_subpixel_and_draw_batch_sorting() {
    let mut cache = GpuGlyphCache::new(GlyphCacheConfig::default()).unwrap();
    cache.begin_frame(FrameIndex(1));

    let alpha_buf = vec![255u8; 12 * 16];
    let emoji_buf = vec![255u8; 24 * 24 * 4];
    let metrics = GlyphMetrics {
        bearing_x: 0.0,
        bearing_y: 14.0,
        advance_x: 12.0,
        bitmap_width: 12,
        bitmap_height: 16,
        ..GlyphMetrics::default()
    };

    for g in 0..20u32 {
        for phase in [
            SubpixelPhase::P0,
            SubpixelPhase::P25,
            SubpixelPhase::P50,
            SubpixelPhase::P75,
        ] {
            let k = GlyphAtlasKey::new(1, g, 16.0, phase, GlyphFormat::Alpha8);
            cache
                .insert_glyph(
                    k,
                    GlyphRasterInput {
                        width: 12,
                        height: 16,
                        input_format: GlyphFormat::Alpha8,
                        metrics,
                        pixels: &alpha_buf,
                    },
                )
                .unwrap();
        }
        let ke = GlyphAtlasKey::new(2, g, 24.0, SubpixelPhase::P0, GlyphFormat::ColorRgba8);
        cache
            .insert_glyph(
                ke,
                GlyphRasterInput {
                    width: 24,
                    height: 24,
                    input_format: GlyphFormat::ColorRgba8,
                    metrics,
                    pixels: &emoji_buf,
                },
            )
            .unwrap();
    }

    // Interleave Alpha8 and ColorRgba8 placements.
    let mut placements = Vec::new();
    for i in 0..200u32 {
        let g = i % 20;
        let fmt = if i % 3 == 0 {
            GlyphFormat::ColorRgba8
        } else {
            GlyphFormat::Alpha8
        };
        let font = if fmt == GlyphFormat::ColorRgba8 { 2 } else { 1 };
        let size = if fmt == GlyphFormat::ColorRgba8 {
            24.0
        } else {
            16.0
        };
        placements.push(GlyphPlacement {
            key: GlyphAtlasKey::new(font, g, size, SubpixelPhase::P0, fmt),
            pen_x: (i as f32) * 12.25,
            pen_y: 40.0,
            scale: 1.0,
            color_rgba: [1.0, 1.0, 1.0, 1.0],
            clip_id: 0,
        });
    }

    let batches = cache.build_draw_batches(&placements);
    assert!(batches.len() >= 2);
    // Verify strict sorting by (format, page_id).
    for w in batches.windows(2) {
        assert!((w[0].format, w[0].page_id) <= (w[1].format, w[1].page_id));
    }
    let total_instances: usize = batches.iter().map(|b| b.instance_count()).sum();
    assert_eq!(total_instances, 200);
    assert!(cache.stats().hit_rate > 0.95);
}

#[test]
fn test_gpu_glyph_cache_lru_eviction_and_compaction_coherence() {
    let cfg = GlyphCacheConfig {
        alpha_page_size: AtlasSize::new(128, 128),
        alpha_vram_budget: 128 * 128, // Strictly 1 small page!
        ..GlyphCacheConfig::default()
    };
    let mut cache = GpuGlyphCache::new(cfg).unwrap();
    let buf = vec![220u8; 28 * 28];
    let metrics = GlyphMetrics::default();

    // Insert across multiple frames to force LRU evictions.
    for frame in 1..=10u64 {
        cache.begin_frame(FrameIndex(frame));
        for g in 0..8u32 {
            let k = GlyphAtlasKey::new(1, (frame as u32) * 100 + g, 28.0, SubpixelPhase::P0, GlyphFormat::Alpha8);
            cache
                .insert_glyph(
                    k,
                    GlyphRasterInput {
                        width: 28,
                        height: 28,
                        input_format: GlyphFormat::Alpha8,
                        metrics,
                        pixels: &buf,
                    },
                )
                .unwrap();
        }
    }

    assert!(cache.stats().total_evictions > 0);
    assert!(cache.pool(GlyphFormat::Alpha8).current_vram_bytes() <= 128 * 128);
    let _ = cache.compact_all_pools(0.0).unwrap();
    cache.verify_all_invariants().unwrap();
}

#[test]
fn test_lcd_subpixel_filter_and_emoji_downsampler() {
    let filter = LcdSubpixelFilter::default();
    // 16x8 output requires 48x8 oversampled input.
    let oversampled = vec![255u8; 48 * 8];
    let lcd = filter.filter_oversampled_3x(&oversampled, 16, 8).unwrap();
    assert_eq!(lcd.len(), 16 * 8 * 4);
    // Interior pixels of solid white should be 255 in all channels.
    let mid = (4 * 16 + 8) * 4;
    assert_eq!(&lcd[mid..mid + 4], &[255, 255, 255, 255]);

    // Emoji premultiply + 128x128 -> 32x32 downsample.
    let mut emoji = vec![0u8; 128 * 128 * 4];
    for px in emoji.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[200, 100, 50, 128]);
    }
    EmojiBitmapProcessor::premultiply_rgba8_in_place(&mut emoji);
    assert_eq!(emoji[0], 100);
    assert_eq!(emoji[3], 128);

    let small = EmojiBitmapProcessor::downsample_rgba8(&emoji, 128, 128, 32, 32).unwrap();
    assert_eq!(small.len(), 32 * 32 * 4);
    assert_eq!(small[0], 100);
    assert_eq!(small[3], 128);
}

#[test]
fn test_render_graph_topological_sort_and_hazard_ordering() {
    let mut graph = RenderGraph::new();
    let gbuf = graph.create_transient_image("gbuffer", 1920, 1080, AtlasPixelFormat::ColorRgba8);
    let lit = graph.create_transient_image("lit", 1920, 1080, AtlasPixelFormat::Rgba16Float);
    let bloom = graph.create_transient_image("bloom", 960, 540, AtlasPixelFormat::Rgba16Float);
    let swapchain = graph.import_image(
        "swapchain",
        1920,
        1080,
        AtlasPixelFormat::ColorRgba8,
        ImageLayout::Undefined,
        Some(ImageLayout::PresentSrcKhr),
    );

    let p_gbuf = graph.add_pass("gbuffer_pass", PassQueueType::Graphics, |p| {
        p.write_image(
            gbuf,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
    });
    let p_light = graph.add_pass("lighting_pass", PassQueueType::Compute, |p| {
        p.read_image(
            gbuf,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            lit,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    let p_bloom = graph.add_pass("bloom_pass", PassQueueType::Compute, |p| {
        p.read_image(
            lit,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            bloom,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    let p_tonemap = graph.add_pass("tonemap_present", PassQueueType::Graphics, |p| {
        p.read_image(
            lit,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )
        .read_image(
            bloom,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            swapchain,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
        .as_sink()
    });

    let compiled = graph.compile().unwrap();
    assert_eq!(compiled.execution_order, vec![p_gbuf, p_light, p_bloom, p_tonemap]);
    assert!(compiled.culled_passes.is_empty());
    // gbuf (pass 0..1) and bloom (pass 2..3) have disjoint lifetimes -> must alias!
    assert!(compiled.memory_savings_bytes() > 0);
}

#[test]
fn test_render_graph_cycle_detection_rejects_cycles() {
    let mut graph = RenderGraph::new();
    let img = graph.create_transient_image("loop_img", 256, 256, AtlasPixelFormat::ColorRgba8);

    let p0 = graph.add_pass("p0", PassQueueType::Compute, |p| {
        p.write_image(
            img,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
        .as_sink()
    });
    let p1 = graph.add_pass("p1", PassQueueType::Compute, |p| {
        p.read_image(
            img,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
    });
    let p2 = graph.add_pass("p2", PassQueueType::Compute, |p| p.with_side_effects());
    // Create cycle p0 -> p1 -> p2 -> p0.
    graph.add_dependency(p1, p2).unwrap();
    graph.add_dependency(p2, p0).unwrap();

    let err = graph.compile().unwrap_err();
    match err {
        AtlasError::GraphCycleDetected { cycle_passes } => {
            assert!(cycle_passes.contains(&p0));
            assert!(cycle_passes.contains(&p1));
            assert!(cycle_passes.contains(&p2));
        }
        other => panic!("expected GraphCycleDetected, got {other:?}"),
    }
}

#[test]
fn test_render_graph_dead_pass_culling() {
    let mut graph = RenderGraph::new();
    let live_img = graph.create_transient_image("live_img", 512, 512, AtlasPixelFormat::ColorRgba8);
    let dead_a = graph.create_transient_image("dead_a", 512, 512, AtlasPixelFormat::ColorRgba8);
    let dead_b = graph.create_transient_image("dead_b", 512, 512, AtlasPixelFormat::ColorRgba8);
    let swapchain = graph.import_image(
        "swapchain",
        512,
        512,
        AtlasPixelFormat::ColorRgba8,
        ImageLayout::Undefined,
        Some(ImageLayout::PresentSrcKhr),
    );

    let p_live_1 = graph.add_pass("live_1", PassQueueType::Graphics, |p| {
        p.write_image(
            live_img,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
    });
    let p_dead_1 = graph.add_pass("dead_1", PassQueueType::Compute, |p| {
        p.write_image(
            dead_a,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    let p_dead_2 = graph.add_pass("dead_2", PassQueueType::Compute, |p| {
        p.read_image(
            dead_a,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            dead_b,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    let p_sink = graph.add_pass("present_sink", PassQueueType::Graphics, |p| {
        p.read_image(
            live_img,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            swapchain,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
        .as_sink()
    });

    let compiled = graph.compile().unwrap();
    assert_eq!(compiled.execution_order, vec![p_live_1, p_sink]);
    assert_eq!(compiled.culled_passes, vec![p_dead_1, p_dead_2]);
    assert!(compiled.allocation_for(dead_a).is_none());
    assert!(compiled.allocation_for(dead_b).is_none());
}

#[test]
fn test_transient_heap_aliasing_zero_overlap_and_vram_savings() {
    let mut graph = RenderGraph::new();
    let swapchain = graph.import_image(
        "swapchain",
        1920,
        1080,
        AtlasPixelFormat::ColorRgba8,
        ImageLayout::Undefined,
        Some(ImageLayout::PresentSrcKhr),
    );

    // Build a 10-stage ping-pong transient chain. Only 2 images are live at any pass!
    let mut imgs = Vec::new();
    for i in 0..10 {
        imgs.push(graph.create_transient_image(
            format!("stage_{i}"),
            1920,
            1080,
            AtlasPixelFormat::ColorRgba8,
        ));
    }

    graph.add_pass("stage_0", PassQueueType::Graphics, |p| {
        p.write_image(
            imgs[0],
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
    });
    for i in 1..10 {
        let prev = imgs[i - 1];
        let curr = imgs[i];
        graph.add_pass(format!("stage_{i}"), PassQueueType::Compute, |p| {
            p.read_image(
                prev,
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_READ,
            )
            .write_image(
                curr,
                ImageLayout::General,
                PipelineStage::COMPUTE_SHADER,
                AccessFlags::SHADER_WRITE,
                true,
            )
        });
    }
    let last = *imgs.last().unwrap();
    graph.add_pass("final_blit", PassQueueType::Graphics, |p| {
        p.read_image(
            last,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            swapchain,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
        .as_sink()
    });

    let compiled = graph.compile().unwrap();
    TransientHeapAliaser::verify_zero_overlap(&compiled.transient_allocations).unwrap();
    // 10 images unaliased vs 2 images peak live -> >= 75% VRAM savings!
    assert!(
        compiled.memory_savings_ratio() >= 0.75,
        "expected >= 75% VRAM savings, got {:.1}%",
        compiled.memory_savings_ratio() * 100.0
    );
    let timeline = TransientHeapAliaser::memory_timeline(
        &compiled.transient_allocations,
        compiled.execution_order.len(),
    );
    let peak_live = timeline.into_iter().max().unwrap_or(0);
    assert!(compiled.total_heap_bytes >= peak_live);
}

#[test]
fn test_transient_heap_multi_heap_spill_and_exhaustion() {
    let aliaser = TransientHeapAliaser::with_max_heap_size(1024 * 1024); // 1 MiB cap per heap
    let lifetimes = vec![
        ResourceLifetime {
            resource: nirvana_gpu::texture_atlas_glyphs::ResourceHandle(0),
            first_pass: 0,
            last_pass: 2,
            size_bytes: 700_000,
            alignment: 65_536,
            is_transient: true,
        },
        ResourceLifetime {
            resource: nirvana_gpu::texture_atlas_glyphs::ResourceHandle(1),
            first_pass: 1,
            last_pass: 3,
            size_bytes: 700_000,
            alignment: 65_536,
            is_transient: true,
        },
    ];
    // Overlapping lifetimes of 700 KB each exceed 1 MiB -> must spill into 2 heaps!
    let res = aliaser.alias_lifetimes(&lifetimes).unwrap();
    assert_eq!(res.heap_sizes.len(), 2);
    TransientHeapAliaser::verify_zero_overlap(&res.allocations).unwrap();

    // Single resource > max_heap_size must return TransientHeapExhausted.
    let huge = vec![ResourceLifetime {
        resource: nirvana_gpu::texture_atlas_glyphs::ResourceHandle(2),
        first_pass: 0,
        last_pass: 0,
        size_bytes: 2 * 1024 * 1024,
        alignment: 65_536,
        is_transient: true,
    }];
    assert!(matches!(
        aliaser.alias_lifetimes(&huge),
        Err(AtlasError::TransientHeapExhausted { .. })
    ));
}

#[test]
fn test_render_graph_automatic_vulkan_barriers_and_aliasing_barriers() {
    let mut graph = RenderGraph::new();
    let img_a = graph.create_transient_image("a", 512, 512, AtlasPixelFormat::ColorRgba8);
    let img_b = graph.create_transient_image("b", 512, 512, AtlasPixelFormat::ColorRgba8);
    let img_c = graph.create_transient_image("c", 512, 512, AtlasPixelFormat::ColorRgba8);
    let swapchain = graph.import_image(
        "swapchain",
        512,
        512,
        AtlasPixelFormat::ColorRgba8,
        ImageLayout::Undefined,
        Some(ImageLayout::PresentSrcKhr),
    );

    let p0 = graph.add_pass("write_a", PassQueueType::Graphics, |p| {
        p.write_image(
            img_a,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
    });
    let p1 = graph.add_pass("a_to_b", PassQueueType::Compute, |p| {
        p.read_image(
            img_a,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            img_b,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    // img_a's lifetime is [0, 1]; img_c starts at pass 2 and will alias img_a's offset 0!
    let p2 = graph.add_pass("b_to_c", PassQueueType::Compute, |p| {
        p.read_image(
            img_b,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            img_c,
            ImageLayout::General,
            PipelineStage::COMPUTE_SHADER,
            AccessFlags::SHADER_WRITE,
            true,
        )
    });
    let p3 = graph.add_pass("c_to_swapchain", PassQueueType::Graphics, |p| {
        p.read_image(
            img_c,
            ImageLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )
        .write_image(
            swapchain,
            ImageLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
            true,
        )
        .as_sink()
    });

    let compiled = graph.compile().unwrap();
    assert_eq!(compiled.execution_order, vec![p0, p1, p2, p3]);

    // p1 must transition img_a from ColorAttachmentOptimal -> ShaderReadOnlyOptimal.
    let p1_barriers = compiled.barriers_for_pass(p1);
    assert!(p1_barriers.iter().any(|b| {
        b.resource == img_a
            && b.old_layout == ImageLayout::ColorAttachmentOptimal
            && b.new_layout == ImageLayout::ShaderReadOnlyOptimal
    }));

    // img_c aliases img_a's heap range -> p2 must include an aliasing barrier for img_c!
    let alloc_a = compiled.allocation_for(img_a).unwrap();
    let alloc_c = compiled.allocation_for(img_c).unwrap();
    assert_eq!(alloc_a.offset_bytes, alloc_c.offset_bytes);
    let p2_barriers = compiled.barriers_for_pass(p2);
    assert!(
        p2_barriers
            .iter()
            .any(|b| b.resource == img_c && b.is_aliasing_barrier),
        "expected aliasing barrier for img_c reusing img_a's memory"
    );

    // Final barrier must transition swapchain -> PresentSrcKhr.
    assert!(compiled.final_barriers.iter().any(|b| {
        b.resource == swapchain && b.new_layout == ImageLayout::PresentSrcKhr
    }));
}

#[test]
fn test_gpu_atlas_frame_orchestrator_end_to_end() {
    let mut orch = GpuAtlasFrameOrchestrator::new(
        GlyphCacheConfig::default(),
        AtlasManagerConfig::standard_2048(AtlasPixelFormat::ColorRgba8, 32 * 1024 * 1024),
    )
    .unwrap();
    orch.begin_frame(FrameIndex(1));
    assert_eq!(orch.current_frame(), FrameIndex(1));

    let compiled = GpuAtlasFrameOrchestrator::build_standard_frame_graph(1920, 1080, true).unwrap();
    assert_eq!(compiled.execution_order.len(), 5);
    assert!(compiled.total_barrier_count() >= 5);
    assert!(compiled.final_barriers.iter().any(|b| b.new_layout == ImageLayout::PresentSrcKhr));
    let dot = compiled.format_dot_graph();
    assert!(dot.contains("atlas_upload"));
    assert!(dot.contains("composite_and_text"));
}
