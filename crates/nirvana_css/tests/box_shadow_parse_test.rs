//! `box-shadow` parsing: every layer, spread, inset, optional colour, invalid values.

use nirvana_core::color::Rgba;
use nirvana_css::ast::{PropertyValue, ShadowLayer};
use nirvana_css::parse_inline_declarations;

fn layers(value: &str) -> Option<Vec<ShadowLayer>> {
    let decls = parse_inline_declarations(&format!("box-shadow: {value}"));
    match decls.into_iter().find(|d| d.name == "box-shadow").map(|d| d.value) {
        Some(PropertyValue::BoxShadows(l)) => Some(l),
        None => None,
        Some(other) => panic!("{value}: unexpected {other:?}"),
    }
}

fn px(v: f32) -> PropertyValue {
    PropertyValue::Px(v)
}

#[test]
fn single_layer_with_all_parts() {
    let l = layers("2px 4px 6px 8px rgba(0, 0, 0, 0.5)").unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!((l[0].offset_x.clone(), l[0].offset_y.clone()), (px(2.0), px(4.0)));
    assert_eq!((l[0].blur.clone(), l[0].spread.clone()), (px(6.0), px(8.0)));
    assert_eq!(l[0].color, Some(Rgba::new(0, 0, 0, 128)));
    assert!(!l[0].inset);
}

#[test]
fn every_layer_is_kept_in_order() {
    let l = layers("0 1px 2px rgba(0,0,0,.2), inset 0 0 0 1px #fff, 0 10px 20px -5px red").unwrap();
    assert_eq!(l.len(), 3);
    assert!(!l[0].inset && l[1].inset && !l[2].inset);
    assert_eq!(l[1].spread, px(1.0));
    assert_eq!(l[1].color, Some(Rgba::new(255, 255, 255, 255)));
    assert_eq!(l[2].spread, px(-5.0));
    assert_eq!(l[2].color, Some(Rgba::new(255, 0, 0, 255)));
}

#[test]
fn colour_and_inset_may_come_first_or_be_missing() {
    let l = layers("red inset 3px 3px").unwrap();
    assert!(l[0].inset);
    assert_eq!(l[0].color, Some(Rgba::new(255, 0, 0, 255)));
    assert_eq!(l[0].blur, px(0.0));
    let l = layers("3px 3px 5px").unwrap();
    assert_eq!(l[0].color, None, "no colour means currentcolor");
    let l = layers("1px 1px currentColor").unwrap();
    assert_eq!(l[0].color, None);
}

#[test]
fn relative_lengths_are_kept_for_the_style_step() {
    let l = layers("0 0.5em 1rem rgba(0,0,0,.3)").unwrap();
    assert_eq!(l[0].offset_y, PropertyValue::Em(0.5));
    assert_eq!(l[0].blur, PropertyValue::Rem(1.0));
}

#[test]
fn invalid_values_drop_the_declaration() {
    for bad in [
        "1px",
        "1px 2px red blue",
        "1px 2px -3px black",
        "1px red 2px",
        "inset inset 1px 1px",
        "1px 2px 3px 4px 5px",
        "1px 2px, ",
        "foo 1px 2px",
    ] {
        assert!(layers(bad).is_none(), "{bad} should be invalid");
    }
}

#[test]
fn none_is_a_keyword() {
    let decls = parse_inline_declarations("box-shadow: none");
    assert_eq!(decls[0].value, PropertyValue::Keyword("none".into()));
}
