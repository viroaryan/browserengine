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

/// A `font` shorthand holding a `var()` is kept whole: the cascade substitutes the
/// variable and then splits it, so the style reset, size and line height still apply
/// (checked after the cascade in `nirvana_style/tests/var_shorthand_test.rs`).
#[test]
fn font_shorthand_with_var_family_stays_whole_for_the_cascade() {
    let sheet = parse_css("cite{font:400 .6rem/.9rem var(--main-font)}");
    let rule = &sheet.rules[0];
    assert!(
        matches!(rule.get_property("font"), Some(PropertyValue::Keyword(k)) if k.contains("var(--main-font)")),
        "{:?}",
        rule.get_property("font")
    );
    assert_eq!(rule.get_property("font-size"), None, "split only after substitution");
}

#[test]
fn container_rules_wait_for_style_matching_and_supports_not_is_skipped() {
    use nirvana_css::parser::parse_css_for_viewport;
    let css = "@container card (min-width: 300px) { .a { color: red } }\
               @container (inline-size > 600px) { .b { color: red } }\
               @container style(--dark: 1) { .c { color: red } }\
               @supports (display: grid) { .d { color: red } }\
               @supports not (display: grid) { .e { color: red } }\
               .f { @container (width < 500px) { color: red } }";
    let sheet = parse_css_for_viewport(css, 412.0, 900.0);
    let rule = |cls: &str| {
        sheet
            .rules
            .iter()
            .find(|r| r.selectors.iter().any(|s| format!("{s:?}").contains(&format!("\"{cls}\""))))
    };
    // Size queries are not settled against the viewport: the rules are kept with their
    // prelude and matched per element against its container at style time.
    for cls in ["a", "b", "c", "f"] {
        let r = rule(cls).unwrap_or_else(|| panic!(".{cls} kept"));
        assert!(r.container.is_some(), ".{cls} keeps its @container condition");
    }
    assert_eq!(rule("a").unwrap().container.as_ref().unwrap()[0].0[0].name.as_deref(), Some("card"));
    assert!(rule("d").is_some_and(|r| r.container.is_none()));
    assert!(rule("e").is_none());
}

#[test]
fn parses_flex_zero_shorthand_multi_token_vars_and_grid_features() {
    let css = r#"
        .flex0 { flex: 0 1 auto; }
        .flex00 { flex: 0 0 120px; }
        .grid2 { display: grid; grid-template-columns: repeat(2, 1fr 2fr); grid-gap: 12px; }
        .vars { --shadow: 0 2px 6px rgba(0, 0, 0, 0.2); --rgb: 10, 20, 30; }
        .grad { background-image: linear-gradient(to right, rgba(255, 0, 0, 0.5), rgba(0, 0, 255, 1)); }
    "#;
    let sheet = parse_css(css);
    let r_flex0 = &sheet.rules[0];
    assert_eq!(r_flex0.get_property("flex-grow"), Some(&PropertyValue::Number(0.0)));
    assert_eq!(r_flex0.get_property("flex-shrink"), Some(&PropertyValue::Number(1.0)));
    assert_eq!(r_flex0.get_property("flex-basis"), Some(&PropertyValue::Auto));

    let r_flex00 = &sheet.rules[1];
    assert_eq!(r_flex00.get_property("flex-grow"), Some(&PropertyValue::Number(0.0)));
    assert_eq!(r_flex00.get_property("flex-shrink"), Some(&PropertyValue::Number(0.0)));
    assert_eq!(r_flex00.get_property("flex-basis"), Some(&PropertyValue::Px(120.0)));

    let r_grid2 = &sheet.rules[2];
    assert_eq!(
        r_grid2.get_property("grid-template-columns"),
        Some(&PropertyValue::GridTracks(vec![
            nirvana_css::ast::GridTrackDef::Fr(1.0),
            nirvana_css::ast::GridTrackDef::Fr(2.0),
            nirvana_css::ast::GridTrackDef::Fr(1.0),
            nirvana_css::ast::GridTrackDef::Fr(2.0),
        ]))
    );
    assert_eq!(r_grid2.get_property("gap"), Some(&PropertyValue::Px(12.0)));

    let r_vars = &sheet.rules[3];
    assert!(matches!(
        r_vars.get_property("--shadow"),
        Some(PropertyValue::Keyword(k)) if k.contains("rgba(0, 0, 0, 0.2)")
    ));
    assert!(matches!(
        r_vars.get_property("--rgb"),
        Some(PropertyValue::Keyword(k)) if k == "10, 20, 30"
    ));

    let r_grad = &sheet.rules[4];
    assert!(matches!(r_grad.get_property("background-image"), Some(PropertyValue::Gradient(_))));
}

#[test]
fn unquoted_url_keeps_slashes_and_colons() {
    use nirvana_css::ast::PropertyValue;
    let cases = [
        (".a{mask-image:url(/static/ssr/search.svg)}", "/static/ssr/search.svg"),
        (".a{background-image:url( https://x.org/a.png?x=1 )}", "https://x.org/a.png?x=1"),
        (".a{mask:url(/i/a.svg) no-repeat center/contain}", "/i/a.svg"),
        (".a{background-image:url('q.png')}", "q.png"),
        (r".a{background-image:url(a\)b.png)}", "a)b.png"),
    ];
    for (css, want) in cases {
        let sheet = nirvana_css::parser::parse_css(css);
        let rule = sheet.rules.first().expect(css);
        let got = format!("{rule:?}");
        assert!(
            got.contains(&format!("{:?}", PropertyValue::ImageUrl(want.to_string()))),
            "{css} -> {got}"
        );
    }
}

#[test]
fn font_face_unicode_range_is_parsed() {
    let sheet = nirvana_css::parser::parse_css(
        "@font-face{font-family:Inter;src:url(cyr.woff2) format('woff2');unicode-range:U+0460-052F, U+1C80-1C88, U+20B4}\
         @font-face{font-family:Inter;src:url(lat.woff2);unicode-range:U+0000-00FF,U+0131,U+4??}\
         .unicode-range{color:blue}\
         u+b{color:red}",
    );
    assert_eq!(sheet.font_faces.len(), 2);
    assert_eq!(sheet.font_faces[0].unicode_ranges, vec![(0x460, 0x52F), (0x1C80, 0x1C88), (0x20B4, 0x20B4)]);
    assert!(!sheet.font_faces[0].covers('a' as u32));
    assert!(sheet.font_faces[1].covers('a' as u32));
    assert!(sheet.font_faces[1].covers(0x4AB));
    assert_eq!(sheet.font_faces[1].src_urls, vec!["lat.woff2".to_string()]);
    // Neither a `.unicode-range` selector nor a `u+b` selector keeps unicode-range state stuck on.
    assert_eq!(sheet.rules.len(), 2);
}

#[test]
fn background_shorthand_reads_tokens_after_the_size() {
    let sheet = parse_css("a { background: url(x.png) center / cover no-repeat; }");
    let rule = &sheet.rules[0];
    let kw = |p: &str| match rule.get_property(p) {
        Some(PropertyValue::Keyword(k)) => k.clone(),
        other => panic!("{p}: {other:?}"),
    };
    assert_eq!(kw("background-size"), "cover");
    assert_eq!(kw("background-repeat"), "no-repeat");
    let sheet = parse_css("a { background: url(x.png) 0 0 / 10px 20px repeat-x fixed; }");
    let rule = &sheet.rules[0];
    let kw = |p: &str| match rule.get_property(p) {
        Some(PropertyValue::Keyword(k)) => k.clone(),
        other => panic!("{p}: {other:?}"),
    };
    assert_eq!(kw("background-size"), "10px 20px");
    assert_eq!(kw("background-repeat"), "repeat-x");
    assert_eq!(kw("background-attachment"), "fixed");
}

#[test]
fn mask_shorthand_sets_mode_composite_and_boxes() {
    let sheet = parse_css("a { mask: linear-gradient(black, black) luminance subtract content-box no-clip; }");
    let rule = &sheet.rules[0];
    let kw = |p: &str| match rule.get_property(p) {
        Some(PropertyValue::Keyword(k)) => k.clone(),
        other => panic!("{p}: {other:?}"),
    };
    assert_eq!(kw("mask-mode"), "luminance");
    assert_eq!(kw("mask-composite"), "subtract");
    assert_eq!(kw("mask-origin"), "content-box");
    assert_eq!(kw("mask-clip"), "no-clip");
    assert!(matches!(rule.get_property("mask-image"), Some(PropertyValue::ImageLayers(l)) if l.len() == 1));
}
