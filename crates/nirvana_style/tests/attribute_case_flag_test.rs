//! The `i` flag on attribute selectors (Selectors 4 §6.3) was dropped by the parser, so
//! `[type=EMAIL i]` matched only the exact case.

use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;

fn is_red(html: &str, css: &str) -> bool {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let id = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some("t")).unwrap();
    let c = tree.get_style(id).unwrap().color;
    (c.r, c.g, c.b) == (255, 0, 0)
}

#[test]
fn i_flag_folds_case_for_every_operator() {
    let el = "<a id=t href='/Files/Report.PDF' data-k='Alpha Beta' lang='EN-gb'>x</a>";
    for sel in [
        "a[href$='.pdf' i]",
        "a[href^='/files' i]",
        "a[href*='report' i]",
        "a[data-k~=beta i]",
        "a[lang|=en i]",
        "a[data-k='alpha beta' i]",
        "a[data-k='ALPHA BETA' I]",
    ] {
        assert!(is_red(el, &format!("{sel} {{ color: red }}")), "{sel}");
    }
}

#[test]
fn without_the_flag_or_with_s_case_matters() {
    let el = "<a id=t href='/Files/Report.PDF'>x</a>";
    assert!(!is_red(el, "a[href$='.pdf'] { color: red }"));
    assert!(!is_red(el, "a[href$='.pdf' s] { color: red }"));
    assert!(is_red(el, "a[href$='.PDF' s] { color: red }"));
}
