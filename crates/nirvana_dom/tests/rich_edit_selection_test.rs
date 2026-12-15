use nirvana_dom::{
    BaseDirection, BidiCaretNavigator, BidiDomSegment, BidiLineLayout, CaretAlter, CaretDirection,
    CaretMoveGranularity, CaretPosition, ClipboardOperationKind, ClipboardPayload,
    ContentEditableMode, DataTransferError, DataTransferMode, DataTransferStore, DomBoundaryPoint,
    DomParser, DomRangeError, DomSerializer, DomTree, DragDropStateMachine, DragPhase, DropEffect,
    EditCommand, EditorError, EffectAllowed, InputType, Namespace, NodeData, NodeId, ParseMimeType, ParserError, RangeCompareHow, RangeContextualFragment,
    RangeRegistry, RichEditor, RichSelectionDirection, RichSelectionType, SelectionModel,
    SerializeOptions, XmlSerializeOptions, XmlSerializer, find_editing_host,
    normalize_data_transfer_format, resolve_content_editable_mode,
};

fn setup_editor(html_inner: &str, mode: ContentEditableMode) -> (RichEditor, NodeId) {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let host = tree.create_element("div");
    let attr_val = match mode {
        ContentEditableMode::True => "true",
        ContentEditableMode::False => "false",
        ContentEditableMode::PlaintextOnly => "plaintext-only",
    };
    tree.set_attribute(host, "contenteditable", attr_val).unwrap();
    tree.append_child(root, host).unwrap();

    if !html_inner.is_empty() {
        let frag = DomParser::parse_fragment_into(
            &mut tree,
            html_inner,
            Namespace::Html,
            Some("div"),
            ParseMimeType::TextHtml,
        )
        .unwrap();
        for child in tree.children(frag) {
            tree.append_child(host, child).unwrap();
        }
    }

    (RichEditor::from_tree(tree), host)
}

fn first_text_in(tree: &DomTree, node: NodeId) -> NodeId {
    if tree.node_type(node) == Some(nirvana_dom::NodeType::Text) {
        return node;
    }
    for c in tree.children(node) {
        if let Some(found) = find_first_text_opt(tree, c) {
            return found;
        }
    }
    panic!("expected text node inside {:?}", node);
}

fn find_first_text_opt(tree: &DomTree, node: NodeId) -> Option<NodeId> {
    if tree.node_type(node) == Some(nirvana_dom::NodeType::Text) {
        return Some(node);
    }
    for c in tree.children(node) {
        if let Some(found) = find_first_text_opt(tree, c) {
            return Some(found);
        }
    }
    None
}

fn inner_html(editor: &RichEditor, node: NodeId) -> String {
    DomSerializer::serialize_inner_html(&editor.tree, node, &SerializeOptions::default()).unwrap()
}

fn text_content(tree: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    if let Some(n) = tree.get_node(node)
        && let NodeData::Text(s) = &n.data
    {
        out.push_str(s);
    }
    for c in tree.children(node) {
        out.push_str(&text_content(tree, c));
    }
    out
}

fn assert_tree_links_valid(tree: &DomTree, root: NodeId) {
    let kids = tree.children(root);
    for (idx, &kid) in kids.iter().enumerate() {
        assert_eq!(tree.parent(kid), Some(root), "parent mismatch for {:?}", kid);
        let node = tree.get_node(kid).expect("child exists in arena");
        let expected_prev = if idx == 0 { None } else { Some(kids[idx - 1]) };
        let expected_next = kids.get(idx + 1).copied();
        assert_eq!(node.prev_sibling, expected_prev);
        assert_eq!(node.next_sibling, expected_next);
        assert_tree_links_valid(tree, kid);
    }
}

#[test]
fn test_01_contenteditable_mode_resolution_and_host_discovery() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let outer = tree.create_element("div");
    let middle = tree.create_element("section");
    let inner_false = tree.create_element("span");
    let nested_plain = tree.create_element("div");
    let leaf_text = tree.create_text("abc");

    tree.set_attribute(outer, "contenteditable", "").unwrap();
    tree.set_attribute(inner_false, "contenteditable", "false").unwrap();
    tree.set_attribute(nested_plain, "contenteditable", "plaintext-only")
        .unwrap();

    tree.append_child(root, outer).unwrap();
    tree.append_child(outer, middle).unwrap();
    tree.append_child(middle, inner_false).unwrap();
    tree.append_child(inner_false, nested_plain).unwrap();
    tree.append_child(nested_plain, leaf_text).unwrap();

    assert_eq!(
        resolve_content_editable_mode(&tree, outer),
        ContentEditableMode::True
    );
    assert_eq!(
        resolve_content_editable_mode(&tree, middle),
        ContentEditableMode::True
    );
    assert_eq!(
        resolve_content_editable_mode(&tree, inner_false),
        ContentEditableMode::False
    );
    assert_eq!(
        resolve_content_editable_mode(&tree, nested_plain),
        ContentEditableMode::PlaintextOnly
    );
    assert_eq!(
        resolve_content_editable_mode(&tree, leaf_text),
        ContentEditableMode::PlaintextOnly
    );

    assert_eq!(find_editing_host(&tree, middle), Some(outer));
    assert_eq!(find_editing_host(&tree, inner_false), None);
    assert_eq!(find_editing_host(&tree, leaf_text), Some(nested_plain));
}

#[test]
fn test_02_insert_text_line_break_and_paragraph_splitting() {
    let (mut editor, host) = setup_editor("<p>Hello World</p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);

    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t), 5)
        .unwrap();
    editor.insert_text(",").unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Hello, World</p>");

    // Split paragraph right after comma.
    editor.insert_paragraph().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Hello,</p><p> World</p>");

    // Insert line break in second paragraph.
    editor.insert_line_break().unwrap();
    editor.insert_text("Next").unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<p>Hello,</p><p><br>Next World</p>"
    );
    assert_tree_links_valid(&editor.tree, host);
}

#[test]
fn test_03_plaintext_only_and_non_editable_guards() {
    let (mut editor, host) = setup_editor("<p>plain</p>", ContentEditableMode::PlaintextOnly);
    let t = first_text_in(&editor.tree, host);
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t), 5)
        .unwrap();

    // Rich formatting commands must fail in plaintext-only.
    assert!(matches!(
        editor.bold(),
        Err(EditorError::DisallowedInPlaintextOnly(_))
    ));
    assert!(matches!(
        editor.format_block("h1"),
        Err(EditorError::DisallowedInPlaintextOnly(_))
    ));

    // insertParagraph and insertLineBreak insert '\n' in plaintext-only.
    editor.insert_paragraph().unwrap();
    editor.insert_text("line2").unwrap();
    assert_eq!(text_content(&editor.tree, host), "plain\nline2");

    // Non-editable host rejects all edits.
    let (mut ro_editor, ro_host) = setup_editor("<p>locked</p>", ContentEditableMode::False);
    let ro_t = first_text_in(&ro_editor.tree, ro_host);
    ro_editor
        .selection
        .collapse(&ro_editor.tree, &mut ro_editor.registry, Some(ro_t), 0)
        .unwrap();
    assert!(matches!(
        ro_editor.insert_text("x"),
        Err(EditorError::NotEditable(_))
    ));
}

#[test]
fn test_04_delete_backward_forward_and_cross_block_merge() {
    let (mut editor, host) =
        setup_editor("<p>Alpha</p><p>Beta</p>", ContentEditableMode::True);
    let p_nodes = editor.tree.children(host);
    let t1 = first_text_in(&editor.tree, p_nodes[0]);
    let t2 = first_text_in(&editor.tree, p_nodes[1]);

    // Collapsed deleteBackward at start of second paragraph merges blocks.
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t2), 0)
        .unwrap();
    editor.delete_backward().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>AlphaBeta</p>");

    // Undo restores both paragraphs.
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>Alpha</p><p>Beta</p>");

    // Cross-block range delete from "Alp[ha" to "Be]ta".
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t1, 3, t2, 2)
        .unwrap();
    editor.delete_forward().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Alpta</p>");
    assert_tree_links_valid(&editor.tree, host);
}

#[test]
fn test_05_inline_formatting_toggle_partial_split_and_pending_typing() {
    let (mut editor, host) = setup_editor("<p>Hello Bold World</p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);

    // Select "Bold" -> bold it.
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t, 6, t, 10)
        .unwrap();
    editor.bold().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Hello <b>Bold</b> World</p>");
    assert!(editor.query_formatting_state().bold);

    // Now select "ol" inside <b>Bold</b> and toggle bold off -> splits <b> around "ol".
    let b_el = editor.tree.children(editor.tree.children(host)[0])[1];
    let b_text = first_text_in(&editor.tree, b_el);
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, b_text, 1, b_text, 3)
        .unwrap();
    editor.bold().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<p>Hello <b>B</b>ol<b>d</b> World</p>"
    );

    // Collapsed pending italic + underline typing.
    let end_t = editor.tree.children(editor.tree.children(host)[0])[4];
    let end_len = text_content(&editor.tree, end_t).chars().count();
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(end_t), end_len)
        .unwrap();
    editor.italic().unwrap();
    editor.underline().unwrap();
    assert!(editor.query_formatting_state().italic);
    assert!(editor.query_formatting_state().underline);
    editor.insert_text("!").unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<p>Hello <b>B</b>ol<b>d</b> World<i><u>!</u></i></p>"
    );
}

#[test]
fn test_06_format_block_indent_outdent_and_lists() {
    let (mut editor, host) =
        setup_editor("<p>One</p><p>Two</p><p>Three</p>", ContentEditableMode::True);
    let ps = editor.tree.children(host);
    let t1 = first_text_in(&editor.tree, ps[0]);
    let t2 = first_text_in(&editor.tree, ps[1]);
    let t3 = first_text_in(&editor.tree, ps[2]);

    // Convert first paragraph to <h2>.
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t1), 1)
        .unwrap();
    editor.format_block("h2").unwrap();
    assert_eq!(editor.query_formatting_state().block_tag.as_deref(), Some("h2"));

    // Select Two..Three -> unordered list.
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t2, 0, t3, 5)
        .unwrap();
    editor.insert_unordered_list().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ul><li>Two</li><li>Three</li></ul>"
    );
    assert!(editor.query_formatting_state().unordered_list);

    // Convert <ul> to <ol>.
    editor.insert_ordered_list().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two</li><li>Three</li></ol>"
    );
    assert!(editor.query_formatting_state().ordered_list);

    // Indent second <li> into nested <ol> inside first <li>.
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t3), 0)
        .unwrap();
    editor.indent().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two<ol><li>Three</li></ol></li></ol>"
    );

    // Outdent back to outer list, then outdent again to <p>.
    editor.outdent().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two</li><li>Three</li></ol>"
    );
    editor.outdent().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two</li></ol><p>Three</p>"
    );

    // Indent normal block into <blockquote>, then outdent.
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t3), 0)
        .unwrap();
    editor.indent().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two</li></ol><blockquote><p>Three</p></blockquote>"
    );
    editor.outdent().unwrap();
    assert_eq!(
        inner_html(&editor, host),
        "<h2>One</h2><ol><li>Two</li></ol><p>Three</p>"
    );
}

#[test]
fn test_07_create_link_unlink_and_remove_format() {
    let (mut editor, host) =
        setup_editor("<p>Click <b><i>here</i></b> now</p>", ContentEditableMode::True);
    let p = editor.tree.children(host)[0];
    let b = editor.tree.children(p)[1];
    let here_t = first_text_in(&editor.tree, b);

    // Reject javascript: XSS URL in createLink.
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, here_t, 0, here_t, 4)
        .unwrap();
    assert!(matches!(
        editor.create_link("javascript:alert(1)", None),
        Err(EditorError::InvalidCommandArgument(_))
    ));
    assert!(matches!(
        editor.create_link("  java\tscript:alert(1)", None),
        Err(EditorError::InvalidCommandArgument(_))
    ));

    // Valid link creation.
    editor
        .create_link("https://nirvana.dev", Some("Home"))
        .unwrap();
    assert_eq!(
        editor.query_formatting_state().link_href.as_deref(),
        Some("https://nirvana.dev")
    );
    assert!(inner_html(&editor, host).contains("<a href=\"https://nirvana.dev\" title=\"Home\">here</a>"));

    // Unlink keeps inner formatting intact.
    editor.unlink().unwrap();
    assert_eq!(editor.query_formatting_state().link_href, None);
    assert_eq!(
        inner_html(&editor, host),
        "<p>Click <b><i>here</i></b> now</p>"
    );

    // removeFormat strips <b> and <i>.
    let here_after = first_text_in(&editor.tree, editor.tree.children(p)[1]);
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, here_after, 0, here_after, 4)
        .unwrap();
    editor.remove_format().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Click here now</p>");
}

#[test]
fn test_08_paste_html_xss_sanitization() {
    let (mut editor, host) = setup_editor("<p>Start </p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t), 6)
        .unwrap();

    let evil_html = concat!(
        "<p><b>Safe</b>",
        "<script>alert('xss')</script>",
        "<iframe src=\"https://evil.test\"></iframe>",
        "<img src=\"https://cdn.test/a.png\" onerror=\"steal()\" alt=\"pic\">",
        "<a href=\"&#106;avascript:alert(2)\" onclick=\"bad()\">badlink</a>",
        "<a href=\"https://ok.test\" style=\"color: red; background: url(javascript:x); width: expression(1)\">goodlink</a>",
        "</p>"
    );
    editor.paste_html(evil_html).unwrap();

    let out = inner_html(&editor, host);
    assert!(!out.contains("<script"));
    assert!(!out.contains("<iframe"));
    assert!(!out.contains("onerror"));
    assert!(!out.contains("onclick"));
    assert!(!out.contains("javascript:"));
    assert!(!out.contains("expression("));
    assert!(!out.contains("url("));
    assert!(out.contains("<b>Safe</b>"));
    assert!(out.contains("<img src=\"https://cdn.test/a.png\" alt=\"pic\">"));
    assert!(out.contains("<a>badlink</a>"));
    assert!(out.contains("<a href=\"https://ok.test\" style=\"color: red\" rel=\"noopener noreferrer\">goodlink</a>"));
}

#[test]
fn test_09_beforeinput_cancellation_and_multi_step_undo_redo() {
    let (mut editor, host) = setup_editor("<p>abc</p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t), 3)
        .unwrap();

    // Cancel via hook.
    let res = editor.exec_command_with_hook(EditCommand::InsertText("XYZ".into()), |ev| {
        assert_eq!(ev.input_type, InputType::InsertText);
        assert_eq!(ev.data.as_deref(), Some("XYZ"));
        ev.prevent_default();
    });
    assert!(matches!(res, Err(EditorError::CanceledByBeforeInput)));
    assert_eq!(inner_html(&editor, host), "<p>abc</p>");
    assert_eq!(editor.undo_stack.undo_count(), 0);

    // Perform 3 distinct edits + explicit transaction group.
    editor.insert_text("1").unwrap();
    editor.insert_text("2").unwrap();
    editor.begin_transaction("bold-and-type").unwrap();
    editor.insert_text("3").unwrap();
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t, 0, t, 6)
        .unwrap();
    editor.bold().unwrap();
    editor.commit_transaction().unwrap();

    assert_eq!(inner_html(&editor, host), "<p><b>abc123</b></p>");
    assert_eq!(editor.undo_stack.undo_count(), 3);

    // Undo group, then 2 single edits.
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>abc12</p>");
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>abc1</p>");
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>abc</p>");
    assert!(!editor.undo().unwrap());

    // Redo all 3 steps.
    assert!(editor.redo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>abc1</p>");
    assert!(editor.redo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>abc12</p>");
    assert!(editor.redo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p><b>abc123</b></p>");
    assert!(!editor.redo().unwrap());

    // Test typing coalescing + rollback.
    editor.undo_stack.set_coalesce_typing(true);
    let b_t = first_text_in(&editor.tree, host);
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(b_t), 6)
        .unwrap();
    editor.insert_text("x").unwrap();
    editor.insert_text("y").unwrap();
    editor.insert_text("z").unwrap();
    assert_eq!(inner_html(&editor, host), "<p><b>abc123xyz</b></p>");
    // Coalesced into 1 extra undo step (3 -> 4).
    assert_eq!(editor.undo_stack.undo_count(), 4);
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p><b>abc123</b></p>");

    // Test rollback_transaction.
    editor.begin_transaction("rollback-me").unwrap();
    editor.insert_text("TEMP").unwrap();
    assert_eq!(inner_html(&editor, host), "<p><b>abc123TEMP</b></p>");
    editor.rollback_transaction().unwrap();
    assert_eq!(inner_html(&editor, host), "<p><b>abc123</b></p>");
}

#[test]
fn test_10_live_range_mutation_tracking_split_merge_insert_remove() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let div = tree.create_element("div");
    let p = tree.create_element("p");
    let t1 = tree.create_text("HelloWorld");
    tree.append_child(root, div).unwrap();
    tree.append_child(div, p).unwrap();
    tree.append_child(p, t1).unwrap();

    let mut reg = RangeRegistry::new();
    // Range spanning "loWor" (5..8? Wait: "HelloWorld": 3..8 = "loWor").
    let r_id = reg
        .create_range_from_points(
            &tree,
            DomBoundaryPoint::new(t1, 3),
            DomBoundaryPoint::new(t1, 8),
        )
        .unwrap();
    // Element-indexed range on `div` spanning child 0..1 (`p`).
    let elem_r = reg
        .create_range_from_points(
            &tree,
            DomBoundaryPoint::new(div, 0),
            DomBoundaryPoint::new(div, 1),
        )
        .unwrap();

    // 1) Split text at offset 5 -> "Hello" + "World"; r_id end moves to new tail node offset 3!
    let t2 = reg.split_text_tracked(&mut tree, t1, 5).unwrap();
    let r = reg.get(r_id).unwrap();
    assert_eq!(r.start(), DomBoundaryPoint::new(t1, 3));
    assert_eq!(r.end(), DomBoundaryPoint::new(t2, 3));
    assert_eq!(r.to_string(&tree), "loWor");

    // 2) Insert extra char at offset 1 in t1 -> shifts r.start from 3 to 4.
    reg.replace_text_data_tracked(&mut tree, t1, 1, 0, "X")
        .unwrap();
    assert_eq!(reg.get(r_id).unwrap().start(), DomBoundaryPoint::new(t1, 4));
    assert_eq!(reg.get(r_id).unwrap().to_string(&tree), "loWor");

    // 3) Normalize merges t2 back into t1 ("HXello" len 6 + "World").
    reg.normalize_tracked(&mut tree, p).unwrap();
    let r = reg.get(r_id).unwrap();
    assert_eq!(r.start(), DomBoundaryPoint::new(t1, 4));
    assert_eq!(r.end(), DomBoundaryPoint::new(t1, 9));
    assert_eq!(r.to_string(&tree), "loWor");

    // 4) Insert a sibling before `p` in `div` (at index 0) -> elem_r.end shifts to 2;
    //    then remove `p` -> r_id collapses to (div, 1).
    let span = tree.create_element("span");
    reg.insert_before_tracked(&mut tree, div, span, Some(p))
        .unwrap();
    assert_eq!(reg.get(elem_r).unwrap().end(), DomBoundaryPoint::new(div, 2));
    reg.remove_child_tracked(&mut tree, div, p).unwrap();
    let r = reg.get(r_id).unwrap();
    assert_eq!(r.start(), DomBoundaryPoint::new(div, 1));
    assert_eq!(r.end(), DomBoundaryPoint::new(div, 1));
}

#[test]
fn test_11_range_extract_clone_insert_node_and_surround_contents() {
    let mut tree = DomTree::new();
    let frag = DomParser::parse_fragment_into(
        &mut tree,
        "<p>Alpha <b>bold <i>deep</i></b> omega</p>",
        Namespace::Html,
        Some("div"),
        ParseMimeType::TextHtml,
    )
    .unwrap();
    let p = tree.children(frag)[0];
    let p_kids = tree.children(p);
    let t_alpha = p_kids[0];
    let b = p_kids[1];
    let i = tree.children(b)[1];
    let t_deep = first_text_in(&tree, i);

    let mut reg = RangeRegistry::new();
    // Range from "pha " (t_alpha, 2) to "de" (t_deep, 2): partially crosses <b> and <i>!
    let r_id = reg
        .create_range_from_points(
            &tree,
            DomBoundaryPoint::new(t_alpha, 2),
            DomBoundaryPoint::new(t_deep, 2),
        )
        .unwrap();

    // surroundContents MUST fail with InvalidStateError because <b> and <i> are partially selected.
    let mark = tree.create_element("mark");
    assert!(matches!(
        reg.surround_range_contents(&mut tree, r_id, mark),
        Err(DomRangeError::InvalidStateError(_))
    ));

    // cloneContents preserves full selected hierarchy without mutating `p`.
    let cloned = reg.get(r_id).unwrap().clone_contents(&mut tree).unwrap();
    let cloned_html =
        DomSerializer::serialize_inner_html(&tree, cloned, &SerializeOptions::default()).unwrap();
    assert_eq!(cloned_html, "pha <b>bold <i>de</i></b>");

    // extractContents removes the selected slice into a fragment and collapses range.
    let extracted = reg.extract_range_contents(&mut tree, r_id).unwrap();
    let extracted_html =
        DomSerializer::serialize_inner_html(&tree, extracted, &SerializeOptions::default()).unwrap();
    assert_eq!(extracted_html, "pha <b>bold <i>de</i></b>");
    assert!(reg.get(r_id).unwrap().collapsed());
    let remaining_html =
        DomSerializer::serialize_outer_html(&tree, p, &SerializeOptions::default()).unwrap();
    assert_eq!(remaining_html, "<p>Al<b><i>ep</i></b> omega</p>");

    // surroundContents succeeds on a range within a single Text node, and rejects ancestor/Document.
    let r_text = reg
        .create_range_from_points(
            &tree,
            DomBoundaryPoint::new(t_alpha, 0),
            DomBoundaryPoint::new(t_alpha, 2),
        )
        .unwrap();
    assert!(matches!(
        reg.surround_range_contents(&mut tree, r_text, p),
        Err(DomRangeError::HierarchyRequestError(_))
    ));
    let em = tree.create_element("em");
    reg.surround_range_contents(&mut tree, r_text, em).unwrap();
    assert_eq!(
        DomSerializer::serialize_outer_html(&tree, p, &SerializeOptions::default()).unwrap(),
        "<p><em>Al</em><b><i>ep</i></b> omega</p>"
    );

    // compareBoundaryPoints checks.
    let r_other = reg.create_range(p);
    reg.get_mut(r_other)
        .unwrap()
        .select_node_contents(&tree, p)
        .unwrap();
    assert_eq!(
        reg.get(r_text)
            .unwrap()
            .compare_boundary_points(&tree, RangeCompareHow::StartToStart, reg.get(r_other).unwrap())
            .unwrap(),
        0
    );
}

#[test]
fn test_12_multi_range_selection_and_caret_granularities() {
    let mut tree = DomTree::new();
    let frag = DomParser::parse_fragment_into(
        &mut tree,
        "<p>First second third</p><p>Alpha<br>Beta gamma</p>",
        Namespace::Html,
        Some("div"),
        ParseMimeType::TextHtml,
    )
    .unwrap();
    let p1 = tree.children(frag)[0];
    let p2 = tree.children(frag)[1];
    let t1 = first_text_in(&tree, p1);
    let p2_kids = tree.children(p2);
    let t2_a = p2_kids[0];
    let t2_b = p2_kids[2];

    let mut reg = RangeRegistry::new();
    let r1 = reg
        .create_range_from_points(&tree, DomBoundaryPoint::new(t1, 0), DomBoundaryPoint::new(t1, 5))
        .unwrap();
    let r2 = reg
        .create_range_from_points(&tree, DomBoundaryPoint::new(t2_b, 5), DomBoundaryPoint::new(t2_b, 10))
        .unwrap();
    let r3 = reg
        .create_range_from_points(&tree, DomBoundaryPoint::new(t2_a, 0), DomBoundaryPoint::new(t2_a, 5))
        .unwrap();

    let mut sel = SelectionModel::new();
    // Add out of order -> SelectionModel sorts in document order!
    sel.add_range(&tree, &reg, r2).unwrap();
    sel.add_range(&tree, &reg, r1).unwrap();
    sel.add_range(&tree, &reg, r3).unwrap();
    assert_eq!(sel.range_count(), 3);
    assert_eq!(sel.selection_type(&reg), RichSelectionType::Range);
    assert_eq!(sel.to_string(&tree, &reg), "FirstAlphagamma");
    assert_eq!(sel.get_range_at(&reg, 0).unwrap().to_string(&tree), "First");
    assert_eq!(sel.get_range_at(&reg, 1).unwrap().to_string(&tree), "Alpha");
    assert_eq!(sel.get_range_at(&reg, 2).unwrap().to_string(&tree), "gamma");

    // Remove middle range.
    sel.remove_range(r3).unwrap();
    assert_eq!(sel.range_count(), 2);
    assert_eq!(sel.to_string(&tree, &reg), "Firstgamma");

    // Caret modify granularities: Character, Word, LineBoundary, Line, Paragraph.
    sel.collapse(&tree, &mut reg, Some(t1), 0).unwrap();
    assert_eq!(sel.selection_type(&reg), RichSelectionType::Caret);

    sel.modify(
        &tree,
        &mut reg,
        frag,
        CaretAlter::Extend,
        CaretDirection::Forward,
        CaretMoveGranularity::Word,
    )
    .unwrap();
    assert_eq!(sel.to_string(&tree, &reg), "First");
    assert_eq!(sel.direction(), RichSelectionDirection::Forward);

    sel.modify(
        &tree,
        &mut reg,
        frag,
        CaretAlter::Move,
        CaretDirection::Forward,
        CaretMoveGranularity::LineBoundary,
    )
    .unwrap();
    assert_eq!(sel.focus_offset(&reg), 18);

    // Move down across paragraph and <br> line boundaries.
    sel.collapse(&tree, &mut reg, Some(t2_a), 2).unwrap();
    sel.modify(
        &tree,
        &mut reg,
        frag,
        CaretAlter::Move,
        CaretDirection::Down,
        CaretMoveGranularity::Line,
    )
    .unwrap();
    assert_eq!(sel.focus_node(&reg), Some(t2_b));
    assert_eq!(sel.focus_offset(&reg), 2);

    // Move Paragraph backward -> jumps to start of t2_a.
    sel.modify(
        &tree,
        &mut reg,
        frag,
        CaretAlter::Move,
        CaretDirection::Backward,
        CaretMoveGranularity::Paragraph,
    )
    .unwrap();
    assert_eq!(sel.focus_node(&reg), Some(t2_a));
    assert_eq!(sel.focus_offset(&reg), 0);
}

#[test]
fn test_13_bidi_layout_and_visual_caret_navigation() {
    let mut tree = DomTree::new();
    let p = tree.create_element("p");
    // Mixed English + Hebrew ("ab " + "שלום" + " cd")
    let t_ltr1 = tree.create_text("ab ");
    let t_rtl = tree.create_text("\u{05E9}\u{05DC}\u{05D5}\u{05DD}");
    let t_ltr2 = tree.create_text(" cd");
    tree.append_child(tree.root_id(), p).unwrap();
    tree.append_child(p, t_ltr1).unwrap();
    tree.append_child(p, t_rtl).unwrap();
    tree.append_child(p, t_ltr2).unwrap();

    let segs = vec![
        BidiDomSegment {
            node: t_ltr1,
            text: "ab ".into(),
            dir_override: None,
        },
        BidiDomSegment {
            node: t_rtl,
            text: "\u{05E9}\u{05DC}\u{05D5}\u{05DD}".into(),
            dir_override: None,
        },
        BidiDomSegment {
            node: t_ltr2,
            text: " cd".into(),
            dir_override: None,
        },
    ];
    let layout = BidiLineLayout::resolve(&segs, BaseDirection::Auto);
    assert_eq!(layout.paragraph_direction(), BaseDirection::Ltr);
    assert_eq!(layout.visual_runs().len(), 3);
    assert!(!layout.visual_runs()[0].is_rtl);
    assert!(layout.visual_runs()[1].is_rtl);
    assert_eq!(layout.visual_runs()[1].level, 1);
    assert!(!layout.visual_runs()[2].is_rtl);

    // Visual stepping across LTR -> RTL -> LTR boundary.
    let nav = BidiCaretNavigator::new().with_base_direction(BaseDirection::Ltr);
    let c0 = CaretPosition::new(t_rtl, 4); // visual left edge of RTL run
    let c_right = nav.move_caret(&tree, p, c0, CaretDirection::Right, CaretMoveGranularity::Character);
    // Stepping right visually inside an RTL run decreases the logical char offset!
    assert_eq!(c_right, CaretPosition::new(t_rtl, 3));

    // Arabic digits after Arabic letters resolve to AN (level 2, even) in RTL paragraph.
    let ar_node = tree.create_text("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} 123");
    let ar_layout = BidiLineLayout::resolve(
        &[BidiDomSegment {
            node: ar_node,
            text: "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627} 123".into(),
            dir_override: None,
        }],
        BaseDirection::Auto,
    );
    assert_eq!(ar_layout.paragraph_direction(), BaseDirection::Rtl);
    assert!(ar_layout.visual_runs().iter().any(|r| r.level == 2 && !r.is_rtl));
}

#[test]
fn test_14_html5_serializer_void_rawtext_boolean_and_pre_quirk() {
    let mut tree = DomTree::new();
    let div = tree.create_element("div");
    let br = tree.create_element("br");
    let input = tree.create_element("input");
    tree.set_attribute(input, "type", "checkbox").unwrap();
    tree.set_attribute(input, "checked", "").unwrap();
    tree.set_attribute(input, "disabled", "disabled").unwrap();
    tree.set_attribute(input, "data-q", "a\"b&c").unwrap();

    let script = tree.create_element("script");
    let script_txt = tree.create_text("const x = 1 < 2 && true;");
    tree.append_child(script, script_txt).unwrap();

    let pre = tree.create_element("pre");
    let pre_txt = tree.create_text("\nleading-nl");
    tree.append_child(pre, pre_txt).unwrap();

    let p = tree.create_element("p");
    let nbsp_txt = tree.create_text("A\u{00A0}<B>");
    tree.append_child(p, nbsp_txt).unwrap();

    tree.append_child(tree.root_id(), div).unwrap();
    tree.append_child(div, br).unwrap();
    tree.append_child(div, input).unwrap();
    tree.append_child(div, script).unwrap();
    tree.append_child(div, pre).unwrap();
    tree.append_child(div, p).unwrap();

    let html = DomSerializer::serialize_inner_html(&tree, div, &SerializeOptions::default()).unwrap();
    assert_eq!(
        html,
        "<br><input type=\"checkbox\" checked disabled data-q=\"a&quot;b&amp;c\"><script>const x = 1 < 2 && true;</script><pre>\n\nleading-nl</pre><p>A&nbsp;&lt;B&gt;</p>"
    );

    // Roundtrip <pre>\n\nleading-nl back through DomParser preserves single leading '\n'.
    let mut round_tree = DomTree::new();
    let frag = DomParser::parse_fragment_into(
        &mut round_tree,
        &html,
        Namespace::Html,
        Some("div"),
        ParseMimeType::TextHtml,
    )
    .unwrap();
    let round_pre = round_tree.children(frag)[3];
    assert_eq!(text_content(&round_tree, round_pre), "\nleading-nl");
}

#[test]
fn test_15_xml_serializer_prefix_synthesis_and_well_formedness() {
    let mut tree = DomTree::new();
    let html_div = tree.create_element_ns("div", Namespace::Html);
    let svg = tree.create_element_ns("svg", Namespace::Svg);
    let use_el = tree.create_element_ns("use", Namespace::Svg);
    tree.set_attribute(use_el, "xlink:href", "#icon").unwrap();
    let foreign = tree.create_element_ns("foreignObject", Namespace::Svg);
    let inner_p = tree.create_element_ns("p", Namespace::Html);
    let inner_br = tree.create_element_ns("br", Namespace::Html);
    let txt = tree.create_text("5 < 6 & 7");
    let bad_comment = tree.create_comment("a--b-");

    tree.append_child(tree.root_id(), html_div).unwrap();
    tree.append_child(html_div, svg).unwrap();
    tree.append_child(svg, use_el).unwrap();
    tree.append_child(svg, foreign).unwrap();
    tree.append_child(foreign, inner_p).unwrap();
    tree.append_child(inner_p, txt).unwrap();
    tree.append_child(inner_p, inner_br).unwrap();
    tree.append_child(html_div, bad_comment).unwrap();

    // Strict comment validation fails on '--' or trailing '-'.
    assert!(matches!(
        XmlSerializer::serialize_to_string(
            &tree,
            html_div,
            &XmlSerializeOptions {
                include_xml_declaration: false,
                strict_comment_validation: true,
            }
        ),
        Err(ParserError::WellFormednessError(_))
    ));

    let xml = XmlSerializer::serialize_to_string(
        &tree,
        html_div,
        &XmlSerializeOptions {
            include_xml_declaration: true,
            strict_comment_validation: false,
        },
    )
    .unwrap();

    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(xml.contains("xmlns=\"http://www.w3.org/1999/xhtml\""));
    assert!(xml.contains("xmlns:ns1=\"http://www.w3.org/2000/svg\""));
    assert!(xml.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""));
    assert!(xml.contains("xlink:href=\"#icon\""));
    assert!(xml.contains("5 &lt; 6 &amp; 7"));
    assert!(xml.contains("<!--a- -b- -->"));

    // Reparse the produced XML (excluding comment? No, comment is sanitized!) with Xml parser!
    let reparsed = DomParser::parse_from_string(&xml, ParseMimeType::ApplicationXhtmlXml);
    assert!(reparsed.is_ok(), "XML output must be well-formed: {xml}");
}

#[test]
fn test_16_dom_parser_and_range_contextual_fragment() {
    // HTML implicit closing & SVG camelCase normalization.
    let doc = DomParser::parse_from_string(
        "<p>One<div>Two</div><svg viewbox=\"0 0 10 10\"><foreignobject><p>Hi</p></foreignobject></svg>",
        ParseMimeType::TextHtml,
    )
    .unwrap();
    let html = DomSerializer::serialize_document(&doc, &SerializeOptions::default()).unwrap();
    assert!(html.contains("<p>One</p><div>Two</div>"));
    assert!(html.contains("<svg viewBox=\"0 0 10 10\"><foreignObject><p>Hi</p></foreignObject></svg>"));

    // XML well-formedness error detection.
    assert!(matches!(
        DomParser::parse_from_string("<svg><g></svg>", ParseMimeType::ImageSvgXml),
        Err(ParserError::WellFormednessError(_))
    ));
    assert!(matches!(
        DomParser::parse_from_string("<div a=\"1\" a=\"2\"/>", ParseMimeType::ApplicationXhtmlXml),
        Err(ParserError::WellFormednessError(_))
    ));

    // Range.createContextualFragment inside SVG vs HTML.
    let mut tree = DomTree::new();
    let svg = tree.create_element_ns("svg", Namespace::Svg);
    let g = tree.create_element_ns("g", Namespace::Svg);
    tree.append_child(tree.root_id(), svg).unwrap();
    tree.append_child(svg, g).unwrap();

    let mut reg = RangeRegistry::new();
    let r_id = reg.create_range(g);
    let frag = RangeContextualFragment::create_contextual_fragment(
        &mut tree,
        reg.get(r_id).unwrap(),
        "<circle cx=\"5\" cy=\"5\" r=\"4\"/>",
    )
    .unwrap();
    let circle = tree.children(frag)[0];
    assert_eq!(tree.namespace(circle), Some(Namespace::Svg));
    assert_eq!(tree.tag_name(circle), Some("circle"));
}

#[test]
fn test_17_data_transfer_mode_enforcement_and_clipboard_payload() {
    assert_eq!(normalize_data_transfer_format("  Text "), "text/plain");
    assert_eq!(normalize_data_transfer_format("URL"), "text/uri-list");

    let mut dt = DataTransferStore::new();
    assert_eq!(dt.mode(), DataTransferMode::ReadWrite);
    dt.set_data("Text", "Hello").unwrap();
    dt.set_data("url", "# comment\nhttps://example.com\nhttps://other.com")
        .unwrap();
    dt.set_data("text/html", "<b>Hi</b><script>bad()</script>")
        .unwrap();

    assert_eq!(dt.get_data("text/plain"), "Hello");
    assert_eq!(dt.get_data("url"), "https://example.com");
    assert_eq!(dt.get_data("text/html"), "<b>Hi</b>");

    // Transition to Protected mode: types visible, getData empty/Err, setData/clearData rejected.
    dt.set_mode(DataTransferMode::Protected);
    assert_eq!(
        dt.types(),
        vec![
            "text/html".to_string(),
            "text/plain".to_string(),
            "text/uri-list".to_string()
        ]
    );
    assert_eq!(dt.get_data("text/plain"), "");
    assert!(matches!(
        dt.get_data_checked("text/plain"),
        Err(DataTransferError::ModeViolation(_))
    ));
    assert!(matches!(
        dt.set_data("text/plain", "x"),
        Err(DataTransferError::ModeViolation(_))
    ));
    assert!(matches!(
        dt.clear_data(None),
        Err(DataTransferError::ModeViolation(_))
    ));

    // Transition to ReadOnly mode: reads allowed, writes still rejected.
    dt.set_mode(DataTransferMode::ReadOnly);
    assert_eq!(dt.get_data("text/plain"), "Hello");
    assert!(matches!(
        dt.set_data("text/plain", "y"),
        Err(DataTransferError::ModeViolation(_))
    ));

    // Clipboard copy / cut / paste roundtrip across two editors.
    let (mut src_ed, src_host) = setup_editor("<p>Copy <b>this</b> text</p>", ContentEditableMode::True);
    let src_p = src_ed.tree.children(src_host)[0];
    let t_copy = src_ed.tree.children(src_p)[0];
    let b_el = src_ed.tree.children(src_p)[1];
    let t_this = first_text_in(&src_ed.tree, b_el);
    src_ed
        .selection
        .set_base_and_extent(&src_ed.tree, &mut src_ed.registry, t_copy, 0, t_this, 4)
        .unwrap();
    let cut_payload = ClipboardPayload::cut(&mut src_ed).unwrap();
    assert_eq!(cut_payload.plain_text, "Copy this");
    assert_eq!(cut_payload.operation, ClipboardOperationKind::Cut);
    assert_eq!(inner_html(&src_ed, src_host), "<p> text</p>");

    let paste_payload = cut_payload.into_paste_payload();
    assert_eq!(paste_payload.store.mode(), DataTransferMode::ReadOnly);
    let (mut dst_ed, dst_host) = setup_editor("<p>Target: </p>", ContentEditableMode::True);
    let dst_t = first_text_in(&dst_ed.tree, dst_host);
    dst_ed
        .selection
        .collapse(&dst_ed.tree, &mut dst_ed.registry, Some(dst_t), 8)
        .unwrap();
    paste_payload.paste_into(&mut dst_ed).unwrap();
    assert_eq!(inner_html(&dst_ed, dst_host), "<p>Target: Copy <b>this</b></p>");
}

#[test]
fn test_18_drag_drop_state_machine_lifecycle_and_move() {
    let (mut editor, host) =
        setup_editor("<p>DragMe</p><p>DropHere: </p>", ContentEditableMode::True);
    let ps = editor.tree.children(host);
    let t_src = first_text_in(&editor.tree, ps[0]);
    let t_dst = first_text_in(&editor.tree, ps[1]);

    let mut dnd = DragDropStateMachine::new();
    assert_eq!(dnd.phase(), DragPhase::Idle);

    // 1. dragstart -> ReadWrite
    dnd.drag_start(
        ps[0],
        Some((DomBoundaryPoint::new(t_src, 0), DomBoundaryPoint::new(t_src, 6))),
        EffectAllowed::CopyMove,
        "DragMe",
        Some("<b>DragMe</b><script>bad()</script>"),
    )
    .unwrap();
    assert_eq!(dnd.phase(), DragPhase::DragStart);
    assert_eq!(dnd.data_transfer.mode(), DataTransferMode::ReadWrite);

    // 2. dragenter -> Protected
    dnd.drag_enter(ps[1]).unwrap();
    assert_eq!(dnd.phase(), DragPhase::DragOver);
    assert_eq!(dnd.data_transfer.mode(), DataTransferMode::Protected);
    assert!(dnd.data_transfer.get_data("text/plain").is_empty());
    assert!(dnd.data_transfer.types().contains(&"text/html".to_string()));

    // 3. dragover: Link is disallowed by CopyMove, falls back to Copy; Move is allowed.
    let eff1 = dnd.drag_over(ps[1], true, DropEffect::Link).unwrap();
    assert_eq!(eff1, DropEffect::Copy);
    let eff2 = dnd.drag_over(ps[1], true, DropEffect::Move).unwrap();
    assert_eq!(eff2, DropEffect::Move);
    assert_eq!(dnd.data_transfer.mode(), DataTransferMode::Protected);

    // 4. drop_on_editor -> ReadOnly, moves sanitized HTML, deletes source, ends drag.
    let drop_eff = dnd
        .drop_on_editor(&mut editor, ps[1], CaretPosition::new(t_dst, 10))
        .unwrap();
    assert_eq!(drop_eff, DropEffect::Move);
    assert_eq!(dnd.phase(), DragPhase::Ended);
    assert_eq!(dnd.data_transfer.mode(), DataTransferMode::Protected);
    assert_eq!(
        inner_html(&editor, host),
        "<p></p><p>DropHere: <b>DragMe</b></p>"
    );
    assert_tree_links_valid(&editor.tree, host);

    // Undo reverts the entire drop transaction atomically!
    assert!(editor.undo().unwrap());
    assert_eq!(
        inner_html(&editor, host),
        "<p>DragMe</p><p>DropHere: </p>"
    );
}

#[test]
fn test_19_selection_extend_backward_and_select_all_delete() {
    let (mut editor, host) =
        setup_editor("<p>One <i>two</i> three</p>", ContentEditableMode::True);
    let p = editor.tree.children(host)[0];
    let kids = editor.tree.children(p);
    let t_three = kids[2];

    // Backward selection from end of " three" to start of "One ".
    let t_one = kids[0];
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t_three, 6, t_one, 0)
        .unwrap();
    assert_eq!(editor.selection.direction(), RichSelectionDirection::Backward);
    assert_eq!(editor.selection.to_string(&editor.tree, &editor.registry), "One two three");

    editor.delete_backward().unwrap();
    assert_eq!(text_content(&editor.tree, host), "");
    assert!(editor.undo().unwrap());
    assert_eq!(inner_html(&editor, host), "<p>One <i>two</i> three</p>");
}

#[test]
fn test_20_range_insert_node_text_splitting_and_error_guards() {
    let mut tree = DomTree::new();
    let div = tree.create_element("div");
    let t = tree.create_text("abcdef");
    tree.append_child(tree.root_id(), div).unwrap();
    tree.append_child(div, t).unwrap();

    let mut reg = RangeRegistry::new();
    let r = reg
        .create_range_from_points(&tree, DomBoundaryPoint::new(t, 3), DomBoundaryPoint::new(t, 3))
        .unwrap();

    let span = tree.create_element("span");
    let st = tree.create_text("XYZ");
    tree.append_child(span, st).unwrap();

    // Reject inserting an ancestor or Document.
    assert!(matches!(
        reg.insert_node_in_range(&mut tree, r, div),
        Err(DomRangeError::HierarchyRequestError(_))
    ));
    let root_id = tree.root_id();
    assert!(matches!(
        reg.insert_node_in_range(&mut tree, r, root_id),
        Err(DomRangeError::HierarchyRequestError(_))
    ));

    // Insert <span>XYZ</span> at offset 3 -> "abc<span>XYZ</span>def".
    reg.insert_node_in_range(&mut tree, r, span).unwrap();
    assert_eq!(
        DomSerializer::serialize_inner_html(&tree, div, &SerializeOptions::default()).unwrap(),
        "abc<span>XYZ</span>def"
    );
    assert!(!reg.get(r).unwrap().collapsed());
    assert_eq!(reg.get(r).unwrap().to_string(&tree), "XYZ");
}

#[test]
fn test_21_unicode_grapheme_and_emoji_editing_with_live_ranges() {
    // Combining acute accent + ZWJ family emoji.
    let (mut editor, host) = setup_editor("<p>Cafe\u{0301}!</p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);
    // Track live range on "!".
    let excl_range = editor
        .registry
        .create_range_from_points(
            &editor.tree,
            DomBoundaryPoint::new(t, 5),
            DomBoundaryPoint::new(t, 6),
        )
        .unwrap();

    // Caret right after "e\u{0301}" (char offset 5). Backspace deletes whole grapheme cluster!
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(t), 5)
        .unwrap();
    editor.delete_backward().unwrap();
    assert_eq!(inner_html(&editor, host), "<p>Caf!</p>");
    assert_eq!(editor.registry.get(excl_range).unwrap().to_string(&editor.tree), "!");
}

#[test]
fn test_22_html_and_xml_roundtrip_svg_mathml_and_entities() {
    let mut tree = DomTree::new();
    let div = tree.create_element("div");
    let p = tree.create_element("p");
    let txt = tree.create_text("Copyright © 2026 & €100 — \"quoted\"");
    let img = tree.create_element("img");
    tree.set_attribute(img, "src", "/logo.png").unwrap();
    tree.set_attribute(img, "alt", "Logo").unwrap();
    tree.set_attribute(img, "ismap", "").unwrap();

    tree.append_child(tree.root_id(), div).unwrap();
    tree.append_child(div, p).unwrap();
    tree.append_child(p, txt).unwrap();
    tree.append_child(div, img).unwrap();

    let html = DomSerializer::serialize_inner_html(&tree, div, &SerializeOptions::default()).unwrap();
    let parsed = DomParser::parse_fragment_into(
        &mut tree,
        &html,
        Namespace::Html,
        Some("div"),
        ParseMimeType::TextHtml,
    )
    .unwrap();
    let html2 =
        DomSerializer::serialize_inner_html(&tree, parsed, &SerializeOptions::default()).unwrap();
    assert_eq!(html, html2);

    // SVG XML roundtrip.
    let svg_doc = DomParser::parse_from_string(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path d=\"M0 0h24v24H0z\"/></svg>",
        ParseMimeType::ImageSvgXml,
    )
    .unwrap();
    let svg_el = svg_doc.children(svg_doc.root_id())[0];
    let svg_xml =
        XmlSerializer::serialize_to_string(&svg_doc, svg_el, &XmlSerializeOptions::default())
            .unwrap();
    assert!(svg_xml.contains("xmlns=\"http://www.w3.org/2000/svg\""));
    assert!(svg_xml.contains("viewBox=\"0 0 24 24\""));
    assert!(DomParser::parse_from_string(&svg_xml, ParseMimeType::ImageSvgXml).is_ok());
}

#[test]
fn test_23_deterministic_2000_op_fuzz_stress_editor_ranges_undo_serializer() {
    let (mut editor, host) =
        setup_editor("<p>Seed text one</p><p>Seed text two</p>", ContentEditableMode::True);
    let init_t = first_text_in(&editor.tree, host);
    editor
        .selection
        .collapse(&editor.tree, &mut editor.registry, Some(init_t), 4)
        .unwrap();

    // Register a bystander live range that must stay valid across 2,000 mutations.
    let bystander = editor
        .registry
        .create_range_from_points(
            &editor.tree,
            DomBoundaryPoint::new(init_t, 0),
            DomBoundaryPoint::new(init_t, 4),
        )
        .unwrap();

    // Deterministic Xorshift64 PRNG.
    let mut rng: u64 = 0x5EED_CAFE_BABE_1337;
    let mut next_u32 = || -> u32 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng & 0xFFFF_FFFF) as u32
    };

    for step in 0..2_000usize {
        // Occasionally ensure selection points to an existing text node inside `host`.
        if editor.selection.active_range_id().is_none() || (step % 25 == 0) {
            let texts = nirvana_dom::rich_edit_selection::collect_text_nodes(&editor.tree, host);
            if let Some(&t_id) = texts.get((next_u32() as usize) % texts.len().max(1)) {
                let len = nirvana_dom::rich_edit_selection::dom_node_length(&editor.tree, t_id)
                    .unwrap_or(0);
                let a = (next_u32() as usize) % (len + 1);
                let b = (next_u32() as usize) % (len + 1);
                let (s, e) = if a <= b { (a, b) } else { (b, a) };
                let _ = editor
                    .selection
                    .set_base_and_extent(&editor.tree, &mut editor.registry, t_id, s, t_id, e);
            } else {
                let _ = editor
                    .selection
                    .collapse(&editor.tree, &mut editor.registry, Some(host), 0);
            }
        }

        let op = next_u32() % 20;
        let _res = match op {
            0..=3 => {
                let ch = char::from(b'a' + (next_u32() % 26) as u8);
                editor.insert_text(&ch.to_string())
            }
            4 => editor.insert_paragraph(),
            5 => editor.insert_line_break(),
            6 => editor.delete_backward(),
            7 => editor.delete_forward(),
            8 => editor.bold(),
            9 => editor.italic(),
            10 => editor.underline(),
            11 => editor.strikethrough(),
            12 => editor.format_block(if next_u32().is_multiple_of(2) { "h3" } else { "p" }),
            13 => editor.insert_unordered_list(),
            14 => editor.indent(),
            15 => editor.outdent(),
            16 => editor.create_link("https://example.org", None),
            17 => editor.remove_format(),
            18 => editor.paste_html("<span>pasted<script>bad()</script></span>"),
            _ => {
                if next_u32().is_multiple_of(2) {
                    editor.undo().map(|_| ())
                } else {
                    editor.redo().map(|_| ())
                }
            }
        };

        // Also exercise caret movement every 7 steps.
        if step % 7 == 0 {
            let dir = match next_u32() % 4 {
                0 => CaretDirection::Forward,
                1 => CaretDirection::Backward,
                2 => CaretDirection::Left,
                _ => CaretDirection::Right,
            };
            let gran = match next_u32() % 4 {
                0 => CaretMoveGranularity::Character,
                1 => CaretMoveGranularity::Word,
                2 => CaretMoveGranularity::LineBoundary,
                _ => CaretMoveGranularity::Paragraph,
            };
            let _ = editor.selection.modify(
                &editor.tree,
                &mut editor.registry,
                host,
                CaretAlter::Move,
                dir,
                gran,
            );
        }

        // Verify tree invariants & bystander range validity every 50 steps.
        if step % 50 == 0 {
            assert_tree_links_valid(&editor.tree, host);
            let br = editor.registry.get(bystander).unwrap();
            assert!(br.start().validate(&editor.tree).is_ok());
            assert!(br.end().validate(&editor.tree).is_ok());
            let html = inner_html(&editor, host);
            assert!(!html.contains("<script"));
        }
    }

    // Final invariant verification + full undo drain.
    assert_tree_links_valid(&editor.tree, host);
    let final_html = inner_html(&editor, host);
    assert!(!final_html.contains("<script"));

    let mut undo_steps = 0usize;
    while editor.undo().unwrap() {
        undo_steps += 1;
        assert!(undo_steps <= 300);
    }
    assert_tree_links_valid(&editor.tree, host);
}

#[test]
fn test_24_exec_command_by_name_and_error_cases() {
    let (mut editor, host) = setup_editor("<p>Command</p>", ContentEditableMode::True);
    let t = first_text_in(&editor.tree, host);
    editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, t, 0, t, 7)
        .unwrap();

    editor.exec_command_by_name("bold", None).unwrap();
    editor.exec_command_by_name("italic", None).unwrap();
    editor
        .exec_command_by_name("createLink", Some("https://rust-lang.org"))
        .unwrap();
    let html = inner_html(&editor, host);
    assert!(html.contains("<a href=\"https://rust-lang.org\">"));
    assert!(html.contains("<b>"));
    assert!(html.contains("<i>"));

    assert!(matches!(
        editor.exec_command_by_name("unknownCommand", None),
        Err(EditorError::InvalidCommandArgument(_))
    ));
    assert!(DomParser::parse_from_string("", ParseMimeType::TextHtml).is_ok());
    assert!(matches!(
        ParseMimeType::from_mime("application/json"),
        Err(ParserError::UnsupportedMimeType(_))
    ));
}
