use nirvana_css::ast::PropertyValue;
use nirvana_css::parser::parse_css;
use nirvana_style::compute::{PseudoKind, compute_styles};

fn dom_with(html: &str) -> nirvana_dom::DomTree {
    nirvana_html::parse_html(html)
}

#[test]
fn pseudo_before_style_is_computed_from_class_rule() {
    let dom = dom_with(r#"<html><body><div class="tag">Label</div></body></html>"#);
    let sheet = parse_css(r#".tag::before { content: "X"; color: #ff0000 }"#);
    let tree = compute_styles(&dom, &[&sheet]);
    let tag = dom
        .nodes()
        .find(|&id| dom.get_attribute(id, "class") == Some("tag"))
        .expect("tag element");
    let selector = &sheet.rules[0].selectors[0];
    assert!(
        nirvana_style::matcher::selector_has_pseudo_element(selector),
        "selector should carry a pseudo element"
    );
    assert!(
        nirvana_style::matcher::matches_selector_ignoring_pseudo_elements(tag, selector, &dom),
        "host element should match ignoring the pseudo element"
    );
    let style = tree.pseudo_style(tag, PseudoKind::Before).expect("pseudo style");
    assert_eq!(
        style.content,
        nirvana_style::values::ContentKind::Text("X".to_string())
    );
    assert_eq!(style.color, nirvana_core::color::Rgba::rgb(255, 0, 0));
}

#[test]
fn content_property_parses_strings_and_attrs() {
    let sheet = parse_css(r#"a::after { content: attr(href) }"#);
    let rule = &sheet.rules[0];
    assert!(matches!(
        rule.declarations[0].value,
        PropertyValue::Keyword(ref k) if k == "attr(href)"
    ));
}
