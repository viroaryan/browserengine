use nirvana_core::color::Rgba;
use nirvana_css::ast::{PropertyValue, SimpleSelector, Specificity};
use nirvana_css::parser::parse_css;

#[test]
fn test_parse_ruleset_and_specificity() {
    let css = r#"
        div.container#main {
            color: #ff0000;
            background-color: #00ff00;
            margin: 10px;
            display: block;
        }
    "#;
    let stylesheet = parse_css(css);
    assert_eq!(stylesheet.rules.len(), 1);

    let rule = &stylesheet.rules[0];
    let selector = &rule.selectors[0];
    assert_eq!(selector.simple_selectors.len(), 3);
    assert!(selector.simple_selectors.contains(&SimpleSelector::Tag("div".into())));
    assert!(selector.simple_selectors.contains(&SimpleSelector::Class("container".into())));
    assert!(selector.simple_selectors.contains(&SimpleSelector::Id("main".into())));

    // Specificity: 1 ID, 1 Class, 1 Tag -> (1, 1, 1)
    assert_eq!(selector.specificity(), Specificity::new(1, 1, 1));

    assert_eq!(rule.get_property("color"), Some(&PropertyValue::Color(Rgba::new(255, 0, 0, 255))));
    assert_eq!(rule.get_property("display"), Some(&PropertyValue::Keyword("block".into())));
    assert_eq!(rule.get_property("margin-top"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("margin-right"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("margin-bottom"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("margin-left"), Some(&PropertyValue::Px(10.0)));
}

#[test]
fn test_parse_multiple_selectors_and_shorthand_margins() {
    let css = "h1, h2 { margin: 10px 20px; }";
    let stylesheet = parse_css(css);
    assert_eq!(stylesheet.rules.len(), 1);

    let rule = &stylesheet.rules[0];
    assert_eq!(rule.selectors.len(), 2);
    assert_eq!(rule.selectors[0].specificity(), Specificity::new(0, 0, 1));
    assert_eq!(rule.selectors[1].specificity(), Specificity::new(0, 0, 1));

    // Shorthand margin: 10px 20px -> top/bottom: 10px, left/right: 20px
    assert_eq!(rule.get_property("margin-top"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("margin-bottom"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("margin-left"), Some(&PropertyValue::Px(20.0)));
    assert_eq!(rule.get_property("margin-right"), Some(&PropertyValue::Px(20.0)));
}

#[test]
fn test_parse_auto_and_shorthand_padding() {
    let css = "div { margin: 0 auto; padding: 5px 10px 15px 20px; }";
    let stylesheet = parse_css(css);
    let rule = &stylesheet.rules[0];

    assert_eq!(rule.get_property("margin-top"), Some(&PropertyValue::Px(0.0)));
    assert_eq!(rule.get_property("margin-bottom"), Some(&PropertyValue::Px(0.0)));
    assert_eq!(rule.get_property("margin-left"), Some(&PropertyValue::Auto));
    assert_eq!(rule.get_property("margin-right"), Some(&PropertyValue::Auto));

    assert_eq!(rule.get_property("padding-top"), Some(&PropertyValue::Px(5.0)));
    assert_eq!(rule.get_property("padding-right"), Some(&PropertyValue::Px(10.0)));
    assert_eq!(rule.get_property("padding-bottom"), Some(&PropertyValue::Px(15.0)));
    assert_eq!(rule.get_property("padding-left"), Some(&PropertyValue::Px(20.0)));
}

#[test]
fn test_specificity_ordering() {
    let id_spec = Specificity::new(1, 0, 0);
    let class_spec = Specificity::new(0, 2, 0);
    let tag_spec = Specificity::new(0, 0, 5);

    assert!(id_spec > class_spec);
    assert!(class_spec > tag_spec);
    assert!(Specificity::new(0, 1, 1) > Specificity::new(0, 1, 0));
}

#[test]
fn test_universal_selector_parsing() {
    let css = "* { color: #ff0000; }";
    let stylesheet = parse_css(css);
    assert_eq!(stylesheet.rules.len(), 1);

    let rule = &stylesheet.rules[0];
    assert_eq!(rule.selectors.len(), 1);
    assert_eq!(rule.selectors[0].simple_selectors, vec![SimpleSelector::Universal]);
    assert_eq!(rule.selectors[0].specificity(), Specificity::new(0, 0, 0));
    assert_eq!(rule.get_property("color"), Some(&PropertyValue::Color(Rgba::new(255, 0, 0, 255))));
}

#[test]
fn test_parse_inline_declarations() {
    use nirvana_css::parser::parse_inline_declarations;
    let decls = parse_inline_declarations("color: #00ff00; margin: 15px;");
    assert!(decls.iter().any(|d| d.name == "color" && d.value == PropertyValue::Color(Rgba::new(0, 255, 0, 255))));
    assert!(decls.iter().any(|d| d.name == "margin-top" && d.value == PropertyValue::Px(15.0)));
}

#[test]
fn test_unitless_zero_vs_nonzero_length() {
    let css = "div { margin-top: 0; margin-bottom: 20; }";
    let stylesheet = parse_css(css);
    let rule = &stylesheet.rules[0];

    // margin-top: 0 is valid (0px)
    assert_eq!(rule.get_property("margin-top"), Some(&PropertyValue::Px(0.0)));
    // margin-bottom: 20 without unit is invalid in CSS lengths, must be rejected
    assert_eq!(rule.get_property("margin-bottom"), None);
}

#[test]
fn test_combinators_media_rgb_border_and_important() {
    let css = r#"
        @font-face { font-family: "Test"; src: url("test.woff2"); }
        @media screen and (max-width: 600px) {
            div.card > p.title {
                color: rgb(26, 115, 232);
                background: #f8fafc;
                border: 2px solid orange;
                font-size: 1.25em;
                display: block !important;
            }
        }
        @media (min-width: 1024px) {
            .desktop-only { display: block; }
        }
    "#;
    let stylesheet = parse_css(css);
    assert_eq!(stylesheet.rules.len(), 1);
    let rule = &stylesheet.rules[0];
    assert_eq!(rule.selectors[0].ancestors.len(), 1);
    assert_eq!(
        rule.get_property("color"),
        Some(&PropertyValue::Color(Rgba::new(26, 115, 232, 255)))
    );
    assert_eq!(
        rule.get_property("background-color"),
        Some(&PropertyValue::Color(Rgba::new(248, 250, 252, 255)))
    );
    assert_eq!(
        rule.get_property("border-color"),
        Some(&PropertyValue::Color(Rgba::new(255, 165, 0, 255)))
    );
    assert_eq!(rule.get_property("font-size"), Some(&PropertyValue::Em(1.25)));
    assert!(rule.declarations.iter().any(|d| d.name == "display" && d.important));
}

#[test]
fn light_dark_preserves_both_light_and_dark_values() {
    let sheet = parse_css("html{background:light-dark(#eee,#222);color:light-dark(rgb(1,2,3), white)}");
    let rule = &sheet.rules[0];
    assert_eq!(
        rule.get_property("background-color"),
        Some(&PropertyValue::LightDark(
            Box::new(PropertyValue::Color(Rgba::new(0xee, 0xee, 0xee, 255))),
            Box::new(PropertyValue::Color(Rgba::new(0x22, 0x22, 0x22, 255))),
        ))
    );
    assert_eq!(
        rule.get_property("color"),
        Some(&PropertyValue::LightDark(
            Box::new(PropertyValue::Color(Rgba::new(1, 2, 3, 255))),
            Box::new(PropertyValue::Color(Rgba::new(255, 255, 255, 255))),
        ))
    );
}

#[test]
fn font_shorthand_with_var_family_still_resets_style() {
    let sheet = parse_css("cite{font:400 .6rem/.9rem var(--main-font)}");
    let rule = &sheet.rules[0];
    assert_eq!(rule.get_property("font-style"), Some(&PropertyValue::Keyword("normal".into())));
    assert_eq!(rule.get_property("font-size"), Some(&PropertyValue::Rem(0.6)));
    assert_eq!(rule.get_property("line-height"), Some(&PropertyValue::Rem(0.9)));
}

#[test]
fn container_queries_use_the_viewport_and_supports_not_is_skipped() {
    use nirvana_css::parser::parse_css_for_viewport;
    let css = "@container card (min-width: 300px) { .a { color: red } }\
               @container (inline-size > 600px) { .b { color: red } }\
               @container style(--dark: 1) { .c { color: red } }\
               @supports (display: grid) { .d { color: red } }\
               @supports not (display: grid) { .e { color: red } }\
               .f { @container (width < 500px) { color: red } }";
    let sheet = parse_css_for_viewport(css, 412.0, 900.0);
    let names: Vec<String> = sheet
        .rules
        .iter()
        .flat_map(|r| r.selectors.iter().map(|s| format!("{s:?}")))
        .collect();
    let has = |cls: &str| names.iter().any(|n| n.contains(&format!("\"{cls}\"")));
    assert!(has("a"), "{names:?}");
    assert!(!has("b"));
    assert!(!has("c"));
    assert!(has("d"));
    assert!(!has("e"));
    assert!(has("f"));
}
