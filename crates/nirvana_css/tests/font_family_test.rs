use nirvana_css::ast::PropertyValue;
use nirvana_css::parse_css;

fn families(css: &str) -> Vec<String> {
    let sheet = parse_css(css);
    for rule in &sheet.rules {
        for d in &rule.declarations {
            if d.name == "font-family"
                && let PropertyValue::FontFamily(f) = &d.value
            {
                return f.clone();
            }
        }
    }
    Vec::new()
}

#[test]
fn unquoted_multi_word_family_is_one_name() {
    assert_eq!(
        families("h2{font-family:BBC Reith Serif,BBCReithSerif-fallback,serif}"),
        ["BBC Reith Serif", "BBCReithSerif-fallback", "serif"]
    );
    assert_eq!(families("p{font-family:\"Noto Sans\", Liberation Sans, sans-serif}"), ["Noto Sans", "Liberation Sans", "sans-serif"]);
}

#[test]
fn font_shorthand_family_starts_after_size() {
    assert_eq!(families("p{font:italic bold 15px/1.45 Open Sans, system-ui, sans-serif}"), ["Open Sans", "system-ui", "sans-serif"]);
    assert_eq!(families("p{font:16px Georgia}"), ["Georgia"]);
}
