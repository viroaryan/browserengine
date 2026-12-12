//! Interaction pseudo-classes (`:hover`, `:focus`, ...) and the structural ones that real
//! sites lean on (`:nth-of-type`, `:only-of-type`, `:nth-child(... of S)`).

use nirvana_css::parser::parse_selector_list;
use nirvana_dom::{DomTree, ElementState, NodeId};
use nirvana_style::matcher::matches_selector;

fn el(tree: &mut DomTree, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = tree.create_element(tag);
    for (k, v) in attrs {
        tree.set_attribute(id, k, v).unwrap();
    }
    tree.append_child(parent, id).unwrap();
    id
}

fn m(tree: &DomTree, node: NodeId, sel: &str) -> bool {
    let list = parse_selector_list(sel);
    assert!(!list.is_empty(), "selector did not parse: {sel}");
    list.iter().any(|s| matches_selector(node, s, tree))
}

struct Page {
    tree: DomTree,
    nav: NodeId,
    menu_item: NodeId,
    form: NodeId,
    input: NodeId,
    check: NodeId,
}

fn page() -> Page {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let html = el(&mut tree, root, "html", &[("lang", "en-US")]);
    let body = el(&mut tree, html, "body", &[]);
    let nav = el(&mut tree, body, "nav", &[("class", "menu")]);
    let menu_item = el(&mut tree, nav, "a", &[("href", "/x")]);
    let form = el(&mut tree, body, "form", &[]);
    let input = el(&mut tree, form, "input", &[("placeholder", "Search"), ("required", "")]);
    let check = el(&mut tree, form, "input", &[("type", "checkbox")]);
    Page { tree, nav, menu_item, form, input, check }
}

#[test]
fn hover_matches_the_element_and_its_ancestors() {
    let mut p = page();
    assert!(!m(&p.tree, p.nav, ".menu:hover"));
    p.tree.set_element_state(ElementState { hovered: Some(p.menu_item), ..Default::default() });
    assert!(m(&p.tree, p.menu_item, "a:hover"));
    assert!(m(&p.tree, p.nav, ".menu:hover"), "hover bubbles to ancestors so dropdowns open");
    assert!(!m(&p.tree, p.form, "form:hover"));
}

#[test]
fn focus_family() {
    let mut p = page();
    let before = p.tree.version();
    p.tree.set_element_state(ElementState { focused: Some(p.input), ..Default::default() });
    assert_ne!(before, p.tree.version(), "state change must change the version");
    let v = p.tree.version();
    p.tree.set_element_state(ElementState { focused: Some(p.input), ..Default::default() });
    assert_eq!(v, p.tree.version(), "setting the same state is not a change");

    assert!(m(&p.tree, p.input, "input:focus"));
    assert!(m(&p.tree, p.input, "input:focus-visible"));
    assert!(m(&p.tree, p.form, "form:focus-within"));
    assert!(!m(&p.tree, p.form, "form:focus"));
    assert!(!m(&p.tree, p.check, ":focus"));

    p.tree.set_element_state(ElementState { focused: Some(p.check), ..Default::default() });
    assert!(m(&p.tree, p.check, ":focus"));
    assert!(!m(&p.tree, p.check, ":focus-visible"), "a tapped checkbox shows no focus ring");
}

#[test]
fn active_and_target() {
    let mut p = page();
    p.tree.set_element_state(ElementState {
        active: Some(p.menu_item),
        target: Some(p.form),
        ..Default::default()
    });
    assert!(m(&p.tree, p.nav, "nav:active"));
    assert!(m(&p.tree, p.form, ":target"));
    assert!(!m(&p.tree, p.nav, ":target"));
}

#[test]
fn form_state_pseudos() {
    let mut p = page();
    assert!(m(&p.tree, p.input, ":placeholder-shown"));
    assert!(m(&p.tree, p.input, ":required"));
    assert!(m(&p.tree, p.check, ":optional"));
    assert!(m(&p.tree, p.input, ":read-write"));
    assert!(m(&p.tree, p.nav, ":read-only"));
    assert!(m(&p.tree, p.input, ":enabled"));
    assert!(!m(&p.tree, p.nav, ":enabled"), ":enabled only applies to form controls");
    assert!(!m(&p.tree, p.check, ":checked"));
    p.tree.set_attribute(p.check, "checked", "").unwrap();
    assert!(m(&p.tree, p.check, ":checked"));
    p.tree.set_attribute(p.input, "value", "hello").unwrap();
    assert!(!m(&p.tree, p.input, ":placeholder-shown"));
    assert!(m(&p.tree, p.menu_item, "a:any-link"));
    assert!(!m(&p.tree, p.menu_item, "a:visited"));
    assert!(m(&p.tree, p.menu_item, ":lang(en)"));
    assert!(!m(&p.tree, p.menu_item, ":lang(fr)"));
    assert!(m(&p.tree, p.menu_item, ":dir(ltr)"));
}

#[test]
fn disabled_fieldset_disables_descendants() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let fs = el(&mut tree, root, "fieldset", &[("disabled", "")]);
    let legend = el(&mut tree, fs, "legend", &[]);
    let in_legend = el(&mut tree, legend, "button", &[]);
    let inner = el(&mut tree, fs, "input", &[]);
    assert!(m(&tree, inner, ":disabled"));
    assert!(!m(&tree, inner, ":enabled"));
    assert!(!m(&tree, in_legend, ":disabled"), "controls in the first legend stay enabled");
}

#[test]
fn of_type_and_nth_of() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let ul = el(&mut tree, root, "ul", &[]);
    let h = el(&mut tree, ul, "h3", &[]);
    let a = el(&mut tree, ul, "li", &[("class", "x")]);
    let b = el(&mut tree, ul, "li", &[]);
    let c = el(&mut tree, ul, "li", &[("class", "x")]);
    let d = el(&mut tree, ul, "li", &[("class", "x")]);

    assert!(m(&tree, a, "li:nth-of-type(1)"));
    assert!(m(&tree, b, "li:nth-of-type(2n)"));
    assert!(m(&tree, d, "li:nth-last-of-type(1)"));
    assert!(m(&tree, h, "h3:only-of-type"));
    assert!(!m(&tree, a, "li:only-of-type"));
    assert!(m(&tree, a, "li:nth-child(2)"), "the h3 counts as child 1");
    assert!(m(&tree, c, "li:nth-child(2 of .x)"));
    assert!(m(&tree, d, "li:nth-child(3 of .x)"));
    assert!(!m(&tree, b, "li:nth-child(2 of .x)"), "b is not .x");
    assert!(m(&tree, a, "li:nth-last-child(3 of .x)"));
    assert!(m(&tree, b, ":nth-child(2n + 1)"));
    assert!(m(&tree, a, ":nth-child(-n+2)"));
    assert!(!m(&tree, c, ":nth-child(-n+2)"));
}
