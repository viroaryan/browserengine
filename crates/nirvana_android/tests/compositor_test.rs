//! Comprehensive integration tests for Phase 2/10 Decoupled Compositor (`S-01`..`S-18`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use nirvana_engine::compositor::{
    AnchorCandidate, CompositorCoordinator, CompositorEdges, CompositorPoint, CompositorRect,
    CompositorSharedState, CompositorSize, CompositorSnapshot, Edge, FlingConfig,
    FlingVelocityTracker, OverScroller, OverscrollAxisBehavior,
    OverscrollController, OverscrollEffectMode, PassiveTouchTracker, PinchZoomController,
    PullToRefreshConfig, PullToRefreshController, PullToRefreshPhase, ScrollAnchorTracker,
    ScrollAnimationKind, ScrollBehavior, ScrollSnapAlign, ScrollSnapSolver, ScrollSnapStop,
    ScrollSnapType, SmoothScrollAnimator, SmoothScrollRequest, SnapAlign, SnapAxis,
    SnapContainerConfig, SnapStrictness, SnapTargetArea, TouchActionFlags, TouchActionPolicy,
    TouchDispatchPath, TouchEventKind, TouchListenerRegion, ViewportConstraints,
};
use nirvana_engine::NirvanaEngine;

#[test]
fn s01_compositor_shared_state_lock_free_concurrent_consistency() {
    let shared = CompositorSharedState::new_shared();
    let stop = Arc::new(AtomicBool::new(false));

    let reader_shared = Arc::clone(&shared);
    let reader_stop = Arc::clone(&stop);
    let reader = thread::spawn(move || {
        let mut last_gen = 0u64;
        while !reader_stop.load(Ordering::Relaxed) {
            let snap = reader_shared.snapshot();
            // Verify tear-free invariant: writer always sets scroll_y == scroll_x * 2.0
            // and zoom_scale == 1.0 + (scroll_x / 1000.0).
            if snap.generation > 0 {
                assert!(snap.generation >= last_gen);
                last_gen = snap.generation;
                assert!(
                    (snap.scroll_y - snap.scroll_x * 2.0).abs() < 1e-3,
                    "torn read detected: scroll_x={}, scroll_y={}",
                    snap.scroll_x,
                    snap.scroll_y
                );
                let expected_zoom = 1.0 + snap.scroll_x / 1000.0;
                assert!(
                    (snap.zoom_scale - expected_zoom).abs() < 1e-3,
                    "torn zoom read: zoom={}, expected={}",
                    snap.zoom_scale,
                    expected_zoom
                );
            }
        }
    });

    for i in 1..=2000 {
        let sx = i as f32;
        let mut snap = CompositorSnapshot {
            scroll_x: sx,
            scroll_y: sx * 2.0,
            max_scroll_x: 5000.0,
            max_scroll_y: 10000.0,
            zoom_scale: 1.0 + sx / 1000.0,
            timestamp_ms: i as u64,
            ..Default::default()
        };
        snap.recompute_transform(CompositorSize::new(412.0, 915.0));
        shared.publish(&snap);
    }

    stop.store(true, Ordering::Relaxed);
    reader.join().expect("reader thread should join cleanly");

    let final_snap = shared.snapshot();
    assert_eq!(final_snap.generation, 2000);
    assert!((final_snap.scroll_x - 2000.0).abs() < 1e-4);
    assert!((final_snap.scroll_y - 4000.0).abs() < 1e-4);
    let packed = final_snap.pack_for_jni();
    assert!((packed[0] - 2000.0).abs() < 1e-4);
    assert!((packed[1] - 4000.0).abs() < 1e-4);
    assert!(shared.metrics().snapshots_published == 2000);
    assert!(shared.metrics().snapshots_read >= 1);
}

#[test]
fn s04_scroll_snap_solver_mandatory_proximity_padding_margin_and_stop_always() {
    let solver = ScrollSnapSolver::new();

    // 3 vertical cards of height 400px each in a 400px viewport.
    let container = SnapContainerConfig {
        snap_type: ScrollSnapType::from_css_str("y mandatory"),
        padding: CompositorEdges::new(20.0, 0.0, 0.0, 0.0),
        viewport_size: CompositorSize::new(360.0, 400.0),
        content_size: CompositorSize::new(360.0, 1400.0),
        proximity_threshold_px: 48.0,
    };

    let areas = vec![
        SnapTargetArea {
            id: 1,
            rect: CompositorRect::new(0.0, 0.0, 360.0, 400.0),
            margin: CompositorEdges::ZERO,
            align: ScrollSnapAlign::from_css_str("start"),
            stop: ScrollSnapStop::Normal,
        },
        SnapTargetArea {
            id: 2,
            rect: CompositorRect::new(0.0, 420.0, 360.0, 400.0),
            margin: CompositorEdges::new(10.0, 0.0, 0.0, 0.0),
            align: ScrollSnapAlign::from_css_str("start"),
            stop: ScrollSnapStop::Always,
        },
        SnapTargetArea {
            id: 3,
            rect: CompositorRect::new(0.0, 840.0, 360.0, 400.0),
            margin: CompositorEdges::ZERO,
            align: ScrollSnapAlign::from_css_str("start"),
            stop: ScrollSnapStop::Normal,
        },
    ];

    // Card 2 effective top = 420 - 10 (margin) = 410; minus padding 20 = 390.
    // Flinging from y=0 toward y=820 with high velocity must stop at Card 2 because `scroll-snap-stop: always`!
    let res = solver.solve(
        &container,
        &areas,
        CompositorPoint::new(0.0, 0.0),
        CompositorPoint::new(0.0, 820.0),
        CompositorPoint::new(0.0, 1800.0),
    );
    assert_eq!(res.snapped_y_id, Some(2));
    assert!((res.target_y.unwrap() - 390.0).abs() < 1e-3);

    // Proximity mode: should NOT snap if intended position is far from any snap point.
    let mut prox_container = container;
    prox_container.snap_type = ScrollSnapType::new(SnapAxis::Y, SnapStrictness::Proximity);
    prox_container.proximity_threshold_px = 30.0;
    let no_snap = solver.solve(
        &prox_container,
        &areas,
        CompositorPoint::new(0.0, 200.0),
        CompositorPoint::new(0.0, 220.0),
        CompositorPoint::ZERO,
    );
    assert!(!no_snap.has_snap());

    // Center alignment test.
    let center_container = SnapContainerConfig {
        snap_type: ScrollSnapType::new(SnapAxis::X, SnapStrictness::Mandatory),
        padding: CompositorEdges::ZERO,
        viewport_size: CompositorSize::new(400.0, 300.0),
        content_size: CompositorSize::new(1200.0, 300.0),
        proximity_threshold_px: 48.0,
    };
    let center_areas = vec![SnapTargetArea::new(
        10,
        CompositorRect::new(500.0, 0.0, 200.0, 300.0),
        ScrollSnapAlign::new(SnapAlign::None, SnapAlign::Center),
    )];
    // Center of area is 600; center of 400px viewport is 200 -> scroll_x = 400.
    let center_res = solver.solve(
        &center_container,
        &center_areas,
        CompositorPoint::ZERO,
        CompositorPoint::new(350.0, 0.0),
        CompositorPoint::ZERO,
    );
    assert!((center_res.target_x.unwrap() - 400.0).abs() < 1e-3);
}

#[test]
fn s05_smooth_scroll_animator_easing_retarget_and_cancel() {
    let mut anim = SmoothScrollAnimator::new();

    // Auto behavior jumps immediately.
    let auto_tick = anim.start(
        CompositorPoint::ZERO,
        SmoothScrollRequest {
            target: CompositorPoint::new(0.0, 500.0),
            behavior: ScrollBehavior::Auto,
            duration_ms: None,
            kind: ScrollAnimationKind::Programmatic,
        },
        0.0,
    );
    assert!(auto_tick.finished);
    assert!((auto_tick.position.y - 500.0).abs() < 1e-3);
    assert!(!anim.is_active());

    // Smooth behavior interpolates monotonically and supports retargeting.
    let start_tick = anim.start(
        CompositorPoint::ZERO,
        SmoothScrollRequest::smooth(0.0, 1000.0),
        100.0,
    );
    assert!(!start_tick.finished);
    assert!(anim.is_active());

    let mid_tick = anim.step(200.0);
    assert!(!mid_tick.finished);
    assert!(mid_tick.position.y > 0.0 && mid_tick.position.y < 1000.0);

    // Retarget mid-flight to y=1500.
    let retarget_tick = anim.retarget(CompositorPoint::new(0.0, 1500.0), 200.0);
    assert!(!retarget_tick.finished);
    assert!((retarget_tick.position.y - mid_tick.position.y).abs() < 1e-2);

    let end_tick = anim.step(1000.0);
    assert!(end_tick.finished);
    assert!((end_tick.position.y - 1500.0).abs() < 1e-2);

    // Cancel aborts active animation.
    anim.start(
        CompositorPoint::ZERO,
        SmoothScrollRequest::smooth(0.0, 800.0),
        1000.0,
    );
    assert!(anim.is_active());
    anim.cancel();
    assert!(!anim.is_active());
}

#[test]
fn s08_overscroll_controller_behavior_and_stretch_glow_physics() {
    let viewport = CompositorSize::new(400.0, 800.0);
    let mut ctrl = OverscrollController::new();
    ctrl.mode = OverscrollEffectMode::Stretch;

    // Auto: allows local stretch AND chaining.
    ctrl.set_behavior(OverscrollAxisBehavior::from_css_str("auto"));
    let res_auto = ctrl.on_pull(0.0, -120.0, viewport);
    assert!(res_auto.consumed_y.abs() > 0.0);
    assert!(res_auto.chained_y < 0.0);
    assert!(res_auto.signed_stretch_y < 0.0);
    assert!(ctrl.stretch_transform(viewport).d > 1.0);

    // Contain: allows local stretch, blocks chaining.
    ctrl.release_all();
    ctrl.set_behavior(OverscrollAxisBehavior::from_css_str("contain"));
    let res_contain = ctrl.on_pull(0.0, 120.0, viewport);
    assert!(res_contain.consumed_y.abs() > 0.0);
    assert_eq!(res_contain.chained_y, 0.0);
    assert!(res_contain.signed_stretch_y > 0.0);

    // None: blocks both local stretch and chaining.
    ctrl.set_behavior(OverscrollAxisBehavior::from_css_str("none"));
    let res_none = ctrl.on_pull(0.0, 120.0, viewport);
    assert_eq!(res_none.consumed_y, 0.0);
    assert_eq!(res_none.chained_y, 0.0);
    assert_eq!(res_none.signed_stretch_y, 0.0);

    // Glow mode + decay back to idle.
    ctrl.mode = OverscrollEffectMode::Glow;
    ctrl.set_behavior(OverscrollAxisBehavior::from_css_str("auto"));
    ctrl.on_absorb(Edge::Bottom, 2500.0, viewport);
    assert!(ctrl.edge_state(Edge::Bottom).glow_alpha > 0.0);
    for step_idx in 1..=60 {
        ctrl.step(step_idx as f64 * 16.0);
    }
    assert!(ctrl.edge_state(Edge::Bottom).glow_alpha < 1e-3);
}

#[test]
fn s09_touch_action_policy_chain_intersection_and_tap_delay() {
    let policy = TouchActionPolicy::new();

    let pan_x = TouchActionFlags::from_css_str("pan-x");
    let pan_y = TouchActionFlags::from_css_str("pan-y");
    let manip = TouchActionFlags::from_css_str("manipulation");
    let auto = TouchActionFlags::from_css_str("auto");

    // Child pan-x inside parent pan-y -> NONE.
    let intersected = policy.resolve_chain(&[pan_x, pan_y]);
    assert_eq!(intersected, TouchActionFlags::NONE);

    // Manipulation eliminates double-tap zoom delay while allowing pan & pinch.
    let eff_manip = policy.resolve_chain(&[auto, manip]);
    assert!(!policy.should_delay_tap_for_double_tap(eff_manip));
    let dec = policy.evaluate_gesture(eff_manip, 10.0, 15.0, false);
    assert!(dec.allow_scroll_x);
    assert!(dec.allow_scroll_y);
    assert!(dec.allow_pinch_zoom);
    assert!(!dec.allow_double_tap_zoom);

    // Directional pan-left: scrolling content right (dx > 0) = finger pan-left -> allowed;
    // scrolling content left (dx < 0) = finger pan-right -> blocked.
    let pan_left = TouchActionFlags::from_css_str("pan-left");
    assert!(policy.evaluate_gesture(pan_left, 10.0, 0.0, false).allow_scroll_x);
    assert!(!policy.evaluate_gesture(pan_left, -10.0, 0.0, false).allow_scroll_x);
}

#[test]
fn s10_passive_touch_tracker_fast_path_blocking_and_timeout_fallback() {
    let mut tracker = PassiveTouchTracker::new();
    tracker.set_ack_timeout_ms(200.0);

    // Passive listener never blocks fast path.
    tracker.register_listener(TouchListenerRegion {
        node_id: 1,
        kind: TouchEventKind::TouchStart,
        passive: true,
        rect: Some(CompositorRect::new(0.0, 0.0, 400.0, 400.0)),
    });
    assert_eq!(
        tracker.classify_touch(CompositorPoint::new(100.0, 100.0), TouchEventKind::TouchStart, 10.0),
        TouchDispatchPath::CompositorFastPath
    );

    // Non-passive listener blocks only inside its rect.
    tracker.register_listener(TouchListenerRegion {
        node_id: 2,
        kind: TouchEventKind::TouchStart,
        passive: false,
        rect: Some(CompositorRect::new(50.0, 50.0, 100.0, 100.0)),
    });
    assert_eq!(
        tracker.classify_touch(CompositorPoint::new(250.0, 250.0), TouchEventKind::TouchStart, 20.0),
        TouchDispatchPath::CompositorFastPath
    );
    assert_eq!(
        tracker.classify_touch(CompositorPoint::new(100.0, 100.0), TouchEventKind::TouchStart, 30.0),
        TouchDispatchPath::MainThreadBlocking { blocking_regions: 1 }
    );

    // If main thread stalls past 200ms, falls back to compositor scroll.
    assert_eq!(
        tracker.classify_touch(CompositorPoint::new(100.0, 100.0), TouchEventKind::TouchStart, 235.0),
        TouchDispatchPath::MainThreadTimedOutFallback
    );

    tracker.acknowledge_main_thread(false);
    tracker.unregister_node(2);
    assert_eq!(tracker.blocking_region_count(), 0);
}

#[test]
fn s11_pinch_zoom_controller_focal_point_visual_viewport_and_double_tap() {
    let mut pz = PinchZoomController::new(CompositorSize::new(400.0, 800.0));
    pz.set_constraints(ViewportConstraints {
        min_scale: 1.0,
        max_scale: 4.0,
        initial_scale: 1.0,
        user_scalable: true,
    });

    let layout_scroll = CompositorPoint::new(0.0, 200.0);
    let max_layout = CompositorPoint::new(0.0, 2000.0);
    let focal = CompositorPoint::new(200.0, 400.0);

    // Pinch 2x around center of screen (200, 400).
    // Document point under focal before pinch: (200, 200 + 400 = 600).
    pz.begin_pinch(focal, 100.0);
    let upd = pz.update_pinch(focal, 200.0, layout_scroll, max_layout);
    pz.end_pinch();

    assert!((upd.scale - 2.0).abs() < 1e-3);
    // After 2x zoom, focal_doc should still be at screen (200, 400):
    // doc_x = layout_scroll.x + visual_offset.x + 200 / 2.0 == 200 -> total_x == 100.
    let total_x = upd.layout_scroll.x + upd.visual_offset.x;
    let total_y = upd.layout_scroll.y + upd.visual_offset.y;
    assert!((total_x - 100.0).abs() < 1e-2);
    assert!((total_y - 400.0).abs() < 1e-2);

    let vv = pz.visual_viewport(upd.layout_scroll);
    assert!((vv.width - 200.0).abs() < 1e-2);
    assert!((vv.height - 400.0).abs() < 1e-2);

    // Double-tap while zoomed in -> zooms back out to min_scale (1.0).
    let plan_out = pz.plan_double_tap_zoom(focal, None, upd.layout_scroll, max_layout);
    assert!((plan_out.target_scale - 1.0).abs() < 1e-3);
}

#[test]
fn s12_fling_velocity_tracker_and_overscroller_physics() {
    let mut tracker = FlingVelocityTracker::new(FlingConfig::default());
    // Swipe upward (finger y decreases from 600 -> 400 over 50ms => -4000 px/s).
    for step in 0..=5 {
        let t = step as f64 * 10.0;
        let y = 600.0 - (step as f32 * 40.0);
        tracker.add_sample(200.0, y, t);
    }
    let vel = tracker.compute_velocity(52.0);
    assert!(vel.y < -3500.0 && vel.y > -4500.0);

    // OverScroller decelerates smoothly and hits max_bound cleanly.
    let mut scroller = OverScroller::new(FlingConfig::default());
    scroller.start_fling(
        CompositorPoint::new(0.0, 100.0),
        CompositorPoint::new(0.0, 3000.0),
        CompositorPoint::ZERO,
        CompositorPoint::new(0.0, 5000.0),
        0.0,
    );
    assert!(scroller.is_active());
    let mid = scroller.step(120.0);
    assert!(mid.position.y > 100.0);
    assert!(!mid.finished);

    // Advance to completion.
    let end = scroller.step(4000.0);
    assert!(end.finished);
    assert!(end.position.y <= 5000.0);
}

#[test]
fn s17_pull_to_refresh_state_machine_lifecycle() {
    let mut ptr = PullToRefreshController::new(PullToRefreshConfig {
        enabled: true,
        trigger_distance_px: 80.0,
        max_pull_px: 160.0,
        resistance: 1.5,
        settle_duration_ms: 200.0,
        min_refresh_duration_ms: 300.0,
    });

    assert_eq!(ptr.phase(), PullToRefreshPhase::Idle);

    // Small pull -> Pulling, releasing -> Cancelled -> settles to Idle.
    let s1 = ptr.on_pull(40.0, true, 10.0);
    assert_eq!(s1.phase, PullToRefreshPhase::Pulling);
    let rel1 = ptr.on_release(20.0);
    assert_eq!(rel1.phase, PullToRefreshPhase::Cancelled);
    assert!(!rel1.should_trigger_reload);
    let settled = ptr.step(250.0);
    assert_eq!(settled.phase, PullToRefreshPhase::Idle);

    // Deep pull -> ReadyToRefresh -> release triggers reload -> finish_refresh -> Idle.
    let s2 = ptr.on_pull(350.0, true, 300.0);
    assert_eq!(s2.phase, PullToRefreshPhase::ReadyToRefresh);
    let rel2 = ptr.on_release(310.0);
    assert_eq!(rel2.phase, PullToRefreshPhase::Refreshing);
    assert!(rel2.should_trigger_reload);

    // Finish early (before min_refresh_duration_ms=300ms): stays Refreshing until 610ms.
    ptr.finish_refresh(400.0);
    assert_eq!(ptr.step(450.0).phase, PullToRefreshPhase::Refreshing);
    assert_eq!(ptr.step(620.0).phase, PullToRefreshPhase::Completing);
    assert_eq!(ptr.step(850.0).phase, PullToRefreshPhase::Idle);
}

#[test]
fn s18_scroll_anchor_tracker_preserves_position_across_relayout() {
    let mut tracker = ScrollAnchorTracker::new();
    let viewport = CompositorSize::new(360.0, 640.0);
    let candidates = vec![
        AnchorCandidate {
            node_id: 1,
            rect: CompositorRect::new(0.0, 0.0, 360.0, 200.0),
            is_visible: true,
            is_excluded: false,
            depth: 1,
            has_content: true,
        },
        AnchorCandidate {
            node_id: 2,
            rect: CompositorRect::new(0.0, 220.0, 360.0, 120.0),
            is_visible: true,
            is_excluded: true, // overflow-anchor: none
            depth: 2,
            has_content: true,
        },
        AnchorCandidate {
            node_id: 3,
            rect: CompositorRect::new(0.0, 350.0, 360.0, 400.0),
            is_visible: true,
            is_excluded: false,
            depth: 2,
            has_content: true,
        },
    ];

    // At scroll_y=0, anchoring is suppressed.
    assert!(tracker
        .select_anchor(CompositorPoint::ZERO, viewport, &candidates)
        .is_none());

    // At scroll_y=300, node 2 is excluded so node 3 is selected.
    let selected = tracker
        .select_anchor(CompositorPoint::new(0.0, 300.0), viewport, &candidates)
        .expect("should select node 3");
    assert_eq!(selected.node_id, 3);

    // Late image above node 3 pushes node 3 down by 180px (350 -> 530).
    let adj = tracker
        .compute_adjustment(
            &[(3, CompositorRect::new(0.0, 530.0, 360.0, 400.0))],
            CompositorPoint::new(0.0, 300.0),
            CompositorPoint::new(0.0, 2000.0),
        )
        .expect("should produce anchor adjustment");
    assert_eq!(adj.anchor_node_id, 3);
    assert!((adj.delta_y - 180.0).abs() < 1e-3);
}

#[test]
fn coordinator_and_engine_integration_live_wiring() {
    let mut coord = CompositorCoordinator::new(CompositorSize::new(400.0, 800.0));
    coord.set_viewport_metrics(
        CompositorSize::new(400.0, 800.0),
        CompositorPoint::new(0.0, 2400.0),
        1.0,
        2.0,
    );

    let path = coord.on_touch_down(CompositorPoint::new(200.0, 600.0), 0.0);
    assert_eq!(path, TouchDispatchPath::CompositorFastPath);
    coord.on_touch_move(CompositorPoint::new(200.0, 450.0), TouchActionFlags::AUTO, 16.0);
    coord.on_touch_move(CompositorPoint::new(200.0, 300.0), TouchActionFlags::AUTO, 32.0);
    let _ = coord.on_touch_up(36.0);
    let frame = coord.tick_frame(52.0);
    assert!(frame.layout_scroll.y > 0.0);
    assert!(coord.shared.snapshot().scroll_y > 0.0);

    // Verify NirvanaEngine live wiring (`CompositorSharedState`, `PinchZoomController`, `ScrollAnchorTracker`).
    let mut engine = NirvanaEngine::new(400, 800);
    engine.load_html("<html><body style='height:2400px'><div>Hello Compositor</div></body></html>", None);
    engine.render();
    let shared = engine.compositor_shared_state();
    engine.scroll_to(0.0, 320.0);
    let snap = shared.snapshot();
    assert!((snap.scroll_y - 320.0).abs() < 1e-2);
    assert!((engine.pinch_zoom_controller().scale() - 1.0).abs() < 1e-3);
    assert!(engine.scroll_anchor_tracker().active_anchor().is_none());
}
