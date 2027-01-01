//! System colours that follow `color-scheme` (CSS Color 4 §6.2) as backgrounds. Before
//! the fix `background-color: Canvas`, which the UA sheet gives every `<dialog>`, was
//! dropped, so dialogs had no background.

use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_core::color::Rgba;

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

#[test]
fn canvas_and_button_face_backgrounds_resolve() {
    let dom = parse_html(
        r#"<html><body><dialog id="d" open>Hi</dialog><div id="c"></div><div id="s"></div><div id="b"></div>
           <div id="k"></div></body></html>"#,
    );
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css("#c{background-color:Canvas} #s{background:canvas} #b{background-color:ButtonFace} #k{color-scheme:dark;background:Canvas}");
    let styles = compute_styles(&dom, &[ua, &author]);
    let bg = |id: &str| styles.get_style(by_id(&dom, id)).unwrap().background_color;
    assert_eq!(bg("d"), Rgba::new(255, 255, 255, 255), "dialog");
    assert_eq!(bg("c"), Rgba::new(255, 255, 255, 255), "background-color: Canvas");
    assert_eq!(bg("s"), Rgba::new(255, 255, 255, 255), "background: canvas");
    assert_eq!(bg("b"), Rgba::new(0xef, 0xef, 0xef, 255), "ButtonFace");
    assert_eq!(bg("k"), Rgba::new(0x12, 0x12, 0x12, 255), "Canvas in the dark scheme");
}
