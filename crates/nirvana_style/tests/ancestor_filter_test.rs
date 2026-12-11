//! The ancestor filter that skips rules before real matching must never skip a rule that
//! matches. Every selector here is checked on every element: the styled result must agree
//! with the plain selector matcher.

use nirvana_core::color::Rgba;
use nirvana_css::parser::{parse_css, parse_selector_list};
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::matches_selector;

const MARK: Rgba = Rgba { r: 1, g: 2, b: 3, a: 255 };

/// A page deep and wide enough that a small filter would fill up: 30 nested levels, each
/// with its own classes and attributes, plus siblings at every level.
fn page() -> String {
    let mut html = String::from("<html dir=\"rtl\" data-theme=\"dark\"><body class=\"page\">");
    for i in 0..30 {
        html.push_str(&format!(
            "<div class=\"lvl{i} c{} shared\" data-k=\"v{i}\" data-long=\"{}\" ARIA-Label=\"Box {i}\" id=\"d{i}\">",
            i % 7,
            "x".repeat(70 + i),
        ));
        html.push_str(&format!(
            "<span class=\"s{i} sib\" title=\"t{i}\">a</span><em data-k=\"e{i}\">b</em><span class=\"after{i}\">c</span>"
        ));
    }
    for _ in 0..30 {
        html.push_str("</div>");
    }
    html.push_str("<section lang=\"en-US\"><p data-state=\"open\"><a href=\"/x\" target=\"_blank\">link</a></p></section>");
    html.push_str("</body></html>");
    html
}

const SELECTORS: &[&str] = &[
    "[data-theme=\"dark\"] .lvl5",
    "[data-theme=\"light\"] .lvl5",
    "[data-theme] span",
    "[dir=rtl] em",
    "[dir=\"ltr\"] em",
    "html[dir] .s3",
    "[data-k=\"v3\"] .s10",
    "[data-k=\"v29\"] .s10",
    "[data-k=\"v3\"] .c2 ~ span",
    "[data-k^=\"v1\"] em",
    "[data-k$=\"9\"] > span",
    "[data-k*=\"2\"] .sib",
    "[data-k~=\"v4\"] .after20",
    "[lang|=\"en\"] a",
    "[aria-label=\"Box 4\"] .s12",
    "[ARIA-LABEL=\"Box 4\"] .s12",
    "[aria-label=\"box 4\"] .s12",
    "[data-long] .s1",
    "[data-long=\"xxxxx\"] .s1",
    "[data-state=open] > a",
    "[data-state=closed] > a",
    "[target] a",
    ".page [title=\"t5\"]",
    "#d4 [data-k=\"e9\"]",
    "#d29 [data-k=\"e9\"]",
    ".lvl0 .lvl1 .lvl2 .lvl3 .lvl28 .s29",
    ".lvl0 .lvl1 .lvl2 .lvl3 .lvl28 .s27",
    "div.c3 > div.c4 > span.s5",
    "body > div > div em",
    ".shared .shared .shared .shared .after25",
    "* [data-k] span",
    "* .s4",
    ":is([data-k=\"v2\"], .nothing) .s8",
    ":not([data-k=\"v2\"]) > .s8",
    "section p a",
    "section > a",
    "[data-k=\"v0\"] + em",
    "span + [data-k=\"e7\"] ~ span",
];

#[test]
fn filtered_styling_agrees_with_the_plain_matcher() {
    let dom = parse_html(&page());
    let mut checked = 0usize;
    let mut hitting = 0usize;
    for sel in SELECTORS {
        let sheet = parse_css(&format!("{sel} {{ background-color: rgb(1, 2, 3); }}"));
        let parsed = parse_selector_list(sel);
        assert!(!parsed.is_empty(), "selector did not parse: {sel}");
        let tree = compute_styles(&dom, &[&sheet]);
        let mut matched = 0usize;
        for node in dom.nodes() {
            if dom.tag_name(node).is_none() {
                continue;
            }
            let Some(style) = tree.get_style(node) else { continue };
            let expect = parsed.iter().any(|s| matches_selector(node, s, &dom));
            let got = style.background_color == MARK;
            assert_eq!(got, expect, "selector {sel} on <{}>", dom.tag_name(node).unwrap_or(""));
            matched += expect as usize;
            checked += 1;
        }
        hitting += (matched > 0) as usize;
    }
    assert!(checked > 1000);
    // Most selectors are meant to hit something, so the check is not trivially true.
    assert!(hitting >= 25, "only {hitting} selectors matched anything");
}

#[test]
fn attribute_ancestor_rules_still_match_deep_inside() {
    let dom = parse_html(&page());
    let sheet = parse_css(
        "[data-theme=\"dark\"] .s29 { color: rgb(1, 2, 3); }\n[data-k=\"v3\"] .after29 { color: rgb(1, 2, 3); }",
    );
    let tree = compute_styles(&dom, &[&sheet]);
    for class in ["s29", "after29"] {
        let node = dom
            .nodes()
            .find(|&n| dom.get_attribute(n, "class").is_some_and(|c| c.split(' ').any(|w| w == class)))
            .expect("element");
        assert_eq!(tree.get_style(node).unwrap().color, MARK, "{class}");
    }
}
