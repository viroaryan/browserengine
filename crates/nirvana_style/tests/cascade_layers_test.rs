//! Integration tests for W3C CSS Cascade Level 5 (`@layer`, `revert-layer`,
//! reversed `!important` layer ordering) and CSS Cascade Level 6 (`@scope` donut scoping
//! & proximity tie-breaking).
#![forbid(unsafe_code)]

use nirvana_core::arena::Id;
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use nirvana_style::cascade_layers::{
    format_cascade_trace, parse_import_layer_rule, CascadeEngine, CascadeOrigin, DomElementView,
    LayerId, ResolutionSource, ScopeCondition, ScopeProximity,
};
use std::collections::HashMap;

fn parse_html(html: &str) -> DomTree {
    nirvana_html::parse_html(html)
}

fn find_by_id(dom: &DomTree, target_id: &str) -> Id<Node> {
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.node_type(id) == Some(NodeType::Element)
            && dom.get_attribute(id, "id") == Some(target_id)
        {
            return id;
        }
        let mut cur = dom.get_node(id).and_then(|n| n.first_child);
        while let Some(c) = cur {
            stack.push(c);
            cur = dom.get_node(c).and_then(|n| n.next_sibling);
        }
    }
    panic!("element with id `{target_id}` not found");
}

#[test]
fn layer_statement_ordering_and_unlayered_precedence() {
    let dom = parse_html(r#"<html><body><button id="btn" class="primary">Click</button></body></html>"#);
    let btn = find_by_id(&dom, "btn");
    let view = DomElementView::new(&dom);

    let css = r#"
        @layer reset, base, components, utilities;

        @layer utilities {
            button { color: green; padding: 4px; }
        }
        @layer components {
            #btn.primary { color: blue; border-width: 2px; }
        }
        @layer base {
            button { color: black; font-size: 14px; }
        }
        @layer reset {
            * { color: gray; margin: 0px; }
        }
        /* Unlayered rule beats ALL normal layered rules regardless of specificity */
        button { padding-top: 12px; }
    "#;

    let mut engine = CascadeEngine::new();
    engine.add_stylesheet(css, CascadeOrigin::Author).unwrap();

    let res = engine.cascade_element(&view, btn, None, &HashMap::new(), None);
    // `utilities` is later than `components`, so `button` (0,0,1) in `utilities`
    // beats `#btn.primary` (1,1,0) in `components`!
    assert_eq!(res["color"].value, "green");
    // Unlayered `button` beats `utilities` for `padding-top`, while `padding-right` stays 4px
    assert_eq!(res["padding-top"].value, "12px");
    assert_eq!(res["padding-right"].value, "4px");
    assert_eq!(res["border-width"].value, "2px");
    assert_eq!(res["font-size"].value, "14px");
    assert_eq!(res["margin-top"].value, "0px");
}

#[test]
fn important_reverses_layer_priority_exact_spec() {
    let dom = parse_html(r#"<html><body><div id="box" class="card">Hi</div></body></html>"#);
    let box_el = find_by_id(&dom, "box");
    let view = DomElementView::new(&dom);

    let css = r#"
        @layer reset, base, components, utilities;

        @layer reset {
            div { color: red !important; }
        }
        @layer utilities {
            #box.card { color: green !important; background-color: yellow !important; }
        }
        /* Unlayered !important has LOWEST priority among Author !important declarations! */
        #box { color: purple !important; background-color: black !important; }
    "#;

    let mut engine = CascadeEngine::new();
    engine.add_stylesheet(css, CascadeOrigin::Author).unwrap();

    let traces = engine.cascade_element_with_trace(&view, box_el, None, &HashMap::new(), None);
    // Earliest layer (`reset`) !important wins over `utilities` !important AND unlayered !important!
    assert_eq!(traces["color"].resolved.value, "red");
    // `utilities` !important beats unlayered !important!
    assert_eq!(traces["background-color"].resolved.value, "yellow");

    // Verify DevTools trace formatter works
    let formatted = format_cascade_trace(&traces["color"]);
    assert!(formatted.contains("reset"));
    assert!(formatted.contains("important=true"));
}

#[test]
fn dotted_nested_sublayers_and_anonymous_layers() {
    let dom = parse_html(r#"<html><body><p id="p" class="lead">Text</p></body></html>"#);
    let p = find_by_id(&dom, "p");
    let view = DomElementView::new(&dom);

    let css = r#"
        @layer framework.reset, framework.theme, app;

        @layer framework {
            /* Direct rules inside `framework` are unlayered within `framework`,
               so they beat `framework.theme` for normal declarations! */
            p { color: navy; font-weight: 600; }
        }
        @layer framework.theme {
            #p.lead { color: teal; font-weight: 400; line-height: 1.5; }
            p { opacity: 0.5 !important; }
        }
        @layer framework {
            p { opacity: 0.9 !important; }
        }
        /* Anonymous layer declared after `app` */
        @layer {
            p { letter-spacing: 2px; }
        }
        @layer app {
            p { letter-spacing: 1px; }
        }
    "#;

    let mut engine = CascadeEngine::new();
    engine.add_stylesheet(css, CascadeOrigin::Author).unwrap();

    let res = engine.cascade_element(&view, p, None, &HashMap::new(), None);
    // Normal: `framework` > `framework.theme`
    assert_eq!(res["color"].value, "navy");
    assert_eq!(res["font-weight"].value, "600");
    assert_eq!(res["line-height"].value, "1.5");
    // !important: `framework.theme` > `framework` (reversed!)
    assert_eq!(res["opacity"].value, "0.5");
    // Anonymous layer appeared after `app` was pre-declared in `@layer ... app;`
    assert_eq!(res["letter-spacing"].value, "2px");

    let reg = engine.layer_registry(CascadeOrigin::Author);
    assert!(reg.lookup("framework.theme").is_some());
    assert!(reg.lookup("framework.reset").is_some());
    assert!(reg.layer_count() >= 5);
}

#[test]
fn revert_layer_and_revert_multi_origin_fallback() {
    let dom = parse_html(r#"<html><body><div id="target" class="box"></div></body></html>"#);
    let target = find_by_id(&dom, "target");
    let view = DomElementView::new(&dom);

    let mut engine = CascadeEngine::new();
    // UA stylesheet
    engine
        .add_stylesheet("div { display: block; color: black; }", CascadeOrigin::UserAgent)
        .unwrap();
    // User stylesheet
    engine
        .add_stylesheet("div { color: darkgray; }", CascadeOrigin::User)
        .unwrap();
    // Author stylesheet with layers and `revert-layer` / `revert`
    let author_css = r#"
        @layer base, theme, override;

        @layer base {
            div { background-color: white; color: navy; display: flex; }
        }
        @layer theme {
            div { background-color: silver; color: teal; }
        }
        @layer override {
            /* Reverts out of `override` -> falls back to `theme` (`silver`) */
            #target { background-color: revert-layer; }
            /* Double-check same-layer skipping: lower-specificity rule in `override` must ALSO be skipped! */
            div { background-color: magenta; }
            /* `revert` skips ALL author layers -> falls back to User origin (`darkgray`) */
            #target { color: revert; }
        }
        /* Unlayered `revert-layer` falls back to highest layer (`override` -> `base` `flex`) */
        #target { display: revert-layer; }
    "#;
    engine.add_stylesheet(author_css, CascadeOrigin::Author).unwrap();

    let res = engine.cascade_element(&view, target, None, &HashMap::new(), None);
    assert_eq!(res["background-color"].value, "silver");
    assert_eq!(res["background-color"].revert_hops, 1);
    assert_eq!(res["color"].value, "darkgray");
    assert_eq!(res["display"].value, "flex");

    // `revert-layer` on inline style falls back to author stylesheet (`silver` after override's revert-layer)
    let res_inline = engine.cascade_element(
        &view,
        target,
        Some("background-color: revert-layer;"),
        &HashMap::new(),
        None,
    );
    assert_eq!(res_inline["background-color"].value, "silver");
    assert_eq!(res_inline["background-color"].revert_hops, 2);

    // Chained `revert-layer` exhausting all layers falls back to `unset` (inherit for inherited, initial for non-inherited)
    let mut parent = HashMap::new();
    parent.insert("font-size".to_string(), "20px".to_string());
    let mut engine2 = CascadeEngine::new();
    engine2
        .add_stylesheet(
            "@layer a { div { font-size: revert-layer; opacity: revert-layer; } }",
            CascadeOrigin::Author,
        )
        .unwrap();
    let res2 = engine2.cascade_element(&view, target, None, &parent, None);
    assert_eq!(res2["font-size"].value, "20px");
    assert_eq!(res2["font-size"].source, ResolutionSource::Inherited);
    assert_eq!(res2["opacity"].value, "1");
    assert_eq!(res2["opacity"].source, ResolutionSource::Initial);
}

#[test]
fn scope_donut_matching_and_proximity_tie_breaking() {
    let dom = parse_html(
        r#"
        <html><body>
          <div id="outer" class="theme-light">
            <p id="p-outer">Outer</p>
            <div id="inner" class="theme-dark">
              <p id="p-inner">Inner</p>
              <div id="hole" class="isolated">
                <p id="p-hole">In donut hole</p>
              </div>
            </div>
          </div>
        </body></html>
        "#,
    );
    let view = DomElementView::new(&dom);
    let p_outer = find_by_id(&dom, "p-outer");
    let p_inner = find_by_id(&dom, "p-inner");
    let p_hole = find_by_id(&dom, "p-hole");

    // 1. Proximity test: `.theme-light` appears AFTER `.theme-dark` in source order,
    //    both have equal specificity `p` (0, 0, 1), yet for `p-inner`, `.theme-dark` is
    //    1 hop away vs `.theme-light` 2 hops away -> `.theme-dark` MUST WIN!
    let css = r#"
        @scope (.theme-dark) to (.isolated) {
            p { color: white; background-color: black; }
        }
        @scope (.theme-light) to (.isolated) {
            p { color: black; background-color: white; }
        }
    "#;

    let mut engine = CascadeEngine::new();
    engine.add_stylesheet(css, CascadeOrigin::Author).unwrap();

    let res_outer = engine.cascade_element(&view, p_outer, None, &HashMap::new(), None);
    assert_eq!(res_outer["color"].value, "black");

    let res_inner = engine.cascade_element(&view, p_inner, None, &HashMap::new(), None);
    assert_eq!(res_inner["color"].value, "white");
    assert_eq!(res_inner["background-color"].value, "black");
    if let ResolutionSource::Declared { scope_proximity, .. } = res_inner["color"].source {
        assert_eq!(scope_proximity, ScopeProximity::Bounded(1));
    } else {
        panic!("expected declared source");
    }

    // 2. Donut hole test: `p-hole` is inside `.isolated`, so NEITHER `@scope` matches it!
    let res_hole = engine.cascade_element(&view, p_hole, None, &HashMap::new(), None);
    assert!(!res_hole.contains_key("color"));

    // 3. Specificity beats scope proximity per CSS Cascade Level 6 §6.1!
    let mut engine2 = CascadeEngine::new();
    engine2
        .add_stylesheet(
            r#"
            @scope (.theme-light) {
                #p-inner { color: gold; }
            }
            @scope (.theme-dark) {
                p { color: silver; }
            }
            "#,
            CascadeOrigin::Author,
        )
        .unwrap();
    let res_spec = engine2.cascade_element(&view, p_inner, None, &HashMap::new(), None);
    assert_eq!(res_spec["color"].value, "gold");

    // 4. Direct `ScopeCondition` check with `:scope` inside limit
    let cond = ScopeCondition::parse("(.theme-dark) to (:scope > .isolated)").unwrap();
    assert!(cond.match_element(&view, p_inner, None).is_some());
    assert!(cond.match_element(&view, p_hole, None).is_none());
}

#[test]
fn cascade_dom_tree_inheritance_and_import_layers() {
    let dom = parse_html(
        r#"<html><body><section id="sec"><div id="child" style="opacity: 0.8;">Hi</div></section></body></html>"#,
    );
    let sec = find_by_id(&dom, "sec");
    let child = find_by_id(&dom, "child");

    let mut engine = CascadeEngine::new();
    engine
        .add_stylesheet(
            r#"
            @layer base, theme;
            @layer base { section { color: crimson; } }
            @layer theme { div { color: inherit; } }
            "#,
            CascadeOrigin::Author,
        )
        .unwrap();

    let tree_styles = engine.cascade_dom_tree(&dom, dom.root_id());
    assert_eq!(tree_styles[&sec]["color"].value, "crimson");
    assert_eq!(tree_styles[&child]["color"].value, "crimson");
    assert_eq!(tree_styles[&child]["opacity"].value, "0.8");

    let imp = parse_import_layer_rule(r#""tokens.css" layer(design.tokens) supports(display: grid) screen"#).unwrap();
    assert_eq!(imp.url, "tokens.css");
    assert_eq!(imp.layer, Some(Some("design.tokens".to_string())));
    assert_eq!(imp.supports.as_deref(), Some("display: grid"));
    assert_eq!(imp.media.as_deref(), Some("screen"));
    assert_eq!(LayerId::UNLAYERED.0, 0);
}
