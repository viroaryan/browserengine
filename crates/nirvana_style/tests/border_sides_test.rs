//! Per-side border colours, styles and widths (CSS Backgrounds 3 §4): every shorthand,
//! the 1-4 value forms, the logical properties, and `border-style: none` zeroing widths.

use nirvana_core::color::Rgba;
use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{BorderStyle, ComputedValues};

const RED: Rgba = Rgba { r: 255, g: 0, b: 0, a: 255 };
const GREEN: Rgba = Rgba { r: 0, g: 128, b: 0, a: 255 };
const BLUE: Rgba = Rgba { r: 0, g: 0, b: 255, a: 255 };
const BLACK: Rgba = Rgba { r: 0, g: 0, b: 0, a: 255 };
const CLEAR: Rgba = Rgba { r: 0, g: 0, b: 0, a: 0 };

/// Computed style of `<div id="t">` under `css`.
fn style(css: &str) -> ComputedValues {
    let dom = parse_html("<html><body><div id=\"t\">x</div></body></html>");
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let node = dom
        .nodes()
        .find(|&n| dom.get_attribute(n, "id").as_deref() == Some("t"))
        .expect("div");
    tree.get_style(node).expect("style").clone()
}

fn widths(s: &ComputedValues) -> [f32; 4] {
    [s.border_top_width, s.border_right_width, s.border_bottom_width, s.border_left_width]
}

#[test]
fn border_without_a_style_paints_nothing() {
    let s = style("#t { border: 4px red; }");
    assert_eq!(widths(&s), [0.0; 4]);
    let s = style("#t { border-width: 4px; border-color: red; }");
    assert_eq!(widths(&s), [0.0; 4]);
}

#[test]
fn style_alone_gives_a_medium_border() {
    let s = style("#t { border-style: solid; }");
    assert_eq!(widths(&s), [3.0; 4]);
    assert_eq!(s.border_colors, [None; 4]);
}

#[test]
fn shorthand_sets_all_three_and_resets_the_rest() {
    let s = style("#t { border-color: blue; border: 2px dashed red; }");
    assert_eq!(widths(&s), [2.0; 4]);
    assert_eq!(s.border_styles, [BorderStyle::Dashed; 4]);
    assert_eq!(s.border_colors, [Some(RED); 4]);
    // A later `border` without a colour resets it to currentcolor.
    let s = style("#t { border: 2px solid red; border: 1px solid; }");
    assert_eq!(s.border_colors, [None; 4]);
}

#[test]
fn one_side_shorthand_keeps_the_other_sides() {
    let s = style("#t { border: 1px solid red; border-top: 3px dotted blue; }");
    assert_eq!(widths(&s), [3.0, 1.0, 1.0, 1.0]);
    assert_eq!(s.border_colors, [Some(BLUE), Some(RED), Some(RED), Some(RED)]);
    assert_eq!(s.border_styles[0], BorderStyle::Dotted);
    assert_eq!(s.border_styles[1], BorderStyle::Solid);
}

#[test]
fn four_value_forms_repeat_like_margin() {
    let s = style("#t { border-style: solid; border-width: 1px 2px 3px 4px; border-color: red green blue black; }");
    assert_eq!(widths(&s), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(s.border_colors, [Some(RED), Some(GREEN), Some(BLUE), Some(BLACK)]);
    let s = style("#t { border-style: solid none; border-width: 5px 7px 9px; }");
    assert_eq!(widths(&s), [5.0, 0.0, 9.0, 0.0]);
    let s = style("#t { border-style: solid; border-color: red transparent; }");
    assert_eq!(s.border_colors, [Some(RED), Some(CLEAR), Some(RED), Some(CLEAR)]);
}

#[test]
fn css_triangle_keeps_its_colours() {
    let s = style(
        "#t { width: 0; height: 0; border-left: 50px solid transparent; border-right: 50px solid transparent; border-bottom: 100px solid red; }",
    );
    assert_eq!(widths(&s), [0.0, 50.0, 100.0, 50.0]);
    assert_eq!(s.border_colors[1], Some(CLEAR));
    assert_eq!(s.border_colors[2], Some(RED));
    assert_eq!(s.border_colors[3], Some(CLEAR));
}

#[test]
fn logical_properties_map_to_physical_sides() {
    let s = style("#t { border-block: 2px solid red; border-inline-start: 4px dashed blue; }");
    assert_eq!(widths(&s), [2.0, 0.0, 2.0, 4.0]);
    assert_eq!(s.border_colors[3], Some(BLUE));
    let s = style("#t { border-style: solid; border-inline-width: 1px 6px; border-block-end-color: green; }");
    assert_eq!(widths(&s), [3.0, 6.0, 3.0, 1.0]);
    assert_eq!(s.border_colors[2], Some(GREEN));
}

#[test]
fn none_and_hidden_zero_the_used_width() {
    let s = style("#t { border: 5px solid red; border-right-style: none; border-left-style: hidden; }");
    assert_eq!(widths(&s), [5.0, 0.0, 5.0, 0.0]);
    let s = style("#t { border: none; }");
    assert_eq!(widths(&s), [0.0; 4]);
    let s = style("#t { border: 0; }");
    assert_eq!(widths(&s), [0.0; 4]);
}

#[test]
fn width_keywords() {
    let s = style("#t { border-style: solid; border-width: thin medium thick; }");
    assert_eq!(widths(&s), [1.0, 3.0, 5.0, 3.0]);
}

#[test]
fn invalid_values_drop_the_declaration() {
    let s = style("#t { border: 2px solid red; border: 3px wavy blue; border-color: red notacolor; }");
    assert_eq!(widths(&s), [2.0; 4]);
    assert_eq!(s.border_colors, [Some(RED); 4]);
}

#[test]
fn var_inside_the_shorthand_resolves() {
    let s = style(":root { --c: blue; --w: 6px; } #t { border: var(--w) solid var(--c); }");
    assert_eq!(widths(&s), [6.0; 4]);
    assert_eq!(s.border_colors, [Some(BLUE); 4]);
}

#[test]
fn inherit_copies_the_parent_side() {
    let dom = parse_html("<html><body><div id=\"p\"><div id=\"t\">x</div></div></body></html>");
    let sheet = parse_css(
        "#p { border: 2px dotted red; border-top-color: blue; } #t { border-style: inherit; border-top-color: inherit; border-width: inherit; }",
    );
    let tree = compute_styles(&dom, &[&sheet]);
    let node = dom.nodes().find(|&n| dom.get_attribute(n, "id").as_deref() == Some("t")).unwrap();
    let s = tree.get_style(node).unwrap();
    assert_eq!(s.border_styles, [BorderStyle::Dotted; 4]);
    assert_eq!(s.border_colors[0], Some(BLUE));
    assert_eq!(s.border_colors[1], None);
    assert_eq!(widths(s), [2.0; 4]);
}
