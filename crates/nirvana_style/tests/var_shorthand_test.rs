//! Shorthands whose value comes through `var()` apply every part after the variable is
//! substituted (CSS Variables §3). Before the fix `font: var(--text-title-shorthand-small)`,
//! which GitHub's Primer puts on every heading, was dropped (headings stayed 2rem), a
//! shorthand fallback such as `var(--x, italic 700 20px/2 serif)` applied only its family,
//! and `padding: var(--pad)` with `--pad: 0 12px` put 0 on every side.

use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_style::compute::{StyleTree, compute_styles};
use nirvana_style::values::{ComputedValues, Length};

fn by_id(dom: &DomTree, id: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(n) = stack.pop() {
        if dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(id) {
            return n;
        }
        stack.extend(dom.children(n));
    }
    panic!("no element #{id}");
}

fn styles(body: &str, css: &str) -> (DomTree, StyleTree) {
    let dom = parse_html(&format!("<html><body>{body}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(css);
    let st = compute_styles(&dom, &[ua, &author]);
    (dom, st)
}

fn get<'a>(dom: &DomTree, st: &'a StyleTree, id: &str) -> &'a ComputedValues {
    st.get_style(by_id(dom, id)).unwrap()
}

#[test]
fn font_through_a_variable_sets_size_weight_and_line_height() {
    let (dom, st) = styles(
        r#"<div class=h data-variant=small id=a>About</div><p id=b>x</p><cite id=c>y</cite>"#,
        ":root{--title-small:600 16px/1.5 sans-serif;--main-font:serif}
         :where(.h){font-size:32px}
         :where(.h):where([data-variant=small]){font:var(--title-small, 600 1rem/1.5 sans-serif)}
         #b{font:var(--missing, italic 700 20px/2 serif)}
         #c{font:italic 400 10px/20px var(--main-font)}",
    );
    let a = get(&dom, &st, "a");
    assert_eq!((a.font_size, a.font_weight, a.line_height), (16.0, 600, 24.0), "variable value");
    let b = get(&dom, &st, "b");
    assert_eq!((b.font_size, b.font_weight, b.font_style_italic, b.line_height), (20.0, 700, true, 40.0), "fallback");
    assert_eq!(&*b.font_family, &["serif".to_string()]);
    let c = get(&dom, &st, "c");
    assert_eq!((c.font_size, c.font_style_italic, c.line_height), (10.0, true, 20.0), "var() in the family");
    assert_eq!(&*c.font_family, &["serif".to_string()]);
}

#[test]
fn margin_and_padding_through_a_variable_reach_every_side() {
    let (dom, st) = styles(
        r#"<div id=p></div><div id=m></div><div id=f></div><div id=two></div>"#,
        "#p{--pad:0 12px;padding:var(--pad)} #m{--m:7px;margin:var(--m)}
         #f{margin:var(--none, 1px 2px 3px 4px)} #two{--a:3px;--b:9px;margin:var(--a) var(--b)}",
    );
    let p = get(&dom, &st, "p");
    assert_eq!((p.padding_top, p.padding_right, p.padding_bottom, p.padding_left), (Length::Px(0.0), Length::Px(12.0), Length::Px(0.0), Length::Px(12.0)));
    let m = get(&dom, &st, "m");
    assert_eq!((m.margin_top, m.margin_right, m.margin_bottom, m.margin_left), (Length::Px(7.0), Length::Px(7.0), Length::Px(7.0), Length::Px(7.0)));
    let f = get(&dom, &st, "f");
    assert_eq!((f.margin_top, f.margin_right, f.margin_bottom, f.margin_left), (Length::Px(1.0), Length::Px(2.0), Length::Px(3.0), Length::Px(4.0)));
    let t = get(&dom, &st, "two");
    assert_eq!((t.margin_top, t.margin_right, t.margin_bottom, t.margin_left), (Length::Px(3.0), Length::Px(9.0), Length::Px(3.0), Length::Px(9.0)));
}
