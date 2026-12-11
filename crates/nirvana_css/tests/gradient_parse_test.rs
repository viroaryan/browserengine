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
