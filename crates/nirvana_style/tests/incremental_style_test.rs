//! Comprehensive integration tests for Phase 3/10 Incremental Style Invalidation
//! & Style Sharing (`crates/nirvana_style/src/incremental.rs`).

use nirvana_core::color::Rgba;
use nirvana_css::parse_css;
use nirvana_dom::node::{Namespace, NodeId};
use nirvana_dom::{DomTree, ElementState};
use nirvana_style::incremental::{
    compute_style_diff, compute_style_diff_detailed, AncestorBloomFilter, BloomFilter64,
    DomMutation, InvalidationRuleCollector, PseudoStateFlags, RestyleDirtyBits, RuleSharingSafety,
    SelectorBloomKey, StyleDiff, StyleDiffFlags, StyleInvalidationEngine, StyleSharingCache,
    StyleSharingEligibility, StyleSharingKey,
};
use nirvana_style::values::{ComputedValues, Display, Length};
use std::sync::Arc;

fn build_elem(dom: &mut DomTree, parent: NodeId, tag: &str) -> NodeId {
    let id = dom.create_element(tag);
    dom.append_child(parent, id).expect("append_child");
    id
}

fn build_elem_with_class(dom: &mut DomTree, parent: NodeId, tag: &str, class: &str) -> NodeId {
    let id = build_elem(dom, parent, tag);
    dom.set_attribute(id, "class", class).expect("set class");
    id
}

#[test]
fn test_class_invalidation_sets_self_and_descendant() {
    let css = r#"
        .active { color: #ff0000; }
        .theme-dark .card { background-color: #112233; }
        .sidebar { color: #444444; }
    "#;
    let sheet = parse_css(css);

    let mut collector = InvalidationRuleCollector::new();
    collector.collect_stylesheet(&sheet);
    let (map, _safety) = collector.finish();

    let active_pair = map.get_class("active").expect("active class indexed");
    assert!(active_pair.invalidates_self);
    assert!(active_pair.descendant.is_none());
    assert!(active_pair.sibling.is_none());

    let dark_pair = map.get_class("theme-dark").expect("theme-dark indexed");
    assert!(!dark_pair.invalidates_self);
    let desc = dark_pair.descendant.as_ref().expect("descendant set");
    assert!(desc.classes().contains("card"));
    assert!(!desc.classes().contains("sidebar"));

    // Verify incremental restyle on a live DOM tree.
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let container = build_elem(&mut dom, body, "div");
    let card = build_elem_with_class(&mut dom, container, "div", "card");
    let sidebar = build_elem_with_class(&mut dom, container, "div", "sidebar");

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let init = engine.restyle(&dom, &[&sheet]);
    assert_eq!(init.pass_stats.full_restyles, 1);
    assert_eq!(
        engine.get_style(card).unwrap().background_color,
        Rgba::new(0, 0, 0, 0)
    );

    // Toggle `theme-dark` on `container`.
    dom.set_attribute(container, "class", "theme-dark")
        .expect("set class");
    engine.notify_class_change(&dom, container, &[], &["theme-dark"]);

    let inc = engine.restyle(&dom, &[&sheet]);
    assert_eq!(inc.pass_stats.incremental_restyles, 1);
    assert!(inc.visited_nodes.contains(&card));
    assert!(!inc.visited_nodes.contains(&sidebar));
    assert_eq!(
        engine.get_style(card).unwrap().background_color,
        Rgba::new(0x11, 0x22, 0x33, 255)
    );
}

#[test]
fn test_id_and_attribute_invalidation_sets() {
    let css = r#"
        #hero { font-size: 32px; }
        #modal[data-open="true"] .dialog { display: block; color: #00aa55; }
        .dialog { display: none; }
    "#;
    let sheet = parse_css(css);

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);

    let hero_pair = engine.invalidation_map().get_id("hero").expect("hero id");
    assert!(hero_pair.invalidates_self);

    let attr_pair = engine
        .invalidation_map()
        .get_attribute("data-open")
        .expect("data-open attr");
    assert!(attr_pair
        .descendant
        .as_ref()
        .is_some_and(|d| d.classes().contains("dialog")));

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let modal = build_elem(&mut dom, body, "div");
    dom.set_attribute(modal, "id", "modal").unwrap();
    let dialog = build_elem_with_class(&mut dom, modal, "div", "dialog");
    let unrelated = build_elem(&mut dom, body, "p");

    engine.restyle(&dom, &[&sheet]);
    assert_eq!(engine.get_style(dialog).unwrap().display, Display::None);

    // Open the modal via attribute change.
    dom.set_attribute(modal, "data-open", "true").unwrap();
    engine.notify_attribute_change(&dom, modal, "data-open", None, Some("true"));

    let pass = engine.restyle(&dom, &[&sheet]);
    assert!(pass.visited_nodes.contains(&dialog));
    assert!(!pass.visited_nodes.contains(&unrelated));
    assert_eq!(engine.get_style(dialog).unwrap().display, Display::Block);
    assert_eq!(
        engine.get_style(dialog).unwrap().color,
        Rgba::new(0x00, 0xaa, 0x55, 255)
    );
    assert_eq!(pass.diff_for(dialog), StyleDiff::ReattachRequired);
}

#[test]
fn test_pseudo_class_invalidation_sets_all_dynamic_pseudos() {
    let css = r#"
        .btn:hover { background-color: #224466; }
        .btn:focus { outline-color: #ff8800; }
        .btn:active { opacity: 0.7; }
        input:checked { color: #008800; }
        input:disabled { opacity: 0.4; }
        .group:focus-within .hint { color: #0000ff; }
        .section:target { background-color: #ffeeaa; }
    "#;
    let sheet = parse_css(css);

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let map = engine.invalidation_map();

    for flag in [
        PseudoStateFlags::HOVER,
        PseudoStateFlags::FOCUS,
        PseudoStateFlags::ACTIVE,
        PseudoStateFlags::CHECKED,
        PseudoStateFlags::DISABLED,
        PseudoStateFlags::TARGET,
    ] {
        let pair = map.get_pseudo(flag).expect("pseudo indexed");
        assert!(pair.invalidates_self, "expected self invalidation for {flag:?}");
    }
    assert!(map.has_focus_within_rules());
    let fw_pair = map
        .get_pseudo(PseudoStateFlags::FOCUS_WITHIN)
        .expect("focus-within indexed");
    assert!(fw_pair
        .descendant
        .as_ref()
        .is_some_and(|d| d.classes().contains("hint")));

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let group = build_elem_with_class(&mut dom, body, "div", "group");
    let btn = build_elem_with_class(&mut dom, group, "button", "btn");
    let hint = build_elem_with_class(&mut dom, group, "span", "hint");
    let section = build_elem_with_class(&mut dom, body, "div", "section");
    let checkbox = build_elem(&mut dom, body, "input");
    dom.set_attribute(checkbox, "type", "checkbox").unwrap();

    engine.restyle(&dom, &[&sheet]);

    // 1. Focus `btn` -> triggers `:focus` on `btn` AND `:focus-within` on `group` -> `.hint`!
    let old_es = dom.element_state();
    let new_es = ElementState {
        focused: Some(btn),
        ..old_es
    };
    dom.set_element_state(new_es);
    engine.notify_element_state_change(&dom, old_es, new_es);
    let pass1 = engine.restyle(&dom, &[&sheet]);
    assert!(pass1.visited_nodes.contains(&btn));
    assert!(pass1.visited_nodes.contains(&hint));
    assert!(!pass1.visited_nodes.contains(&section));
    assert_eq!(
        engine.get_style(hint).unwrap().color,
        Rgba::new(0x00, 0x00, 0xff, 255)
    );

    // 2. Hover + active on `btn` and `:target` on `section`.
    let old_es2 = dom.element_state();
    let new_es2 = ElementState {
        focused: Some(btn),
        hovered: Some(btn),
        active: Some(btn),
        target: Some(section),
    };
    dom.set_element_state(new_es2);
    engine.notify_element_state_change(&dom, old_es2, new_es2);
    let pass2 = engine.restyle(&dom, &[&sheet]);
    assert!(pass2.visited_nodes.contains(&btn));
    assert!(pass2.visited_nodes.contains(&section));
    assert!((engine.get_style(btn).unwrap().opacity - 0.7).abs() < 1e-4);
    assert_eq!(
        engine.get_style(section).unwrap().background_color,
        Rgba::new(0xff, 0xee, 0xaa, 255)
    );

    // 3. Toggle `checked` and `disabled` attributes on `checkbox`.
    dom.set_attribute(checkbox, "checked", "").unwrap();
    engine.notify_attribute_change(&dom, checkbox, "checked", None, Some(""));
    dom.set_attribute(checkbox, "disabled", "").unwrap();
    engine.notify_attribute_change(&dom, checkbox, "disabled", None, Some(""));
    let pass3 = engine.restyle(&dom, &[&sheet]);
    assert!(pass3.visited_nodes.contains(&checkbox));
    assert!((engine.get_style(checkbox).unwrap().opacity - 0.4).abs() < 1e-4);
    assert_eq!(
        engine.get_style(checkbox).unwrap().color,
        Rgba::new(0x00, 0x88, 0x00, 255)
    );
}

#[test]
fn test_adjacent_sibling_combinator_invalidation() {
    let css = r#"
        .panel { opacity: 0.2; }
        .toggle.on + .panel { opacity: 1.0; }
    "#;
    let sheet = parse_css(css);

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);

    let on_pair = engine.invalidation_map().get_class("on").expect("on class");
    let sib_set = on_pair.sibling.as_ref().expect("sibling set");
    assert_eq!(sib_set.max_direct_adjacent_selectors(), 1);
    assert!(sib_set.classes().contains("panel"));

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let before = build_elem_with_class(&mut dom, body, "div", "panel");
    let toggle = build_elem_with_class(&mut dom, body, "div", "toggle");
    let panel1 = build_elem_with_class(&mut dom, body, "div", "panel");
    let panel2 = build_elem_with_class(&mut dom, body, "div", "panel");

    engine.restyle(&dom, &[&sheet]);
    assert!((engine.get_style(panel1).unwrap().opacity - 0.2).abs() < 1e-4);

    // Add `.on` to `toggle` -> only `panel1` (distance 1) should be invalidated!
    dom.set_attribute(toggle, "class", "toggle on").unwrap();
    engine.notify_class_change(&dom, toggle, &["toggle"], &["toggle", "on"]);

    let pass = engine.restyle(&dom, &[&sheet]);
    assert!(pass.visited_nodes.contains(&panel1));
    assert!(!pass.visited_nodes.contains(&before));
    assert!(!pass.visited_nodes.contains(&panel2));
    assert!((engine.get_style(panel1).unwrap().opacity - 1.0).abs() < 1e-4);
    assert!((engine.get_style(panel2).unwrap().opacity - 0.2).abs() < 1e-4);
    assert_eq!(pass.diff_for(panel1), StyleDiff::CompositorOnly);
    assert!(pass.pass_stats.sibling_invalidations_propagated >= 1);
}

#[test]
fn test_general_sibling_and_sibling_then_descendant_invalidation() {
    let css = r#"
        .label { color: #111111; }
        .tab-active ~ .pane .label { color: #00cc44; }
    "#;
    let sheet = parse_css(css);

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);

    let tab_pair = engine
        .invalidation_map()
        .get_class("tab-active")
        .expect("tab-active");
    let sib_set = tab_pair.sibling.as_ref().expect("sibling set");
    assert_eq!(sib_set.max_direct_adjacent_selectors(), u32::MAX);
    assert!(sib_set.classes().contains("pane"));
    assert!(sib_set
        .descendant_set()
        .is_some_and(|d| d.classes().contains("label")));

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let tab = build_elem(&mut dom, body, "div");
    let spacer = build_elem(&mut dom, body, "div");
    let pane = build_elem_with_class(&mut dom, body, "div", "pane");
    let label = build_elem_with_class(&mut dom, pane, "span", "label");
    let other_child = build_elem(&mut dom, pane, "p");

    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(label).unwrap().color,
        Rgba::new(0x11, 0x11, 0x11, 255)
    );

    dom.set_attribute(tab, "class", "tab-active").unwrap();
    engine.notify_class_change(&dom, tab, &[], &["tab-active"]);

    let pass = engine.restyle(&dom, &[&sheet]);
    assert!(pass.visited_nodes.contains(&label));
    assert!(!pass.visited_nodes.contains(&spacer));
    assert!(!pass.visited_nodes.contains(&other_child));
    assert_eq!(
        engine.get_style(label).unwrap().color,
        Rgba::new(0x00, 0xcc, 0x44, 255)
    );
}

#[test]
fn test_chained_adjacent_sibling_distance() {
    let css = r#"
        .c { color: #000000; }
        .a + .b + .c { color: #dd1122; }
    "#;
    let sheet = parse_css(css);

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);

    let a_pair = engine.invalidation_map().get_class("a").expect("a class");
    let sib = a_pair.sibling.as_ref().expect("sibling set");
    assert!(sib.max_direct_adjacent_selectors() >= 2);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let el_a = build_elem(&mut dom, body, "div");
    let _el_b = build_elem_with_class(&mut dom, body, "div", "b");
    let el_c = build_elem_with_class(&mut dom, body, "div", "c");

    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(el_c).unwrap().color,
        Rgba::new(0, 0, 0, 255)
    );

    dom.set_attribute(el_a, "class", "a").unwrap();
    engine.notify_class_change(&dom, el_a, &[], &["a"]);
    let pass = engine.restyle(&dom, &[&sheet]);
    assert!(pass.visited_nodes.contains(&el_c));
    assert_eq!(
        engine.get_style(el_c).unwrap().color,
        Rgba::new(0xdd, 0x11, 0x22, 255)
    );
}

#[test]
fn test_ancestor_bloom_filter_256_and_64_push_pop_and_fast_rejection() {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let nav = build_elem_with_class(&mut dom, root, "nav", "top-bar primary");
    dom.set_attribute(nav, "id", "main-nav").unwrap();
    dom.set_attribute(nav, "data-role", "navigation").unwrap();
    let list = build_elem_with_class(&mut dom, nav, "ul", "menu");
    let _item = build_elem_with_class(&mut dom, list, "li", "item");

    let mut bloom = AncestorBloomFilter::new();
    let mut bloom64 = BloomFilter64::new();

    bloom.push_element(&dom, nav);
    bloom.push_element(&dom, list);
    bloom64.push_element(&dom, nav);
    bloom64.push_element(&dom, list);
    assert_eq!(bloom.depth(), 2);
    assert_eq!(bloom64.depth(), 2);

    // Selector whose ancestors ARE present: must ALWAYS return true (zero false negatives).
    let matching_sheet = parse_css(r#"#main-nav.top-bar[data-role="navigation"] ul.menu .item { color: red; }"#);
    let matching_key = SelectorBloomKey::from_selector(&matching_sheet.rules[0].selectors[0]);
    assert!(!matching_key.is_empty());
    assert!(bloom.might_match(&matching_key));
    assert!(bloom.might_match_64(&matching_key));
    assert!(bloom64.might_match(&matching_key));

    // 40 non-matching ancestor selectors: 256-bit filter should reject almost all of them!
    let mut rejected = 0usize;
    for i in 0..40 {
        let s = parse_css(&format!(".absent-ancestor-{i} .item {{ color: blue; }}"));
        let key = SelectorBloomKey::from_selector(&s.rules[0].selectors[0]);
        if !bloom.might_match(&key) {
            rejected += 1;
        }
    }
    assert!(
        rejected >= 35,
        "expected >= 35/40 fast rejections, got {rejected}"
    );

    // Pop both elements and verify counters return cleanly to zero.
    bloom.pop_element(&dom, list);
    bloom.pop_element(&dom, nav);
    bloom64.pop_element(&dom, list);
    bloom64.pop_element(&dom, nav);
    assert_eq!(bloom.depth(), 0);
    assert_eq!(bloom64.depth(), 0);
    assert_eq!(bloom.fill_ratio(), 0.0);
    assert_eq!(bloom64.mask(), 0);
    assert!(!bloom.might_match(&matching_key));
}

#[test]
fn test_bloom_filter_fast_rejection_during_restyle() {
    let mut css = String::from(".target { color: #222222; }\n");
    for i in 0..60 {
        css.push_str(&format!(
            ".ghost-wrapper-{i} .target {{ color: #ff00ff; }}\n"
        ));
    }
    let sheet = parse_css(&css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let target = build_elem_with_class(&mut dom, body, "div", "target");

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let pass = engine.restyle(&dom, &[&sheet]);

    assert_eq!(
        engine.get_style(target).unwrap().color,
        Rgba::new(0x22, 0x22, 0x22, 255)
    );
    assert!(pass.pass_stats.bloom_filter_checks >= 60);
    assert!(
        pass.pass_stats.bloom_rejection_rate() > 0.85,
        "expected >85% bloom rejection rate, got {}",
        pass.pass_stats.bloom_rejection_rate()
    );
}

#[test]
fn test_minimal_subtree_restyle_on_5000_node_tree() {
    let css = r#"
        .section { display: block; }
        .item { display: block; opacity: 1; background-color: #ffffff; }
        .item.highlighted { background-color: #ffff00; }
        .section.collapsed .item { display: none; }
    "#;
    let sheet = parse_css(css);

    // Build a 5,000+ element DOM tree: 100 sections x 50 items = 5,000 items + 102 containers.
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let mut sections = Vec::with_capacity(100);
    let mut target_item = None;

    for s in 0..100 {
        let sec = build_elem_with_class(&mut dom, body, "section", "section");
        sections.push(sec);
        for i in 0..50 {
            let item = build_elem_with_class(&mut dom, sec, "div", "item");
            if s == 42 && i == 17 {
                target_item = Some(item);
            }
        }
    }
    let target_item = target_item.unwrap();
    let target_section = sections[42];

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let initial = engine.restyle(&dom, &[&sheet]);
    assert_eq!(initial.pass_stats.full_restyles, 1);
    assert!(initial.pass_stats.nodes_visited >= 5100);

    // Mutate a single leaf item's class out of 5,102 elements!
    dom.set_attribute(target_item, "class", "item highlighted")
        .unwrap();
    engine.notify_class_change(&dom, target_item, &["item"], &["item", "highlighted"]);

    let plan = engine.plan_restyle(&dom);
    assert!(!plan.full_restyle);
    assert_eq!(plan.planned_visit_count(), 1);
    assert!(plan.estimated_savings_ratio() > 0.99);

    let inc_leaf = engine.restyle(&dom, &[&sheet]);
    assert_eq!(inc_leaf.pass_stats.incremental_restyles, 1);
    assert_eq!(inc_leaf.visited_nodes, vec![target_item]);
    assert!(inc_leaf.pass_stats.nodes_skipped >= 5100);
    assert_eq!(inc_leaf.diff_for(target_item), StyleDiff::RepaintOnly);
    assert!(!inc_leaf.requires_layout());
    assert_eq!(
        engine.get_style(target_item).unwrap().background_color,
        Rgba::new(0xff, 0xff, 0x00, 255)
    );

    // Now collapse a single section (50 items) out of 100 sections (5,000 items).
    dom.set_attribute(target_section, "class", "section collapsed")
        .unwrap();
    engine.notify_class_change(
        &dom,
        target_section,
        &["section"],
        &["section", "collapsed"],
    );

    let inc_sec = engine.restyle(&dom, &[&sheet]);
    assert_eq!(inc_sec.visited_nodes.len(), 50);
    assert!(inc_sec.pass_stats.nodes_skipped >= 5050);
    assert_eq!(engine.get_style(target_item).unwrap().display, Display::None);
}

#[test]
fn test_style_diff_compositor_only_opacity_and_transform() {
    let css = r#"
        .box { display: block; width: 100px; height: 100px; opacity: 1; transform: translateX(0px); }
        .box.faded { opacity: 0.5; }
        .box.moved { transform: translateX(40px); }
    "#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let box_el = build_elem_with_class(&mut dom, body, "div", "box");

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    engine.restyle(&dom, &[&sheet]);

    // Opacity change -> CompositorOnly (skips layout AND repaint!).
    dom.set_attribute(box_el, "class", "box faded").unwrap();
    engine.notify_class_change(&dom, box_el, &["box"], &["box", "faded"]);
    let pass1 = engine.restyle(&dom, &[&sheet]);
    assert_eq!(pass1.diff_for(box_el), StyleDiff::CompositorOnly);
    assert!(pass1.is_compositor_only());
    assert!(!pass1.requires_layout());
    assert!(!pass1.requires_repaint());
    assert_eq!(pass1.pass_stats.diff_compositor_only, 1);

    // Transform change -> CompositorOnly (skips layout AND repaint!).
    dom.set_attribute(box_el, "class", "box faded moved")
        .unwrap();
    engine.notify_class_change(&dom, box_el, &["box", "faded"], &["box", "faded", "moved"]);
    let pass2 = engine.restyle(&dom, &[&sheet]);
    assert_eq!(pass2.diff_for(box_el), StyleDiff::CompositorOnly);
    assert!(!pass2.requires_layout());
    assert!(!pass2.requires_repaint());
}

#[test]
fn test_style_diff_repaint_only_color_and_background() {
    let old = ComputedValues {
        display: Display::Block,
        width: Length::Px(120.0),
        color: Rgba::new(10, 10, 10, 255),
        background_color: Rgba::new(255, 255, 255, 255),
        ..Default::default()
    };

    let mut new = old.clone();
    new.background_color = Rgba::new(240, 240, 255, 255);
    new.border_radius = 8.0;

    let report = compute_style_diff_detailed(&old, &new);
    assert_eq!(report.diff, StyleDiff::RepaintOnly);
    assert!(!report.diff.needs_layout());
    assert!(report.diff.needs_repaint());
    assert!(report.flags.contains(StyleDiffFlags::BACKGROUND));
    assert!(report.flags.contains(StyleDiffFlags::BORDER_VISUAL));
    assert!(!report.inherited_changed);
}

#[test]
fn test_style_diff_relayout_and_reattach_classification() {
    let base = ComputedValues {
        display: Display::Block,
        width: Length::Px(100.0),
        padding_left: Length::Px(8.0),
        ..Default::default()
    };

    // Identical -> None
    assert_eq!(compute_style_diff(&base, &base), StyleDiff::None);

    // Geometry change -> RelayoutRequired
    let mut wider = base.clone();
    wider.width = Length::Px(200.0);
    let r_layout = compute_style_diff_detailed(&base, &wider);
    assert_eq!(r_layout.diff, StyleDiff::RelayoutRequired);
    assert!(r_layout.flags.contains(StyleDiffFlags::SIZING));
    assert!(r_layout.diff.needs_layout());
    assert!(!r_layout.diff.needs_reattach());

    // Display change -> ReattachRequired
    let mut hidden = base.clone();
    hidden.display = Display::None;
    let r_reattach = compute_style_diff_detailed(&base, &hidden);
    assert_eq!(r_reattach.diff, StyleDiff::ReattachRequired);
    assert!(r_reattach.flags.contains(StyleDiffFlags::DISPLAY_STRUCTURE));
    assert!(r_reattach.diff.needs_reattach());
}

#[test]
fn test_style_sharing_cache_hits_on_identical_list_items() {
    let css = r#"
        ul { display: block; }
        li.row { display: block; padding: 8px; color: #333333; background-color: #fafafa; }
    "#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let ul = build_elem(&mut dom, body, "ul");

    let mut rows = Vec::with_capacity(200);
    for i in 0..200 {
        let li = build_elem_with_class(&mut dom, ul, "li", "row");
        // Unique unreferenced IDs should NOT prevent style sharing!
        dom.set_attribute(li, "id", &format!("row-{i}")).unwrap();
        rows.push(li);
    }

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let pass = engine.restyle(&dom, &[&sheet]);

    // 1st `li.row` computes style; remaining 199 siblings share its exact `Arc<ComputedValues>`!
    assert_eq!(pass.pass_stats.style_sharing_hits, 199);
    assert!(pass.pass_stats.style_sharing_hit_rate() > 0.95);

    let first_arc = engine.get_style_arc(rows[0]).unwrap();
    for &row in &rows[1..] {
        let row_arc = engine.get_style_arc(row).unwrap();
        assert!(
            Arc::ptr_eq(&first_arc, &row_arc),
            "expected sibling list items to share identical Arc<ComputedValues>"
        );
    }
}

#[test]
fn test_style_sharing_cache_lru_eviction_and_soundness() {
    let mut cache = StyleSharingCache::with_capacity(3);
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let n1 = build_elem(&mut dom, root, "div");
    let n2 = build_elem(&mut dom, root, "span");
    let n3 = build_elem(&mut dom, root, "p");
    let n4 = build_elem(&mut dom, root, "a");

    let k1 = StyleSharingKey::from_parts("div", Namespace::Html, 100, vec![], vec![], PseudoStateFlags::NONE, false);
    let k2 = StyleSharingKey::from_parts("span", Namespace::Html, 100, vec![], vec![], PseudoStateFlags::NONE, false);
    let k3 = StyleSharingKey::from_parts("p", Namespace::Html, 100, vec![], vec![], PseudoStateFlags::NONE, false);
    let k4 = StyleSharingKey::from_parts("a", Namespace::Html, 100, vec![], vec![], PseudoStateFlags::NONE, false);

    let st = Arc::new(ComputedValues::default());
    cache.insert(n1, k1.clone(), st.clone());
    cache.insert(n2, k2.clone(), st.clone());
    cache.insert(n3, k3.clone(), st.clone());
    // Touch k1 so k2 becomes the LRU entry.
    assert!(cache.lookup(&k1).is_some());
    // Insert k4 -> evicts k2!
    cache.insert(n4, k4.clone(), st);
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.stats().evictions, 1);
    assert!(cache.lookup(&k2).is_none());
    assert!(cache.lookup(&k1).is_some());
    assert!(cache.lookup(&k4).is_some());

    // Soundness checks: inline style, referenced ID, and positional rules disallow sharing.
    let mut safety = RuleSharingSafety::default();
    safety.referenced_ids.insert("special".to_string());

    let inline_el = build_elem(&mut dom, root, "div");
    dom.set_attribute(inline_el, "style", "color: red").unwrap();
    assert_eq!(
        StyleSharingKey::from_element(&dom, inline_el, 100, PseudoStateFlags::NONE, &safety),
        Err(StyleSharingEligibility::HasInlineStyle)
    );

    let id_el = build_elem(&mut dom, root, "div");
    dom.set_attribute(id_el, "id", "special").unwrap();
    assert_eq!(
        StyleSharingKey::from_element(&dom, id_el, 100, PseudoStateFlags::NONE, &safety),
        Err(StyleSharingEligibility::HasReferencedId)
    );

    safety.has_positional_pseudos = true;
    let plain_el = build_elem(&mut dom, root, "div");
    assert_eq!(
        StyleSharingKey::from_element(&dom, plain_el, 100, PseudoStateFlags::NONE, &safety),
        Err(StyleSharingEligibility::UnsafeStructuralRules)
    );
}

#[test]
fn test_inherited_property_change_propagates_and_non_inherited_prunes() {
    let css = r#"
        .parent { color: #111111; background-color: #ffffff; }
        .parent.bg-alt { background-color: #eeeeee; }
        .parent.color-alt { color: #cc0000; }
    "#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let parent = build_elem_with_class(&mut dom, body, "div", "parent");
    let mut children = Vec::new();
    for _ in 0..50 {
        children.push(build_elem(&mut dom, parent, "span"));
    }

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    engine.restyle(&dom, &[&sheet]);

    // 1. Change non-inherited `background-color` on `parent`: children MUST be pruned!
    dom.set_attribute(parent, "class", "parent bg-alt").unwrap();
    engine.notify_class_change(&dom, parent, &["parent"], &["parent", "bg-alt"]);
    let pass_bg = engine.restyle(&dom, &[&sheet]);
    assert_eq!(pass_bg.visited_nodes, vec![parent]);
    assert!(pass_bg.pass_stats.subtrees_pruned >= 1);

    // 2. Change inherited `color` on `parent`: all 50 children MUST inherit the new color!
    dom.set_attribute(parent, "class", "parent bg-alt color-alt")
        .unwrap();
    engine.notify_class_change(
        &dom,
        parent,
        &["parent", "bg-alt"],
        &["parent", "bg-alt", "color-alt"],
    );
    let pass_color = engine.restyle(&dom, &[&sheet]);
    assert_eq!(pass_color.visited_nodes.len(), 51);
    for &c in &children {
        assert_eq!(
            engine.get_style(c).unwrap().color,
            Rgba::new(0xcc, 0x00, 0x00, 255)
        );
    }
}

#[test]
fn test_inline_style_mutation_and_cascade_specificity() {
    let css = r#"
        .box { opacity: 1; color: #000000; }
    "#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let el = build_elem_with_class(&mut dom, body, "div", "box");
    let sibling = build_elem_with_class(&mut dom, body, "div", "box");

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    engine.restyle(&dom, &[&sheet]);

    dom.set_attribute(el, "style", "opacity: 0.25;").unwrap();
    engine.notify_mutation(&dom, &DomMutation::InlineStyleChanged { node: el });
    let pass = engine.restyle(&dom, &[&sheet]);

    assert_eq!(pass.visited_nodes, vec![el]);
    assert!(!pass.visited_nodes.contains(&sibling));
    assert!((engine.get_style(el).unwrap().opacity - 0.25).abs() < 1e-4);
    assert!((engine.get_style(sibling).unwrap().opacity - 1.0).abs() < 1e-4);
    assert_eq!(pass.diff_for(el), StyleDiff::CompositorOnly);
}

#[test]
fn test_node_insertion_and_removal_with_empty_and_first_child_rules() {
    let css = r#"
        .list:empty { background-color: #dddddd; }
        .list { background-color: #ffffff; }
        .entry { color: #333333; }
        .entry:first-child { color: #0055ff; }
    "#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    let list = build_elem_with_class(&mut dom, body, "div", "list");

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(list).unwrap().background_color,
        Rgba::new(0xdd, 0xdd, 0xdd, 255)
    );

    // Insert first entry -> `.list` is no longer `:empty`, and `e1` matches `:first-child`.
    let e1 = build_elem_with_class(&mut dom, list, "div", "entry");
    engine.notify_node_inserted(&dom, list, e1, None);
    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(list).unwrap().background_color,
        Rgba::new(0xff, 0xff, 0xff, 255)
    );
    assert_eq!(
        engine.get_style(e1).unwrap().color,
        Rgba::new(0x00, 0x55, 0xff, 255)
    );

    // Insert second entry before e1 -> e2 becomes `:first-child`, e1 loses `:first-child`.
    let e2 = dom.create_element("div");
    dom.set_attribute(e2, "class", "entry").unwrap();
    dom.insert_before(list, e2, Some(e1)).unwrap();
    engine.notify_node_inserted(&dom, list, e2, Some(e1));
    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(e2).unwrap().color,
        Rgba::new(0x00, 0x55, 0xff, 255)
    );
    assert_eq!(
        engine.get_style(e1).unwrap().color,
        Rgba::new(0x33, 0x33, 0x33, 255)
    );

    // Remove e2 -> e1 becomes `:first-child` again!
    dom.remove_child(list, e2).unwrap();
    engine.notify_node_removed(&dom, list, Some(e1));
    engine.restyle(&dom, &[&sheet]);
    assert_eq!(
        engine.get_style(e1).unwrap().color,
        Rgba::new(0x00, 0x55, 0xff, 255)
    );
}

#[test]
fn test_noop_restyle_and_telemetry_accumulation() {
    let css = r#".item { display: block; color: #123456; }"#;
    let sheet = parse_css(css);

    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = build_elem(&mut dom, root, "html");
    let body = build_elem(&mut dom, html, "body");
    for _ in 0..25 {
        build_elem_with_class(&mut dom, body, "div", "item");
    }

    let mut engine = StyleInvalidationEngine::new();
    engine.rebuild_invalidation_sets(&[&sheet]);
    let p1 = engine.restyle(&dom, &[&sheet]);
    assert_eq!(p1.pass_stats.full_restyles, 1);
    assert!(!engine.is_dirty());
    assert_eq!(engine.dirty_node_count(), 0);

    // Clean no-op restyle visits 0 nodes and skips all 27 elements!
    let p2 = engine.restyle(&dom, &[&sheet]);
    assert_eq!(p2.pass_stats.incremental_restyles, 1);
    assert_eq!(p2.pass_stats.nodes_visited, 0);
    assert_eq!(p2.pass_stats.nodes_skipped, 27);
    assert_eq!(p2.max_diff, StyleDiff::None);

    // Verify dirty bits can be marked manually and cleared cleanly.
    engine.mark_node_dirty(&dom, body, RestyleDirtyBits::NEEDS_STYLE_RECALC);
    assert!(engine.is_dirty());
    let p3 = engine.restyle(&dom, &[&sheet]);
    assert_eq!(p3.visited_nodes, vec![body]);
    assert_eq!(p3.diff_for(body), StyleDiff::None);

    // Cumulative telemetry reflects all 3 passes.
    assert_eq!(engine.stats().total_restyles, 3);
    assert_eq!(engine.stats().full_restyles, 1);
    assert_eq!(engine.stats().incremental_restyles, 2);
}

/// Changing `list-style-type` between two visible styles (disc to decimal) is an inherited
/// change and needs a restyle. It used to be compared only as "none or not", so the list
/// items under a `<ul>` kept their old markers.
#[test]
fn list_style_type_change_is_seen_by_the_diff() {
    use nirvana_style::incremental::inherited_properties_changed;
    use nirvana_style::values::ListStyleType;
    let old = ComputedValues { list_style_type: ListStyleType::Named("disc".into()), ..ComputedValues::default() };
    let new = ComputedValues { list_style_type: ListStyleType::Named("decimal".into()), ..ComputedValues::default() };
    assert!(inherited_properties_changed(&old, &new));
    assert_ne!(compute_style_diff(&old, &new), StyleDiff::None);
    assert!(!inherited_properties_changed(&old, &old.clone()));
}
