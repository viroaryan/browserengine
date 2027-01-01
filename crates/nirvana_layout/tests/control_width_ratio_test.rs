//! Form controls, iframes and `<audio controls>` have a default size but no natural
//! aspect ratio (CSS Images 3 §5.1): giving one a width must not stretch its height.
//! Before the fix a `width: 100%` button on a phone was drawn about 200px tall.

use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::{LayoutBox, layout_document};
use nirvana_style::compute::compute_styles;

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

fn find_box(b: &LayoutBox, id: NodeId) -> Option<&LayoutBox> {
    if b.node_id() == Some(id) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find_box(c, id))
}

/// Border-box (width, height) of each id, laid out at a 412px phone width.
fn sizes(body: &str, css: &str, ids: &[&str]) -> Vec<(f32, f32)> {
    let dom = parse_html(&format!("<html><body>{body}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(&format!("body{{margin:0}} div.w{{padding:16px}} {css}"));
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    ids.iter()
        .map(|id| {
            let b = find_box(&root, by_id(&dom, id)).unwrap_or_else(|| panic!("no box for #{id}"));
            let bb = b.dimensions.border_box();
            (bb.width(), bb.height())
        })
        .collect()
}

#[test]
fn full_width_button_stays_one_line_tall() {
    let got = sizes(
        r#"<div class="w"><button id="a">Sign in</button><button id="b">Sign in</button><button id="c">Sign in</button></div>"#,
        "button{display:block} #b{width:100%} #c{width:300px}",
        &["a", "b", "c"],
    );
    let plain_h = got[0].1;
    assert!(plain_h > 10.0 && plain_h < 30.0, "plain button height {plain_h}");
    for (i, (_, h)) in got.iter().enumerate().skip(1) {
        assert!((h - plain_h).abs() < 0.5, "button {i} is {h}px tall, the plain one is {plain_h}px");
    }
    // Chromium's UA sheet sizes buttons by their border box: 100% of the 380px content box.
    assert!((got[1].0 - 380.0).abs() < 0.5, "width:100% button is {}px wide", got[1].0);
    assert!((got[2].0 - 300.0).abs() < 0.5, "width:300px button is {}px wide", got[2].0);
}

#[test]
fn padded_full_width_button_and_input_keep_their_height() {
    let got = sizes(
        r#"<div class="w"><input id="i0"><input id="i1"><button id="b0">Go</button><button id="b1">Go</button></div>"#,
        "input,button{display:block;padding:10px;font-size:15px;border:0} #i1,#b1{width:100%}",
        &["i0", "i1", "b0", "b1"],
    );
    assert!((got[0].1 - got[1].1).abs() < 0.5, "input heights {:?} vs {:?}", got[0], got[1]);
    assert!((got[2].1 - got[3].1).abs() < 0.5, "button heights {:?} vs {:?}", got[2], got[3]);
    assert!(got[3].1 < 60.0, "padded button is {}px tall", got[3].1);
}

#[test]
fn inline_block_controls_with_a_width_keep_their_height() {
    let got = sizes(
        r#"<div class="w"><select id="s0"><option>One</option></select><select id="s1"><option>One</option></select>
           <textarea id="t0"></textarea><textarea id="t1"></textarea>
           <button id="b0">x</button><button id="b1">x</button></div>"#,
        "#s1,#t1,#b1{width:100%}",
        &["s0", "s1", "t0", "t1", "b0", "b1"],
    );
    for pair in got.chunks(2) {
        assert!((pair[0].1 - pair[1].1).abs() < 0.5, "height changed with width: {:?}", pair);
    }
}

#[test]
fn iframe_with_only_a_width_keeps_its_height() {
    // Chromium: an <iframe> has no natural ratio, so `width: 100%` keeps the 150px default.
    let got = sizes(
        r#"<div class="w"><iframe id="f" src="about:blank"></iframe><iframe id="g" width="560" height="315" src="about:blank"></iframe></div>"#,
        "iframe{display:block;border:0;width:100%}",
        &["f", "g"],
    );
    assert!((got[0].1 - 150.0).abs() < 0.5, "default iframe is {}px tall", got[0].1);
    assert!((got[1].1 - 315.0).abs() < 0.5, "iframe height=315 is {}px tall", got[1].1);
}

#[test]
fn images_still_keep_their_ratio() {
    // The natural ratio still applies to images, canvas and svg with a size.
    let got = sizes(
        r#"<div class="w"><canvas id="c" width="200" height="100"></canvas><svg id="s" width="40" height="20"></svg></div>"#,
        "canvas,svg{display:block;width:100%}",
        &["c", "s"],
    );
    assert!((got[0].1 - 190.0).abs() < 0.5, "canvas is {}px tall", got[0].1);
    assert!((got[1].1 - 190.0).abs() < 0.5, "svg is {}px tall", got[1].1);
}
