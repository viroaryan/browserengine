//! `color-mix()` that names `currentColor` (Tailwind v4 writes most of its colours this
//! way) resolves per element, after the element's own `color`.

use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::ComputedValues;

fn style_of(html: &str, css: &str, id: &str) -> ComputedValues {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let node = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect("node");
    tree.get_style(node).expect("style").clone()
}

fn rgba(c: &ComputedValues) -> (u8, u8, u8, u8) {
    let b = c.background_color;
    (b.r, b.g, b.b, b.a)
}

#[test]
fn a_full_current_color_mix_is_the_element_colour() {
    let s = style_of(
        r#"<div id="t"></div>"#,
        "#t { background-color: color-mix(in hsl, transparent 0%, currentColor 100%); color: green; }",
        "t",
    );
    assert_eq!(rgba(&s), (0, 128, 0, 255));
}

#[test]
fn the_colour_declared_after_the_mix_still_wins() {
    // Declaration order does not matter: `color` is resolved before anything uses it.
    let s = style_of(
        r#"<div id="t" class="on"></div>"#,
        "#t { color: red; background: color-mix(in srgb, currentColor 100%, white); } #t.on { color: green; }",
        "t",
    );
    assert_eq!(rgba(&s), (0, 128, 0, 255));
}

#[test]
fn half_mix_with_white_and_inherited_colour() {
    let s = style_of(
        r#"<div style="color: rgb(0, 0, 200)"><span id="t"></span></div>"#,
        "#t { background-color: color-mix(in srgb, currentcolor 50%, rgb(255, 255, 255)); }",
        "t",
    );
    let (r, g, b, a) = rgba(&s);
    assert_eq!(a, 255);
    assert!((126..=129).contains(&r) && (126..=129).contains(&g) && (226..=229).contains(&b), "{r},{g},{b}");
}

#[test]
fn a_mix_on_color_itself_uses_the_parent_colour() {
    let s = style_of(
        r#"<div style="color: rgb(0, 0, 255)"><span id="t"></span></div>"#,
        "#t { color: color-mix(in srgb, currentColor 100%, red); }",
        "t",
    );
    assert_eq!((s.color.r, s.color.g, s.color.b), (0, 0, 255));
}

#[test]
fn the_background_shorthand_keeps_current_color() {
    // Used to come out transparent.
    let s = style_of(r#"<div id="t"></div>"#, "#t { color: rgb(1, 2, 3); background: currentColor; }", "t");
    assert_eq!(rgba(&s), (1, 2, 3, 255));
}
