//! The counters walk: list numbering, counter scopes, `counter()` / `counters()`, quotes
//! and `::marker` (CSS Lists 3, CSS Generated Content 3).

use nirvana_css::parser::parse_css;
use nirvana_style::compute::{PseudoKind, compute_styles};
use nirvana_style::lists::{GeneratedSlot, generate_content};

fn run(html: &str, css: &str) -> (nirvana_dom::DomTree, nirvana_style::lists::GeneratedContent) {
    let dom = nirvana_html::parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let generated = generate_content(&dom, &tree);
    (dom, generated)
}

fn by_id(dom: &nirvana_dom::DomTree, id: &str) -> nirvana_core::arena::Id<nirvana_dom::node::Node> {
    dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect(id)
}

fn markers(dom: &nirvana_dom::DomTree, g: &nirvana_style::lists::GeneratedContent, ids: &[&str]) -> Vec<String> {
    ids.iter()
        .map(|id| g.marker(by_id(dom, id)).map(|m| m.text.clone()).unwrap_or_default())
        .collect()
}

#[test]
fn ordered_lists_number_their_items() {
    let (dom, g) = run(
        "<ol><li id=a>A<li id=b>B<li id=c>C</ol><ul><li id=d>D</ul>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c", "d"]), ["1. ", "2. ", "3. ", "• "]);
}

#[test]
fn start_value_and_reversed_follow_html() {
    let (dom, g) = run(
        "<ol start=5><li id=a>A<li id=b value=10>B<li id=c>C</ol>\
         <ol reversed><li id=d>D<li id=e>E<li id=f>F</ol>\
         <ol reversed start=10><li id=g>G<li id=h>H</ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c"]), ["5. ", "10. ", "11. "]);
    assert_eq!(markers(&dom, &g, &["d", "e", "f"]), ["3. ", "2. ", "1. "]);
    assert_eq!(markers(&dom, &g, &["g", "h"]), ["10. ", "9. "]);
}

#[test]
fn nested_lists_start_their_own_counter() {
    let (dom, g) = run(
        "<ol><li id=a>A<ol><li id=b>B<li id=c>C</ol><li id=d>D</ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c", "d"]), ["1. ", "1. ", "2. ", "2. "]);
}

#[test]
fn list_style_types_pick_the_counter_style() {
    let (dom, g) = run(
        "<ol><li id=a>A<li id=b>B<li id=c>C<li id=d>D</ol>",
        "#a { list-style-type: upper-roman } #b { list-style-type: lower-alpha }
         #c { list-style-type: \"→ \" } #d { list-style-type: none }",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c", "d"]), ["I. ", "b. ", "→ ", ""]);
}

#[test]
fn any_list_item_display_gets_a_marker() {
    let (dom, g) = run(
        "<div id=p><span id=a>A</span><span id=b>B</span></div>",
        "#p span { display: list-item; list-style-type: decimal }",
    );
    assert_eq!(markers(&dom, &g, &["a", "b"]), ["1. ", "2. "]);
}

#[test]
fn author_counter_styles_are_used_for_markers() {
    let (dom, g) = run(
        "<ol><li id=a>A<li id=b>B<li id=c>C</ol>",
        "@counter-style thumbs { system: cyclic; symbols: \"👍\" \"👎\"; suffix: \" \"; }
         ol { list-style-type: thumbs }",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c"]), ["👍 ", "👎 ", "👍 "]);
}

#[test]
fn counters_follow_reset_increment_and_set() {
    let (dom, g) = run(
        "<div id=root><h2 id=a>A</h2><h3 id=a1>x</h3><h3 id=a2>y</h3><h2 id=b>B</h2><h3 id=b1>z</h3></div>",
        "#root { counter-reset: sec }
         h2 { counter-increment: sec; counter-reset: sub }
         h3 { counter-increment: sub }
         h2::before { content: counter(sec, upper-roman) \". \" }
         h3::before { content: counter(sec) \".\" counter(sub) \" \" }
         #b1 { counter-set: sub 7 }",
    );
    let text = |id: &str| g.text(by_id(&dom, id), GeneratedSlot::Before).unwrap_or("").to_string();
    assert_eq!(text("a"), "I. ");
    assert_eq!(text("a1"), "1.1 ");
    assert_eq!(text("a2"), "1.2 ");
    assert_eq!(text("b"), "II. ");
    assert_eq!(text("b1"), "2.7 ");
}

#[test]
fn counters_function_joins_nested_scopes() {
    let (dom, g) = run(
        "<ol><li>a<ol><li>b<ol><li id=x>c</ol></ol><li id=y>d</ol>",
        "ol { counter-reset: item; list-style: none }
         li { counter-increment: item }
         li::before { content: counters(item, \".\") \" \" }",
    );
    assert_eq!(g.text(by_id(&dom, "x"), GeneratedSlot::Before), Some("1.1.1 "));
    assert_eq!(g.text(by_id(&dom, "y"), GeneratedSlot::Before), Some("2 "));
}

#[test]
fn a_sibling_reset_replaces_the_counter_instead_of_nesting() {
    let (dom, g) = run(
        "<div><p id=a>a</p><p id=r>r</p><p id=b>b</p></div>",
        "p { counter-increment: n } #r { counter-reset: n 10 }
         p::before { content: counters(n, \"-\") }",
    );
    let text = |id: &str| g.text(by_id(&dom, id), GeneratedSlot::Before).unwrap_or("").to_string();
    assert_eq!(text("a"), "1");
    // The reset happens before the same element's increment.
    assert_eq!(text("r"), "11");
    assert_eq!(text("b"), "12");
}

#[test]
fn hidden_elements_do_not_count() {
    let (dom, g) = run(
        "<ol><li id=a>A<li style=\"display:none\">B<li id=c>C</ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "c"]), ["1. ", "2. "]);
}

#[test]
fn quotes_nest_and_follow_the_quotes_property() {
    let (dom, g) = run(
        "<p id=p><q id=a>x<q id=b>y</q></q></p><p id=q2><q id=c>z</q></p>",
        "q::before { content: open-quote } q::after { content: close-quote }
         #q2 { quotes: \"«\" \"»\" }",
    );
    let t = |id: &str, slot| g.text(by_id(&dom, id), slot).unwrap_or("").to_string();
    assert_eq!(t("a", GeneratedSlot::Before), "\u{201C}");
    assert_eq!(t("b", GeneratedSlot::Before), "\u{2018}");
    assert_eq!(t("b", GeneratedSlot::After), "\u{2019}");
    assert_eq!(t("a", GeneratedSlot::After), "\u{201D}");
    assert_eq!(t("c", GeneratedSlot::Before), "«");
}

#[test]
fn marker_pseudo_element_styles_and_replaces_the_marker() {
    let dom = nirvana_html::parse_html("<ul><li id=a>A<li id=b>B</ul>");
    let sheet = parse_css(
        "li::marker { color: rgb(255, 0, 0) } #b::marker { content: \"★ \" }",
    );
    let tree = compute_styles(&dom, &[&sheet]);
    let a = by_id(&dom, "a");
    let ms = tree.pseudo_style(a, PseudoKind::Marker).expect("marker style");
    assert_eq!(ms.color, nirvana_core::color::Rgba::rgb(255, 0, 0));
    let g = generate_content(&dom, &tree);
    assert_eq!(markers(&dom, &g, &["a", "b"]), ["• ", "★ "]);
}

#[test]
fn inside_position_and_image_are_recorded() {
    let (dom, g) = run(
        "<ul><li id=a>A<li id=b>B</ul>",
        "#a { list-style: inside square } #b { list-style-image: url(\"dot.png\") }",
    );
    let a = g.marker(by_id(&dom, "a")).unwrap();
    assert!(a.inside);
    assert_eq!(a.text, "▪ ");
    let b = g.marker(by_id(&dom, "b")).unwrap();
    assert_eq!(b.image.as_deref(), Some("dot.png"));
}

#[test]
fn plain_content_strings_still_compute_as_text() {
    let dom = nirvana_html::parse_html("<p id=a>x</p>");
    let sheet = parse_css("#a::before { content: \"\\201C hi\" } #a::after { content: \"\" }");
    let tree = compute_styles(&dom, &[&sheet]);
    let a = by_id(&dom, "a");
    assert_eq!(
        tree.pseudo_style(a, PseudoKind::Before).unwrap().content,
        nirvana_style::values::ContentKind::Text("\u{201C}hi".to_string())
    );
    assert_eq!(
        tree.pseudo_style(a, PseudoKind::After).unwrap().content,
        nirvana_style::values::ContentKind::Text(String::new())
    );
}

#[test]
fn html_type_attributes_are_presentational_hints() {
    let (dom, g) = run(
        "<ol type=a><li id=a>A<li id=b type=I>B</ol>\
         <ol type=A><li id=c>C</ol>\
         <ul type=square><li id=d>D<li id=e type=circle>E</ul>\
         <ol type=i id=styled><li id=f>F</ol>",
        "#styled { list-style-type: upper-roman }",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c"]), ["a. ", "II. ", "A. "]);
    assert_eq!(markers(&dom, &g, &["d", "e"]), ["▪ ", "◦ "]);
    // Author CSS outranks the hint.
    assert_eq!(markers(&dom, &g, &["f"]), ["I. "]);
}

#[test]
fn symbols_function_makes_an_anonymous_style() {
    let (dom, g) = run(
        "<ol id=l1><li id=a>A<li id=b>B<li id=c>C</ol>\
         <ol id=l2><li id=d>D<li id=e>E<li id=f>F</ol>\
         <ol id=l3><li id=h>H<li id=i>I<li id=j>J</ol>\
         <p id=p></p>",
        "#l1 { list-style-type: symbols(cyclic \"*\" \"\\2020\") }\
         #l2 { list-style-type: symbols(\"*\") }\
         #l3 { list-style-type: symbols(fixed \"x\" \"y\") }\
         #p { counter-reset: n 3 } #p::before { content: counter(n, symbols(numeric \"0\" \"1\")) }",
    );
    // Cyclic repeats, symbolic doubles up, fixed falls back to decimal; suffix is a space.
    assert_eq!(markers(&dom, &g, &["a", "b", "c"]), ["* ", "† ", "* "]);
    assert_eq!(markers(&dom, &g, &["d", "e", "f"]), ["* ", "** ", "*** "]);
    assert_eq!(markers(&dom, &g, &["h", "i", "j"]), ["x ", "y ", "3 "]);
    assert_eq!(g.text(by_id(&dom, "p"), GeneratedSlot::Before), Some("11"));
}

#[test]
fn invalid_symbols_functions_are_dropped() {
    use nirvana_style::lists::parse_list_style_type;
    assert!(parse_list_style_type("symbols(alphabetic \"a\")").is_none());
    assert!(parse_list_style_type("symbols(numeric \"0\")").is_none());
    assert!(parse_list_style_type("symbols(bogus \"a\")").is_none());
    assert!(parse_list_style_type("symbols()").is_none());
    assert_eq!(
        parse_list_style_type("symbols(cyclic 'a' \"b\")").map(|t| t.to_css()).as_deref(),
        Some("symbols(cyclic \"a\" \"b\")")
    );
}

#[test]
fn summary_shows_a_disclosure_marker() {
    let (dom, g) = run(
        "<ol><li id=a>A</li></ol>\
         <details><summary id=closed>More</summary>body</details>\
         <details open><summary id=open>Less</summary>body</details>\
         <ol><li id=b>B</li></ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["closed", "open"]), ["▸ ", "▾ "]);
    let m = g.marker(by_id(&dom, "closed")).expect("marker");
    assert!(m.inside);
    // `counter-increment: list-item 0` keeps summaries from counting as list items.
    assert_eq!(markers(&dom, &g, &["a", "b"]), ["1. ", "1. "]);
}

#[test]
fn reversed_lists_count_down_to_an_item_value() {
    // CSS Lists 3 §4.4.2: the walk back from the last item stops at `<li value>`.
    let (dom, g) = run(
        "<ol reversed><li id=a>seven<li id=b value=6>six<li id=c>five</ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "c"]), ["7. ", "6. ", "5. "]);
}

#[test]
fn reversed_start_counts_custom_steps_and_sets() {
    let (dom, g) = run(
        "<ol reversed><li id=a>3<li id=b>2<li id=c>1</ol>\
         <ol reversed><li id=d>5<li id=e>4<li id=f style='counter-increment: list-item -2'>2</ol>\
         <ol reversed><li id=g>5<li id=h value=3 style='counter-increment: list-item -2'>3<li id=i>2</ol>",
        "",
    );
    assert_eq!(
        markers(&dom, &g, &["a", "b", "c", "d", "e", "f", "g", "h", "i"]),
        ["3. ", "2. ", "1. ", "5. ", "4. ", "2. ", "5. ", "3. ", "2. "]
    );
}

#[test]
fn style_containment_keeps_counters_inside() {
    let (dom, g) = run(
        "<ol><li id=a>A</li><li id=b>B</li><div style='contain: style'><li id=x>X</li><li id=y>Y</li></div><li id=c>C</li></ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "b", "x", "y", "c"]), ["1. ", "2. ", "1. ", "2. ", "3. "]);
}

#[test]
fn a_style_contained_item_still_counts_in_its_list() {
    let (dom, g) = run(
        "<ol><li id=a>A</li><li id=x style='contain: style'>X</li><li id=c>C</li></ol>",
        "",
    );
    assert_eq!(markers(&dom, &g, &["a", "x", "c"]), ["1. ", "2. ", "3. "]);
}

#[test]
fn image_orientation_is_inherited() {
    let dom = nirvana_html::parse_html("<ul id=u style='image-orientation: none'><li id=a>x</li></ul><p id=p>y</p>");
    let tree = compute_styles(&dom, &[]);
    let get = |id| tree.get_style(by_id(&dom, id)).unwrap().image_orientation_none;
    assert!(get("u") && get("a"));
    assert!(!get("p"));
}
