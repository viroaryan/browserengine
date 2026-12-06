//! Adversarial-input guards: the parser must stay fast and bounded on hostile markup.

use std::time::{Duration, Instant};

use nirvana_html::{parse_html, parse_html_with_limit};

fn depth_of_deepest(dom: &nirvana_dom::DomTree) -> usize {
    let mut max = 0;
    let mut stack = vec![(dom.root_id(), 0usize)];
    while let Some((n, d)) = stack.pop() {
        max = max.max(d);
        for c in dom.children(n) {
            stack.push((c, d + 1));
        }
    }
    max
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    let out = f();
    (out, start.elapsed())
}

#[test]
fn deep_nesting_is_capped_and_fast() {
    let html = "<div>".repeat(50_000) + "x";
    let (dom, t) = timed(|| parse_html(&html));
    assert!(depth_of_deepest(&dom) <= nirvana_html::tree_builder::MAX_TREE_DEPTH + 4);
    assert!(t < Duration::from_secs(10), "took {t:?}");
}

#[test]
fn thousands_of_distinct_formatting_elements_stay_fast() {
    let mut html = String::new();
    for i in 0..20_000 {
        html.push_str(&format!("<b id={i}>"));
    }
    html.push_str("text</b></p>more");
    let (_dom, t) = timed(|| parse_html(&html));
    assert!(t < Duration::from_secs(10), "took {t:?}");
}

#[test]
fn misnested_formatting_storm_stays_fast() {
    let html = "<a><b><i><u><p>x</a></b></i></u>".repeat(5_000);
    let (_dom, t) = timed(|| parse_html(&html));
    assert!(t < Duration::from_secs(10), "took {t:?}");
}

#[test]
fn table_foster_parenting_storm_stays_fast() {
    let html = format!("<table>{}</table>", "<tr>x<td>y<b>z".repeat(5_000));
    let (_dom, t) = timed(|| parse_html(&html));
    assert!(t < Duration::from_secs(10), "took {t:?}");
}

#[test]
fn node_budget_truncates() {
    let html = "<p>a</p>".repeat(10_000);
    let (dom, truncated) = parse_html_with_limit(&html, 500);
    assert!(truncated);
    assert!(dom.node_count() <= 520);
}

#[test]
fn unterminated_constructs_do_not_hang() {
    for html in [
        "<!--",
        "<!DOCTYPE",
        "<script>",
        "<a href='",
        "<textarea>",
        "<![CDATA[",
        "<svg><![CDATA[abc",
        "&#x",
        "<table><caption><table>",
        "<select><table><tr><td><select>",
        "<template><template><td>",
        "<frameset><frame></frameset>",
        "<math><mtext><table><mglyph>",
    ] {
        let _ = parse_html(html);
    }
}
