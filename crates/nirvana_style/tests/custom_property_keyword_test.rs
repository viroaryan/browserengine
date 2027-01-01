//! CSS-wide keywords on custom properties, and media features browsers don't know.

use nirvana_core::arena::Id;
use nirvana_css::parser::parse_css;
use nirvana_dom::DomTree;
use nirvana_dom::node::Node;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::ComputedValues;

fn find_id(dom: &DomTree, root: Id<Node>, id: &str) -> Option<Id<Node>> {
    for c in dom.children(root) {
        if dom.get_attribute(c, "id").is_some_and(|v| v == id) {
            return Some(c);
        }
        if let Some(f) = find_id(dom, c, id) {
            return Some(f);
        }
    }
    None
}

fn style_of_b(css: &str) -> ComputedValues {
    let dom = parse_html("<html><body><div id=a><div id=b class=b>x</div></div></body></html>");
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let b = find_id(&dom, dom.root_id(), "b").unwrap();
    tree.get_style(b).unwrap().clone()
}

fn bg(css: &str) -> (u8, u8, u8, u8) {
    let c = style_of_b(css).background_color;
    (c.r, c.g, c.b, c.a)
}

#[test]
fn initial_custom_property_makes_var_use_its_fallback() {
    // YouTube resets its colour tokens with `initial` before it sets them.
    assert_eq!(bg(":root{--a:initial}.b{background:var(--a, red)}"), (255, 0, 0, 255));
    assert_eq!(bg(":root{--a:initial}:root{--a:#0f0f0f}.b{background:var(--a, red)}"), (15, 15, 15, 255));
    // Inherited as the guaranteed-invalid value too.
    assert_eq!(bg(":root{--a:blue}#a{--a:initial}.b{background:var(--a, red)}"), (255, 0, 0, 255));
}

#[test]
fn inherit_on_a_custom_property_takes_the_parent_value() {
    assert_eq!(bg("#a{--a:green}.b{--a:blue}#b{--a:inherit}.b{background:var(--a)}"), (0, 128, 0, 255));
    assert_eq!(bg("#a{--a:green}.b{--a:blue}#b{--a:unset}.b{background:var(--a)}"), (0, 128, 0, 255));
}

#[test]
fn old_ie_and_firefox_media_features_never_match() {
    let css = "@media (-ms-high-contrast:active),(forced-colors:active){.b{background:red}}.b{}";
    assert_eq!(bg(css), (0, 0, 0, 0));
    assert_eq!(bg("@media (-ms-high-contrast:none){.b{background:red}}"), (0, 0, 0, 0));
    assert_eq!(bg("@media (-moz-touch-enabled){.b{background:red}}"), (0, 0, 0, 0));
    assert_eq!(bg("@media (forced-colors:none){.b{background:green}}"), (0, 128, 0, 255));
}
