//! `will-change` flags and filter-list interpolation.

use nirvana_style::animation::{interpolate, AnimValue};
use nirvana_style::compute::will_change_flags;
use nirvana_style::effects::FilterOp;

#[test]
fn will_change_flags_by_property() {
    assert_eq!(will_change_flags("auto"), (false, false));
    assert_eq!(will_change_flags("scroll-position"), (false, false));
    assert_eq!(will_change_flags("opacity"), (true, true));
    assert_eq!(will_change_flags("Filter"), (true, true));
    assert_eq!(will_change_flags("transform"), (true, false));
    assert_eq!(will_change_flags("color, backdrop-filter"), (true, true));
    assert_eq!(will_change_flags("color"), (false, false));
    // Keywords that are not allowed in the list void the whole value.
    assert_eq!(will_change_flags("opacity, none"), (false, false));
    assert_eq!(will_change_flags("opacity transform"), (false, false));
}

fn filters(v: Option<AnimValue>) -> Vec<FilterOp> {
    match v {
        Some(AnimValue::Filters(f)) => f,
        other => panic!("not a filter list: {other:?}"),
    }
}

#[test]
fn filters_interpolate_function_by_function() {
    let a = AnimValue::Filters(vec![FilterOp::Brightness(0.0), FilterOp::Blur(0.0)]);
    let b = AnimValue::Filters(vec![FilterOp::Brightness(1.0), FilterOp::Blur(10.0)]);
    let mid = filters(interpolate(&a, &b, 0.5));
    assert_eq!(mid.len(), 2);
    assert!(matches!(mid[0], FilterOp::Brightness(v) if (v - 0.5).abs() < 1e-5));
    assert!(matches!(mid[1], FilterOp::Blur(v) if (v - 5.0).abs() < 1e-5));
}

#[test]
fn none_interpolates_with_identity_functions() {
    let a = AnimValue::Filters(vec![FilterOp::Sepia(1.0), FilterOp::HueRotate(180.0)]);
    let none = AnimValue::Filters(Vec::new());
    let mid = filters(interpolate(&a, &none, 0.5));
    assert!(matches!(mid[0], FilterOp::Sepia(v) if (v - 0.5).abs() < 1e-5));
    assert!(matches!(mid[1], FilterOp::HueRotate(v) if (v - 90.0).abs() < 1e-4));
    let mid = filters(interpolate(&none, &AnimValue::Filters(vec![FilterOp::Saturate(3.0)]), 0.25));
    assert!(matches!(mid[0], FilterOp::Saturate(v) if (v - 1.5).abs() < 1e-5));
}

#[test]
fn mismatched_functions_do_not_interpolate() {
    let a = AnimValue::Filters(vec![FilterOp::Invert(1.0)]);
    let b = AnimValue::Filters(vec![FilterOp::Contrast(2.0)]);
    assert!(interpolate(&a, &b, 0.5).is_none());
}

#[test]
fn clamped_functions_stay_in_range() {
    let a = AnimValue::Filters(vec![FilterOp::Grayscale(0.0)]);
    let b = AnimValue::Filters(vec![FilterOp::Grayscale(1.0)]);
    let over = filters(interpolate(&a, &b, 1.5));
    assert!(matches!(over[0], FilterOp::Grayscale(v) if v <= 1.0));
}

#[test]
fn mask_lists_parse_every_longhand() {
    use nirvana_style::background::{parse_mask_box, parse_mask_composite, parse_mask_mode, BoxArea, MaskComposite, MaskMode};
    assert_eq!(parse_mask_mode("luminance"), Some(MaskMode::Luminance));
    assert_eq!(parse_mask_mode("bogus"), None);
    assert_eq!(parse_mask_composite("source-in"), Some(MaskComposite::Intersect));
    assert_eq!(parse_mask_composite("xor"), Some(MaskComposite::Exclude));
    assert_eq!(parse_mask_box("no-clip", true), Some((BoxArea::BorderBox, true)));
    assert_eq!(parse_mask_box("no-clip", false), None);
    assert_eq!(parse_mask_box("fill-box", false), Some((BoxArea::ContentBox, false)));
}
