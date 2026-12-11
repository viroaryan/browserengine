//! CSS Values 5 `sibling-index()` and `sibling-count()`, resolved per element.

use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{ComputedValues, Length};

/// Computed styles of every `<li>` under `css`, in document order.
fn items(html: &str, css: &str) -> Vec<ComputedValues> {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    dom.nodes()
        .filter(|&n| dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("li")))
        .map(|n| tree.get_style(n).expect("style").clone())
        .collect()
}

fn px(l: &Length) -> f32 {
    match l {
        Length::Px(v) => *v,
        other => panic!("expected px, got {other:?}"),
    }
}

const LIST: &str = "<ul><li>a</li><!-- c --><li>b</li> text <li>c</li></ul>";

#[test]
fn sibling_index_counts_element_siblings_only() {
    let s = items(LIST, "li { width: calc(10px * sibling-index()); }");
    let w: Vec<f32> = s.iter().map(|c| px(&c.width)).collect();
    assert_eq!(w, vec![10.0, 20.0, 30.0]);
}

#[test]
fn sibling_count_is_the_same_for_every_child() {
    let s = items(LIST, "li { height: calc(sibling-count() * 7px); }");
    let h: Vec<f32> = s.iter().map(|c| px(&c.height)).collect();
    assert_eq!(h, vec![21.0, 21.0, 21.0]);
}

#[test]
fn tree_counting_inside_a_custom_property() {
    let s = items(LIST, "li { --w: calc(sibling-index() * 5px); width: var(--w); }");
    let w: Vec<f32> = s.iter().map(|c| px(&c.width)).collect();
    assert_eq!(w, vec![5.0, 10.0, 15.0]);
}

#[test]
fn colour_from_sibling_index() {
    let s = items(LIST, "li { color: hsl(calc(120deg * sibling-index()) 100% 50%); }");
    // 120deg is pure green, 240deg pure blue, 360deg red.
    assert_eq!((s[0].color.r, s[0].color.g, s[0].color.b), (0, 255, 0));
    assert_eq!((s[1].color.r, s[1].color.g, s[1].color.b), (0, 0, 255));
    assert_eq!((s[2].color.r, s[2].color.g, s[2].color.b), (255, 0, 0));
}
