//! Computed `box-shadow` layers: units, currentcolor, var(), inheritance and `none`.

use nirvana_core::color::Rgba;
use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{BoxShadowLayer, ComputedValues};

fn style_of(html: &str, css: &str, id: &str) -> ComputedValues {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let node = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect("element");
    tree.get_style(node).unwrap().clone()
}

fn layers(s: &ComputedValues) -> Vec<BoxShadowLayer> {
    s.box_shadows.as_deref().map(|l| l.to_vec()).unwrap_or_default()
}

#[test]
fn em_lengths_use_the_element_font_size() {
    let s = style_of(r#"<div id="a">x</div>"#, "#a { font-size: 20px; box-shadow: 0 0.5em 1em 0.1em black; }", "a");
    let l = layers(&s);
    assert_eq!(l.len(), 1);
    assert_eq!((l[0].offset_y, l[0].blur, l[0].spread), (10.0, 20.0, 2.0));
}

#[test]
fn layers_spread_inset_and_currentcolor() {
    let s = style_of(
        r#"<div id="a">x</div>"#,
        "#a { color: #ff0000; box-shadow: inset 0 0 0 1px, 0 4px 8px -2px rgba(0,0,0,.25); }",
        "a",
    );
    let l = layers(&s);
    assert_eq!(l.len(), 2);
    assert!(l[0].inset && l[0].color.is_none() && l[0].spread == 1.0);
    assert!(!l[1].inset && l[1].spread == -2.0);
    // The older single-shadow field holds the first outer layer.
    assert_eq!(s.box_shadow, Some((0.0, 4.0, 8.0, Rgba::new(0, 0, 0, 64))));
}

#[test]
fn shadows_from_custom_properties() {
    let s = style_of(
        r#"<div id="a">x</div>"#,
        ":root { --ring: 0 0 0 3px rgba(59,130,246,.5); --drop: 0 1px 3px rgba(0,0,0,.1); } #a { box-shadow: var(--ring), var(--drop); }",
        "a",
    );
    let l = layers(&s);
    assert_eq!(l.len(), 2, "{l:?}");
    assert_eq!(l[0].spread, 3.0);
    assert_eq!(l[1].offset_y, 1.0);
}

#[test]
fn none_clears_and_shadows_do_not_inherit() {
    let s = style_of(
        r#"<div id="p"><span id="c">x</span></div>"#,
        "#p { box-shadow: 0 0 4px red; } ",
        "c",
    );
    assert!(layers(&s).is_empty(), "box-shadow is not inherited");
    let s = style_of(r#"<div id="a" class="b">x</div>"#, ".b { box-shadow: 0 0 4px red; } #a { box-shadow: none; }", "a");
    assert!(s.box_shadows.is_none() && s.box_shadow.is_none());
}

#[test]
fn an_invalid_value_keeps_the_earlier_shadow() {
    let s = style_of(r#"<div id="a">x</div>"#, "#a { box-shadow: 0 0 4px red; box-shadow: 1px red 2px; }", "a");
    assert_eq!(layers(&s).len(), 1);
    assert_eq!(layers(&s)[0].blur, 4.0);
}
