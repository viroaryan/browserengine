//! `@container` preludes, container query units and `vmin` / `vmax` in the CSS parser.

use nirvana_css::ast::PropertyValue;
use nirvana_css::calc::CalcContext;
use nirvana_css::container_query::{
    parse_container_query_list, CmpOp, ContainerCondition, ContainerType, QueryContainerContext, SizeFeature,
};
use nirvana_css::parse_css;

fn container(width: f32, height: f32, kind: ContainerType, names: &[&str]) -> QueryContainerContext {
    QueryContainerContext {
        names: names.iter().map(|n| n.to_string()).collect(),
        container_type: kind,
        width,
        height,
        inline_size: width,
        block_size: height,
        font_size: 16.0,
        ..Default::default()
    }
}

#[test]
fn rules_keep_their_container_preludes_outermost_first() {
    let sheet = parse_css(
        ".a { color: red }
         @container card (width >= 30em) { .b { color: blue } }
         @container (min-width: 400px) { @container (max-width: 800px) { .c { color: green } } }
         .d { @container x (inline-size > 100px) { color: green } }",
    );
    let find = |sel: &str| {
        sheet
            .rules
            .iter()
            .find(|r| format!("{:?}", r.selectors).contains(sel))
            .unwrap_or_else(|| panic!("rule {sel}"))
    };
    assert!(find("\"a\"").container.is_none());
    let b = find("\"b\"").container.clone().expect("in @container");
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].0[0].name.as_deref(), Some("card"));
    assert_eq!(
        b[0].0[0].condition,
        ContainerCondition::SizeCmp { feature: SizeFeature::Width, op: CmpOp::Ge, value: 30.0, unit: "em".into() }
    );
    assert_eq!(find("\"c\"").container.as_ref().map(|c| c.len()), Some(2), "nested rules keep both levels");
    let d = find("\"d\"").container.clone().expect("nested in a style rule");
    assert_eq!(d[0].0[0].name.as_deref(), Some("x"));
}

#[test]
fn an_invalid_prelude_drops_the_block() {
    let sheet = parse_css("@container card { .x { color: red } } .y { color: blue }");
    assert!(sheet.rules.iter().all(|r| !format!("{:?}", r.selectors).contains("\"x\"")));
    assert!(sheet.rules.iter().any(|r| format!("{:?}", r.selectors).contains("\"y\"")));
}

#[test]
fn a_comma_list_holds_when_any_query_holds() {
    let list = parse_container_query_list("(width < 75px), card (width > 150px)").expect("parses");
    assert_eq!(list.0.len(), 2);
    assert_eq!(list.0[1].name.as_deref(), Some("card"));
    let plain = container(100.0, 0.0, ContainerType::InlineSize, &[]);
    let card = container(200.0, 0.0, ContainerType::InlineSize, &["card"]);
    assert!(!list.evaluate_against_ancestors(std::slice::from_ref(&plain)));
    assert!(list.evaluate_against_ancestors(&[plain, card]), "the second query finds `card` further up");
    assert!(list.evaluate_against_ancestors(&[container(50.0, 0.0, ContainerType::InlineSize, &[])]));
}

#[test]
fn range_syntax_with_two_comparisons() {
    let list = parse_container_query_list("(75px <= width <= 150px)").expect("parses");
    let at = |w: f32| list.evaluate_against_ancestors(&[container(w, 0.0, ContainerType::InlineSize, &[])]);
    assert!(!at(74.0));
    assert!(at(75.0));
    assert!(at(150.0));
    assert!(!at(151.0));
}

#[test]
fn height_queries_need_a_size_container() {
    let list = parse_container_query_list("(height > 10px)").expect("parses");
    assert!(!list.evaluate_against_ancestors(&[container(500.0, 500.0, ContainerType::InlineSize, &[])]));
    assert!(list.evaluate_against_ancestors(&[container(500.0, 500.0, ContainerType::Size, &[])]));
}

fn single_value(css: &str, prop: &str) -> PropertyValue {
    let sheet = parse_css(css);
    sheet.rules[0].get_property(prop).cloned().unwrap_or_else(|| panic!("{prop} in {css}"))
}

fn eval(v: &PropertyValue, container: [f32; 4]) -> f32 {
    let PropertyValue::Calc(node) = v else { panic!("symbolic value expected, got {v:?}") };
    let mut cx = CalcContext::new(16.0, 16.0, 800.0, 600.0, 0.0);
    cx.container = container;
    node.eval(&cx)
}

#[test]
fn container_units_stay_symbolic_until_styling() {
    let v = single_value(".a { width: 50cqi }", "width");
    assert!(v.uses_container_units());
    assert_eq!(eval(&v, [400.0, 300.0, 400.0, 300.0]), 200.0);
    for (unit, expected) in [("cqw", 40.0), ("cqh", 30.0), ("cqb", 30.0), ("cqmin", 30.0), ("cqmax", 40.0)] {
        let v = single_value(&format!(".a {{ width: 10{unit} }}"), "width");
        assert_eq!(eval(&v, [400.0, 300.0, 400.0, 300.0]), expected, "{unit}");
    }
}

#[test]
fn container_units_mix_with_other_units_in_calc() {
    let v = single_value(".a { width: calc(50cqi + 10px) }", "width");
    assert!(v.uses_container_units());
    assert_eq!(eval(&v, [300.0, 0.0, 300.0, 0.0]), 160.0);
    let PropertyValue::Calc(node) = &v else { unreachable!() };
    assert!(!node.is_absolute());
    assert!(node.to_css().contains("cqi"), "serializes the unit back: {}", node.to_css());
}

#[test]
fn vmin_and_vmax_are_not_vw() {
    let min = single_value(".a { width: 10vmin }", "width");
    let max = single_value(".a { width: 10vmax }", "width");
    assert_eq!(eval(&min, [0.0; 4]), 60.0, "10% of the 600px side");
    assert_eq!(eval(&max, [0.0; 4]), 80.0, "10% of the 800px side");
    assert!(!min.uses_container_units());
}

#[test]
fn plain_units_still_fold_to_simple_values() {
    assert_eq!(single_value(".a { width: calc(10px + 5px) }", "width"), PropertyValue::Px(15.0));
    assert_eq!(single_value(".a { width: 5vw }", "width"), PropertyValue::Vw(5.0));
}

#[test]
fn container_units_in_raw_values_are_detected() {
    assert!(PropertyValue::Keyword("10cqi 0".into()).uses_container_units());
    assert!(PropertyValue::Keyword("calc(1.5CQMAX - 2px)".into()).uses_container_units());
    assert!(!PropertyValue::Keyword("cqi-thing".into()).uses_container_units(), "not a length");
    assert!(!PropertyValue::Keyword("10px".into()).uses_container_units());
}

#[test]
fn rules_report_whether_they_depend_on_containers() {
    let sheet = parse_css(".a { width: 10px } .b { padding: 2cqw } @container (width > 1px) { .c { color: red } }");
    let deps: Vec<bool> = sheet.rules.iter().map(|r| r.depends_on_containers()).collect();
    assert_eq!(deps, vec![false, true, true]);
}

#[test]
fn container_units_in_gradients_resolve_against_the_container() {
    let v = single_value(".a { background-image: linear-gradient(green 5cqw, blue 10cqh) }", "background-image");
    let mut g = match v {
        PropertyValue::Gradient(g) => g,
        PropertyValue::ImageLayers(layers) => match layers.into_iter().next() {
            Some(PropertyValue::Gradient(g)) => g,
            other => panic!("gradient expected, got {other:?}"),
        },
        other => panic!("gradient expected, got {other:?}"),
    };
    assert!(g.uses_container_units());
    g.resolve_lengths_in(16.0, 16.0, 8.0, 6.0, [400.0, 300.0, 400.0, 300.0]);
    let px: Vec<f32> = g.stops.iter().filter_map(|s| s.position.map(|p| p.to_px(0.0))).collect();
    assert_eq!(px, vec![20.0, 30.0]);
}

#[test]
fn a_prelude_starting_with_a_multibyte_character_does_not_panic() {
    // The case-insensitive prefix checks sliced `s[..len]` by bytes, which panicked
    // when byte `len` fell inside a character (here U+1CDE, three bytes, at byte 5).
    for prelude in ["(wid\u{1cde}th > 1px)", "n\u{1cde}t (width > 1px)", "sty\u{1cde}le(--x: 1)", "\u{1cde}"] {
        let _ = parse_container_query_list(prelude);
    }
    let css = "@container (wid\u{1cde}th > 1px) { a { color: red } }";
    let _ = parse_css(css);
}
