use nirvana_css::parser::parse_css;
use nirvana_dom::DomTree;
use nirvana_style::matcher::matches_selector;

#[test]
fn test_selector_matching_tag_class_id() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let btn = tree.create_element("button");
    tree.set_attribute(btn, "class", "btn primary").unwrap();
    tree.set_attribute(btn, "id", "submit-btn").unwrap();
    tree.append_child(root, btn).unwrap();

    let css = "button { } .btn { } .primary { } #submit-btn { } .btn.primary { } div { } .secondary { }";
    let stylesheet = parse_css(css);

    // button matches
    assert!(matches_selector(btn, &stylesheet.rules[0].selectors[0], &tree));
    // .btn matches
    assert!(matches_selector(btn, &stylesheet.rules[1].selectors[0], &tree));
    // .primary matches
    assert!(matches_selector(btn, &stylesheet.rules[2].selectors[0], &tree));
    // #submit-btn matches
    assert!(matches_selector(btn, &stylesheet.rules[3].selectors[0], &tree));
    // .btn.primary matches compound
    assert!(matches_selector(btn, &stylesheet.rules[4].selectors[0], &tree));
    // div does not match button
    assert!(!matches_selector(btn, &stylesheet.rules[5].selectors[0], &tree));
    // .secondary does not match
    assert!(!matches_selector(btn, &stylesheet.rules[6].selectors[0], &tree));
}

#[test]
fn test_universal_selector_matching() {
    use nirvana_css::ast::{Selector, SimpleSelector};

    let mut tree = DomTree::new();
    let root = tree.root_id();
    let div = tree.create_element("div");
    tree.append_child(root, div).unwrap();
    let text = tree.create_text("hello");
    tree.append_child(div, text).unwrap();

    let universal = Selector::new(vec![SimpleSelector::Universal]);

    // Matches element
    assert!(matches_selector(div, &universal, &tree));
    // Does not match text node
    assert!(!matches_selector(text, &universal, &tree));
}

#[test]
fn test_combinators_attribute_and_pseudo_matching() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let card = tree.create_element("div");
    tree.set_attribute(card, "class", "card").unwrap();
    let hidden_inp = tree.create_element("input");
    tree.set_attribute(hidden_inp, "type", "hidden").unwrap();
    let link = tree.create_element("a");
    tree.set_attribute(link, "href", "https://nirvana.local").unwrap();

    tree.append_child(root, card).unwrap();
    tree.append_child(card, hidden_inp).unwrap();
    tree.append_child(card, link).unwrap();

    let css = r#"
        div.card > a { }
        div.card input[type="hidden"] { }
        a:link { }
        a:hover { }
    "#;
    let sheet = parse_css(css);

    assert!(matches_selector(link, &sheet.rules[0].selectors[0], &tree));
    assert!(matches_selector(hidden_inp, &sheet.rules[1].selectors[0], &tree));
    assert!(matches_selector(link, &sheet.rules[2].selectors[0], &tree));
    assert!(!matches_selector(link, &sheet.rules[3].selectors[0], &tree));
}

#[test]
fn test_defined_and_not_defined_selectors() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let html = tree.create_element("html");
    let div = tree.create_element("div");
    let widget = tree.create_element("x-widget");
    let svg_el = tree.create_element_ns("custom-svg", nirvana_dom::Namespace::Svg);
    tree.append_child(root, html).unwrap();
    tree.append_child(html, div).unwrap();
    tree.append_child(div, widget).unwrap();
    tree.append_child(div, svg_el).unwrap();

    let sheet = parse_css(":defined { } :not(:defined) { visibility: hidden; } :host { display: block; } :host(.open) { opacity: 1; }");
    let sel_defined = &sheet.rules[0].selectors[0];
    let sel_not_defined = &sheet.rules[1].selectors[0];
    let sel_host = &sheet.rules[2].selectors[0];
    let sel_host_open = &sheet.rules[3].selectors[0];

    // Built-in elements (no '-') are always :defined
    assert!(matches_selector(html, sel_defined, &tree));
    assert!(!matches_selector(html, sel_not_defined, &tree));
    assert!(matches_selector(div, sel_defined, &tree));
    assert!(!matches_selector(div, sel_not_defined, &tree));
    // Non-HTML namespace elements are also :defined
    assert!(matches_selector(svg_el, sel_defined, &tree));

    // Unregistered autonomous custom element is NOT :defined -> matches :not(:defined)
    assert!(!matches_selector(widget, sel_defined, &tree));
    assert!(matches_selector(widget, sel_not_defined, &tree));

    // Defining the custom element flips :defined -> true and :not(:defined) -> false
    tree.define_custom_element("x-widget");
    assert!(matches_selector(widget, sel_defined, &tree));
    assert!(!matches_selector(widget, sel_not_defined, &tree));

    // :host and :host(.open)
    assert!(!matches_selector(widget, sel_host, &tree));
    tree.mark_shadow_host(widget);
    assert!(matches_selector(widget, sel_host, &tree));
    assert!(!matches_selector(widget, sel_host_open, &tree));
    tree.set_attribute(widget, "class", "open").unwrap();
    assert!(matches_selector(widget, sel_host_open, &tree));
}
