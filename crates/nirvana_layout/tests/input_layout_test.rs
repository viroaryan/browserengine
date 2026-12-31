use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn find_element_by_tag(dom: &DomTree, tag_name: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(node_id) = stack.pop() {
        if dom.node_type(node_id) == Some(NodeType::Element)
            && dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case(tag_name))
        {
            return node_id;
        }
        for child in dom.children(node_id) {
            stack.push(child);
        }
    }
    panic!("Element <{tag_name}> not found in DOM");
}

#[test]
fn test_input_default_intrinsic_size() {
    let html = "<html><body><input type=\"text\"></body></html>";
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);
    let input_id = find_element_by_tag(&dom, "input");

    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let body_box = &layout_root.children[0];
    let input_box = body_box
        .children
        .iter()
        .find(|c| c.node_id() == Some(input_id))
        .expect("input layout box should exist");

    assert_eq!(input_box.dimensions.content.size.width, 160.0);
    assert_eq!(input_box.dimensions.content.size.height, 24.0);
    assert_eq!(input_box.dimensions.border.left, 1.0);
    assert_eq!(input_box.dimensions.padding.left, 2.0); // Chromium: padding 1px 2px
}

#[test]
fn test_input_size_attribute() {
    let html = "<html><body><input type=\"text\" size=\"10\"></body></html>";
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);
    let input_id = find_element_by_tag(&dom, "input");

    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let body_box = &layout_root.children[0];
    let input_box = body_box
        .children
        .iter()
        .find(|c| c.node_id() == Some(input_id))
        .unwrap();

    assert_eq!(input_box.dimensions.content.size.width, 80.0);
    assert_eq!(input_box.dimensions.content.size.height, 24.0);
}

#[test]
fn test_textarea_default_and_rows_cols() {
    let html = "<html><body><textarea></textarea><textarea cols=\"30\" rows=\"5\"></textarea></body></html>";
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);

    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let body_box = &layout_root.children[0];

    // First textarea (default)
    let ta1 = &body_box.children[0];
    assert_eq!(ta1.dimensions.content.size.width, 200.0);
    assert_eq!(ta1.dimensions.content.size.height, 60.0);

    // Second textarea (cols=30 rows=5)
    let ta2 = &body_box.children[1];
    assert_eq!(ta2.dimensions.content.size.width, 240.0);
    assert_eq!(ta2.dimensions.content.size.height, 90.0);
}

#[test]
fn test_input_css_override() {
    let html = "<html><body><input style=\"width: 320px; height: 44px;\"></body></html>";
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let css = parse_css("input { width: 320px; height: 44px; }");
    let style_tree = compute_styles(&dom, &[ua_sheet, &css]);
    let input_id = find_element_by_tag(&dom, "input");

    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let body_box = &layout_root.children[0];
    let input_box = body_box
        .children
        .iter()
        .find(|c| c.node_id() == Some(input_id))
        .unwrap();

    assert_eq!(input_box.dimensions.content.size.width, 320.0);
    assert_eq!(input_box.dimensions.content.size.height, 44.0);
}

#[test]
fn test_button_intrinsic_size() {
    let html = "<html><body><button>Click</button></body></html>";
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);
    let btn_id = find_element_by_tag(&dom, "button");

    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let body_box = &layout_root.children[0];
    let btn_box = body_box
        .children
        .iter()
        .find(|c| c.node_id() == Some(btn_id))
        .unwrap();

    // Chromium sizes a plain button to its label: no 80px minimum. "Click" at the UA
    // 13.333px Arial is about 31px wide; the content box is one normal line tall.
    let w = btn_box.dimensions.content.size.width;
    assert!((25.0..40.0).contains(&w), "button content width {w}");
    assert_eq!(btn_box.dimensions.content.size.height, 17.0);
}

#[test]
fn test_select_appearance_none_omits_ua_arrow_space() {
    let html = r#"<html><body>
        <select id="native"><option selected>All Regions</option></select>
        <select id="unstyled" style="-webkit-appearance: none; appearance: none;"><option selected>All Regions</option></select>
    </body></html>"#;
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);
    let root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();

    fn find_by_id<'a>(b: &'a nirvana_layout::box_type::LayoutBox, dom: &nirvana_dom::DomTree, id: &str) -> Option<&'a nirvana_layout::box_type::LayoutBox> {
        if b.node_id().is_some_and(|n| dom.get_attribute(n, "id") == Some(id)) {
            return Some(b);
        }
        b.children.iter().find_map(|c| find_by_id(c, dom, id))
    }

    let native_sel = find_by_id(&root, &dom, "native").unwrap();
    let unstyled_sel = find_by_id(&root, &dom, "unstyled").unwrap();
    // The label is the option's text alone; the arrow is painted, not a "v" in the text.
    assert_eq!(native_sel.text_content.as_deref(), Some("All Regions"));
    assert_eq!(unstyled_sel.text_content.as_deref(), Some("All Regions"));
    // The native select keeps room for its arrow; appearance: none does not.
    let (nw, uw) = (native_sel.dimensions.content.size.width, unstyled_sel.dimensions.content.size.width);
    assert!((nw - uw - nirvana_layout::tree_builder::SELECT_ARROW_SPACE).abs() < 0.5, "{nw} vs {uw}");
}

#[test]
fn select_is_as_wide_as_its_widest_option_and_uses_labels() {
    let html = r#"<html><body>
        <select id="s"><option>A</option><option>A much longer option label</option></select>
        <select id="l"><option label="Short" selected>Very long text that the label replaces</option></select>
        <select id="e"></select>
    </body></html>"#;
    let dom = parse_html(html);
    let ua_sheet = nirvana_style::user_agent::user_agent_stylesheet();
    let style_tree = compute_styles(&dom, &[ua_sheet]);
    let root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    fn find<'a>(b: &'a nirvana_layout::box_type::LayoutBox, dom: &nirvana_dom::DomTree, id: &str) -> Option<&'a nirvana_layout::box_type::LayoutBox> {
        if b.node_id().is_some_and(|n| dom.get_attribute(n, "id") == Some(id)) {
            return Some(b);
        }
        b.children.iter().find_map(|c| find(c, dom, id))
    }
    let s = find(&root, &dom, "s").unwrap();
    assert_eq!(s.text_content.as_deref(), Some("A"), "the first option is shown");
    assert!(s.dimensions.content.size.width > 150.0, "fits the long option: {}", s.dimensions.content.size.width);
    let l = find(&root, &dom, "l").unwrap();
    assert_eq!(l.text_content.as_deref(), Some("Short"));
    assert_eq!(find(&root, &dom, "e").unwrap().text_content.as_deref(), Some(""), "an empty select shows nothing");
}
