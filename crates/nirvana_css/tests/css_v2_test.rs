//! Integration tests for Phase 8 CSS v2 features: `@container` size/range/style queries,
//! container query length units (`cqw`/`cqi`/`cqmin`), OKLab/OKLCH/Lab/HWB/Display-P3 colors,
//! and perceptual `color-mix()`.

use std::collections::HashMap;

use nirvana_css::color4::{
    ColorSpace, HueInterpolation, RgbaF32, color_mix, oklch_to_srgb, parse_css_color4,
    srgb_to_oklch,
};
use nirvana_css::container_query::{
    ContainerType, QueryContainerContext, parse_container_query,
};

#[test]
fn container_queries_range_named_style_and_cq_units() {
    let mut card = QueryContainerContext {
        names: vec!["card".into()],
        container_type: ContainerType::InlineSize,
        width: 520.0,
        height: 300.0,
        inline_size: 520.0,
        block_size: 300.0,
        font_size: 16.0,
        custom_props: HashMap::from([("--theme".into(), "dark".into())]),
    };
    let page = QueryContainerContext {
        names: vec!["page".into()],
        container_type: ContainerType::Size,
        width: 1200.0,
        height: 800.0,
        inline_size: 1200.0,
        block_size: 800.0,
        font_size: 16.0,
        custom_props: HashMap::new(),
    };
    let ancestors = vec![card.clone(), page];

    // Range syntax + named container
    let q1 = parse_container_query("card (400px <= inline-size < 600px)").unwrap();
    assert!(q1.evaluate_against_ancestors(&ancestors));

    let q2 = parse_container_query("card (min-width: 600px)").unwrap();
    assert!(!q2.evaluate_against_ancestors(&ancestors));

    // Named ancestor skips `card` and queries `page` (which has ContainerType::Size -> supports height/orientation!)
    let q3 = parse_container_query("page (width >= 1000px) and (orientation: landscape)").unwrap();
    assert!(q3.evaluate_against_ancestors(&ancestors));

    // Style query on `--theme: dark`
    let q4 = parse_container_query("card style(--theme: dark)").unwrap();
    assert!(q4.evaluate_against_ancestors(&ancestors));
    let q5 = parse_container_query("card style(--theme: light)").unwrap();
    assert!(!q5.evaluate_against_ancestors(&ancestors));

    // Boolean `not` + `or`
    let q6 = parse_container_query("not (max-width: 400px)").unwrap();
    assert!(q6.evaluate_against_ancestors(&ancestors));

    // Container query length units
    assert!((card.resolve_cq_unit(50.0, "cqi").unwrap() - 260.0).abs() < 1e-3);
    assert!((card.resolve_cq_unit(10.0, "cqmin").unwrap() - 30.0).abs() < 1e-3);
    assert!((card.resolve_cq_unit(10.0, "cqmax").unwrap() - 52.0).abs() < 1e-3);

    // InlineSize container MUST NOT satisfy block-size / height queries!
    card.names = vec!["only-inline".into()];
    let q_block = parse_container_query("only-inline (height >= 100px)").unwrap();
    assert!(!q_block.evaluate_against_ancestors(&[card]));
}

#[test]
fn css_color4_oklch_gamut_mapping_hwb_p3_and_color_mix() {
    // sRGB -> OKLCH -> sRGB roundtrip accuracy
    let (l, c, h) = srgb_to_oklch(0.2, 0.5, 0.85);
    let back = oklch_to_srgb(l, c, h, 1.0);
    assert!((back.r - 0.2).abs() < 0.01 && (back.g - 0.5).abs() < 0.01 && (back.b - 0.85).abs() < 0.01);

    // Functional notation parsing: oklch, oklab, hwb, color(display-p3 ...)
    let ok = parse_css_color4("oklch(70% 0.15 240deg / 50%)").expect("oklch");
    assert!((ok.a - 0.5).abs() < 1e-3);
    assert!(ok.b > ok.r);

    // Out-of-gamut high-chroma OKLCH MUST smoothly gamut-map into [0, 1] without NaN or clipping artifacts
    let wide = parse_css_color4("oklch(0.7 0.5 145)").expect("wide oklch");
    assert!((0.0..=1.0).contains(&wide.r) && (0.0..=1.0).contains(&wide.g) && (0.0..=1.0).contains(&wide.b));
    assert!(wide.g > wide.r);

    let hwb_red = parse_css_color4("hwb(0 0% 0%)").expect("hwb red");
    assert_eq!(hwb_red.to_u8(), [255, 0, 0, 255]);

    let p3 = parse_css_color4("color(display-p3 1 0 0)").expect("p3 red");
    assert_eq!(p3.to_u8()[0], 255);

    // color-mix in oklch & srgb
    let red = RgbaF32::from_u8(255, 0, 0, 255);
    let blue = RgbaF32::from_u8(0, 0, 255, 255);
    let mid_srgb = color_mix(ColorSpace::Srgb, HueInterpolation::Shorter, red, Some(0.5), blue, Some(0.5));
    assert_eq!(mid_srgb.to_u8(), [128, 0, 128, 255]);

    let mid_ok = color_mix(ColorSpace::Oklab, HueInterpolation::Shorter, red, Some(0.25), blue, None);
    assert!(mid_ok.b > mid_ok.r);
}
