#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::Instant;

use nirvana_dom::{DomTree, NodeId};
use nirvana_html::forms_custom_elements::{
    ControlRuntimeOverrides, CustomElementDefinition, CustomElementError, CustomElementReaction,
    CustomElementRegistry, CustomElementState, DatalistFilter, DatalistMatchKind, DatalistOption,
    DateTimeColorParser, EcmaRegExp, ElementInternals, ExactDecimal, FileInputState,
    FileValidationError, FormDataSet, FormEncoding, FormEntryValue, FormFile, FormSubmissionError,
    FormSubmitter, FormValidator, HtmlColor, HtmlDate, HtmlDateTimeLocal, HtmlMonth, HtmlTime,
    HtmlWeek, ImageSubmitCoords, InputConstraintSpec, InputType, InternalsFormValue,
    PatternMatchResult, RadioButtonEntry, RadioGroupCoordinator, ReactionQueue,
    ShadowEncapsulation, ShadowRootConfig, ShadowSlotMode, SlotAssignmentEngine, StepError,
    SubmissionMethod, SubmitterInfo, ValidityFlag, ValidityState, is_reserved_custom_element_name,
    is_valid_custom_element_name, is_valid_whatwg_email, is_valid_whatwg_email_list,
    is_valid_whatwg_url, utf16_len, utf16_truncate,
};
use nirvana_html::parse_html;

fn find_first_by_tag_and_attr(tree: &DomTree, tag: &str, attr: &str, val: &str) -> Option<NodeId> {
    let mut stack = vec![tree.root_id()];
    while let Some(id) = stack.pop() {
        if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag))
            && tree.get_attribute(id, attr) == Some(val)
        {
            return Some(id);
        }
        for c in tree.children(id).into_iter().rev() {
            stack.push(c);
        }
    }
    None
}

fn find_first_by_tag(tree: &DomTree, tag: &str) -> Option<NodeId> {
    let mut stack = vec![tree.root_id()];
    while let Some(id) = stack.pop() {
        if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            return Some(id);
        }
        for c in tree.children(id).into_iter().rev() {
            stack.push(c);
        }
    }
    None
}

// ----------------------------------------------------------------------------
// Test 1: All 10 ValidityState flags + ValidationMessage formatting
// ----------------------------------------------------------------------------
#[test]
fn test_validity_state_all_flags_and_messages() {
    let validator = FormValidator::new();

    // 1. valueMissing
    let spec_req = InputConstraintSpec::input(InputType::Text).with_required(true);
    let rep_req = validator.validate_control(&spec_req, None);
    assert!(rep_req.will_validate);
    assert!(rep_req.validity.value_missing);
    assert!(!rep_req.validity.valid());
    assert!(!rep_req.validation_message.is_empty());

    // 2. typeMismatch
    let spec_email = InputConstraintSpec::input(InputType::Email).with_value("not-an-email");
    let rep_email = validator.validate_control(&spec_email, None);
    assert!(rep_email.validity.type_mismatch);
    assert_eq!(rep_email.validity.primary_flag(), Some(ValidityFlag::TypeMismatch));

    // 3. patternMismatch
    let spec_pat = InputConstraintSpec::input(InputType::Text)
        .with_pattern("[A-Z]{3}-[0-9]{2}")
        .with_title("Format: AAA-99")
        .with_value("ab-12");
    let rep_pat = validator.validate_control(&spec_pat, None);
    assert!(rep_pat.validity.pattern_mismatch);
    assert!(rep_pat.validation_message.contains("AAA-99"));

    // 4. tooShort
    let spec_short = InputConstraintSpec::input(InputType::Text)
        .with_min_length(5)
        .with_value("abc");
    let rep_short = validator.validate_control(&spec_short, None);
    assert!(rep_short.validity.too_short);
    assert!(rep_short.validation_message.contains("5"));
    assert!(rep_short.validation_message.contains("3"));

    // 5. tooLong
    let spec_long = InputConstraintSpec::textarea()
        .with_max_length(4)
        .with_value("abcdef");
    let rep_long = validator.validate_control(&spec_long, None);
    assert!(rep_long.validity.too_long);
    assert!(rep_long.validation_message.contains("4"));

    // 6. rangeUnderflow
    let spec_under = InputConstraintSpec::input(InputType::Number)
        .with_min("10")
        .with_value("5");
    let rep_under = validator.validate_control(&spec_under, None);
    assert!(rep_under.validity.range_underflow);
    assert!(rep_under.pseudo_states.out_of_range);

    // 7. rangeOverflow
    let spec_over = InputConstraintSpec::input(InputType::Number)
        .with_max("10")
        .with_value("12");
    let rep_over = validator.validate_control(&spec_over, None);
    assert!(rep_over.validity.range_overflow);
    assert!(rep_over.pseudo_states.out_of_range);

    // 8. stepMismatch
    let spec_step = InputConstraintSpec::input(InputType::Number)
        .with_min("0")
        .with_step("2")
        .with_value("3");
    let rep_step = validator.validate_control(&spec_step, None);
    assert!(rep_step.validity.step_mismatch);
    assert_eq!(
        rep_step.nearest_step_values,
        Some(("2".to_string(), "4".to_string()))
    );

    // 9. badInput
    let spec_bad = InputConstraintSpec::input(InputType::Number).with_bad_input(true);
    let rep_bad = validator.validate_control(&spec_bad, None);
    assert!(rep_bad.validity.bad_input);

    // 10. customError + clearing
    let mut spec_custom = InputConstraintSpec::input(InputType::Text)
        .with_value("ok")
        .with_custom_error("Username already taken");
    let rep_custom = validator.validate_control(&spec_custom, None);
    assert!(rep_custom.validity.custom_error);
    assert_eq!(rep_custom.validation_message, "Username already taken");

    spec_custom.set_custom_validity("");
    let rep_cleared = validator.validate_control(&spec_custom, None);
    assert!(rep_cleared.validity.valid());
    assert!(rep_cleared.validation_message.is_empty());
}

// ----------------------------------------------------------------------------
// Test 2: willValidate exclusions (disabled, readonly, hidden, datalist, fieldset/legend)
// ----------------------------------------------------------------------------
#[test]
fn test_will_validate_exclusions_and_fieldset_first_legend() {
    let html = r#"
        <form id="f">
            <input id="hid" type="hidden" required>
            <input id="dis" type="text" disabled required>
            <input id="ro" type="text" readonly required>
            <input id="btn" type="button" value="Click">
            <datalist id="dl"><option><input id="in_dl" type="text" required></option></datalist>
            <fieldset disabled>
                <legend><input id="in_first_legend" type="text" required></legend>
                <legend><input id="in_second_legend" type="text" required></legend>
                <input id="in_fieldset_body" type="text" required>
            </fieldset>
        </form>
    "#;
    let tree = parse_html(html);
    let validator = FormValidator::new();

    for barred_id in ["hid", "dis", "ro", "btn", "in_dl", "in_second_legend", "in_fieldset_body"] {
        let node = find_first_by_tag_and_attr(&tree, "input", "id", barred_id).unwrap();
        let spec = InputConstraintSpec::from_dom(&tree, node).unwrap();
        let rep = validator.validate_control(&spec, None);
        assert!(!rep.will_validate, "expected {barred_id} to be barred");
        assert!(rep.check_validity(), "barred {barred_id} must pass checkValidity");
    }

    // Control inside the FIRST <legend> of a disabled <fieldset> is NOT disabled!
    let legend_input = find_first_by_tag_and_attr(&tree, "input", "id", "in_first_legend").unwrap();
    let legend_spec = InputConstraintSpec::from_dom(&tree, legend_input).unwrap();
    let legend_rep = validator.validate_control(&legend_spec, None);
    assert!(legend_rep.will_validate);
    assert!(legend_rep.validity.value_missing);
    assert!(!legend_rep.check_validity());
}

// ----------------------------------------------------------------------------
// Test 3: WHATWG Email Single & Multiple Validation
// ----------------------------------------------------------------------------
#[test]
fn test_whatwg_email_single_and_multiple_validation() {
    assert!(is_valid_whatwg_email("alice+tag@example.com"));
    assert!(is_valid_whatwg_email("a.b_c!#$%&'*+/=?^`{|}~-@sub-1.domain.io"));
    assert!(is_valid_whatwg_email("user@localhost")); // WHATWG allows single-label domains
    assert!(!is_valid_whatwg_email("user@-bad.com"));
    assert!(!is_valid_whatwg_email("user@bad-.com"));
    assert!(!is_valid_whatwg_email("user@"));
    assert!(!is_valid_whatwg_email("@example.com"));
    assert!(!is_valid_whatwg_email("a@@b.com"));
    let long_label = "a".repeat(64);
    assert!(!is_valid_whatwg_email(&format!("u@{long_label}.com")));

    // Multiple email list
    assert!(is_valid_whatwg_email_list(
        " a@example.com , b@example.org ",
        true
    ));
    assert!(!is_valid_whatwg_email_list("a@example.com, ", true));
    assert!(!is_valid_whatwg_email_list("a@example.com, bad@", true));

    let validator = FormValidator::new();
    let spec = InputConstraintSpec::input(InputType::Email)
        .with_multiple(true)
        .with_value("  one@site.org, two@site.net  ");
    assert!(validator.validate_control(&spec, None).validity.valid());
}

// ----------------------------------------------------------------------------
// Test 4: WHATWG URL Validation (schemes, IPv4, IPv6, ports)
// ----------------------------------------------------------------------------
#[test]
fn test_whatwg_url_validation() {
    assert!(is_valid_whatwg_url("https://example.com/path?a=1#frag"));
    assert!(is_valid_whatwg_url("http://[::1]:8080/index.html"));
    assert!(is_valid_whatwg_url("https://[2001:db8::192.0.2.1]:443/"));
    assert!(is_valid_whatwg_url("ws://192.168.1.10:9000/socket"));
    assert!(is_valid_whatwg_url("mailto:support@nirvana.dev"));
    assert!(is_valid_whatwg_url("file:///C:/Users/test/doc.html"));

    assert!(!is_valid_whatwg_url("not a url"));
    assert!(!is_valid_whatwg_url("https:///missing-host"));
    assert!(!is_valid_whatwg_url("https://example.com:70000/badport"));
    assert!(!is_valid_whatwg_url("https://example.com/has space"));
    assert!(!is_valid_whatwg_url("http://[invalid::ipv6::addr]/"));
    assert!(!is_valid_whatwg_url("://noscheme.com"));
}

// ----------------------------------------------------------------------------
// Test 5: ECMAScript RegExp (`u`-flag) Anchored patternMismatch
// ----------------------------------------------------------------------------
#[test]
fn test_ecma_regexp_u_anchored_pattern_mismatch() {
    let validator = FormValidator::new();

    // Must match ENTIRE value (`^(?:...)$`), not just a substring!
    let spec = InputConstraintSpec::input(InputType::Text)
        .with_pattern(r"\d{3}-\d{2}")
        .with_value("123-45");
    assert!(validator.validate_control(&spec, None).validity.valid());

    let spec_extra = InputConstraintSpec::input(InputType::Text)
        .with_pattern(r"\d{3}-\d{2}")
        .with_value("123-456");
    assert!(validator.validate_control(&spec_extra, None).validity.pattern_mismatch);

    // Unicode code point escape `\u{1F600}` + Unicode property `\p{Lu}`
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"\p{Lu}[a-z]+\u{1F600}", "Hello😀"),
        PatternMatchResult::Matched
    );
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"\p{Lu}[a-z]+\u{1F600}", "hello😀"),
        PatternMatchResult::Mismatched
    );

    // Capturing group + backreference + non-capturing alternation
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"(foo|bar)-\1", "foo-foo"),
        PatternMatchResult::Matched
    );
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"(foo|bar)-\1", "foo-bar"),
        PatternMatchResult::Mismatched
    );

    // Lookahead assertion
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"(?=.*[A-Z])(?=.*\d)[A-Za-z\d]{6,}", "Abc123"),
        PatternMatchResult::Matched
    );
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"(?=.*[A-Z])(?=.*\d)[A-Za-z\d]{6,}", "abcdef"),
        PatternMatchResult::Mismatched
    );

    // Invalid `u`-mode syntax (`\a` identity escape or `[z-a]` reversed range) is IGNORED by HTML5!
    assert_eq!(
        EcmaRegExp::check_html_pattern(r"\a", "anything"),
        PatternMatchResult::InvalidPatternIgnored
    );
    let spec_invalid_pat = InputConstraintSpec::input(InputType::Text)
        .with_pattern("[z-a")
        .with_value("hello");
    assert!(validator.validate_control(&spec_invalid_pat, None).validity.valid());
}

// ----------------------------------------------------------------------------
// Test 6: UTF-16 Code-Unit Counting & Dirty-Value Rule for tooLong / tooShort
// ----------------------------------------------------------------------------
#[test]
fn test_utf16_code_unit_minlength_maxlength_and_dirty_value() {
    let validator = FormValidator::new();
    // "😀" is 1 Unicode scalar, 4 UTF-8 bytes, 2 UTF-16 code units!
    assert_eq!(utf16_len("😀"), 2);
    assert_eq!(utf16_len("a😀b"), 4);
    assert_eq!(utf16_truncate("a😀b", 2), "a");
    assert_eq!(utf16_truncate("a😀b", 3), "a😀");

    // Clean initial HTML value (`dirty_value = false`) does NOT trigger tooShort/tooLong
    let spec_clean = InputConstraintSpec::input(InputType::Text)
        .with_min_length(5)
        .with_initial_value("a😀"); // 3 UTF-16 units < 5
    let rep_clean = validator.validate_control(&spec_clean, None);
    assert!(!rep_clean.validity.too_short);

    // Dirty value (`dirty_value = true`) triggers tooShort / tooLong using UTF-16 units
    let spec_dirty_short = InputConstraintSpec::input(InputType::Text)
        .with_min_length(4)
        .with_value("a😀"); // 3 UTF-16 units < 4
    assert!(validator.validate_control(&spec_dirty_short, None).validity.too_short);

    let spec_dirty_ok = InputConstraintSpec::input(InputType::Text)
        .with_min_length(4)
        .with_max_length(4)
        .with_value("a😀b"); // exactly 4 UTF-16 units
    assert!(validator.validate_control(&spec_dirty_ok, None).validity.valid());

    let spec_dirty_long = InputConstraintSpec::input(InputType::Text)
        .with_max_length(3)
        .with_value("😀😀"); // 4 UTF-16 units > 3
    assert!(validator.validate_control(&spec_dirty_long, None).validity.too_long);
}

// ----------------------------------------------------------------------------
// Test 7: IEEE-Safe Float stepMismatch, stepUp(n), and stepDown(n)
// ----------------------------------------------------------------------------
#[test]
fn test_ieee_safe_float_step_mismatch_and_step_up_down() {
    let validator = FormValidator::new();

    // Classic IEEE-754 trap: 0.1 + 0.2 = 0.30000000000000004!
    let a = ExactDecimal::parse_html("0.1").unwrap();
    let b = ExactDecimal::parse_html("0.2").unwrap();
    let sum = a.checked_add(b).unwrap();
    assert_eq!(sum.to_canonical_string(), "0.3");

    // `min="0.05" step="0.01" value="0.08"` must be step-aligned!
    let mut spec = InputConstraintSpec::input(InputType::Number)
        .with_min("0.05")
        .with_max("0.15")
        .with_step("0.01")
        .with_value("0.08");
    let rep = validator.validate_control(&spec, None);
    assert!(!rep.validity.step_mismatch);
    assert!(rep.validity.valid());

    // `stepUp(3)` -> 0.11 (exact, no float noise)
    assert_eq!(spec.step_up(3).unwrap(), "0.11");
    // `stepUp(10)` clamps to max-aligned `0.15`
    assert_eq!(spec.step_up(10).unwrap(), "0.15");
    // `stepDown(1)` -> `0.14`
    assert_eq!(spec.step_down(1).unwrap(), "0.14");

    // Off-step value `0.084` snaps cleanly
    let mut off_step = InputConstraintSpec::input(InputType::Number)
        .with_min("0")
        .with_step("0.1")
        .with_value("0.3");
    assert!(validator.validate_control(&off_step, None).validity.valid());
    off_step.value = "0.24".to_string();
    let off_rep = validator.validate_control(&off_step, None);
    assert!(off_rep.validity.step_mismatch);
    assert_eq!(
        off_rep.nearest_step_values,
        Some(("0.2".to_string(), "0.3".to_string()))
    );
    assert_eq!(off_step.step_up(1).unwrap(), "0.3");

    // `step="any"` disables stepMismatch and errors on stepUp()
    let mut any_step = InputConstraintSpec::input(InputType::Number)
        .with_step("any")
        .with_value("1.23456");
    assert!(validator.validate_control(&any_step, None).validity.valid());
    assert!(matches!(any_step.step_up(1), Err(StepError::InvalidStateError(_))));
}

// ----------------------------------------------------------------------------
// Test 8: Date, Month, Week, Time, Datetime-Local & Color State Machines
// ----------------------------------------------------------------------------
#[test]
fn test_date_month_week_time_datetime_color_state_machines() {
    // Leap year stepping for <input type="date">
    let mut date_spec = InputConstraintSpec::input(InputType::Date)
        .with_min("2024-02-28")
        .with_step("1")
        .with_value("2024-02-28");
    assert_eq!(date_spec.step_up(1).unwrap(), "2024-02-29");
    assert_eq!(date_spec.step_up(1).unwrap(), "2024-03-01");
    assert_eq!(date_spec.step_down(1).unwrap(), "2024-02-29");

    // Month stepping across year boundary
    let mut month_spec = InputConstraintSpec::input(InputType::Month)
        .with_min("2024-01")
        .with_step("3")
        .with_value("2024-10");
    assert_eq!(month_spec.step_up(1).unwrap(), "2025-01");
    assert_eq!(month_spec.step_down(2).unwrap(), "2024-07");

    // ISO 53-week year (2020 had 53 ISO weeks; 2021 had 52)
    assert_eq!(
        DateTimeColorParser::parse_week("2020-W53"),
        Some(HtmlWeek { year: 2020, week: 53 })
    );
    assert_eq!(DateTimeColorParser::parse_week("2021-W53"), None);
    let mut week_spec = InputConstraintSpec::input(InputType::Week).with_value("2020-W52");
    assert_eq!(week_spec.step_up(1).unwrap(), "2020-W53");
    assert_eq!(week_spec.step_up(1).unwrap(), "2021-W01");

    // Time canonicalization & sub-second stepping (`step="0.5"`)
    assert_eq!(
        DateTimeColorParser::parse_time("09:05:00.500")
            .unwrap()
            .to_canonical_string(),
        "09:05:00.5"
    );
    let mut time_spec = InputConstraintSpec::input(InputType::Time)
        .with_min("09:00")
        .with_step("0.5")
        .with_value("09:00:00.5");
    assert!(FormValidator::new().validate_control(&time_spec, None).validity.valid());
    assert_eq!(time_spec.step_up(1).unwrap(), "09:00:01");

    // Datetime-local parsing (space or T normalized to T)
    assert_eq!(
        DateTimeColorParser::parse_datetime_local("2026-06-15 14:30:00"),
        Some(HtmlDateTimeLocal {
            date: HtmlDate {
                year: 2026,
                month: 6,
                day: 15
            },
            time: HtmlTime {
                hour: 14,
                minute: 30,
                second: 0,
                millisecond: 0
            }
        })
    );
    assert_eq!(
        DateTimeColorParser::parse_month("2026-06"),
        Some(HtmlMonth { year: 2026, month: 6 })
    );

    // Color `#rrggbb` normalization
    assert_eq!(
        DateTimeColorParser::parse_simple_color("#A1B2C3"),
        Some(HtmlColor::new(0xA1, 0xB2, 0xC3))
    );
    assert_eq!(
        DateTimeColorParser::normalize_color_or_default("#ABCDEF"),
        "#abcdef"
    );
    assert_eq!(
        DateTimeColorParser::normalize_color_or_default("#abc"),
        "#000000"
    );
    assert_eq!(
        DateTimeColorParser::normalize_color_or_default("red"),
        "#000000"
    );
}

// ----------------------------------------------------------------------------
// Test 9: Range Sanitization & CSS Pseudo-States (:valid/:invalid/:user-valid/:user-invalid/:in-range)
// ----------------------------------------------------------------------------
#[test]
fn test_range_sanitization_and_pseudo_states() {
    assert_eq!(
        DateTimeColorParser::sanitize_range_value("invalid", Some("0"), Some("100"), Some("10")),
        "50"
    );
    assert_eq!(
        DateTimeColorParser::sanitize_range_value("120", Some("0"), Some("100"), Some("5")),
        "100"
    );
    assert_eq!(
        DateTimeColorParser::sanitize_range_value("17", Some("0"), Some("100"), Some("5")),
        "15"
    );

    let mut validator = FormValidator::new();
    let mut tree = DomTree::new();
    let input_node = tree.create_element("input");

    let mut spec = InputConstraintSpec::input(InputType::Number)
        .with_node_id(input_node)
        .with_min("10")
        .with_max("20")
        .with_value("5");

    // Before user interaction: :invalid + :out-of-range, NOT :user-invalid
    let r1 = validator.validate_control(&spec, None);
    assert!(r1.pseudo_states.invalid);
    assert!(r1.pseudo_states.out_of_range);
    assert!(!r1.pseudo_states.user_invalid);
    assert!(!r1.pseudo_states.user_valid);

    // Edit without blur: still NOT :user-invalid
    validator.interacted.mark_edited(input_node);
    let r2 = validator.validate_control(&spec, None);
    assert!(!r2.pseudo_states.user_invalid);

    // Blur after edit -> :user-invalid becomes true!
    validator.interacted.mark_blurred(input_node);
    let r3 = validator.validate_control(&spec, None);
    assert!(r3.pseudo_states.user_invalid);
    assert!(!r3.pseudo_states.user_valid);

    // Fix value to in-range -> :valid + :user-valid + :in-range!
    spec.value = "15".to_string();
    let r4 = validator.validate_control(&spec, None);
    assert!(r4.pseudo_states.valid);
    assert!(r4.pseudo_states.user_valid);
    assert!(r4.pseudo_states.in_range);
    assert!(!r4.pseudo_states.out_of_range);

    // Form reset clears user-interacted
    validator.interacted.reset_control(input_node);
    let r5 = validator.validate_control(&spec, None);
    assert!(!r5.pseudo_states.user_valid);
}

// ----------------------------------------------------------------------------
// Test 10: FormData JS-Compatible API (append, delete, get, getAll, has, set)
// ----------------------------------------------------------------------------
#[test]
fn test_form_data_js_api_semantics() {
    let mut fd = FormDataSet::new();
    fd.append("tag", "rust");
    fd.append("user", "alice");
    fd.append("tag", "html5");
    fd.append("tag", "dom");

    assert!(fd.has("tag"));
    assert_eq!(fd.get("tag"), Some(&FormEntryValue::Text("rust".into())));
    assert_eq!(fd.get_all("tag").len(), 3);

    // `set` replaces first occurrence in-place and deletes remaining duplicates!
    fd.set("tag", "nirvana");
    assert_eq!(fd.get_all("tag"), vec![&FormEntryValue::Text("nirvana".into())]);
    let keys: Vec<&str> = fd.keys().collect();
    assert_eq!(keys, vec!["tag", "user"]);

    fd.delete("tag");
    assert!(!fd.has("tag"));
    assert_eq!(fd.len(), 1);
}

// ----------------------------------------------------------------------------
// Test 11: Constructing Entry List (fieldset/legend, radio, checkbox, select, image, submitter)
// ----------------------------------------------------------------------------
#[test]
fn test_constructing_entry_list_spec_rules() {
    let html = r#"
        <form id="signup" action="/submit" method="post">
            <input type="hidden" name="_charset_">
            <input type="text" name="username" value="aryan" dirname="user.dir" dir="rtl">
            <input type="checkbox" name="agree" checked>
            <input type="checkbox" name="newsletter">
            <input type="radio" name="plan" value="free">
            <input type="radio" name="plan" value="pro" checked>
            <select name="skills" multiple>
                <option value="rust" selected>Rust</option>
                <optgroup disabled>
                    <option value="disabled_grp" selected>Disabled</option>
                </optgroup>
                <option value="css" selected>CSS</option>
            </select>
            <fieldset disabled>
                <legend><input type="text" name="legend_field" value="kept"></legend>
                <input type="text" name="blocked_field" value="dropped">
            </fieldset>
            <datalist><option><input type="text" name="dl_field" value="dropped"></option></datalist>
            <button id="save_btn" type="submit" name="action" value="save">Save</button>
            <button id="other_btn" type="submit" name="action" value="cancel">Cancel</button>
            <input id="img_btn" type="image" name="map">
        </form>
    "#;
    let tree = parse_html(html);
    let form_id = find_first_by_tag(&tree, "form").unwrap();
    let save_btn = find_first_by_tag_and_attr(&tree, "button", "id", "save_btn").unwrap();
    let img_btn = find_first_by_tag_and_attr(&tree, "input", "id", "img_btn").unwrap();

    let dataset = FormDataSet::construct_entry_list(
        &tree,
        form_id,
        SubmitterInfo {
            node_id: Some(save_btn),
            image_coords: None,
        },
        &HashMap::new(),
        None,
    );

    assert_eq!(dataset.get("_charset_"), Some(&FormEntryValue::Text("UTF-8".into())));
    assert_eq!(dataset.get("username"), Some(&FormEntryValue::Text("aryan".into())));
    assert_eq!(dataset.get("user.dir"), Some(&FormEntryValue::Text("rtl".into())));
    assert_eq!(dataset.get("agree"), Some(&FormEntryValue::Text("on".into())));
    assert!(!dataset.has("newsletter"));
    assert_eq!(dataset.get("plan"), Some(&FormEntryValue::Text("pro".into())));
    assert_eq!(
        dataset.get_all("skills"),
        vec![
            &FormEntryValue::Text("rust".into()),
            &FormEntryValue::Text("css".into()),
        ]
    );
    assert_eq!(dataset.get("legend_field"), Some(&FormEntryValue::Text("kept".into())));
    assert!(!dataset.has("blocked_field"));
    assert!(!dataset.has("dl_field"));
    assert_eq!(dataset.get_all("action"), vec![&FormEntryValue::Text("save".into())]);
    assert!(!dataset.has("map.x"));

    // Image submitter produces `map.x` and `map.y`
    let img_ds = FormDataSet::construct_entry_list(
        &tree,
        form_id,
        SubmitterInfo {
            node_id: Some(img_btn),
            image_coords: Some(ImageSubmitCoords { x: 42, y: 17 }),
        },
        &HashMap::new(),
        None,
    );
    assert_eq!(img_ds.get("map.x"), Some(&FormEntryValue::Text("42".into())));
    assert_eq!(img_ds.get("map.y"), Some(&FormEntryValue::Text("17".into())));
    assert!(!img_ds.has("action"));
}

// ----------------------------------------------------------------------------
// Test 12: RFC 7578 Multipart/Form-Data Roundtrip + Binary Payload & UrlEncoded
// ----------------------------------------------------------------------------
#[test]
fn test_multipart_form_data_roundtrip_and_encodings() {
    let mut ds = FormDataSet::new();
    ds.append("greeting", "hello world\r\nline 2");
    ds.append("weird\"name", "val=1&2");
    ds.append_file(
        "avatar",
        FormFile::new(
            "pic\"1.png",
            "image/png",
            vec![0x89, b'P', b'N', b'G', b'\r', b'\n', b'-', b'-', 0x00, 0xFF],
        ),
    );

    let (content_type, body) = ds.to_multipart_form_data();
    assert!(content_type.starts_with("multipart/form-data; boundary=----NirvanaFormBoundary"));

    let parsed = FormDataSet::from_multipart_form_data(&content_type, &body).unwrap();
    assert_eq!(parsed, ds);

    // UrlEncoded roundtrip
    let mut url_ds = FormDataSet::new();
    url_ds.append("q", "hello world & rust+html");
    url_ds.append("lang", "en-US");
    let encoded = url_ds.to_url_encoded();
    assert_eq!(encoded, "q=hello+world+%26+rust%2Bhtml&lang=en-US");
    assert_eq!(FormDataSet::from_url_encoded(&encoded), url_ds);

    // TextPlain serialization
    assert_eq!(
        url_ds.to_text_plain(),
        "q=hello world & rust+html\r\nlang=en-US\r\n"
    );
}

// ----------------------------------------------------------------------------
// Test 13: FormSubmitter (GET, POST, Dialog, formaction/formnovalidate Overrides)
// ----------------------------------------------------------------------------
#[test]
fn test_form_submitter_get_post_dialog_and_overrides() {
    let html = r#"
        <form id="f" action="/default" method="get">
            <input type="email" name="email" required value="bad-email">
            <button id="normal_sub" type="submit">Go</button>
            <button id="draft_sub" type="submit" formaction="/draft" formmethod="post"
                    formenctype="multipart/form-data" formnovalidate formtarget="_blank">Draft</button>
            <button id="dlg_sub" type="submit" formmethod="dialog" formnovalidate value="confirmed">OK</button>
        </form>
    "#;
    let tree = parse_html(html);
    let form_id = find_first_by_tag(&tree, "form").unwrap();
    let normal_sub = find_first_by_tag_and_attr(&tree, "button", "id", "normal_sub").unwrap();
    let draft_sub = find_first_by_tag_and_attr(&tree, "button", "id", "draft_sub").unwrap();
    let dlg_sub = find_first_by_tag_and_attr(&tree, "button", "id", "dlg_sub").unwrap();

    let mut validator = FormValidator::new();
    let internals = HashMap::new();

    // Normal submission fails constraint validation
    let err = FormSubmitter::prepare_submission(
        &tree,
        form_id,
        "https://app.local/page",
        SubmitterInfo {
            node_id: Some(normal_sub),
            image_coords: None,
        },
        &mut validator,
        &internals,
        None,
    )
    .unwrap_err();
    assert!(matches!(err, FormSubmissionError::ConstraintValidationFailed(ids) if ids.len() == 1));

    // `formnovalidate` bypasses validation and uses submitter overrides
    let draft_req = FormSubmitter::prepare_submission(
        &tree,
        form_id,
        "https://app.local/page",
        SubmitterInfo {
            node_id: Some(draft_sub),
            image_coords: None,
        },
        &mut validator,
        &internals,
        None,
    )
    .unwrap();
    assert_eq!(draft_req.action, "/draft");
    assert_eq!(draft_req.method, SubmissionMethod::Post);
    assert_eq!(draft_req.encoding, FormEncoding::MultipartFormData);
    assert_eq!(draft_req.target, "_blank");
    assert!(draft_req.content_type.starts_with("multipart/form-data; boundary="));

    // `formmethod="dialog"` returns dialog returnValue
    let dlg_req = FormSubmitter::prepare_submission(
        &tree,
        form_id,
        "https://app.local/page",
        SubmitterInfo {
            node_id: Some(dlg_sub),
            image_coords: None,
        },
        &mut validator,
        &internals,
        None,
    )
    .unwrap();
    assert_eq!(dlg_req.method, SubmissionMethod::Dialog);
    assert_eq!(dlg_req.dialog_return_value.as_deref(), Some("confirmed"));
}

// ----------------------------------------------------------------------------
// Test 14: ElementInternals (set_form_value, set_validity, states, form integration)
// ----------------------------------------------------------------------------
#[test]
fn test_element_internals_form_value_and_validity() {
    let html = r#"
        <form id="checkout" action="/pay" method="post">
            <x-card-input name="card"></x-card-input>
        </form>
    "#;
    let mut tree = parse_html(html);
    let form_id = find_first_by_tag(&tree, "form").unwrap();
    let custom_el = find_first_by_tag(&tree, "x-card-input").unwrap();

    let mut registry = CustomElementRegistry::new();
    let def = CustomElementDefinition::autonomous("x-card-input", 1).with_form_associated(true);
    registry.define(&mut tree, def).unwrap();

    // Must already have internals attached during formAssociated upgrade or via attach_internals
    let internals = registry.internals_mut(custom_el).unwrap();
    assert_eq!(internals.form, Some(form_id));
    internals.add_state("empty");
    assert!(internals.has_state("empty"));

    // Invalid state blocks submission
    let bad_flags = ValidityState {
        value_missing: true,
        ..Default::default()
    };
    internals
        .set_validity(bad_flags, "Card number required", None)
        .unwrap();
    assert!(!internals.check_validity());

    let mut validator = FormValidator::new();
    let invalid_res = validator.validate_form(&tree, form_id, registry.all_internals(), false);
    assert!(!invalid_res.valid);
    assert_eq!(invalid_res.invalid_controls.len(), 1);

    // Fix validity and set FormData form value
    let internals = registry.internals_mut(custom_el).unwrap();
    internals.remove_state("empty");
    internals
        .set_validity(ValidityState::new(), "", None)
        .unwrap();
    let mut nested = FormDataSet::new();
    nested.append("card_last4", "4242");
    nested.append("card_exp", "12/29");
    internals.set_form_value(Some(InternalsFormValue::FormData(nested)), None);

    let ds = FormDataSet::construct_entry_list(
        &tree,
        form_id,
        SubmitterInfo::default(),
        registry.all_internals(),
        None,
    );
    assert_eq!(ds.get("card_last4"), Some(&FormEntryValue::Text("4242".into())));
    assert_eq!(ds.get("card_exp"), Some(&FormEntryValue::Text("12/29".into())));

    // Standalone ElementInternals lifecycle checks
    let mut standalone = ElementInternals::new(Some(form_id));
    standalone.set_text_value("standalone-val");
    assert_eq!(standalone.report_validity(), (true, ""));
    assert_eq!(
        standalone.form_state,
        Some(InternalsFormValue::Text("standalone-val".into()))
    );
}

// ----------------------------------------------------------------------------
// Test 15: RadioGroupCoordinator (Mutual Exclusion, Required Group, Keyboard Stepping)
// ----------------------------------------------------------------------------
#[test]
fn test_radio_group_coordinator_mutual_exclusion_and_stepping() {
    let mut coord = RadioGroupCoordinator::new();
    let r1 = NodeId::from_raw(10);
    let r2 = NodeId::from_raw(11);
    let r3 = NodeId::from_raw(12);
    let r_other = NodeId::from_raw(13);

    coord.register(RadioButtonEntry {
        node_id: r1,
        form_owner: None,
        name: "tier".into(),
        value: "basic".into(),
        checked: false,
        default_checked: false,
        required: true,
        disabled: false,
    });
    coord.register(RadioButtonEntry {
        node_id: r2,
        form_owner: None,
        name: "tier".into(),
        value: "mid".into(),
        checked: false,
        default_checked: false,
        required: false,
        disabled: true, // disabled radio should be skipped by keyboard stepping
    });
    coord.register(RadioButtonEntry {
        node_id: r3,
        form_owner: None,
        name: "tier".into(),
        value: "pro".into(),
        checked: false,
        default_checked: false,
        required: false,
        disabled: false,
    });
    coord.register(RadioButtonEntry {
        node_id: r_other,
        form_owner: None,
        name: "billing".into(),
        value: "annual".into(),
        checked: true,
        default_checked: true,
        required: false,
        disabled: false,
    });

    assert!(!coord.is_group_required_satisfied(None, "tier"));
    assert!(coord.select_radio(r1));
    assert!(coord.is_group_required_satisfied(None, "tier"));
    assert_eq!(coord.selected_value(None, "tier"), Some("basic"));
    // Other group unaffected
    assert_eq!(coord.selected_value(None, "billing"), Some("annual"));

    // Keyboard next skips disabled `r2` -> selects `r3` and unchecks `r1`
    assert_eq!(coord.step_next(r1), Some(r3));
    assert_eq!(coord.selected_in_group(None, "tier"), Some(r3));
    assert_eq!(coord.step_prev(r3), Some(r1));
}

// ----------------------------------------------------------------------------
// Test 16: DatalistFilter Prefix, Word-Boundary & Substring Ranking
// ----------------------------------------------------------------------------
#[test]
fn test_datalist_filter_prefix_and_substring_matching() {
    let html = r#"
        <datalist id="langs">
            <option value="TypeScript" label="TS">
            <option value="Rust" label="Systems Language">
            <option value="rustfmt" disabled>
            <option value="WebAssembly Rust" label="WASM">
            <option value="Trusty" label="Safe">
        </datalist>
    "#;
    let tree = parse_html(html);
    let filter = DatalistFilter::from_dom_by_id(&tree, "langs").unwrap();

    // Disabled `rustfmt` must be excluded
    assert_eq!(filter.enabled_options().len(), 4);

    let hits = filter.filter("rust");
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].option.value, "Rust");
    assert_eq!(hits[0].match_kind, DatalistMatchKind::Exact);
    assert_eq!(hits[1].option.value, "WebAssembly Rust");
    assert_eq!(hits[1].match_kind, DatalistMatchKind::WordBoundary);
    assert_eq!(hits[2].option.value, "Trusty");
    assert_eq!(hits[2].match_kind, DatalistMatchKind::Substring);

    // Programmatic options prefix check
    let pfilter = DatalistFilter::from_options(vec![DatalistOption {
        value: "chrome".into(),
        label: "Browser".into(),
        disabled: false,
    }]);
    assert_eq!(pfilter.filter("chr")[0].match_kind, DatalistMatchKind::Prefix);
}

// ----------------------------------------------------------------------------
// Test 17: FileInputState accept MIME/Extension Filtering & Fakepath
// ----------------------------------------------------------------------------
#[test]
fn test_file_input_state_accept_filtering_and_fakepath() {
    let mut single = FileInputState::new(false, Some(".pdf, image/*"));
    let img = FormFile::new("photo.jpg", "image/jpeg", vec![1, 2, 3]);
    let pdf = FormFile::new("Report.PDF", "application/octet-stream", vec![4, 5]);
    let exe = FormFile::new("malware.exe", "application/x-msdownload", vec![6]);

    assert!(single.is_file_accepted(&img));
    assert!(single.is_file_accepted(&pdf));
    assert!(!single.is_file_accepted(&exe));

    // Strict rejects disallowed file or multiple files on non-multiple input
    assert!(matches!(
        single.set_files_strict(vec![exe.clone()]),
        Err(FileValidationError::RejectedByAccept { .. })
    ));
    assert!(matches!(
        single.set_files_strict(vec![img.clone(), pdf.clone()]),
        Err(FileValidationError::MultipleNotAllowed)
    ));

    single.set_files_strict(vec![pdf.clone()]).unwrap();
    assert_eq!(single.dom_value(), "C:\\fakepath\\Report.PDF");

    let mut multi = FileInputState::new(true, Some("image/png, .svg"));
    multi.set_files_filtered(vec![
        img,
        FormFile::new("icon.svg", "image/svg+xml", vec![7]),
        FormFile::new("hero.png", "image/png", vec![8]),
    ]);
    assert_eq!(multi.len(), 2);
}

// ----------------------------------------------------------------------------
// Test 18: Custom Elements v1 Name Validation & Reserved Names
// ----------------------------------------------------------------------------
#[test]
fn test_custom_element_name_validation_and_reserved_names() {
    assert!(is_valid_custom_element_name("x-button"));
    assert!(is_valid_custom_element_name("my-card-2_v1.0"));
    assert!(is_valid_custom_element_name("el-café"));

    // Invalid names
    assert!(!is_valid_custom_element_name("div"));
    assert!(!is_valid_custom_element_name("My-Card"));
    assert!(!is_valid_custom_element_name("1-card"));
    assert!(!is_valid_custom_element_name("-card"));
    assert!(!is_valid_custom_element_name(""));

    // All 8 reserved MathML/SVG names must be rejected
    for reserved in [
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ] {
        assert!(is_reserved_custom_element_name(reserved));
        assert!(!is_valid_custom_element_name(reserved));
    }
}

// ----------------------------------------------------------------------------
// Test 19: Custom Elements v1 Tree-Order Upgrade & Customized Built-ins
// ----------------------------------------------------------------------------
#[test]
fn test_custom_elements_v1_tree_order_upgrade_and_when_defined() {
    let html = r#"
        <div id="root">
            <x-panel id="p1" theme="dark">
                <x-panel id="p2" theme="light"></x-panel>
            </x-panel>
            <button id="b1" is="fancy-btn">Click</button>
        </div>
    "#;
    let mut tree = parse_html(html);
    let p1 = find_first_by_tag_and_attr(&tree, "x-panel", "id", "p1").unwrap();
    let p2 = find_first_by_tag_and_attr(&tree, "x-panel", "id", "p2").unwrap();
    let b1 = find_first_by_tag_and_attr(&tree, "button", "id", "b1").unwrap();

    let mut reg = CustomElementRegistry::new();
    assert_eq!(reg.state_of(&tree, p1), CustomElementState::Undefined);

    let waiter = reg.when_defined("x-panel").unwrap().unwrap();
    assert!(matches!(
        reg.define(&mut tree, CustomElementDefinition::autonomous("font-face", 1)),
        Err(CustomElementError::SyntaxError(_))
    ));

    reg.reactions.enter_ce_reactions();
    reg.define(
        &mut tree,
        CustomElementDefinition::autonomous("x-panel", 101)
            .with_observed_attributes(["theme"]),
    )
    .unwrap();
    reg.define(
        &mut tree,
        CustomElementDefinition::autonomous("fancy-btn", 102).with_extends("button"),
    )
    .unwrap();

    assert_eq!(reg.drain_resolved_when_defined(), vec![(waiter, "x-panel".into())]);
    assert!(tree.is_custom_element_defined("x-panel"));
    assert_eq!(reg.state_of(&tree, p1), CustomElementState::Custom);
    assert_eq!(reg.state_of(&tree, p2), CustomElementState::Custom);
    assert_eq!(reg.state_of(&tree, b1), CustomElementState::Custom);

    let reactions = reg.reactions.leave_ce_reactions();
    // Strict tree order: p1 (Upgrade, AttributeChanged, Connected), then p2, then b1
    let upgrade_order: Vec<NodeId> = reactions
        .iter()
        .filter_map(|r| match r {
            CustomElementReaction::Upgrade { element, .. } => Some(*element),
            _ => None,
        })
        .collect();
    assert_eq!(upgrade_order, vec![p1, p2, b1]);

    // Verify observed attribute fired on p1 before Connected
    assert!(matches!(
        &reactions[1],
        CustomElementReaction::AttributeChanged {
            element,
            local_name,
            old_value: None,
            new_value: Some(v),
            ..
        } if *element == p1 && local_name == "theme" && v == "dark"
    ));
    assert!(matches!(
        &reactions[2],
        CustomElementReaction::Connected { element, .. } if *element == p1
    ));
}

// ----------------------------------------------------------------------------
// Test 20: CEReactions Nested Stack & Backup Element Queue Microtask Drain
// ----------------------------------------------------------------------------
#[test]
fn test_ce_reactions_stack_and_backup_element_queue() {
    let mut rq = ReactionQueue::new();
    let e1 = NodeId::from_raw(1);
    let e2 = NodeId::from_raw(2);
    let e3 = NodeId::from_raw(3);

    // Outside [CEReactions]: goes to backup queue
    rq.enqueue(CustomElementReaction::Connected {
        element: e1,
        definition_name: "my-el".into(),
    });
    assert!(rq.has_backup_reactions());
    assert!(rq.is_processing_backup());
    assert_eq!(rq.scope_depth(), 0);

    // Outer [CEReactions]
    rq.enter_ce_reactions();
    rq.enqueue(CustomElementReaction::AttributeChanged {
        element: e2,
        definition_name: "my-el".into(),
        local_name: "a".into(),
        old_value: None,
        new_value: Some("1".into()),
        namespace: None,
    });

    // Inner nested [CEReactions]
    rq.enter_ce_reactions();
    assert_eq!(rq.scope_depth(), 2);
    rq.enqueue(CustomElementReaction::Disconnected {
        element: e3,
        definition_name: "my-el".into(),
    });
    rq.enqueue(CustomElementReaction::Adopted {
        element: e3,
        definition_name: "my-el".into(),
        old_document_id: 1,
        new_document_id: 2,
    });

    let inner = rq.leave_ce_reactions();
    assert_eq!(inner.len(), 2);
    assert!(matches!(inner[0], CustomElementReaction::Disconnected { element, .. } if element == e3));
    assert!(matches!(inner[1], CustomElementReaction::Adopted { element, .. } if element == e3));

    let outer = rq.leave_ce_reactions();
    assert_eq!(outer.len(), 1);
    assert!(matches!(outer[0], CustomElementReaction::AttributeChanged { element, .. } if element == e2));

    // Backup queue still holds e1 until microtask drain
    let backup = rq.drain_backup();
    assert_eq!(backup.len(), 1);
    assert_eq!(backup[0].element(), e1);
    assert!(!rq.has_backup_reactions());
}

// ----------------------------------------------------------------------------
// Test 21: Shadow DOM `<slot>` Named & Manual `assign()` Slotting
// ----------------------------------------------------------------------------
#[test]
fn test_shadow_slot_named_and_manual_assign() {
    let mut tree = DomTree::new();
    let mut engine = SlotAssignmentEngine::new();

    // Named shadow root: duplicate `<slot name="hdr">` (first wins!) + default `<slot>`
    let host = tree.create_element("my-card");
    tree.append_child(tree.root_id(), host).unwrap();

    let light_hdr = tree.create_element("h1");
    tree.set_attribute(light_hdr, "slot", "hdr").unwrap();
    let light_body = tree.create_element("p");
    let light_text = tree.create_text("hello");
    let light_orphan = tree.create_element("span");
    tree.set_attribute(light_orphan, "slot", "missing").unwrap();
    for n in [light_hdr, light_body, light_text, light_orphan] {
        tree.append_child(host, n).unwrap();
    }

    engine
        .attach_shadow(&mut tree, host, ShadowRootConfig::open_named())
        .unwrap();
    let slot_hdr_1 = tree.create_element("slot");
    tree.set_attribute(slot_hdr_1, "name", "hdr").unwrap();
    let slot_hdr_2 = tree.create_element("slot");
    tree.set_attribute(slot_hdr_2, "name", "hdr").unwrap();
    let slot_default = tree.create_element("slot");

    engine.append_shadow_child(&mut tree, host, slot_hdr_1).unwrap();
    engine.append_shadow_child(&mut tree, host, slot_hdr_2).unwrap();
    engine.append_shadow_child(&mut tree, host, slot_default).unwrap();

    assert_eq!(engine.assigned_nodes(&tree, slot_hdr_1, false), vec![light_hdr]);
    assert!(engine.assigned_nodes(&tree, slot_hdr_2, false).is_empty());
    assert_eq!(
        engine.assigned_nodes(&tree, slot_default, false),
        vec![light_body, light_text]
    );
    assert_eq!(
        engine.assigned_elements(&tree, slot_default, false),
        vec![light_body]
    );
    assert_eq!(engine.assigned_slot(&tree, light_hdr), Some(slot_hdr_1));
    assert_eq!(engine.assigned_slot(&tree, light_orphan), None);

    // Manual slotting (`slotAssignment: 'manual'`)
    let mhost = tree.create_element("div");
    tree.append_child(tree.root_id(), mhost).unwrap();
    let m1 = tree.create_element("span");
    let m2 = tree.create_element("span");
    tree.append_child(mhost, m1).unwrap();
    tree.append_child(mhost, m2).unwrap();

    engine
        .attach_shadow(&mut tree, mhost, ShadowRootConfig::open_manual())
        .unwrap();
    let ms_a = tree.create_element("slot");
    let ms_b = tree.create_element("slot");
    engine.append_shadow_child(&mut tree, mhost, ms_a).unwrap();
    engine.append_shadow_child(&mut tree, mhost, ms_b).unwrap();

    engine.assign_manual(&tree, ms_a, vec![m1, m2]).unwrap();
    assert_eq!(engine.assigned_nodes(&tree, ms_a, false), vec![m1, m2]);

    // Reassigning `m2` to `ms_b` removes `m2` from `ms_a`!
    engine.assign_manual(&tree, ms_b, vec![m2]).unwrap();
    assert_eq!(engine.assigned_nodes(&tree, ms_a, false), vec![m1]);
    assert_eq!(engine.assigned_nodes(&tree, ms_b, false), vec![m2]);
    assert_eq!(engine.shadow_root_internal(mhost).unwrap().config.slot_mode, ShadowSlotMode::Manual);
    assert_eq!(engine.shadow_root_internal(host).unwrap().config.encapsulation, ShadowEncapsulation::Open);
}

// ----------------------------------------------------------------------------
// Test 22: Nested Slot Forwarding (flatten: true), Fallback Content & Coalesced `slotchange`
// ----------------------------------------------------------------------------
#[test]
fn test_nested_slot_forwarding_flatten_and_coalesced_slotchange() {
    let mut tree = DomTree::new();
    let mut engine = SlotAssignmentEngine::new();

    // Outer host wraps inner host; outer `<slot>` is slotted into inner `<slot>`!
    let outer_host = tree.create_element("outer-box");
    tree.append_child(tree.root_id(), outer_host).unwrap();
    let outer_light_item = tree.create_element("em");
    tree.append_child(outer_host, outer_light_item).unwrap();

    engine
        .attach_shadow(&mut tree, outer_host, ShadowRootConfig::open_named())
        .unwrap();
    let inner_host = tree.create_element("inner-box");
    engine.append_shadow_child(&mut tree, outer_host, inner_host).unwrap();
    let outer_slot = tree.create_element("slot");
    tree.append_child(inner_host, outer_slot).unwrap();

    // Inner host shadow tree has `<slot>` with fallback `<b>default</b>`
    engine
        .attach_shadow(&mut tree, inner_host, ShadowRootConfig::open_named())
        .unwrap();
    let inner_slot = tree.create_element("slot");
    let fallback = tree.create_element("b");
    tree.append_child(inner_slot, fallback).unwrap();
    engine.append_shadow_child(&mut tree, inner_host, inner_slot).unwrap();

    // Non-flattened: inner_slot sees [outer_slot]
    assert_eq!(engine.assigned_nodes(&tree, inner_slot, false), vec![outer_slot]);
    // Flattened: inner_slot recursively resolves outer_slot -> [outer_light_item]!
    assert_eq!(
        engine.assigned_nodes(&tree, inner_slot, true),
        vec![outer_light_item]
    );

    // Unassigned slot with fallback returns fallback when flatten == true
    let empty_host = tree.create_element("div");
    tree.append_child(tree.root_id(), empty_host).unwrap();
    engine
        .attach_shadow(&mut tree, empty_host, ShadowRootConfig::closed_named())
        .unwrap();
    let fb_slot = tree.create_element("slot");
    let fb_child = tree.create_element("span");
    tree.append_child(fb_slot, fb_child).unwrap();
    engine.append_shadow_child(&mut tree, empty_host, fb_slot).unwrap();
    assert!(engine.assigned_nodes(&tree, fb_slot, false).is_empty());
    assert_eq!(engine.assigned_nodes(&tree, fb_slot, true), vec![fb_child]);

    // Closed shadow root hides assignedSlot on light children
    let hidden_light = tree.create_element("p");
    tree.append_child(empty_host, hidden_light).unwrap();
    engine.notify_host_light_dom_mutated(&tree, empty_host);
    assert_eq!(engine.assigned_slot(&tree, hidden_light), None);

    // Drain previous events, then mutate outer_host multiple times and verify `slotchange` coalescing!
    let _ = engine.flush_slotchange_events(&tree);
    let extra1 = tree.create_element("i");
    let extra2 = tree.create_element("u");
    tree.append_child(outer_host, extra1).unwrap();
    engine.notify_host_light_dom_mutated(&tree, outer_host);
    tree.append_child(outer_host, extra2).unwrap();
    engine.notify_host_light_dom_mutated(&tree, outer_host);

    let events = engine.flush_slotchange_events(&tree);
    assert_eq!(events.len(), 1, "multiple mutations to outer_slot must coalesce to 1 slotchange");
    assert_eq!(events[0].slot, outer_slot);
    assert_eq!(events[0].assigned_nodes, vec![outer_light_item, extra1, extra2]);
    assert!(!engine.has_pending_slotchanges());
}

// ----------------------------------------------------------------------------
// Test 23: Stress Test — 5,000 Form Controls Validation & Multipart Serialization
// ----------------------------------------------------------------------------
#[test]
fn test_stress_5000_controls_validation_and_multipart_roundtrip() {
    let mut html = String::with_capacity(512 * 1024);
    html.push_str("<form id=\"mega\" action=\"/bulk\" method=\"post\" enctype=\"multipart/form-data\">");
    for i in 0..5000 {
        if i % 100 == 0 {
            // 50 invalid required controls
            html.push_str(&format!(
                "<input type=\"email\" name=\"f_{i}\" required value=\"bad_email_{i}\">"
            ));
        } else if i % 10 == 0 {
            html.push_str(&format!(
                "<input type=\"number\" name=\"f_{i}\" min=\"0\" max=\"10000\" step=\"0.5\" value=\"{}.5\">",
                i % 500
            ));
        } else {
            html.push_str(&format!(
                "<input type=\"text\" name=\"f_{i}\" pattern=\"[a-z0-9_]+\" value=\"val_{i}\">"
            ));
        }
    }
    html.push_str("</form>");

    let start = Instant::now();
    let tree = parse_html(&html);
    let form_id = find_first_by_tag(&tree, "form").unwrap();
    let mut validator = FormValidator::new();
    let internals = HashMap::new();

    let val_res = validator.validate_form(&tree, form_id, &internals, true);
    assert_eq!(val_res.total_validated, 5000);
    assert!(!val_res.valid);
    assert_eq!(val_res.invalid_controls.len(), 50);

    let ds = FormDataSet::construct_entry_list(
        &tree,
        form_id,
        SubmitterInfo::default(),
        &internals,
        Some(&ControlRuntimeOverrides::default()),
    );
    assert_eq!(ds.len(), 5000);

    let (ct, body) = ds.to_multipart_form_data();
    let parsed = FormDataSet::from_multipart_form_data(&ct, &body).unwrap();
    assert_eq!(parsed.len(), 5000);
    assert_eq!(parsed.get("f_4999"), Some(&FormEntryValue::Text("val_4999".into())));

    let elapsed = start.elapsed();
    assert!(
        elapsed.as_secs_f64() < 10.0,
        "5,000-control validation + multipart roundtrip took {:?}",
        elapsed
    );
}
