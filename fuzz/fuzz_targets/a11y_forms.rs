#![no_main]
use libfuzzer_sys::fuzz_target;

// Accessibility and forms on page input. Byte 0 picks: the accessibility tree, names and
// form validation of a parsed page; the form value parsers (dates, times, email, URL,
// colour); or an `<input pattern>` matched against a value (pattern, NUL, value).
fuzz_target!(|data: &[u8]| {
    use nirvana_a11y::aria::compute_accessible_name;
    use nirvana_a11y::forms;
    use nirvana_a11y::tree::AxTree;
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    if text.len() > 16_384 {
        return;
    }
    match pick % 3 {
        0 => {
            let (dom, _) = nirvana_html::parse_html_with_limit(text, 2_000);
            let tree = AxTree::from_dom(&dom, None);
            let _ = tree.build_tab_order();
            for node in dom.nodes().take(300) {
                let _ = compute_accessible_name(&dom, node);
                if dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
                    let _ = forms::validate_form(&dom, node);
                    let entries = forms::collect_form_entries(&dom, node, None);
                    let _ = forms::encode_url_encoded(&entries);
                }
            }
        }
        1 => {
            let _ = forms::is_valid_email(text);
            let _ = forms::is_valid_url(text);
            let _ = forms::is_valid_color(text);
            let _ = forms::parse_html_date(text);
            let _ = forms::parse_html_month(text);
            let _ = forms::parse_html_week(text);
            let _ = forms::parse_html_time(text);
            let _ = forms::parse_html_datetime_local(text);
        }
        _ => {
            let (pattern, value) = text.split_once('\0').unwrap_or((text, "abc"));
            let _ = forms::matches_html_pattern(pattern, value);
        }
    }
});
