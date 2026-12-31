//! Accessible Name and Description Computation 1.2 edge cases: reference cycles, hidden
//! content, whitespace-only labels, fallbacks and very deep content.

use nirvana_a11y::compute_accessible_name;
use nirvana_dom::node::NodeId;
use nirvana_dom::tree::DomTree;

fn elem(dom: &mut DomTree, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = dom.create_element(tag);
    for (k, v) in attrs {
        dom.set_attribute(id, k, v).unwrap();
    }
    dom.append_child(parent, id).unwrap();
    id
}

fn text(dom: &mut DomTree, parent: NodeId, t: &str) {
    let id = dom.create_text(t);
    dom.append_child(parent, id).unwrap();
}

fn body() -> (DomTree, NodeId) {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let b = elem(&mut dom, root, "body", &[]);
    (dom, b)
}

#[test]
fn labelledby_cycles_end_and_are_followed_one_step() {
    // Step 2B: a node reached through aria-labelledby does not follow its own.
    let (mut dom, b) = body();
    let a = elem(&mut dom, b, "button", &[("id", "a"), ("aria-labelledby", "b")]);
    text(&mut dom, a, "Alpha");
    let bb = elem(&mut dom, b, "span", &[("id", "b"), ("aria-labelledby", "a")]);
    text(&mut dom, bb, "Beta");
    assert_eq!(compute_accessible_name(&dom, a), "Beta");
    let me = elem(&mut dom, b, "button", &[("id", "me"), ("aria-labelledby", "me")]);
    text(&mut dom, me, "Self");
    assert_eq!(compute_accessible_name(&dom, me), "Self");
}

#[test]
fn labelledby_joins_several_ids_and_skips_missing_ones() {
    let (mut dom, b) = body();
    let x = elem(&mut dom, b, "span", &[("id", "x")]);
    text(&mut dom, x, "Billing");
    let y = elem(&mut dom, b, "span", &[("id", "y"), ("hidden", "")]);
    text(&mut dom, y, "Address");
    let input = elem(&mut dom, b, "input", &[("aria-labelledby", "x nope y")]);
    // A hidden node still names when it is referenced directly.
    assert_eq!(compute_accessible_name(&dom, input), "Billing Address");
}

#[test]
fn hidden_content_and_blank_labels_do_not_name() {
    let (mut dom, b) = body();
    let btn = elem(&mut dom, b, "button", &[("aria-label", "   ")]);
    text(&mut dom, btn, "Save");
    let h = elem(&mut dom, btn, "span", &[("aria-hidden", "true")]);
    text(&mut dom, h, "icon");
    let h2 = elem(&mut dom, btn, "span", &[("hidden", "")]);
    text(&mut dom, h2, "secret");
    assert_eq!(compute_accessible_name(&dom, btn), "Save");
    let close = elem(&mut dom, b, "button", &[]);
    elem(&mut dom, close, "img", &[("alt", "Close")]);
    assert_eq!(compute_accessible_name(&dom, close), "Close");
}

#[test]
fn a_wrapping_label_and_the_title_fallback_name_inputs() {
    let (mut dom, b) = body();
    let label = elem(&mut dom, b, "label", &[]);
    text(&mut dom, label, "Full name ");
    let input = elem(&mut dom, label, "input", &[("type", "text")]);
    assert_eq!(compute_accessible_name(&dom, input), "Full name");
    let search = elem(&mut dom, b, "input", &[("type", "search"), ("title", "Search the site")]);
    assert_eq!(compute_accessible_name(&dom, search), "Search the site");
}

#[test]
fn very_deep_content_names_without_overflowing_the_stack() {
    // A page can nest elements far deeper than any recursion budget; run on a small
    // stack like the engine's worker threads have.
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let (mut dom, b) = body();
            let btn = elem(&mut dom, b, "button", &[]);
            let mut n = btn;
            for _ in 0..20_000 {
                n = elem(&mut dom, n, "span", &[]);
            }
            text(&mut dom, n, "deep");
            let name = compute_accessible_name(&dom, btn);
            assert!(name.is_empty() || name == "deep", "{name}");
        })
        .unwrap()
        .join()
        .expect("accessible name of deep content panicked or overflowed");
}

#[test]
fn a_very_deep_page_builds_and_exports_its_accessibility_tree() {
    // The TalkBack tree of a page that script nested 20,000 deep: build it, walk the tab
    // order, hit-test it and export it, all on a 1 MiB stack.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let (mut dom, b) = body();
            let mut n = b;
            for i in 0..20_000 {
                n = elem(&mut dom, n, if i % 100 == 0 { "button" } else { "div" }, &[]);
            }
            text(&mut dom, n, "bottom");
            let tree = nirvana_a11y::AxTree::from_dom_with_options(&dom, None, &nirvana_a11y::AxTreeOptions::default());
            let _ = tree.build_tab_order();
            let _ = tree.hit_test(1.0, 1.0);
            assert!(!tree.export_talkback_json("p").is_empty());
            assert!(!tree.export_talkback_tree("p").is_empty());
        })
        .unwrap()
        .join()
        .expect("building the accessibility tree of a deep page panicked or overflowed");
}
