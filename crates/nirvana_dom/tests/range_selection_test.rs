use nirvana_dom::node::NodeData;
use nirvana_dom::{
    BoundaryComparison, CustomElementDefinition, CustomElementError, CustomElementReaction,
    CustomElementRegistry, CustomElementState, DomTree, LiveRangeRegistry, NodeId, Range,
    RangeError, Selection, SelectionAlter, SelectionDirection, SelectionGranularity,
    SelectionType, ShadowRootInit, ShadowRootManager, ShadowRootMode, SlotAssignmentMode,
    StaticRange, ValidityStateFlags, is_valid_custom_element_name, is_valid_shadow_host_tag,
};

fn build_sample_dom() -> (DomTree, NodeId, NodeId, NodeId, NodeId, NodeId) {
    // <div><p>Hello <b>bold</b> world</p><span>tail</span></div>
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let div = tree.create_element("div");
    let p = tree.create_element("p");
    let t1 = tree.create_text("Hello ");
    let b = tree.create_element("b");
    let t2 = tree.create_text("bold");
    let t3 = tree.create_text(" world");
    let span = tree.create_element("span");
    let t4 = tree.create_text("tail");

    tree.append_child(root, div).unwrap();
    tree.append_child(div, p).unwrap();
    tree.append_child(p, t1).unwrap();
    tree.append_child(p, b).unwrap();
    tree.append_child(b, t2).unwrap();
    tree.append_child(p, t3).unwrap();
    tree.append_child(div, span).unwrap();
    tree.append_child(span, t4).unwrap();

    (tree, div, p, t1, t2, t3)
}

fn text_of(tree: &DomTree, id: NodeId) -> String {
    let mut out = String::new();
    if let Some(n) = tree.get_node(id) {
        if let NodeData::Text(ref s) = n.data {
            out.push_str(s);
        }
    }
    for c in tree.children(id) {
        out.push_str(&text_of(tree, c));
    }
    out
}

#[test]
fn range_boundary_points_comparisons_and_to_string() {
    let (tree, _div, p, t1, t2, t3) = build_sample_dom();
    let mut r = Range::new(tree.root_id());
    r.set_start(&tree, t1, 2).unwrap(); // "llo "
    r.set_end(&tree, t3, 4).unwrap(); // " wor"

    assert!(!r.collapsed());
    assert_eq!(r.common_ancestor_container(&tree), Some(p));
    assert_eq!(r.to_string(&tree), "llo bold wor");
    assert!(r.is_point_in_range(&tree, t2, 2).unwrap());
    assert!(!r.is_point_in_range(&tree, t1, 1).unwrap());
    assert_eq!(r.compare_point(&tree, t1, 0).unwrap(), -1);
    assert_eq!(r.compare_point(&tree, t2, 0).unwrap(), 0);
    assert_eq!(r.compare_point(&tree, t3, 6).unwrap(), 1);
    assert!(r.intersects_node(&tree, t2).unwrap());

    let mut r2 = Range::new(tree.root_id());
    r2.select_node_contents(&tree, t2).unwrap();
    assert_eq!(r2.to_string(&tree), "bold");
    assert_eq!(
        r.compare_boundary_points(&tree, BoundaryComparison::StartToStart, &r2)
            .unwrap(),
        -1
    );
    assert_eq!(
        r.compare_boundary_points(&tree, BoundaryComparison::EndToEnd, &r2)
            .unwrap(),
        1
    );

    let sr = StaticRange::new(t1, 2, t3, 4);
    assert!(sr.is_valid(&tree));
    assert!(!sr.collapsed());
    assert_eq!(sr.to_range(&tree).unwrap(), r);

    r.collapse(true);
    assert!(r.collapsed());
    assert_eq!(r.to_string(&tree), "");
}

#[test]
fn range_clone_extract_delete_insert_and_surround() {
    let (mut tree, _div, p, t1, _t2, t3) = build_sample_dom();

    // cloneContents across element boundary: "llo <b>bold</b> wor"
    let mut r = Range::new(tree.root_id());
    r.set_start(&tree, t1, 2).unwrap();
    r.set_end(&tree, t3, 4).unwrap();
    let cloned = r.clone_contents(&mut tree).unwrap();
    assert_eq!(text_of(&tree, cloned), "llo bold wor");
    // Original DOM untouched
    assert_eq!(text_of(&tree, p), "Hello bold world");

    // extractContents removes the selected slice and returns it in a fragment
    let extracted = r.extract_contents(&mut tree).unwrap();
    assert_eq!(text_of(&tree, extracted), "llo bold wor");
    assert!(r.collapsed());
    assert_eq!(text_of(&tree, p), "Held");

    // insertNode inside a Text node splits the text node
    let mut r_ins = Range::new(tree.root_id());
    r_ins.set_start(&tree, t1, 1).unwrap();
    r_ins.collapse(true);
    let em = tree.create_element("em");
    let em_t = tree.create_text("X");
    tree.append_child(em, em_t).unwrap();
    r_ins.insert_node(&mut tree, em).unwrap();
    assert_eq!(text_of(&tree, p), "HXeld");

    // surroundContents on a single Text node slice
    let mut tree2 = DomTree::new();
    let root2 = tree2.root_id();
    let div2 = tree2.create_element("div");
    let txt = tree2.create_text("abcdef");
    tree2.append_child(root2, div2).unwrap();
    tree2.append_child(div2, txt).unwrap();

    let mut r_sur = Range::new(root2);
    r_sur.set_start(&tree2, txt, 1).unwrap();
    r_sur.set_end(&tree2, txt, 5).unwrap();
    let mark = tree2.create_element("mark");
    r_sur.surround_contents(&mut tree2, mark).unwrap();
    assert_eq!(text_of(&tree2, mark), "bcde");
    assert_eq!(text_of(&tree2, div2), "abcdef");

    // surroundContents must fail with InvalidStateError when partially selecting an element
    let (mut tree3, _div3, _p3, t1_3, t2_3, _t3_3) = build_sample_dom();
    let mut r_bad = Range::new(tree3.root_id());
    r_bad.set_start(&tree3, t1_3, 2).unwrap();
    r_bad.set_end(&tree3, t2_3, 2).unwrap();
    let wrapper = tree3.create_element("span");
    let err = r_bad.surround_contents(&mut tree3, wrapper).unwrap_err();
    assert!(matches!(err, RangeError::InvalidStateError(_)));
}

#[test]
fn live_range_registry_adjusts_on_mutations() {
    let (tree, div, p, t1, _t2, _t3) = build_sample_dom();
    let mut reg = LiveRangeRegistry::new();
    let mut r = Range::new(tree.root_id());
    r.set_start(&tree, div, 1).unwrap(); // before <span>
    r.set_end(&tree, div, 2).unwrap();
    let id = reg.insert(r);

    reg.notify_insert(div, 0, 1);
    let updated = reg.get(id).unwrap();
    assert_eq!(updated.start_offset(), 2);
    assert_eq!(updated.end_offset(), 3);

    reg.notify_remove(&tree, p, div, 0);
    let updated2 = reg.get(id).unwrap();
    assert_eq!(updated2.start_offset(), 1);
    assert_eq!(updated2.end_offset(), 2);

    let mut r_txt = Range::new(tree.root_id());
    r_txt.set_start(&tree, t1, 2).unwrap();
    r_txt.set_end(&tree, t1, 5).unwrap();
    let id2 = reg.insert(r_txt);
    reg.notify_replace_data(t1, 1, 2, 4);
    assert_eq!(reg.get(id2).unwrap().start_offset(), 1);
    assert_eq!(reg.get(id2).unwrap().end_offset(), 7);
}

#[test]
fn selection_forward_backward_extend_collapse_and_modify() {
    let (mut tree, _div, p, t1, t2, t3) = build_sample_dom();
    let mut sel = Selection::new();
    assert_eq!(sel.selection_type(), SelectionType::None);
    assert_eq!(sel.range_count(), 0);
    assert!(sel.is_collapsed());

    // Collapse into t1 at offset 6, then extend backward to offset 0
    sel.collapse(&tree, Some(t1), 6).unwrap();
    assert_eq!(sel.selection_type(), SelectionType::Caret);
    assert_eq!(sel.range_count(), 1);

    sel.extend(&tree, t1, 0).unwrap();
    assert_eq!(sel.selection_type(), SelectionType::Range);
    assert_eq!(sel.direction(), SelectionDirection::Backward);
    assert_eq!(sel.anchor_node(), Some(t1));
    assert_eq!(sel.anchor_offset(), 6);
    assert_eq!(sel.focus_node(), Some(t1));
    assert_eq!(sel.focus_offset(), 0);
    assert_eq!(sel.to_string(&tree), "Hello ");

    // Extend forward across elements to t3 offset 6
    sel.collapse_to_start().unwrap();
    assert!(sel.is_collapsed());
    sel.extend(&tree, t3, 6).unwrap();
    assert_eq!(sel.direction(), SelectionDirection::Forward);
    assert_eq!(sel.to_string(&tree), "Hello bold world");
    assert!(sel.contains_node(&tree, t1, true).unwrap());
    assert!(!sel.contains_node(&tree, t1, false).unwrap());
    assert!(sel.contains_node(&tree, t2, false).unwrap());

    // selectAllChildren + deleteFromDocument
    sel.select_all_children(&tree, p).unwrap();
    assert_eq!(sel.to_string(&tree), "Hello bold world");
    sel.delete_from_document(&mut tree).unwrap();
    assert_eq!(text_of(&tree, p), "");

    // Word modify
    let t_words = tree.create_text("alpha beta gamma");
    tree.append_child(p, t_words).unwrap();
    sel.collapse(&tree, Some(t_words), 0).unwrap();
    sel.modify(
        &tree,
        SelectionAlter::Extend,
        SelectionDirection::Forward,
        SelectionGranularity::Word,
    )
    .unwrap();
    assert_eq!(sel.to_string(&tree), "alpha");

    sel.remove_all_ranges();
    assert_eq!(sel.range_count(), 0);
    assert_eq!(sel.selection_type(), SelectionType::None);
}

#[test]
fn custom_element_registry_upgrade_reactions_and_internals() {
    // Spec name validation
    assert!(is_valid_custom_element_name("my-widget"));
    assert!(is_valid_custom_element_name("x-1"));
    assert!(!is_valid_custom_element_name("widget"));
    assert!(!is_valid_custom_element_name("My-Widget"));
    assert!(!is_valid_custom_element_name("font-face"));
    assert!(!is_valid_custom_element_name("annotation-xml"));

    let mut tree = DomTree::new();
    let root = tree.root_id();
    let form = tree.create_element("form");
    let el = tree.create_element("my-input");
    tree.set_attribute(el, "value", "42").unwrap();
    tree.set_attribute(el, "ignored", "x").unwrap();
    tree.append_child(root, form).unwrap();
    tree.append_child(form, el).unwrap();

    let mut reg = CustomElementRegistry::new();
    assert_eq!(reg.state_of(&tree, el), CustomElementState::Undefined);

    // Register whenDefined waiter before define
    let waiter = reg.when_defined("my-input").unwrap();
    assert!(waiter.is_some());

    // Invalid name rejected
    let bad = CustomElementDefinition::autonomous("font-face", 99);
    assert!(matches!(
        reg.define(&mut tree, bad),
        Err(CustomElementError::SyntaxError(_))
    ));

    // Define inside a [CEReactions] scope
    reg.reactions.enter_ce_reactions();
    let def = CustomElementDefinition::autonomous("my-input", 1)
        .with_observed_attributes(["value", "disabled"])
        .with_form_associated(true);
    reg.define(&mut tree, def).unwrap();
    assert!(tree.is_custom_element_defined("my-input"));
    assert_eq!(reg.get_name(1), Some("my-input"));
    assert_eq!(reg.state_of(&tree, el), CustomElementState::Custom);
    assert_eq!(reg.drain_resolved_when_defined(), vec![(waiter.unwrap(), "my-input".to_string())]);

    let reactions = reg.reactions.leave_ce_reactions();
    assert_eq!(reactions.len(), 4);
    assert!(matches!(reactions[0], CustomElementReaction::Upgrade { element, .. } if element == el));
    assert!(matches!(
        reactions[1],
        CustomElementReaction::AttributeChanged { ref local_name, ref new_value, .. }
        if local_name == "value" && new_value.as_deref() == Some("42")
    ));
    assert!(matches!(reactions[2], CustomElementReaction::Connected { element, .. } if element == el));
    assert!(matches!(reactions[3], CustomElementReaction::FormAssociated { form: Some(f), .. } if f == form));

    // Observed vs unobserved attribute changes + disconnect + adopt
    reg.notify_attribute_changed(el, "value", Some("42".into()), Some("99".into()));
    reg.notify_attribute_changed(el, "unobserved", None, Some("1".into()));
    reg.notify_disconnected(el);
    reg.notify_adopted(el, 1, 2);
    reg.notify_form_disabled(el, true);
    reg.notify_form_reset(el);

    let drained = reg.drain_reactions();
    assert_eq!(drained.len(), 5);
    assert!(matches!(drained[0], CustomElementReaction::AttributeChanged { ref local_name, .. } if local_name == "value"));
    assert!(matches!(drained[1], CustomElementReaction::Disconnected { .. }));
    assert!(matches!(drained[2], CustomElementReaction::Adopted { old_document_id: 1, new_document_id: 2, .. }));
    assert!(matches!(drained[3], CustomElementReaction::FormDisabled { disabled: true, .. }));
    assert!(matches!(drained[4], CustomElementReaction::FormReset { .. }));

    // ElementInternals validity + custom states
    let internals = reg.internals_mut(el).unwrap();
    internals.set_form_value(Some("99".into()), None);
    internals.set_validity(
        ValidityStateFlags {
            value_missing: true,
            ..Default::default()
        },
        "Required field",
    );
    assert!(!internals.check_validity());
    internals.add_state("checked");
    assert!(internals.has_state("checked"));
}

#[test]
fn declarative_shadow_dom_open_closed_slots_and_serialization() {
    assert!(is_valid_shadow_host_tag("div"));
    assert!(is_valid_shadow_host_tag("my-card"));
    assert!(!is_valid_shadow_host_tag("input"));
    assert!(!is_valid_shadow_host_tag("img"));

    let mut tree = DomTree::new();
    let root = tree.root_id();
    let host_open = tree.create_element("my-card");
    let tpl_open = tree.create_element("template");
    tree.set_attribute(tpl_open, "shadowrootmode", "open").unwrap();
    tree.set_attribute(tpl_open, "shadowrootdelegatesfocus", "").unwrap();
    tree.set_attribute(tpl_open, "shadowrootserializable", "").unwrap();

    let slot_title = tree.create_element("slot");
    tree.set_attribute(slot_title, "name", "title").unwrap();
    let slot_default = tree.create_element("slot");
    let fallback = tree.create_text("fallback");
    tree.append_child(slot_default, fallback).unwrap();

    tree.append_child(tpl_open, slot_title).unwrap();
    tree.append_child(tpl_open, slot_default).unwrap();
    tree.append_child(host_open, tpl_open).unwrap();

    // Light DOM child assigned to named slot "title"
    let h2 = tree.create_element("h2");
    tree.set_attribute(h2, "slot", "title").unwrap();
    let h2_txt = tree.create_text("Card Title");
    tree.append_child(h2, h2_txt).unwrap();
    tree.append_child(host_open, h2).unwrap();

    // Closed declarative shadow root host
    let host_closed = tree.create_element("div");
    let tpl_closed = tree.create_element("template");
    tree.set_attribute(tpl_closed, "shadowrootmode", "closed").unwrap();
    let secret = tree.create_element("p");
    tree.append_child(tpl_closed, secret).unwrap();
    tree.append_child(host_closed, tpl_closed).unwrap();

    tree.append_child(root, host_open).unwrap();
    tree.append_child(root, host_closed).unwrap();

    let mut mgr = ShadowRootManager::new();
    let attached = mgr.process_declarative_shadow_dom(&mut tree);
    assert_eq!(attached.len(), 2);

    // Open shadow root is publicly visible; closed is hidden via shadow_root() but visible internally
    let open_rec = mgr.shadow_root(host_open).expect("open shadow root");
    assert_eq!(open_rec.mode, ShadowRootMode::Open);
    assert!(open_rec.delegates_focus);
    assert!(open_rec.serializable);
    assert!(open_rec.declarative);
    assert!(mgr.shadow_root(host_closed).is_none());
    assert_eq!(
        mgr.shadow_root_internal(host_closed).unwrap().mode,
        ShadowRootMode::Closed
    );

    // Named slot assignment & fallback flattening
    assert_eq!(mgr.assigned_elements(&tree, slot_title, false), vec![h2]);
    assert_eq!(mgr.assigned_nodes(&tree, slot_default, false), Vec::<NodeId>::new());
    assert_eq!(mgr.assigned_nodes(&tree, slot_default, true), vec![fallback]);

    // Manual slot assignment
    let manual_host = tree.create_element("section");
    let light_a = tree.create_element("span");
    let manual_slot = tree.create_element("slot");
    tree.append_child(root, manual_host).unwrap();
    tree.append_child(manual_host, light_a).unwrap();
    mgr.attach_shadow(
        &mut tree,
        manual_host,
        ShadowRootInit {
            slot_assignment: SlotAssignmentMode::Manual,
            ..ShadowRootInit::open()
        },
    )
    .unwrap();
    tree.append_child(manual_host, manual_slot).unwrap();
    tree.mark_shadow_node(manual_slot);
    mgr.assign_manual_slot(manual_slot, vec![light_a]);
    assert_eq!(mgr.assigned_elements(&tree, manual_slot, false), vec![light_a]);

    // Serializable shadow root emits `<template shadowrootmode="open" ...>` in getHTML()
    let html = mgr.serialize_declarative_shadow_dom(&tree, root, true);
    assert!(html.contains("<template shadowrootmode=\"open\""));
    assert!(html.contains("shadowrootdelegatesfocus=\"\""));
    assert!(html.contains("Card Title"));
}
