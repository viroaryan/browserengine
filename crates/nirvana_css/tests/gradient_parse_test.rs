//! Gradient and colour parsing edge cases taken from the WPT css-images suite.

use nirvana_core::color::Rgba;
use nirvana_css::ast::{GradLen, Gradient, GradientKind, PropertyValue};
use nirvana_css::parse_inline_declarations;

fn value(css: &str, name: &str) -> Option<PropertyValue> {
    parse_inline_declarations(css).into_iter().rev().find(|d| d.name == name).map(|d| d.value)
}

fn gradient(css: &str) -> Option<Gradient> {
    match value(&format!("background-image: {css}"), "background-image")? {
        PropertyValue::Gradient(g) => Some(g),
        _ => None,
    }
}

const GREEN: Rgba = Rgba { r: 0, g: 128, b: 0, a: 255 };

#[test]
fn single_stop_paints_one_colour() {
    for css in ["linear-gradient(green)", "radial-gradient(green)", "conic-gradient(green)", "repeating-linear-gradient(green 50px)"] {
        let g = gradient(css).unwrap_or_else(|| panic!("{css} should parse"));
        let colours: Vec<Rgba> = g.stops.iter().filter(|s| !s.hint).map(|s| s.color).collect();
        assert_eq!(colours, vec![GREEN, GREEN], "{css}");
        assert!(g.stops.iter().all(|s| s.position.is_none()), "{css}: a lone stop has no position");
    }
}

#[test]
fn head_without_stops_is_invalid() {
    assert!(gradient("linear-gradient(to right)").is_none());
    assert!(gradient("radial-gradient(circle)").is_none());
    assert!(gradient("conic-gradient(from 90deg)").is_none());
}

#[test]
fn misplaced_hint_invalidates_gradient() {
    assert!(gradient("linear-gradient(red, 30%, blue)").is_some());
    assert!(gradient("linear-gradient(30%, red, blue)").is_none());
    assert!(gradient("linear-gradient(red, blue, 30%)").is_none());
    assert!(gradient("linear-gradient(red, 20%, 30%, blue)").is_none());
}

#[test]
fn calc_stop_positions_parse() {
    let g = gradient("linear-gradient(red calc(10% + 5px), blue calc(50%))").expect("calc stops");
    assert_eq!(g.kind, GradientKind::Linear);
    assert!(matches!(g.stops[1].position, Some(GradLen::Percent(p)) if (p - 50.0).abs() < 1e-3));
    assert!(g.stops[0].position.is_some());
}

#[test]
fn infinite_lengths_clamp_instead_of_failing() {
    let g = gradient("radial-gradient(circle calc(infinity * 1px), red, blue)").expect("infinite radius parses");
    assert_eq!(g.kind, GradientKind::Radial);
    let g = gradient("linear-gradient(red calc(-infinity * 1px), blue calc(infinity * 1px))").expect("infinite stops");
    for s in &g.stops {
        let px = s.position.expect("positioned").to_px(100.0);
        assert!(px.is_finite(), "clamped to a finite length, got {px}");
    }
}

#[test]
fn image_set_accepts_gradients() {
    for css in [
        "image-set(linear-gradient(green, lightgreen) 1x)",
        "image-set(conic-gradient(green, lightgreen) 1x)",
        "image-set(repeating-radial-gradient(green, lightgreen 10px) 1x, url(a.png) 3x)",
    ] {
        let v = value(&format!("background-image: {css}"), "background-image");
        assert!(matches!(v, Some(PropertyValue::Gradient(_))), "{css}: {v:?}");
    }
    let v = value("background-image: image-set(url(a.png) 1x, url(b.png) 2x)", "background-image");
    assert!(matches!(v, Some(PropertyValue::ImageUrl(ref u)) if u == "b.png"), "{v:?}");
}

#[test]
fn calc_inside_colour_functions() {
    let v = value("color: hsl(calc(50deg * 2) 100% 50%)", "color");
    let expect = value("color: hsl(100deg 100% 50%)", "color");
    assert!(expect.is_some());
    assert_eq!(format!("{v:?}"), format!("{expect:?}"));
    let v = value("color: rgb(calc(255 / 1) 0 0)", "color");
    assert!(matches!(v, Some(PropertyValue::Color(c)) if c.r == 255 && c.g == 0), "{v:?}");
    let v = value("color: rgb(calc(20% * 5) 0 0)", "color");
    assert!(matches!(v, Some(PropertyValue::Color(c)) if c.r == 255), "{v:?}");
}

#[test]
fn none_components_are_zero() {
    let a = value("color: oklch(0.8 0.4 none)", "color");
    let b = value("color: oklch(0.8 0.4 0)", "color");
    assert!(a.is_some());
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
}

#[test]
fn tree_counting_functions_stay_as_text() {
    let v = value("width: calc(10px * sibling-index())", "width");
    assert!(matches!(v, Some(PropertyValue::Keyword(ref k)) if k.contains("sibling-index")), "{v:?}");
    let v = value("background: conic-gradient(hsl(calc(50deg * sibling-count()) 100% 50%), green)", "background");
    assert!(matches!(v, Some(PropertyValue::Keyword(ref k)) if k.contains("sibling-count")), "{v:?}");
}

#[test]
fn interpolation_space_is_parsed_in_any_position() {
    use nirvana_core::colorspace::{ColorInterp, ColorSpace, HueMethod};
    let cases = [
        ("linear-gradient(to right in oklab, red, blue)", ColorInterp::OKLAB),
        ("linear-gradient(in hsl longer hue to right, red, blue)", ColorInterp { space: ColorSpace::Hsl, hue: HueMethod::Longer }),
        ("radial-gradient(circle in lch decreasing hue, red, blue)", ColorInterp { space: ColorSpace::Lch, hue: HueMethod::Decreasing }),
        ("conic-gradient(from 90deg in display-p3, red, blue)", ColorInterp { space: ColorSpace::DisplayP3, hue: HueMethod::Shorter }),
        ("linear-gradient(in xyz, red, blue)", ColorInterp { space: ColorSpace::XyzD65, hue: HueMethod::Shorter }),
    ];
    for (css, want) in cases {
        let g = gradient(css).unwrap_or_else(|| panic!("{css} should parse"));
        assert_eq!(g.interpolation, want, "{css}");
    }
    // A hue method needs a polar space, and the space must exist.
    assert!(gradient("linear-gradient(in oklab longer hue, red, blue)").is_none());
    assert!(gradient("linear-gradient(in nonsense, red, blue)").is_none());
}

#[test]
fn modern_colours_default_to_oklab() {
    use nirvana_core::colorspace::ColorInterp;
    assert_eq!(gradient("linear-gradient(red, blue)").unwrap().interpolation, ColorInterp::SRGB);
    assert_eq!(gradient("linear-gradient(rgb(calc(255) 0 0), #00f)").unwrap().interpolation, ColorInterp::SRGB);
    for css in [
        "linear-gradient(oklch(0.6 0.2 30), blue)",
        "linear-gradient(red, lab(50 20 30))",
        "linear-gradient(color(display-p3 1 0 0), blue)",
        "linear-gradient(rgb(none 255 0), red)",
    ] {
        assert_eq!(gradient(css).unwrap().interpolation, ColorInterp::OKLAB, "{css}");
    }
}

#[test]
fn color_mix_supports_hue_methods() {
    // Red (0deg) to blue (240deg) the long way round passes through yellow and green:
    // the midpoint is hue 300 the short way (magenta) but hue 120 the long way (lime).
    let short = value("color: color-mix(in hsl, red, blue)", "color");
    let long = value("color: color-mix(in hsl longer hue, red, blue)", "color");
    assert_eq!(short, Some(PropertyValue::Color(Rgba::new(255, 0, 255, 255))));
    assert_eq!(long, Some(PropertyValue::Color(Rgba::new(0, 255, 0, 255))));
}

#[test]
fn conic_unitless_zero_stop_is_an_angle() {
    use nirvana_css::ast::{GradLen, PropertyValue};
    let sheet = nirvana_css::parser::parse_css("a { background-image: conic-gradient(red 25%, green 0); }");
    let Some(PropertyValue::Gradient(g)) = sheet.rules[0].get_property("background-image") else { panic!("no gradient") };
    assert_eq!(g.stops.len(), 2);
    assert!(matches!(g.stops[1].position, Some(GradLen::Deg(v)) if v == 0.0), "{:?}", g.stops[1].position);
}

#[test]
fn lh_in_a_gradient_waits_for_the_line_height() {
    use nirvana_css::ast::{GradLen, PropertyValue};
    let sheet = nirvana_css::parser::parse_css("a { background-image: radial-gradient(at 1lh 2px, red, blue); }");
    let Some(PropertyValue::Gradient(mut g)) = sheet.rules[0].get_property("background-image").cloned() else { panic!("no gradient") };
    g.resolve_lh(40.0);
    assert!(matches!(g.position.0, GradLen::Px(v) if (v - 40.0).abs() < 1e-4), "{:?}", g.position.0);
}
