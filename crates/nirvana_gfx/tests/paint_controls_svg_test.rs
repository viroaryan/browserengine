use nirvana_gfx::paint_controls_svg::{
    AccentColor, CaretSpec, CheckboxValue, ClipPathRasterizer, ClipPathShape, ConicGradientSpec,
    ControlKind, ControlState, ControlTheme, DitherMode, DitheredGradientPainter, FillRule,
    FocusRingSpec, FocusRingStyle, ForeignHtmlBlock, GradientColorRamp, GradientInterpolation,
    GradientSpec, GradientSpread, GradientStop, GradientStopSummary, LinearGradientSpec,
    MeterRegion, MeterSpec, NativeControlPainter, PaintSurface, Point2D, PreserveAspectRatio,
    ProgressSpec, RadialGradientSpec, Radii2D, RangeOrientation, RangeSpec, RangeTickMark, Rect2D,
    Rgba8, SelectSpec, SelectionHandleKind, SelectionHandleSpec, SelectionRangeSpec,
    SvgEmbeddedPainter, SvgForeignObjectBox, SvgNode, SvgNodeKind, SvgPaint, SvgStyleProps,
    SvgSymbolRegistry, SvgUseError, SvgUseResolver, SvgViewBox, Transform2D, dither_threshold,
    normalize_css_gradient_stops, parse_svg_path_data,
};

#[test]
fn test_checkbox_states_and_custom_accent_contrast() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let rect = Rect2D::new(10.0, 10.0, 24.0, 24.0);

    // Unchecked
    let mut s_unchecked = PaintSurface::filled(44, 44, Rgba8::WHITE);
    let m_u = painter.paint_control(
        &mut s_unchecked,
        rect,
        &ControlKind::Checkbox(CheckboxValue::Unchecked),
        &ControlState::normal(),
    );
    assert!(m_u.pixels_touched > 40);
    // Center of unchecked checkbox should remain white surface
    assert_eq!(s_unchecked.pixel(22, 22), Rgba8::WHITE);

    // Checked
    let mut s_checked = PaintSurface::filled(44, 44, Rgba8::WHITE);
    let m_c = painter.paint_control(
        &mut s_checked,
        rect,
        &ControlKind::Checkbox(CheckboxValue::Checked),
        &ControlState::normal(),
    );
    assert!(m_c.pixels_touched > 200);
    // Near top-left corner inside box should be Chrome blue accent
    let corner_px = s_checked.pixel(14, 14);
    assert!(corner_px.b > corner_px.r + 60, "expected blue accent, got {corner_px:?}");
    // Checkmark vertex at (10 + 24*0.42, 10 + 24*0.73) = (20, 27) should be white/light
    let check_px = s_checked.pixel(20, 27);
    assert!(check_px.r > 180 && check_px.g > 180 && check_px.b > 180, "expected light checkmark, got {check_px:?}");

    // Indeterminate
    let mut s_indet = PaintSurface::filled(44, 44, Rgba8::WHITE);
    painter.paint_control(
        &mut s_indet,
        rect,
        &ControlKind::Checkbox(CheckboxValue::Indeterminate),
        &ControlState::normal(),
    );
    let bar_px = s_indet.pixel(22, 22);
    assert!(bar_px.r > 200 && bar_px.g > 200 && bar_px.b > 200, "expected light indeterminate bar");

    // Disabled checked should use muted grey instead of vibrant blue
    let mut s_dis = PaintSurface::filled(44, 44, Rgba8::WHITE);
    painter.paint_control(
        &mut s_dis,
        rect,
        &ControlKind::Checkbox(CheckboxValue::Checked),
        &ControlState::disabled(),
    );
    let dis_px = s_dis.pixel(14, 14);
    assert!((dis_px.b as i32 - dis_px.r as i32).abs() < 20, "disabled checkbox should be muted, got {dis_px:?}");

    // Bright yellow custom accent should automatically pick dark contrasting checkmark
    let yellow_accent = AccentColor::Custom(Rgba8::rgb(255, 235, 59));
    let fg = yellow_accent.contrasting_foreground(ControlTheme::Light);
    assert!(fg.r < 60 && fg.g < 60 && fg.b < 60, "bright accent should choose dark foreground");
}

#[test]
fn test_radio_button_light_and_dark_themes() {
    let rect = Rect2D::new(12.0, 12.0, 24.0, 24.0);

    let light_painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let mut s_off = PaintSurface::filled(48, 48, Rgba8::WHITE);
    light_painter.paint_control(
        &mut s_off,
        rect,
        &ControlKind::Radio { checked: false },
        &ControlState::normal(),
    );
    assert_eq!(s_off.pixel(24, 24), Rgba8::WHITE);

    let mut s_on = PaintSurface::filled(48, 48, Rgba8::WHITE);
    light_painter.paint_control(
        &mut s_on,
        rect,
        &ControlKind::Radio { checked: true },
        &ControlState::normal(),
    );
    let center = s_on.pixel(24, 24);
    assert!(center.b > 180 && center.r < 80, "expected blue inner radio dot, got {center:?}");

    let dark_painter = NativeControlPainter::new(ControlTheme::Dark, AccentColor::Auto);
    let mut s_dark = PaintSurface::filled(48, 48, Rgba8::from_hex_rgb(0x121212));
    let metrics = dark_painter.paint_control(
        &mut s_dark,
        rect,
        &ControlKind::Radio { checked: true },
        &ControlState::normal(),
    );
    assert!(metrics.pixels_touched > 150);
    assert!(metrics.accent_contrast_ratio >= 4.5);
}

#[test]
fn test_range_slider_horizontal_vertical_ticks_and_rtl() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);

    // Horizontal with ticks at 50%
    let mut spec = RangeSpec::new(0.0, 100.0, 50.0);
    spec.ticks = vec![
        RangeTickMark { value: 0.0 },
        RangeTickMark { value: 25.0 },
        RangeTickMark { value: 50.0 },
        RangeTickMark { value: 75.0 },
        RangeTickMark { value: 100.0 },
    ];
    let rect = Rect2D::new(10.0, 10.0, 160.0, 28.0);
    let mut surf = PaintSurface::filled(180, 48, Rgba8::WHITE);
    let m = painter.paint_control(
        &mut surf,
        rect,
        &ControlKind::Range(spec.clone()),
        &ControlState::normal(),
    );
    assert!(m.pixels_touched > 300);
    // Left of thumb (x=45, cy=24) should be active blue; right of thumb (x=135, cy=24) should be inactive gray
    let left_track = surf.pixel(45, 24);
    let right_track = surf.pixel(135, 24);
    assert!(left_track.b > left_track.r + 50, "left track should be active blue, got {left_track:?}");
    assert!((right_track.b as i32 - right_track.r as i32).abs() < 25, "right track should be inactive gray, got {right_track:?}");

    // RTL flips active side to the right
    let mut surf_rtl = PaintSurface::filled(180, 48, Rgba8::WHITE);
    let rtl_state = ControlState {
        rtl: true,
        ..ControlState::normal()
    };
    painter.paint_control(&mut surf_rtl, rect, &ControlKind::Range(spec), &rtl_state);
    let rtl_right = surf_rtl.pixel(135, 24);
    assert!(rtl_right.b > rtl_right.r + 50, "RTL right track should be active blue, got {rtl_right:?}");

    // Vertical slider
    let mut vspec = RangeSpec::new(0.0, 100.0, 75.0);
    vspec.orientation = RangeOrientation::Vertical;
    let mut surf_v = PaintSurface::filled(48, 160, Rgba8::WHITE);
    let mv = painter.paint_control(
        &mut surf_v,
        Rect2D::new(10.0, 10.0, 28.0, 140.0),
        &ControlKind::Range(vspec),
        &ControlState::normal(),
    );
    assert!(mv.pixels_touched > 250);
}

#[test]
fn test_select_chevron_open_closed_and_rtl() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let rect = Rect2D::new(8.0, 8.0, 140.0, 32.0);

    let mut closed = PaintSurface::filled(160, 48, Rgba8::WHITE);
    let mut open = PaintSurface::filled(160, 48, Rgba8::WHITE);

    painter.paint_control(
        &mut closed,
        rect,
        &ControlKind::Select(SelectSpec {
            open: false,
            ..SelectSpec::default()
        }),
        &ControlState::normal(),
    );
    painter.paint_control(
        &mut open,
        rect,
        &ControlKind::Select(SelectSpec {
            open: true,
            ..SelectSpec::default()
        }),
        &ControlState::normal(),
    );
    assert_ne!(closed.pixels, open.pixels, "open and closed chevrons should differ");

    let mut rtl = PaintSurface::filled(160, 48, Rgba8::WHITE);
    painter.paint_control(
        &mut rtl,
        rect,
        &ControlKind::Select(SelectSpec::default()),
        &ControlState {
            rtl: true,
            ..ControlState::normal()
        },
    );
    assert_ne!(closed.pixels, rtl.pixels, "RTL chevron should be on opposite side");
}

#[test]
fn test_progress_determinate_and_indeterminate() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let rect = Rect2D::new(10.0, 16.0, 120.0, 10.0);

    let mut det = PaintSurface::filled(140, 40, Rgba8::WHITE);
    painter.paint_control(
        &mut det,
        rect,
        &ControlKind::Progress(ProgressSpec::determinate(0.5, 1.0)),
        &ControlState::normal(),
    );
    let filled_px = det.pixel(35, 21);
    let empty_px = det.pixel(105, 21);
    assert!(filled_px.b > filled_px.r + 50, "progress bar left half should be accent blue");
    assert!((empty_px.b as i32 - empty_px.r as i32).abs() < 25, "progress bar right half should be track gray");

    let mut ind0 = PaintSurface::filled(140, 40, Rgba8::WHITE);
    let mut ind1 = PaintSurface::filled(140, 40, Rgba8::WHITE);
    painter.paint_control(
        &mut ind0,
        rect,
        &ControlKind::Progress(ProgressSpec::indeterminate(0.2)),
        &ControlState::normal(),
    );
    painter.paint_control(
        &mut ind1,
        rect,
        &ControlKind::Progress(ProgressSpec::indeterminate(0.75)),
        &ControlState::normal(),
    );
    assert_ne!(ind0.pixels, ind1.pixels, "indeterminate progress phases should animate position");
}

#[test]
fn test_meter_optimum_suboptimum_even_less_good_colors() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let rect = Rect2D::new(10.0, 12.0, 120.0, 12.0);

    let mk_meter = |val: f32| MeterSpec {
        value: val,
        min: 0.0,
        max: 100.0,
        low: Some(30.0),
        high: Some(70.0),
        optimum: Some(85.0), // high is optimal
    };

    let opt = mk_meter(85.0);
    let sub = mk_meter(50.0);
    let bad = mk_meter(20.0);
    assert_eq!(opt.region(), MeterRegion::Optimum);
    assert_eq!(sub.region(), MeterRegion::Suboptimum);
    assert_eq!(bad.region(), MeterRegion::EvenLessGood);

    // Also test low-optimum inversion
    let low_opt = MeterSpec {
        value: 85.0,
        min: 0.0,
        max: 100.0,
        low: Some(30.0),
        high: Some(70.0),
        optimum: Some(15.0),
    };
    assert_eq!(low_opt.region(), MeterRegion::EvenLessGood);

    let mut s_opt = PaintSurface::filled(140, 36, Rgba8::WHITE);
    let mut s_sub = PaintSurface::filled(140, 36, Rgba8::WHITE);
    let mut s_bad = PaintSurface::filled(140, 36, Rgba8::WHITE);

    painter.paint_control(&mut s_opt, rect, &ControlKind::Meter(opt), &ControlState::normal());
    painter.paint_control(&mut s_sub, rect, &ControlKind::Meter(sub), &ControlState::normal());
    painter.paint_control(&mut s_bad, rect, &ControlKind::Meter(bad), &ControlState::normal());

    let p_opt = s_opt.pixel(20, 18);
    let p_sub = s_sub.pixel(20, 18);
    let p_bad = s_bad.pixel(20, 18);

    // Optimum is green (g > r && g > b), Suboptimum is amber (r > g > b), EvenLessGood is red (r > g && r > b)
    assert!(p_opt.g > p_opt.r && p_opt.g > p_opt.b, "expected green optimum, got {p_opt:?}");
    assert!(p_sub.r > 200 && p_sub.g > 120 && p_sub.b < 40, "expected amber suboptimum, got {p_sub:?}");
    assert!(p_bad.r > 180 && p_bad.g < 80 && p_bad.b < 80, "expected red even-less-good, got {p_bad:?}");
}

#[test]
fn test_dual_ring_high_contrast_focus_visible() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let rect = Rect2D::new(20.0, 20.0, 40.0, 24.0);

    // Paint on mid-gray background so both white inner ring and dark outer ring are clearly visible
    let bg = Rgba8::rgb(128, 128, 128);
    let mut surf = PaintSurface::filled(80, 64, bg);
    let metrics = painter.paint_control(
        &mut surf,
        rect,
        &ControlKind::Button {
            primary: false,
            border_radius: 4.0,
        },
        &ControlState::focus_visible(),
    );
    assert!(metrics.focus_ring_painted);

    // Sample horizontally outward from right edge (x = 60):
    // offset = 2px -> inner white ring around x=62..64, outer dark ring around x=64..66
    let mut saw_light_inner = false;
    let mut saw_dark_outer = false;
    for x in 61..68 {
        let p = surf.pixel(x, 32);
        if p.r > 200 && p.g > 200 && p.b > 200 {
            saw_light_inner = true;
        }
        if p.r < 60 && p.g < 60 && p.b < 60 {
            saw_dark_outer = true;
        }
    }
    assert!(saw_light_inner, "expected bright inner focus ring");
    assert!(saw_dark_outer, "expected dark outer focus ring");

    // Solid ring style also works
    let mut solid_surf = PaintSurface::filled(80, 64, Rgba8::WHITE);
    let mut ring = FocusRingSpec::for_palette(&painter.palette, Radii2D::uniform(4.0), 1.0);
    ring.style = FocusRingStyle::Solid;
    let n = painter.paint_focus_ring(&mut solid_surf, rect, &ring);
    assert!(n > 80);
}

#[test]
fn test_text_selection_highlight_and_android_teardrop_handles() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let mut surf = PaintSurface::filled(160, 90, Rgba8::WHITE);

    let range = SelectionRangeSpec {
        rects: vec![Rect2D::new(30.0, 20.0, 100.0, 18.0)],
        highlight_color: None,
        start_handle: Some(SelectionHandleSpec::new(
            SelectionHandleKind::LeftTeardrop,
            30.0,
            38.0,
            10.0,
        )),
        end_handle: Some(SelectionHandleSpec::new(
            SelectionHandleKind::RightTeardrop,
            130.0,
            38.0,
            10.0,
        )),
        caret: Some(CaretSpec {
            x: 130.0,
            y: 20.0,
            height: 18.0,
            width: 2.0,
            color: None,
        }),
    };
    let touched = painter.paint_selection_range(&mut surf, &range);
    assert!(touched > 1500);

    // Highlight interior should be tinted blue over white
    let hl = surf.pixel(80, 28);
    assert!(hl.b > hl.r, "selection highlight should be tinted blue, got {hl:?}");

    // Left teardrop bulb is centered at (anchor_x - r, anchor_y + r) = (20, 48)
    let left_bulb = surf.pixel(20, 48);
    assert!(left_bulb.b > 180 && left_bulb.r < 80, "left teardrop bulb should be accent blue, got {left_bulb:?}");

    // Right teardrop bulb is centered at (anchor_x + r, anchor_y + r) = (140, 48)
    let right_bulb = surf.pixel(140, 48);
    assert!(right_bulb.b > 180 && right_bulb.r < 80, "right teardrop bulb should be accent blue, got {right_bulb:?}");

    // Center insertion teardrop
    let mut s_center = PaintSurface::filled(80, 80, Rgba8::WHITE);
    let c_touched = painter.paint_selection_handle(
        &mut s_center,
        &SelectionHandleSpec::new(SelectionHandleKind::CenterInsertion, 40.0, 20.0, 10.0),
    );
    assert!(c_touched > 250);
    let c_bulb = s_center.pixel(40, 34);
    assert!(c_bulb.b > 180 && c_bulb.r < 80, "center insertion bulb should be accent blue");
}

#[test]
fn test_switch_button_and_invalid_text_field() {
    let painter = NativeControlPainter::new(ControlTheme::Light, AccentColor::Auto);
    let mut surf = PaintSurface::filled(160, 120, Rgba8::WHITE);

    let m_sw = painter.paint_control(
        &mut surf,
        Rect2D::new(10.0, 10.0, 44.0, 24.0),
        &ControlKind::Switch { checked: true },
        &ControlState::normal(),
    );
    assert!(m_sw.pixels_touched > 400);

    let m_btn = painter.paint_control(
        &mut surf,
        Rect2D::new(10.0, 44.0, 80.0, 28.0),
        &ControlKind::Button {
            primary: true,
            border_radius: 6.0,
        },
        &ControlState::normal(),
    );
    assert!(m_btn.pixels_touched > 1500);

    let m_tf = painter.paint_control(
        &mut surf,
        Rect2D::new(10.0, 82.0, 120.0, 28.0),
        &ControlKind::TextField {
            border_radius: 4.0,
            invalid: true,
        },
        &ControlState::normal(),
    );
    assert!(m_tf.pixels_touched > 500);
    // Top border of invalid text field should be red
    let border_px = surf.pixel(60, 82);
    assert!(border_px.r > 180 && border_px.g < 90, "invalid text field border should be red, got {border_px:?}");
}

#[test]
fn test_clip_path_inset_with_rounded_corners() {
    let shape = ClipPathShape::parse("inset(10px 15px 10px 15px round 12px)").unwrap();
    let rast = ClipPathRasterizer::default();
    let ref_box = Rect2D::new(0.0, 0.0, 100.0, 80.0);
    let mask = rast.rasterize_mask(&shape, ref_box, 100, 80);

    // Center is fully opaque
    assert_eq!(mask.coverage_at(50, 40), 255);
    // Outside inset margin is 0
    assert_eq!(mask.coverage_at(5, 40), 0);
    assert_eq!(mask.coverage_at(50, 4), 0);
    // Rounded corner tip at (15, 10) should be clipped out (0)
    assert_eq!(mask.coverage_at(15, 10), 0);
    // Must have anti-aliased partial coverage pixels along the rounded corners
    assert!(mask.antialiased_edge_count() > 20);
    assert!(rast.hit_test(&shape, ref_box, 50.0, 40.0));
    assert!(!rast.hit_test(&shape, ref_box, 16.0, 11.0));
}

#[test]
fn test_clip_path_circle_and_ellipse_keywords() {
    let rast = ClipPathRasterizer::default();
    let ref_box = Rect2D::new(0.0, 0.0, 100.0, 60.0);

    // circle(closest-side at 50% 50%) -> radius = 30
    let c_shape = ClipPathShape::parse("circle(closest-side at center center)").unwrap();
    let c_mask = rast.rasterize_mask(&c_shape, ref_box, 100, 60);
    assert_eq!(c_mask.coverage_at(50, 30), 255);
    assert_eq!(c_mask.coverage_at(10, 30), 0);
    assert!(c_mask.antialiased_edge_count() > 40);
    assert!(rast.hit_test(&c_shape, ref_box, 50.0, 30.0));
    assert!(!rast.hit_test(&c_shape, ref_box, 15.0, 30.0));

    // ellipse(40% 30% at 50% 50%) -> rx=40, ry=18
    let e_shape = ClipPathShape::parse("ellipse(40% 30% at 50% 50%)").unwrap();
    let e_mask = rast.rasterize_mask(&e_shape, ref_box, 100, 60);
    assert_eq!(e_mask.coverage_at(50, 30), 255);
    assert_eq!(e_mask.coverage_at(85, 30), 255); // dx=35 < rx=40
    assert_eq!(e_mask.coverage_at(50, 5), 0); // dy=25 > ry=18
    assert!(e_mask.antialiased_edge_count() > 40);
}

#[test]
fn test_clip_path_polygon_evenodd_vs_nonzero_star() {
    // 5-pointed self-intersecting star: center pentagon has winding=2 (filled in NonZero, hollow in EvenOdd)
    let star_coords = "50% 5%, 65% 95%, 5% 35%, 95% 35%, 35% 95%";
    let poly_eo = ClipPathShape::parse(&format!("polygon(evenodd, {star_coords})")).unwrap();
    let poly_nz = ClipPathShape::parse(&format!("polygon(nonzero, {star_coords})")).unwrap();
    assert!(matches!(&poly_eo, ClipPathShape::Polygon(p) if p.fill_rule == FillRule::EvenOdd));
    assert!(matches!(&poly_nz, ClipPathShape::Polygon(p) if p.fill_rule == FillRule::NonZero));

    let rast = ClipPathRasterizer::default();
    let ref_box = Rect2D::new(0.0, 0.0, 100.0, 100.0);

    let mask_eo = rast.rasterize_mask(&poly_eo, ref_box, 100, 100);
    let mask_nz = rast.rasterize_mask(&poly_nz, ref_box, 100, 100);

    // Center of star (50, 50): hollow under EvenOdd, solid under NonZero!
    assert_eq!(mask_eo.coverage_at(50, 50), 0, "star center must be hollow under evenodd");
    assert_eq!(mask_nz.coverage_at(50, 50), 255, "star center must be filled under nonzero");
    // Top point of star (50, 20): filled under both
    assert_eq!(mask_eo.coverage_at(50, 20), 255);
    assert_eq!(mask_nz.coverage_at(50, 20), 255);

    assert!(!rast.hit_test(&poly_eo, ref_box, 50.0, 50.0));
    assert!(rast.hit_test(&poly_nz, ref_box, 50.0, 50.0));
}

#[test]
fn test_clip_path_svg_path_all_commands_and_arcs() {
    // Exercises M, H, V, L, C, S, Q, T, A (including compact arc flags 01), and Z
    let d = "M 10 20 H 40 C 50 20 55 10 65 10 S 80 20 85 30 Q 90 45 80 60 T 60 80 A 20 20 0 0120 80 L 10 50 V 20 Z";
    let cmds = parse_svg_path_data(d).unwrap();
    assert!(cmds.len() >= 10);

    let shape = ClipPathShape::parse(&format!("path(nonzero, \"{d}\")")).unwrap();
    let rast = ClipPathRasterizer::default();
    let ref_box = Rect2D::new(0.0, 0.0, 100.0, 100.0);
    let mask = rast.rasterize_mask(&shape, ref_box, 100, 100);

    assert_eq!(mask.coverage_at(50, 50), 255);
    assert_eq!(mask.coverage_at(2, 2), 0);
    assert!(mask.antialiased_edge_count() > 50, "curved SVG path should have smooth AA edges");

    // Apply clip-path directly to a solid red surface
    let mut surf = PaintSurface::filled(100, 100, Rgba8::rgb(220, 40, 40));
    rast.apply_clip_path(&mut surf, &shape, ref_box);
    assert_eq!(surf.pixel(50, 50).a, 255);
    assert_eq!(surf.pixel(2, 2).a, 0);
}

#[test]
fn test_svg_use_transforms_symbol_viewbox_and_current_color() {
    // Symbol with viewBox="0 0 20 20" containing a rect with fill="currentColor"
    let icon_symbol = SvgNode::new(SvgNodeKind::Symbol {
        view_box: Some(SvgViewBox::new(0.0, 0.0, 20.0, 20.0)),
        preserve_aspect_ratio: PreserveAspectRatio::default(),
        children: vec![SvgNode::new(SvgNodeKind::Rect {
            x: 2.0,
            y: 2.0,
            width: 16.0,
            height: 16.0,
            rx: 0.0,
            ry: 0.0,
        })
        .with_style(SvgStyleProps::default().with_fill(SvgPaint::CurrentColor))],
    })
    .with_id("badge");

    let defs = SvgNode::new(SvgNodeKind::Defs {
        children: vec![icon_symbol],
    });

    // Two <use> instances with different positions, sizes, and inherited `color`
    let use_red = SvgNode::new(SvgNodeKind::Use {
        href: "#badge".to_string(),
        x: 10.0,
        y: 10.0,
        width: Some(40.0),
        height: Some(40.0),
    })
    .with_style(SvgStyleProps::default().with_color(Rgba8::rgb(230, 30, 30)));

    let use_green = SvgNode::new(SvgNodeKind::Use {
        href: "#badge".to_string(),
        x: 60.0,
        y: 10.0,
        width: Some(40.0),
        height: Some(40.0),
    })
    .with_style(SvgStyleProps::default().with_color(Rgba8::rgb(20, 180, 60)));

    let root = SvgNode::new(SvgNodeKind::Group {
        children: vec![defs, use_red, use_green],
    });

    let mut surf = PaintSurface::filled(120, 60, Rgba8::WHITE);
    let painter = SvgEmbeddedPainter::default();
    let report = painter.paint_svg_tree(&mut surf, &root, None);

    assert_eq!(report.use_instances_resolved, 2);
    assert_eq!(report.shapes_painted, 2);
    assert_eq!(report.cycles_blocked, 0);

    // Center of first badge (30, 30) should be red; center of second (80, 30) should be green
    assert_eq!(surf.pixel(30, 30), Rgba8::rgb(230, 30, 30));
    assert_eq!(surf.pixel(80, 30), Rgba8::rgb(20, 180, 60));
    // Margin outside badges remains white
    assert_eq!(surf.pixel(2, 2), Rgba8::WHITE);
}

#[test]
fn test_svg_use_cycle_safety_and_diamond_reuse() {
    let mut registry = SvgSymbolRegistry::new();

    // Mutual cycle: #a -> #b -> #a
    registry.register(
        "a",
        SvgNode::new(SvgNodeKind::Group {
            children: vec![SvgNode::new(SvgNodeKind::Use {
                href: "#b".to_string(),
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            })],
        })
        .with_id("a"),
    );
    registry.register(
        "b",
        SvgNode::new(SvgNodeKind::Group {
            children: vec![SvgNode::new(SvgNodeKind::Use {
                href: "#a".to_string(),
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            })],
        })
        .with_id("b"),
    );

    // Self cycle: #self_loop -> #self_loop
    registry.register(
        "self_loop",
        SvgNode::new(SvgNodeKind::Use {
            href: "#self_loop".to_string(),
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        })
        .with_id("self_loop"),
    );

    // Valid diamond DAG: #d_left -> #leaf, #d_right -> #leaf (NOT a cycle!)
    registry.register(
        "leaf",
        SvgNode::new(SvgNodeKind::Rect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
            rx: 0.0,
            ry: 0.0,
        })
        .with_id("leaf"),
    );
    registry.register(
        "d_left",
        SvgNode::new(SvgNodeKind::Use {
            href: "#leaf".to_string(),
            x: 0.0,
            y: 0.0,
            width: None,
            height: None,
        })
        .with_id("d_left"),
    );
    registry.register(
        "d_right",
        SvgNode::new(SvgNodeKind::Use {
            href: "#leaf".to_string(),
            x: 20.0,
            y: 0.0,
            width: None,
            height: None,
        })
        .with_id("d_right"),
    );

    let resolver = SvgUseResolver::default();
    assert!(matches!(
        resolver.validate_use_href("#a", &registry),
        Err(SvgUseError::CycleDetected { .. })
    ));
    assert!(matches!(
        resolver.validate_use_href("#self_loop", &registry),
        Err(SvgUseError::CycleDetected { .. })
    ));
    assert!(matches!(
        resolver.validate_use_href("#missing", &registry),
        Err(SvgUseError::MissingTarget(_))
    ));
    assert!(resolver.validate_use_href("#d_left", &registry).is_ok());

    // Scene combining cycle + diamond reuse must terminate cleanly, block cycles, and paint both diamond leaves
    let scene = SvgNode::new(SvgNodeKind::Group {
        children: vec![
            SvgNode::new(SvgNodeKind::Use {
                href: "#a".to_string(),
                x: 0.0,
                y: 0.0,
                width: None,
                height: None,
            }),
            SvgNode::new(SvgNodeKind::Use {
                href: "#d_left".to_string(),
                x: 5.0,
                y: 5.0,
                width: None,
                height: None,
            }),
            SvgNode::new(SvgNodeKind::Use {
                href: "#d_right".to_string(),
                x: 5.0,
                y: 5.0,
                width: None,
                height: None,
            }),
        ],
    });
    let (resolved, report) = resolver.resolve_scene(&scene, &registry);
    assert_eq!(report.cycles_blocked.len(), 1);
    assert_eq!(resolved.len(), 2, "both diamond leaf rects must resolve");
}

#[test]
fn test_svg_foreign_object_viewport_clipping_and_compositing() {
    // Oversized HTML surface (80x80) placed inside a 40x30 <foreignObject> with overflow_hidden=true
    let html_surf = PaintSurface::filled(80, 80, Rgba8::rgb(40, 120, 220));
    let fo = SvgForeignObjectBox::from_surface(20.0, 15.0, 40.0, 30.0, html_surf);

    // Also test HtmlBlocks content with a block extending past the viewport
    let fo_blocks = SvgForeignObjectBox::from_blocks(
        70.0,
        15.0,
        30.0,
        30.0,
        Some(Rgba8::rgb(240, 240, 240)),
        vec![ForeignHtmlBlock {
            rect: Rect2D::new(5.0, 5.0, 50.0, 20.0), // overflows right edge of 30px viewport
            fill: Rgba8::rgb(200, 60, 40),
            border_color: Some(Rgba8::BLACK),
            border_width: 1.0,
            border_radius: 3.0,
        }],
    );

    let root = SvgNode::new(SvgNodeKind::Group {
        children: vec![
            SvgNode::new(SvgNodeKind::ForeignObject(fo)),
            SvgNode::new(SvgNodeKind::ForeignObject(fo_blocks)),
        ],
    });

    let mut surf = PaintSurface::filled(120, 60, Rgba8::WHITE);
    let painter = SvgEmbeddedPainter::default();
    let report = painter.paint_svg_tree(&mut surf, &root, None);

    assert_eq!(report.foreign_objects_painted, 2);
    // Inside first foreignObject [20..60, 15..45]
    assert_eq!(surf.pixel(40, 30), Rgba8::rgb(40, 120, 220));
    // Strictly clipped outside right/bottom edge of first foreignObject
    assert_eq!(surf.pixel(63, 30), Rgba8::WHITE);
    assert_eq!(surf.pixel(40, 48), Rgba8::WHITE);
    // Second foreignObject block interior at (85, 30) is red, clipped past x=100
    assert_eq!(surf.pixel(85, 30), Rgba8::rgb(200, 60, 40));
    assert_eq!(surf.pixel(105, 30), Rgba8::WHITE);
}

#[test]
fn test_dithered_linear_gradient_eliminates_banding() {
    let painter = DitheredGradientPainter::new();
    let rect = Rect2D::new(0.0, 0.0, 256.0, 16.0);
    // Subtle 8-step ramp across 256 pixels -> without dithering, creates wide 32px flat bands!
    let stops = vec![
        GradientStop::new(0.0, Rgba8::rgb(40, 40, 48)),
        GradientStop::new(1.0, Rgba8::rgb(48, 48, 56)),
    ];

    let render_with = |mode: DitherMode| {
        let mut s = PaintSurface::new(256, 16);
        let mut spec = LinearGradientSpec::new(0.0, 0.0, 256.0, 0.0, stops.clone());
        spec.dither = mode;
        painter.paint_gradient(&mut s, rect, &GradientSpec::Linear(spec), None);
        DitheredGradientPainter::measure_horizontal_banding(&s, 8, 0, 256)
    };

    let m_none = render_with(DitherMode::None);
    let m_b4 = render_with(DitherMode::OrderedBayer4x4);
    let m_b8 = render_with(DitherMode::OrderedBayer8x8);
    let m_ign = render_with(DitherMode::InterleavedGradientNoise);

    assert!(m_none.max_flat_run >= 24, "undithered subtle ramp should show wide flat bands");
    assert!(m_b4.max_flat_run < m_none.max_flat_run, "Bayer4x4 should break up flat bands");
    assert!(m_b8.max_flat_run < m_none.max_flat_run, "Bayer8x8 should break up flat bands");
    assert!(m_ign.max_flat_run < m_none.max_flat_run, "IGN should break up flat bands");
    assert!(m_ign.transitions > m_none.transitions * 4, "IGN should produce fine spatial dithering");

    // Verify dither thresholds are bounded in [-0.5, 0.5]
    for y in 0..8 {
        for x in 0..8 {
            for mode in [
                DitherMode::OrderedBayer4x4,
                DitherMode::OrderedBayer8x8,
                DitherMode::InterleavedGradientNoise,
            ] {
                let d = dither_threshold(mode, x, y);
                assert!((-0.5..=0.5).contains(&d), "dither out of range: {d}");
            }
        }
    }
}

#[test]
fn test_gradient_interpolation_srgb_linear_oklab_and_oklch() {
    let painter = DitheredGradientPainter::new();
    let stops = vec![
        GradientStop::new(0.0, Rgba8::rgb(0, 80, 255)),   // vivid blue
        GradientStop::new(1.0, Rgba8::rgb(255, 220, 0)),  // vivid yellow
    ];

    let sample_mid = |space: GradientInterpolation| {
        let mut spec = LinearGradientSpec::new(0.0, 0.0, 100.0, 0.0, stops.clone());
        spec.interpolation = space;
        spec.dither = DitherMode::None;
        painter.sample_pixel(&GradientSpec::Linear(spec), 50.0, 0.0, 50, 0)
    };

    let mid_srgb = sample_mid(GradientInterpolation::Srgb);
    let mid_lin = sample_mid(GradientInterpolation::LinearSrgb);
    let mid_oklab = sample_mid(GradientInterpolation::Oklab);
    let mid_lch_short = sample_mid(GradientInterpolation::OklchShorter);
    let mid_lch_long = sample_mid(GradientInterpolation::OklchLonger);

    // Linear sRGB and OKLab should produce brighter, less muddy midpoints than legacy sRGB
    assert!(mid_lin.r > mid_srgb.r && mid_lin.g > mid_srgb.g);
    assert_ne!(mid_oklab, mid_srgb);
    // Shorter vs longer OKLCH hue arcs traverse completely different hues (greenish vs magenta/purple)
    assert_ne!(mid_lch_short, mid_lch_long);
}

#[test]
fn test_radial_conic_repeating_gradients_and_lut_ramp() {
    let painter = DitheredGradientPainter::new();
    let stops = normalize_css_gradient_stops(&[
        (Some(0.0), Rgba8::rgb(255, 0, 0)),
        (None, Rgba8::rgb(0, 255, 0)),
        (Some(0.5), Rgba8::rgb(0, 0, 255)),
    ]);
    assert_eq!(stops.len(), 3);
    assert!((stops[1].offset - 0.25).abs() < 1e-4);

    let summary = GradientStopSummary::from_stops(&stops);
    assert_eq!(summary.stop_count, 3);
    assert!(!summary.has_transparency);

    // Repeating radial gradient
    let mut rad = RadialGradientSpec::circle(40.0, 40.0, 30.0, stops.clone());
    rad.spread = GradientSpread::Repeat;
    rad.interpolation = GradientInterpolation::Oklab;
    let mut s_rad = PaintSurface::new(80, 80);
    let stats_rad = painter.paint_gradient(
        &mut s_rad,
        Rect2D::new(0.0, 0.0, 80.0, 80.0),
        &GradientSpec::Radial(rad),
        None,
    );
    assert_eq!(stats_rad.pixels_painted, 6400);
    assert!(stats_rad.unique_colors_emitted > 40);

    // Conic gradient starting at 0deg (12 o'clock)
    let mut con = ConicGradientSpec::new(40.0, 40.0, 0.0, stops.clone());
    con.spread = GradientSpread::Reflect;
    let mut s_con = PaintSurface::new(80, 80);
    let stats_con = painter.paint_gradient(
        &mut s_con,
        Rect2D::new(0.0, 0.0, 80.0, 80.0),
        &GradientSpec::Conic(con),
        None,
    );
    assert_eq!(stats_con.pixels_painted, 6400);
    // Just clockwise of 12 o'clock should be reddish
    let top_px = s_con.pixel(41, 10);
    assert!(top_px.r > top_px.b, "top of conic gradient should start red, got {top_px:?}");

    // Pre-baked GradientColorRamp matches exact interpolation
    let ramp = GradientColorRamp::bake(&stops, GradientSpread::Repeat, GradientInterpolation::Oklab, 256);
    let lut_px = ramp.sample_dithered(0.0, DitherMode::None, 1.0, 0, 0);
    assert_eq!(lut_px, Rgba8::rgb(255, 0, 0));
}

#[test]
fn test_css_angle_linear_gradient_and_color_transform_parsers() {
    let rect = Rect2D::new(0.0, 0.0, 100.0, 100.0);
    let lin = LinearGradientSpec::from_css_angle(
        90.0,
        rect,
        vec![
            GradientStop::new(0.0, Rgba8::parse_css("#ff0000").unwrap()),
            GradientStop::new(1.0, Rgba8::parse_css("rgb(0, 0, 255)").unwrap()),
        ],
        GradientInterpolation::Oklab,
        DitherMode::OrderedBayer8x8,
    );
    // 90deg = left-to-right
    assert!((lin.x0 - 0.0).abs() < 1e-3 && (lin.x1 - 100.0).abs() < 1e-3);

    // CSS color parsing variants
    assert_eq!(Rgba8::parse_css("#0f8"), Some(Rgba8::rgb(0, 255, 136)));
    assert_eq!(Rgba8::parse_css("#11223380"), Some(Rgba8::new(0x11, 0x22, 0x33, 0x80)));
    assert_eq!(Rgba8::parse_css("hsl(120deg, 100%, 50%)"), Some(Rgba8::rgb(0, 255, 0)));
    assert_eq!(Rgba8::parse_css("rebeccapurple"), Some(Rgba8::rgb(102, 51, 153)));

    // SVG transform parser
    let xf = Transform2D::parse_svg_transform("translate(10, 20) rotate(90) scale(2)").unwrap();
    let pt = xf.transform_point(Point2D::new(1.0, 0.0));
    assert!((pt.x - 10.0).abs() < 1e-3 && (pt.y - 22.0).abs() < 1e-3);
}

#[test]
fn test_svg_url_clip_path_resolution_via_registry() {
    let mut registry = SvgSymbolRegistry::new();
    registry.register_clip_path(
        "circleClip",
        ClipPathShape::parse("circle(25px at 50px 50px)").unwrap(),
    );

    let root = SvgNode::new(SvgNodeKind::Rect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
        rx: 0.0,
        ry: 0.0,
    })
    .with_style(SvgStyleProps::default().with_fill(SvgPaint::Color(Rgba8::rgb(30, 150, 240))))
    .with_clip_path(ClipPathShape::parse("url(#circleClip)").unwrap());

    let mut surf = PaintSurface::filled(100, 100, Rgba8::WHITE);
    let painter = SvgEmbeddedPainter::default();
    painter.paint_svg_tree(&mut surf, &root, Some(&registry));

    assert_eq!(surf.pixel(50, 50), Rgba8::rgb(30, 150, 240));
    assert_eq!(surf.pixel(10, 10), Rgba8::WHITE);
}
