use nirvana_dom::tree::{DomTree, DomError};
use nirvana_dom::node::NodeType;

#[test]
fn test_dom_tree_construction_and_traversal() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    
    let html = tree.create_element("html");
    let body = tree.create_element("body");
    let p = tree.create_element("p");
    let text = tree.create_text("Hello Nirvana Engine");

    tree.append_child(root, html).unwrap();
    tree.append_child(html, body).unwrap();
    tree.append_child(body, p).unwrap();
    tree.append_child(p, text).unwrap();

    assert_eq!(tree.parent(text), Some(p));
    assert_eq!(tree.parent(p), Some(body));
    assert_eq!(tree.children(body), vec![p]);
    assert_eq!(tree.children(p), vec![text]);
    assert_eq!(tree.node_type(p), Some(NodeType::Element));
    assert_eq!(tree.node_type(text), Some(NodeType::Text));
}

#[test]
fn test_dom_cycle_prevention() {
    let mut tree = DomTree::new();
    let div1 = tree.create_element("div");
    let div2 = tree.create_element("div");

    tree.append_child(div1, div2).unwrap();
    // Attempting to append parent as a child of its own child must fail
    assert!(matches!(tree.append_child(div2, div1), Err(DomError::CycleDetected)));
}

#[test]
fn test_dom_element_attributes() {
    let mut tree = DomTree::new();
    let link = tree.create_element("a");
    tree.set_attribute(link, "href", "https://nirvanabrowser.org").unwrap();
    tree.set_attribute(link, "target", "_blank").unwrap();

    assert_eq!(tree.get_attribute(link, "href"), Some("https://nirvanabrowser.org"));
    assert_eq!(tree.get_attribute(link, "target"), Some("_blank"));
    assert_eq!(tree.get_attribute(link, "id"), None);
}

#[test]
fn test_cannot_append_document_root() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let div = tree.create_element("div");
    assert!(matches!(tree.append_child(div, root), Err(DomError::CannotAppendDocumentRoot)));
}

#[test]
fn test_invalid_node_id_returns_none_type() {
    let tree = DomTree::new();
    let invalid_id = nirvana_core::arena::Id::from_raw(9999);
    assert_eq!(tree.node_type(invalid_id), None);
}

#[test]
fn test_custom_element_and_shadow_host_tracking() {
    let mut tree = DomTree::new();
    let host = tree.create_element("x-widget");
    assert!(!tree.has_defined_custom_elements());
    assert!(!tree.is_custom_element_defined("x-widget"));
    tree.define_custom_element("X-Widget");
    assert!(tree.has_defined_custom_elements());
    assert!(tree.is_custom_element_defined("x-widget"));
    assert!(tree.is_custom_element_defined("X-WIDGET"));

    // Built-in tags without '-' are never recorded as custom elements.
    tree.define_custom_element("div");
    assert!(!tree.is_custom_element_defined("div"));

    assert!(!tree.is_shadow_host(host));
    tree.mark_shadow_host(host);
    assert!(tree.is_shadow_host(host));
}
