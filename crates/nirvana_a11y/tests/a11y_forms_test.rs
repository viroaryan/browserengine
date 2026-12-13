use std::collections::HashMap;

use nirvana_a11y::{
    AriaRole, AxRect, AxTree, AxTreeOptions, FormControl, FormEnctype, FormEntry,
    InputType, NameSource, SelectOption, collect_form_entries, compute_accname_full,
    compute_accessible_name, compute_implicit_role, compute_role, encode_form_payload,
    encode_multipart_form_data, encode_text_plain, encode_url_encoded, is_valid_email,
    is_valid_url, matches_html_pattern, validate_form,
};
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

fn text_node(dom: &mut DomTree, parent: NodeId, text: &str) -> NodeId {
    let id = dom.create_text(text);
    dom.append_child(parent, id).unwrap();
    id
}

#[test]
fn test_aria_1_2_implicit_roles_and_overrides() {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let body = elem(&mut dom, root, "body", &[]);
    let header = elem(&mut dom, body, "header", &[]);
    let nav = elem(&mut dom, header, "nav", &[]);
    let main_el = elem(&mut dom, body, "main", &[]);
    let h1 = elem(&mut dom, main_el, "h1", &[]);
    let a_href = elem(&mut dom, nav, "a", &[("href", "https://example.com")]);
    let a_no_href = elem(&mut dom, nav, "a", &[]);
    let btn = elem(&mut dom, main_el, "button", &[]);
    let btn_override = elem(&mut dom, main_el, "div", &[("role", "button")]);
    let input_text = elem(&mut dom, main_el, "input", &[("type", "text")]);
    let input_search = elem(&mut dom, main_el, "input", &[("type", "search")]);
    let input_chk = elem(&mut dom, main_el, "input", &[("type", "checkbox")]);
    let input_radio = elem(&mut dom, main_el, "input", &[("type", "radio")]);
    let input_range = elem(&mut dom, main_el, "input", &[("type", "range")]);
    let input_num = elem(&mut dom, main_el, "input", &[("type", "number")]);
    let img_named = elem(&mut dom, main_el, "img", &[("alt", "Nirvana Logo")]);
    let img_decorative = elem(&mut dom, main_el, "img", &[("alt", "")]);
    let ul = elem(&mut dom, main_el, "ul", &[]);
    let li = elem(&mut dom, ul, "li", &[]);
    let footer = elem(&mut dom, body, "footer", &[]);

    assert_eq!(compute_implicit_role(&dom, header), AriaRole::Banner);
    assert_eq!(compute_implicit_role(&dom, nav), AriaRole::Navigation);
    assert_eq!(compute_implicit_role(&dom, main_el), AriaRole::Main);
    assert_eq!(compute_implicit_role(&dom, h1), AriaRole::Heading);
    assert_eq!(compute_implicit_role(&dom, a_href), AriaRole::Link);
    assert_eq!(compute_implicit_role(&dom, a_no_href), AriaRole::Generic);
    assert_eq!(compute_implicit_role(&dom, btn), AriaRole::Button);
    assert_eq!(compute_implicit_role(&dom, btn_override), AriaRole::Generic);
    assert_eq!(compute_role(&dom, btn_override), AriaRole::Button);
    assert_eq!(compute_implicit_role(&dom, input_text), AriaRole::Textbox);
    assert_eq!(compute_implicit_role(&dom, input_search), AriaRole::Searchbox);
    assert_eq!(compute_implicit_role(&dom, input_chk), AriaRole::Checkbox);
    assert_eq!(compute_implicit_role(&dom, input_radio), AriaRole::Radio);
    assert_eq!(compute_implicit_role(&dom, input_range), AriaRole::Slider);
    assert_eq!(compute_implicit_role(&dom, input_num), AriaRole::Spinbutton);
    assert_eq!(compute_implicit_role(&dom, img_named), AriaRole::Img);
    assert_eq!(compute_implicit_role(&dom, img_decorative), AriaRole::Presentation);
    assert_eq!(compute_implicit_role(&dom, ul), AriaRole::List);
    assert_eq!(compute_implicit_role(&dom, li), AriaRole::ListItem);
    assert_eq!(compute_implicit_role(&dom, footer), AriaRole::ContentInfo);
}

#[test]
fn test_accname_1_2_precedence_and_sources() {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let body = elem(&mut dom, root, "body", &[]);

    // 1. aria-labelledby takes precedence over aria-label and text content
    let lbl_span = elem(&mut dom, body, "span", &[("id", "lbl-1")]);
    text_node(&mut dom, lbl_span, "Submit Order");
    let btn1 = elem(
        &mut dom,
        body,
        "button",
        &[("aria-labelledby", "lbl-1"), ("aria-label", "Fallback Label")],
    );
    text_node(&mut dom, btn1, "Click");
    let res1 = compute_accname_full(&dom, btn1);
    assert_eq!(res1.name, "Submit Order");
    assert_eq!(res1.name_source, NameSource::AriaLabelledBy);

    // 2. aria-label takes precedence over <label for> and inner text
    let label_for_btn2 = elem(&mut dom, body, "label", &[("for", "email-in")]);
    text_node(&mut dom, label_for_btn2, "Email Address");
    let email_in = elem(
        &mut dom,
        body,
        "input",
        &[("id", "email-in"), ("type", "email"), ("aria-label", "Work Email")],
    );
    let res2 = compute_accname_full(&dom, email_in);
    assert_eq!(res2.name, "Work Email");
    assert_eq!(res2.name_source, NameSource::AriaLabel);

    // 3. <label for> associates with input when aria-label is absent
    let label_for_user = elem(&mut dom, body, "label", &[("for", "user-in")]);
    text_node(&mut dom, label_for_user, "Username");
    let user_in = elem(&mut dom, body, "input", &[("id", "user-in"), ("type", "text")]);
    let res3 = compute_accname_full(&dom, user_in);
    assert_eq!(res3.name, "Username");
    assert_eq!(res3.name_source, NameSource::AssociatedLabel);

    // 4. <img alt="...">
    let img = elem(&mut dom, body, "img", &[("alt", "Chart showing Q4 growth")]);
    let res4 = compute_accname_full(&dom, img);
    assert_eq!(res4.name, "Chart showing Q4 growth");
    assert_eq!(res4.name_source, NameSource::AltAttribute);

    // 5. Button text content
    let btn2 = elem(&mut dom, body, "button", &[]);
    text_node(&mut dom, btn2, "  Save   Changes  ");
    assert_eq!(compute_accessible_name(&dom, btn2), "Save Changes");
}

#[test]
fn test_axtree_tab_order_hit_testing_and_talkback_export() {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let body = elem(&mut dom, root, "body", &[]);
    let main_el = elem(&mut dom, body, "main", &[]);

    let btn_natural = elem(&mut dom, main_el, "button", &[]);
    text_node(&mut dom, btn_natural, "Natural");

    let btn_tab2 = elem(&mut dom, main_el, "button", &[("tabindex", "2")]);
    text_node(&mut dom, btn_tab2, "Second");

    let btn_tab1 = elem(&mut dom, main_el, "button", &[("tabindex", "1")]);
    text_node(&mut dom, btn_tab1, "First");

    let btn_neg = elem(&mut dom, main_el, "button", &[("tabindex", "-1")]);
    text_node(&mut dom, btn_neg, "Hidden From Tab");

    let btn_disabled = elem(&mut dom, main_el, "button", &[("disabled", "")]);
    text_node(&mut dom, btn_disabled, "Disabled");

    let mut rects = HashMap::new();
    rects.insert(main_el, AxRect::new(0.0, 0.0, 400.0, 400.0));
    rects.insert(btn_natural, AxRect::new(10.0, 10.0, 120.0, 40.0));
    rects.insert(btn_tab2, AxRect::new(10.0, 60.0, 120.0, 40.0));
    rects.insert(btn_tab1, AxRect::new(10.0, 110.0, 120.0, 40.0));
    rects.insert(btn_neg, AxRect::new(10.0, 160.0, 120.0, 40.0));
    rects.insert(btn_disabled, AxRect::new(10.0, 210.0, 120.0, 40.0));

    let opts = AxTreeOptions {
        prune_generic_wrappers: true,
        focused_dom_node: Some(btn_tab1),
        viewport: Some(AxRect::new(0.0, 0.0, 400.0, 400.0)),
        package_name: "com.nirvana.browser".to_string(),
    };
    let tree = AxTree::from_dom_with_options(&dom, Some(&rects), &opts);

    // Tab order: tabindex=1 -> tabindex=2 -> natural (tabindex=None/0).
    // Excluded: tabindex=-1 and disabled.
    let tab_order = tree.build_tab_order();
    let tab_names: Vec<&str> = tab_order
        .iter()
        .filter_map(|id| tree.get(*id))
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(tab_names, vec!["First", "Second", "Natural"]);

    let ax_tab1 = tree.ax_for_dom(btn_tab1).unwrap();
    let ax_tab2 = tree.ax_for_dom(btn_tab2).unwrap();
    let ax_nat = tree.ax_for_dom(btn_natural).unwrap();
    assert_eq!(tree.next_focusable(Some(ax_tab1)), Some(ax_tab2));
    assert_eq!(tree.next_focusable(Some(ax_tab2)), Some(ax_nat));
    assert_eq!(tree.prev_focusable(Some(ax_tab2)), Some(ax_tab1));
    assert_eq!(tree.focused_node(), Some(ax_tab1));

    // Hit testing (deepest node at coordinates)
    assert_eq!(tree.hit_test(50.0, 125.0), Some(ax_tab1));
    assert_eq!(tree.hit_test(50.0, 25.0), Some(ax_nat));
    assert!(!tree.hit_test_all(50.0, 125.0).is_empty());

    // Android TalkBack export
    let talkback = tree.export_talkback_tree("com.nirvana.browser");
    assert!(!talkback.is_empty());
    let tb_tab1 = tree.to_android_node_info(ax_tab1, "com.nirvana.browser").unwrap();
    assert_eq!(tb_tab1.text.as_deref(), Some("First"));
    assert_eq!(tb_tab1.class_name, "android.widget.Button");
    assert!(tb_tab1.focusable);
    assert!(tb_tab1.focused);
    assert!(tb_tab1.clickable);
    assert!(tb_tab1.enabled);

    let json = tree.export_talkback_json("com.nirvana.browser");
    assert!(json.contains("\"packageName\":\"com.nirvana.browser\""));
    assert!(json.contains("\"text\":\"First\""));
}

#[test]
fn test_html5_constraint_validation_and_form_encoding() {
    // Email & URL validators
    assert!(is_valid_email("alice@example.com"));
    assert!(!is_valid_email("not-an-email"));
    assert!(is_valid_url("https://nirvana.dev/path?q=1"));
    assert!(!is_valid_url("just-text"));

    // Pattern matcher
    assert_eq!(matches_html_pattern("[A-Z]{3}-[0-9]{2}", "ABC-42"), Ok(true));
    assert_eq!(matches_html_pattern("[A-Z]{3}-[0-9]{2}", "abc-42"), Ok(false));

    // Required + email validation
    let mut email_ctrl = FormControl::new_input(InputType::Email, "email", "");
    email_ctrl.required = true;
    let v_missing = email_ctrl.validate();
    assert!(v_missing.value_missing);
    assert!(!v_missing.valid());

    email_ctrl.value = "bad-email".to_string();
    let v_type = email_ctrl.validate();
    assert!(v_type.type_mismatch);
    assert!(!v_type.valid());

    email_ctrl.value = "user@example.org".to_string();
    assert!(email_ctrl.check_validity());

    // Number min / max / step
    let mut num_ctrl = FormControl::new_input(InputType::Number, "qty", "5");
    num_ctrl.min = Some("10".to_string());
    num_ctrl.max = Some("100".to_string());
    num_ctrl.step = Some("5".to_string());
    assert!(num_ctrl.validate().range_underflow);

    num_ctrl.value = "120".to_string();
    assert!(num_ctrl.validate().range_overflow);

    num_ctrl.value = "13".to_string();
    assert!(num_ctrl.validate().step_mismatch);

    num_ctrl.value = "15".to_string();
    assert!(num_ctrl.check_validity());

    // Pattern + custom error
    let mut code_ctrl = FormControl::new_input(InputType::Text, "code", "12");
    code_ctrl.pattern = Some("[0-9]{4}".to_string());
    assert!(code_ctrl.validate().pattern_mismatch);
    code_ctrl.value = "1234".to_string();
    assert!(code_ctrl.check_validity());
    code_ctrl.custom_validity = "Code already used".to_string();
    assert!(code_ctrl.validate().custom_error);

    // Select required placeholder
    let mut sel_ctrl = FormControl::new_select(
        "country",
        vec![
            SelectOption {
                value: String::new(),
                label: "Choose...".to_string(),
                selected: true,
                disabled: false,
                is_placeholder: true,
            },
            SelectOption {
                value: "US".to_string(),
                label: "United States".to_string(),
                selected: false,
                disabled: false,
                is_placeholder: false,
            },
        ],
    );
    sel_ctrl.required = true;
    assert!(sel_ctrl.validate().value_missing);

    // Full DOM form validation & collection
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let form = elem(&mut dom, root, "form", &[]);
    let _in1 = elem(
        &mut dom,
        form,
        "input",
        &[("type", "text"), ("name", "user"), ("value", "Alice Smith"), ("required", "")],
    );
    let _in2 = elem(
        &mut dom,
        form,
        "input",
        &[("type", "number"), ("name", "age"), ("value", "25"), ("min", "18")],
    );
    let _chk = elem(
        &mut dom,
        form,
        "input",
        &[("type", "checkbox"), ("name", "agree"), ("value", "yes"), ("checked", "")],
    );
    let _disabled = elem(
        &mut dom,
        form,
        "input",
        &[("type", "text"), ("name", "ignored"), ("value", "x"), ("disabled", "")],
    );

    let report = validate_form(&dom, form);
    assert!(report.valid);
    assert_eq!(report.entries.len(), 4);

    let entries = collect_form_entries(&dom, form, None);
    assert_eq!(entries.len(), 3);

    let url_encoded = encode_url_encoded(&entries);
    assert_eq!(url_encoded, "user=Alice+Smith&age=25&agree=yes");

    let text_plain = encode_text_plain(&entries);
    assert!(text_plain.contains("user=Alice Smith\r\n"));

    let mut mp_entries = entries;
    mp_entries.push(FormEntry::file(
        "avatar",
        "pic.png",
        "image/png",
        vec![0x89, 0x50, 0x4E, 0x47],
    ));
    let mp_bytes = encode_multipart_form_data(&mp_entries, "BOUNDARY123");
    let mp_str = String::from_utf8_lossy(&mp_bytes);
    assert!(mp_str.contains("--BOUNDARY123\r\n"));
    assert!(mp_str.contains("filename=\"pic.png\""));
    assert!(mp_str.contains("--BOUNDARY123--\r\n"));

    let (ct, payload) = encode_form_payload(&mp_entries, FormEnctype::UrlEncoded, "B");
    assert_eq!(ct, "application/x-www-form-urlencoded");
    assert!(!payload.is_empty());
}
