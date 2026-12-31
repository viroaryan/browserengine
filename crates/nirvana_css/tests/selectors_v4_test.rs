//! Integration tests for W3C Selectors Level 4, `@supports selector(...)`,
//! and CSS Nesting Level 1 `&` rule desugaring.
#![forbid(unsafe_code)]

use nirvana_css::ast::Specificity;
use nirvana_css::selectors_v4::{
    closest_v4, desugar_nested_selector, evaluate_supports_selector, format_desugared_rule_css,
    matches_complex_selector_v4, matching_specificity_v4,
    parse_and_desugar_nested_css, parse_complex_selector_v4, parse_selector_list_v4,
    query_selector_all_v4, to_legacy_selector, AnPlusB, ElementState, ElementView, EvalContext,
    HasUsageSummary, InvalidationFeature, InvalidationMap, SelectorDom, SelectorIndex,
    SupportsCapabilities, SupportsCondition,
};

fn build_sample_dom() -> (SelectorDom, usize, usize, usize, usize, usize, usize, usize) {
    // <html lang="en-US">
    //   <body id="app" class="theme-light">
    //     <article class="card featured" data-role="Hero-Card">
    //       <h2 class="title">Heading</h2>
    //       <p class="lead">Lead</p>
    //       <ul class="items">
    //         <li class="item">1</li>
    //         <li class="item active">2</li>
    //         <li class="item">3</li>
    //         <li class="item active">4</li>
    //         <li class="item active">5</li>
    //       </ul>
    //     </article>
    //     <aside class="sidebar">
    //       <p class="note">Note</p>
    //     </aside>
    //   </body>
    // </html>
    let mut dom = SelectorDom::new();
    let html = dom.add_element(None, "html");
    dom.set_attr(html, "lang", "en-US");

    let body = dom.add_element(Some(html), "body");
    dom.set_id(body, "app").add_class(body, "theme-light");

    let article = dom.add_element(Some(body), "article");
    dom.add_class(article, "card")
        .add_class(article, "featured")
        .set_attr(article, "data-role", "Hero-Card");

    let h2 = dom.add_element(Some(article), "h2");
    dom.add_class(h2, "title").set_text_content(h2, true);

    let p_lead = dom.add_element(Some(article), "p");
    dom.add_class(p_lead, "lead").set_text_content(p_lead, true);

    let ul = dom.add_element(Some(article), "ul");
    dom.add_class(ul, "items");

    let li1 = dom.add_element(Some(ul), "li");
    dom.add_class(li1, "item").set_text_content(li1, true);
    let li2 = dom.add_element(Some(ul), "li");
    dom.add_class(li2, "item")
        .add_class(li2, "active")
        .set_text_content(li2, true);
    let li3 = dom.add_element(Some(ul), "li");
    dom.add_class(li3, "item").set_text_content(li3, true);
    let li4 = dom.add_element(Some(ul), "li");
    dom.add_class(li4, "item")
        .add_class(li4, "active")
        .set_text_content(li4, true);
    let li5 = dom.add_element(Some(ul), "li");
    dom.add_class(li5, "item")
        .add_class(li5, "active")
        .set_text_content(li5, true);

    let aside = dom.add_element(Some(body), "aside");
    dom.add_class(aside, "sidebar");
    let p_note = dom.add_element(Some(aside), "p");
    dom.add_class(p_note, "note").set_text_content(p_note, true);

    (dom, html, body, article, h2, p_lead, ul, aside)
}

#[test]
fn is_where_forgiving_and_specificity() {
    let (dom, _html, _body, article, h2, p_lead, _ul, aside) = build_sample_dom();
    let ctx = EvalContext::default();

    // Forgiving `:is()` drops invalid `:bogus-pseudo` and keeps `#app article` and `.sidebar`
    let sel_is = parse_complex_selector_v4(":is(:bogus-pseudo, #app article, .sidebar)").unwrap();
    assert_eq!(sel_is.specificity(), Specificity::new(1, 0, 1));
    assert!(matches_complex_selector_v4(&dom, article, &sel_is, ctx));
    assert!(matches_complex_selector_v4(&dom, aside, &sel_is, ctx));
    assert!(!matches_complex_selector_v4(&dom, h2, &sel_is, ctx));

    // `:where()` always has specificity (0, 0, 0) even with `#id` arguments
    let sel_where = parse_complex_selector_v4(":where(#app > article, :not-a-real-pseudo, p.lead)").unwrap();
    assert_eq!(sel_where.specificity(), Specificity::new(0, 0, 0));
    assert!(matches_complex_selector_v4(&dom, article, &sel_where, ctx));
    assert!(matches_complex_selector_v4(&dom, p_lead, &sel_where, ctx));
}

#[test]
fn not_complex_selector_list() {
    let (dom, _html, _body, article, _h2, p_lead, _ul, aside) = build_sample_dom();
    let ctx = EvalContext::default();

    // Selectors Level 4 allows complex selectors inside `:not(...)`
    let sel = parse_complex_selector_v4("p:not(aside > p, .missing)").unwrap();
    assert_eq!(sel.specificity(), Specificity::new(0, 1, 1));
    assert!(matches_complex_selector_v4(&dom, p_lead, &sel, ctx));

    let p_note = dom.element_children(aside)[0];
    assert!(!matches_complex_selector_v4(&dom, p_note, &sel, ctx));

    // Complex descendant inside `:not()`
    let sel2 = parse_complex_selector_v4(":not(#app .featured)").unwrap();
    assert!(!matches_complex_selector_v4(&dom, article, &sel2, ctx));
    assert!(matches_complex_selector_v4(&dom, aside, &sel2, ctx));
}

#[test]
fn has_relational_combinators_child_descendant_siblings() {
    let (dom, _html, _body, article, h2, p_lead, ul, aside) = build_sample_dom();
    let ctx = EvalContext::default();

    // Direct child `>`
    let has_child = parse_complex_selector_v4("article:has(> h2.title)").unwrap();
    assert!(matches_complex_selector_v4(&dom, article, &has_child, ctx));
    let has_not_direct = parse_complex_selector_v4("article:has(> li.active)").unwrap();
    assert!(!matches_complex_selector_v4(&dom, article, &has_not_direct, ctx));

    // Descendant ` `
    let has_desc = parse_complex_selector_v4("article:has(li.active)").unwrap();
    assert!(matches_complex_selector_v4(&dom, article, &has_desc, ctx));

    // Chained child + descendant inside `:has(...)`
    let has_chain = parse_complex_selector_v4("article:has(> ul.items > li.active)").unwrap();
    assert!(matches_complex_selector_v4(&dom, article, &has_chain, ctx));

    // Next-sibling `+`
    let has_next = parse_complex_selector_v4("h2:has(+ p.lead)").unwrap();
    assert!(matches_complex_selector_v4(&dom, h2, &has_next, ctx));
    let has_next_wrong = parse_complex_selector_v4("h2:has(+ ul)").unwrap();
    assert!(!matches_complex_selector_v4(&dom, h2, &has_next_wrong, ctx));

    // Subsequent-sibling `~`
    let has_sub = parse_complex_selector_v4("h2:has(~ ul.items)").unwrap();
    assert!(matches_complex_selector_v4(&dom, h2, &has_sub, ctx));

    // Sibling after article
    let article_has_aside = parse_complex_selector_v4("article:has(+ aside.sidebar)").unwrap();
    assert!(matches_complex_selector_v4(&dom, article, &article_has_aside, ctx));
    assert!(!matches_complex_selector_v4(&dom, aside, &article_has_aside, ctx));

    // `:has()` usage summary
    let list = parse_selector_list_v4("h2:has(+ p), article:has(> ul, li.active)").unwrap();
    let summary = HasUsageSummary::analyze_selector_list(&list);
    assert!(summary.uses_next_sibling);
    assert!(summary.uses_child);
    assert!(summary.uses_descendant);
    assert!(!summary.uses_subsequent_sibling);

    let _ = (p_lead, ul);
}

#[test]
fn nth_child_and_nth_last_child_of_selector_filter() {
    let (dom, _html, _body, _article, _h2, _p_lead, ul, _aside) = build_sample_dom();
    let lis = dom.element_children(ul);
    assert_eq!(lis.len(), 5);
    // Active items are at 0-based indices 1, 3, 4 (1-based filtered indices: 1, 2, 3)
    let ctx = EvalContext::default();

    let sel_2nd_active = parse_complex_selector_v4("li:nth-child(2 of .active)").unwrap();
    assert_eq!(sel_2nd_active.specificity(), Specificity::new(0, 2, 1));
    assert!(!matches_complex_selector_v4(&dom, lis[0], &sel_2nd_active, ctx));
    assert!(!matches_complex_selector_v4(&dom, lis[1], &sel_2nd_active, ctx));
    assert!(!matches_complex_selector_v4(&dom, lis[2], &sel_2nd_active, ctx));
    assert!(matches_complex_selector_v4(&dom, lis[3], &sel_2nd_active, ctx));
    assert!(!matches_complex_selector_v4(&dom, lis[4], &sel_2nd_active, ctx));

    // `:nth-child(odd of .active)` -> filtered #1 (lis[1]) and filtered #3 (lis[4])
    let sel_odd_active = parse_complex_selector_v4("li:nth-child(odd of .active)").unwrap();
    assert!(matches_complex_selector_v4(&dom, lis[1], &sel_odd_active, ctx));
    assert!(!matches_complex_selector_v4(&dom, lis[3], &sel_odd_active, ctx));
    assert!(matches_complex_selector_v4(&dom, lis[4], &sel_odd_active, ctx));

    // `:nth-last-child(1 of .active)` -> last active item = lis[4]
    let sel_last_active = parse_complex_selector_v4("li:nth-last-child(1 of .active)").unwrap();
    assert!(!matches_complex_selector_v4(&dom, lis[1], &sel_last_active, ctx));
    assert!(!matches_complex_selector_v4(&dom, lis[3], &sel_last_active, ctx));
    assert!(matches_complex_selector_v4(&dom, lis[4], &sel_last_active, ctx));

    // `:nth-last-child(2 of .active)` -> second-to-last active item = lis[3]
    let sel_2nd_last = parse_complex_selector_v4("li:nth-last-child(2 of .active)").unwrap();
    assert!(matches_complex_selector_v4(&dom, lis[3], &sel_2nd_last, ctx));
}

#[test]
fn supports_selector_feature_queries() {
    let caps = SupportsCapabilities::default();

    assert!(evaluate_supports_selector(":has(> img)", &caps));
    assert!(evaluate_supports_selector(":is(.a, #b)", &caps));
    assert!(evaluate_supports_selector(":where(div > p)", &caps));
    assert!(evaluate_supports_selector("li:nth-child(2n+1 of .active)", &caps));
    assert!(evaluate_supports_selector("div:not(.a, .b > span)", &caps));

    // Unsupported / invalid selectors must evaluate to false
    assert!(!evaluate_supports_selector(":not-a-real-pseudo", &caps));
    assert!(!evaluate_supports_selector(":has(:has(a))", &caps));
    assert!(!evaluate_supports_selector("div >> span", &caps));
    assert!(!evaluate_supports_selector("", &caps));

    // Full boolean `@supports` expressions
    let cond_and = SupportsCondition::parse(
        "selector(:has(> img)) and (display: grid) and not selector(:unknown-future)",
    )
    .unwrap();
    assert!(cond_and.evaluate(&caps));

    let cond_or = SupportsCondition::parse(
        "selector(:unknown-future) or selector(li:nth-child(2 of .x))",
    )
    .unwrap();
    assert!(cond_or.evaluate(&caps));

    let cond_false = SupportsCondition::parse("selector(:has(:has(p)))").unwrap();
    assert!(!cond_false.evaluate(&caps));

    // Disabling `:has()` in capabilities causes `selector(:has(...))` to return false
    let no_has = SupportsCapabilities {
        support_has: false,
        ..Default::default()
    };
    assert!(!evaluate_supports_selector(":has(> img)", &no_has));
}

#[test]
fn css_nesting_level_1_desugaring() {
    // 1. Implicit descendant combinator + explicit `&` + leading combinator
    let parent = parse_selector_list_v4(".card").unwrap();
    assert_eq!(
        desugar_nested_selector(&parent, ".title").unwrap().to_string(),
        ".card .title"
    );
    assert_eq!(
        desugar_nested_selector(&parent, "&.featured").unwrap().to_string(),
        ".card.featured"
    );
    assert_eq!(
        desugar_nested_selector(&parent, "> header").unwrap().to_string(),
        ".card > header"
    );
    assert_eq!(
        desugar_nested_selector(&parent, ".dark &").unwrap().to_string(),
        ".dark .card"
    );

    // 2. Multi-selector parent wraps in `:is(...)` per CSS Nesting Level 1 §2.1
    let multi_parent = parse_selector_list_v4("h1, #hero").unwrap();
    let expanded = desugar_nested_selector(&multi_parent, "& > span").unwrap();
    assert_eq!(expanded.to_string(), ":is(h1, #hero) > span");
    // Specificity must be max(h1, #hero) + span = (1, 0, 1)
    assert_eq!(expanded.max_specificity(), Specificity::new(1, 0, 1));

    // 3. Full nested stylesheet with deep nesting and `@media` bubbling
    let nested_css = r#"
        .card {
            padding: 16px;
            &:hover {
                border-color: blue;
            }
            > .body {
                color: #222;
                p.lead {
                    font-weight: bold;
                }
            }
            @media (min-width: 768px) {
                padding: 24px;
                .title {
                    font-size: 2rem;
                }
            }
        }
    "#;
    let rules = parse_and_desugar_nested_css(nested_css).unwrap();
    assert_eq!(rules.len(), 6);
    assert_eq!(rules[0].selector_text(), ".card");
    assert_eq!(rules[1].selector_text(), ".card:hover");
    assert_eq!(rules[2].selector_text(), ".card > .body");
    assert_eq!(rules[3].selector_text(), ".card > .body p.lead");
    assert_eq!(rules[4].selector_text(), ".card");
    assert_eq!(rules[4].at_rules.len(), 1);
    assert_eq!(rules[4].at_rules[0].name, "media");
    assert_eq!(rules[5].selector_text(), ".card .title");
    assert!(format_desugared_rule_css(&rules[5]).contains("@media (min-width: 768px)"));
}

#[test]
fn attribute_case_flags_lang_bloom_index_and_invalidation() {
    let (mut dom, html, body, article, _h2, p_lead, _ul, aside) = build_sample_dom();
    dom.set_state(article, ElementState::NONE.with(ElementState::HOVER));
    let ctx = EvalContext::default();

    // Case-insensitive `i` vs case-sensitive `s`
    let attr_i = parse_complex_selector_v4(r#"[data-role="hero-card" i]"#).unwrap();
    let attr_s = parse_complex_selector_v4(r#"[data-role="hero-card" s]"#).unwrap();
    assert!(matches_complex_selector_v4(&dom, article, &attr_i, ctx));
    assert!(!matches_complex_selector_v4(&dom, article, &attr_s, ctx));

    // `:lang()` inherited from `<html lang="en-US">`
    let lang_en = parse_complex_selector_v4("p:lang(en)").unwrap();
    let lang_fr = parse_complex_selector_v4("p:lang(fr)").unwrap();
    assert!(matches_complex_selector_v4(&dom, p_lead, &lang_en, ctx));
    assert!(!matches_complex_selector_v4(&dom, p_lead, &lang_fr, ctx));

    // `query_selector_all_v4` and `closest_v4`
    let active_list = parse_selector_list_v4("li.active").unwrap();
    assert_eq!(query_selector_all_v4(&dom, html, &active_list).len(), 3);
    let card_list = parse_selector_list_v4("article.card").unwrap();
    assert_eq!(closest_v4(&dom, p_lead, &card_list, ctx), Some(article));
    assert_eq!(closest_v4(&dom, aside, &card_list, ctx), None);

    // `matching_specificity_v4`
    let multi = parse_selector_list_v4("article, .card.featured, #app article").unwrap();
    assert_eq!(
        matching_specificity_v4(&dom, article, &multi, ctx),
        Some(Specificity::new(1, 0, 1))
    );

    // `SelectorIndex` with Bloom filter prefiltering
    let mut index = SelectorIndex::new();
    index.insert(parse_complex_selector_v4("#app article.card").unwrap(), "rule1");
    index.insert(parse_complex_selector_v4(".nonexistent article.card").unwrap(), "rule2");
    index.insert(parse_complex_selector_v4("article:hover").unwrap(), "rule3");
    let hits: Vec<&str> = index
        .matching_payloads(&dom, article, ctx)
        .into_iter()
        .map(|(_, &tag)| tag)
        .collect();
    assert!(hits.contains(&"rule1"));
    assert!(!hits.contains(&"rule2"));
    assert!(hits.contains(&"rule3"));

    // `InvalidationMap` including `:has()` upward invalidation
    let mut inv = InvalidationMap::new();
    inv.add_selector_list(&parse_selector_list_v4("article:has(> h2.title), .theme-light .lead").unwrap());
    let title_inv = inv.get(&InvalidationFeature::Class("title".into())).unwrap();
    assert!(title_inv.invalidates_parent_via_has);
    let theme_inv = inv.get(&InvalidationFeature::Class("theme-light".into())).unwrap();
    assert!(theme_inv.descendant_classes.contains("lead"));
    let affected = theme_inv.collect_affected_elements(&dom, body);
    assert!(affected.contains(&p_lead));

    // Legacy selector conversion interop
    let legacy = to_legacy_selector(&parse_complex_selector_v4("#app > article.card").unwrap());
    assert_eq!(legacy.ancestors.len(), 1);
    assert_eq!(AnPlusB::parse("2n+1").unwrap().to_string(), "2n+1");
}

#[test]
fn supports_conditions_with_multibyte_text_do_not_panic() {
    // Keyword checks for `not`, `and`, `or` sliced the rest of the input by bytes.
    for cond in ["n\u{e9}t (display: grid)", "(display: grid) a\u{e9}d (color: red)", "\u{1cde}", "o\u{e9}"] {
        let _ = SupportsCondition::parse(cond);
    }
}
