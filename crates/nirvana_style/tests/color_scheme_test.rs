//! `color-scheme: light dark` and `light-dark()` follow the user's scheme
//! (`nirvana_css::set_prefers_dark`), as example.com's 2025 page relies on.

use nirvana_core::arena::Id;
use nirvana_core::color::Rgba;
use nirvana_css::parser::parse_css;
use nirvana_dom::DomTree;
use nirvana_dom::node::Node;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;

fn find(dom: &DomTree, root: Id<Node>, tag: &str) -> Option<Id<Node>> {
    for c in dom.children(root) {
        if dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            return Some(c);
        }
        if let Some(f) = find(dom, c, tag) {
            return Some(f);
        }
    }
    None
}

const CSS: &str = "html{color-scheme:light dark;background:light-dark(#eee,#222)}";

fn styles(dark: bool) -> (Rgba, Rgba, bool) {
    nirvana_css::set_prefers_dark(dark);
    let dom = parse_html("<html><body><p>Hi</p></body></html>");
    let sheet = parse_css(CSS);
    let tree = compute_styles(&dom, &[&sheet]);
    let html = find(&dom, dom.root_id(), "html").unwrap();
    let p = find(&dom, dom.root_id(), "p").unwrap();
    let hs = tree.get_style(html).unwrap();
    (hs.background_color, tree.get_style(p).unwrap().color, hs.color_scheme_dark)
}

#[test]
fn light_dark_follows_the_user_scheme() {
    // One test so the process-wide flag isn't raced by another test.
    let (bg, text, dark) = styles(false);
    assert!(!dark);
    assert_eq!(bg, Rgba::new(0xee, 0xee, 0xee, 255));
    assert_eq!(text, Rgba::new(0, 0, 0, 255));

    let (bg, text, dark) = styles(true);
    assert!(dark, "color-scheme: light dark resolves dark for a dark user");
    assert_eq!(bg, Rgba::new(0x22, 0x22, 0x22, 255));
    assert_eq!(text, Rgba::new(255, 255, 255, 255));
    nirvana_css::set_prefers_dark(false);
}
