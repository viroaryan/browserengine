//! Phase 2 integration tests:
//! - WOFF 1.0 / WOFF 2.0 webfont decoding & registration
//! - CSS Cascade Layers (`@layer` normal + `!important` precedence)
//! - CSS Nesting Module 1 (`&`, `>`, implicit descendant)
//! - Selectors Level 4 (`:has()`, `:is()`, `:where()` 0-specificity, `:not()`, `:nth-child()`)
//! - Live viewport `@media` re-evaluation on `resize()` + live `vw`/`vh` units
//! - Spec-grade Table intrinsic min/max column sizing & cell clamping
//! - Full recursive CSS Stacking Context hoisting & isolation paint order

use nirvana_core::color::Rgba;
use nirvana_css::parser::{parse_css, parse_css_for_viewport};
use nirvana_engine::engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_html::parse_html;
use nirvana_style::compute::{compute_styles, compute_styles_with_viewport};

fn find_by_id(dom: &nirvana_dom::DomTree, id: &str) -> nirvana_dom::NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(nid) = stack.pop() {
        if dom.get_attribute(nid, "id") == Some(id) {
            return nid;
        }
        stack.extend(dom.children(nid));
    }
    panic!("element #{id} not found");
}

#[test]
fn cascade_layers_honor_normal_and_important_precedence() {
    let html = r#"<html><body>
        <div id="norm" class="box">normal</div>
        <div id="imp" class="box">important</div>
    </body></html>"#;
    let css = r#"
        @layer reset, theme;
        @layer theme {
            #norm { color: #00aa00; }
            #imp { color: #0000cc !important; }
        }
        @layer reset {
            #norm.box { color: #cc0000; }
            #imp { color: #cc0000 !important; }
        }
        div#norm { color: #112233; }
        #imp { color: #445566 !important; }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);

    // Unlayered normal beats both `theme` and `reset` even though `reset` has higher specificity
    let norm = styles.get_style(find_by_id(&dom, "norm")).unwrap();
    assert_eq!(norm.color, Rgba::new(0x11, 0x22, 0x33, 255));

    // CSS Cascade Level 5: earlier layer `!important` (`reset`) beats later layer (`theme`) beats unlayered `!important`
    let imp = styles.get_style(find_by_id(&dom, "imp")).unwrap();
    assert_eq!(imp.color, Rgba::new(0xcc, 0x00, 0x00, 255));
}

#[test]
fn cascade_layers_order_beats_higher_specificity_in_earlier_layer() {
    let html = r#"<html><body><div id="a" class="x y z">hi</div></body></html>"#;
    let css = r#"
        @layer base, overrides;
        @layer overrides {
            div { color: #22aa44; }
        }
        @layer base {
            #a.x.y.z { color: #ff0000; }
        }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);
    assert_eq!(
        styles.get_style(find_by_id(&dom, "a")).unwrap().color,
        Rgba::new(0x22, 0xaa, 0x44, 255)
    );
}

#[test]
fn css_nesting_ampersand_and_child_combinators_work() {
    let html = r#"<html><body>
        <div id="card1" class="card">
            <h2 id="t1" class="title">Title</h2>
            <div class="inner"><span id="m1" class="meta">Meta</span></div>
        </div>
        <div id="card2" class="card featured">Featured</div>
    </body></html>"#;
    let css = r#"
        .card {
            color: #101010;
            &.featured {
                color: #ee4400;
            }
            > .title {
                color: #0055cc;
            }
            .meta {
                color: #777777;
            }
        }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);

    assert_eq!(styles.get_style(find_by_id(&dom, "card1")).unwrap().color, Rgba::new(0x10, 0x10, 0x10, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "card2")).unwrap().color, Rgba::new(0xee, 0x44, 0x00, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "t1")).unwrap().color, Rgba::new(0x00, 0x55, 0xcc, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "m1")).unwrap().color, Rgba::new(0x77, 0x77, 0x77, 255));
}

#[test]
fn selectors_level4_has_is_where_not_and_nth_child() {
    let html = r#"<html><body>
        <article id="with_img"><img src="a.png"><p>cap</p></article>
        <article id="no_img"><p>text</p></article>
        <h3 id="heading">Heading</h3><p id="after_h3">Lead</p>
        <div id="spec_box" class="hero">Spec</div>
        <ul>
            <li id="li1">1</li>
            <li id="li2">2</li>
            <li id="li3" class="skip">3</li>
        </ul>
    </body></html>"#;
    let css = r#"
        article:has(> img) { color: #008800; }
        article:not(:has(img)) { color: #880000; }
        h3:has(+ p) { color: #0000aa; }
        /* :where(#spec_box.hero) has (0,0,0) specificity, so plain `div` (0,0,1) wins */
        :where(#spec_box.hero) { color: #ff0000; }
        div { color: #123456; }
        li:nth-child(2n+1):not(.skip) { color: #224466; }
        li:nth-child(even) { color: #664422; }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);

    assert_eq!(styles.get_style(find_by_id(&dom, "with_img")).unwrap().color, Rgba::new(0x00, 0x88, 0x00, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "no_img")).unwrap().color, Rgba::new(0x88, 0x00, 0x00, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "heading")).unwrap().color, Rgba::new(0x00, 0x00, 0xaa, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "spec_box")).unwrap().color, Rgba::new(0x12, 0x34, 0x56, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "li1")).unwrap().color, Rgba::new(0x22, 0x44, 0x66, 255));
    assert_eq!(styles.get_style(find_by_id(&dom, "li2")).unwrap().color, Rgba::new(0x66, 0x44, 0x22, 255));
    assert_ne!(styles.get_style(find_by_id(&dom, "li3")).unwrap().color, Rgba::new(0x22, 0x44, 0x66, 255));
}

#[test]
fn live_viewport_media_queries_and_vw_units_update_on_resize() {
    let html = r#"<html><body style="margin:0;">
        <div id="hero" style="width:50vw; height:40px;">Hero</div>
    </body></html>"#;
    let css = r#"
        #hero { background-color: #cc0000; }
        @media (min-width: 700px) {
            #hero { background-color: #00cc00; }
        }
    "#;

    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(html, Some(css));
    engine.render();

    let hero_id = find_by_id(engine.dom().unwrap(), "hero");
    let st_small = engine.style_tree().unwrap().get_style(hero_id).unwrap();
    assert_eq!(st_small.background_color, Rgba::new(0xcc, 0x00, 0x00, 255));
    assert_eq!(st_small.width, nirvana_style::values::Length::Px(200.0));

    // Resize to desktop width -> @media (min-width: 700px) activates and 50vw becomes 400px!
    engine.resize(800, 600);
    let hero_id2 = find_by_id(engine.dom().unwrap(), "hero");
    let st_wide = engine.style_tree().unwrap().get_style(hero_id2).unwrap();
    assert_eq!(st_wide.background_color, Rgba::new(0x00, 0xcc, 0x00, 255));
    assert_eq!(st_wide.width, nirvana_style::values::Length::Px(400.0));

    // Also verify parse_css_for_viewport orientation query directly
    let portrait = parse_css_for_viewport("@media (orientation: landscape) { a { color: red; } }", 390.0, 844.0);
    let landscape = parse_css_for_viewport("@media (orientation: landscape) { a { color: red; } }", 844.0, 390.0);
    assert!(portrait.rules.is_empty());
    assert_eq!(landscape.rules.len(), 1);

    // Verify compute_styles_with_viewport resolves vh accurately
    let dom = parse_html(r#"<div id="v" style="height:25vh;"></div>"#);
    let st = compute_styles_with_viewport(&dom, &[], 400.0, 1000.0);
    assert_eq!(
        st.get_style(find_by_id(&dom, "v")).unwrap().height,
        nirvana_style::values::Length::Px(250.0)
    );
}

#[test]
fn table_intrinsic_sizing_clamps_cells_inside_viewport() {
    let html = r#"<html><body style="margin:0;">
        <table id="t" style="width:100%;">
            <tr>
                <td id="c1" style="width:450px;">Label</td>
                <td id="c2">
                    <p>First stacked paragraph inside cell two</p>
                    <p>Second stacked paragraph inside cell two</p>
                    <p>Third stacked paragraph inside cell two</p>
                </td>
            </tr>
        </table>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 600);
    engine.load_html(html, None);
    engine.render();

    fn check_bounds(b: &nirvana_layout::box_type::LayoutBox, max_right: f32) {
        let right = b.dimensions.border_box().right();
        assert!(
            right <= max_right + 1.5,
            "table layout box overflowed viewport: right={right} > {max_right}"
        );
        for child in &b.children {
            check_bounds(child, max_right);
        }
    }

    let root = engine.layout_root().expect("layout root");
    check_bounds(root, 360.0);
}

#[test]
fn stacking_context_hoisting_and_isolation_paint_order() {
    let html = r#"<html><body style="margin:0;">
        <!-- Case A: hoisting across non-stacking static wrapper -->
        <div id="wrap1">
            <div id="hoisted_top" style="position:relative; z-index:20; width:80px; height:40px; background:#00ff00;"></div>
        </div>
        <div id="wrap2">
            <div id="sibling_mid" style="position:relative; z-index:5; width:80px; height:40px; background:#0000ff;"></div>
        </div>
        <!-- Case B: isolation traps z-index:999 inside z-index:1 below sibling z-index:2 -->
        <div id="sc_a" style="position:relative; z-index:1; width:80px; height:40px;">
            <div id="trapped_999" style="position:relative; z-index:999; width:80px; height:40px; background:#ff0000;"></div>
        </div>
        <div id="sc_b" style="position:relative; z-index:2; width:80px; height:40px; background:#ffff00;"></div>
    </body></html>"#;

    let mut engine = NirvanaEngine::new(300, 400);
    engine.load_html(html, None);
    engine.render();

    let list = engine.display_list().expect("display list");
    let pos_of = |target: Rgba| -> usize {
        list.commands
            .iter()
            .position(|cmd| matches!(cmd, DisplayCommand::SolidColor { color, .. } if *color == target))
            .unwrap_or_else(|| panic!("color {target:?} not found in display list"))
    };

    let idx_trapped_999 = pos_of(Rgba::new(255, 0, 0, 255));
    let idx_sc_b = pos_of(Rgba::new(255, 255, 0, 255));
    let idx_sibling_mid = pos_of(Rgba::new(0, 0, 255, 255));
    let idx_hoisted_top = pos_of(Rgba::new(0, 255, 0, 255));

    // Order in root stacking context: z=1 (sc_a + trapped_999) < z=2 (sc_b) < z=5 (sibling_mid) < z=20 (hoisted_top)
    assert!(
        idx_trapped_999 < idx_sc_b,
        "z-index:999 trapped in z-index:1 must paint BEFORE sibling z-index:2 ({idx_trapped_999} vs {idx_sc_b})"
    );
    assert!(
        idx_sc_b < idx_sibling_mid,
        "z-index:2 must paint BEFORE z-index:5 ({idx_sc_b} vs {idx_sibling_mid})"
    );
    assert!(
        idx_sibling_mid < idx_hoisted_top,
        "hoisted z-index:20 inside earlier static wrapper must paint AFTER z-index:5 ({idx_sibling_mid} vs {idx_hoisted_top})"
    );
}

#[test]
fn woff_and_woff2_decoder_handles_valid_and_invalid_payloads() {
    // Corrupt WOFF2 / WOFF1 magic headers must cleanly return None (never panic)
    assert!(nirvana_font::webfont::decode_web_font_bytes(b"wOF2corrupt_payload_data").is_none());
    assert!(nirvana_font::webfont::decode_web_font_bytes(b"wOFFcorrupt_payload_data").is_none());
    assert!(nirvana_font::webfont::decode_web_font_bytes(b"short").is_none());

    // Raw TTF magic passes through cleanly
    let mut fake_ttf = vec![0x00, 0x01, 0x00, 0x00];
    fake_ttf.extend_from_slice(&[0u8; 32]);
    assert!(nirvana_font::webfont::decode_web_font_bytes(&fake_ttf).is_some());
}

#[test]
fn bare_zero_applies_to_opacity_z_index_and_flex_shrink() {
    let html = r#"<html><body>
        <div id="hidden_cb" style="opacity: 0; z-index: 0; flex-shrink: 0; order: 0; background: #fff;"></div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(200, 200);
    engine.load_html(html, None);
    engine.render();

    let id = find_by_id(engine.dom().unwrap(), "hidden_cb");
    let st = engine.style_tree().unwrap().get_style(id).unwrap();
    assert_eq!(st.opacity, 0.0);
    assert_eq!(st.z_index, Some(0));
    assert!(st.flex_shrink_zero);
    assert_eq!(st.flex_order, 0);
}

#[test]
fn scoped_css_custom_properties_inherit_from_dark_header_ancestor() {
    let html = r#"<html><body>
        <header data-color-mode="dark">
            <a id="dark_btn" class="btn">Icon</a>
        </header>
        <a id="light_btn" class="btn">Light</a>
    </body></html>"#;
    let css = r#"
        :root { --btn-fg: #111111; }
        [data-color-mode="dark"] { --btn-fg: #f0f6fc; }
        .btn { color: var(--btn-fg); }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);

    assert_eq!(
        styles.get_style(find_by_id(&dom, "dark_btn")).unwrap().color,
        Rgba::new(0xf0, 0xf6, 0xfc, 255)
    );
    assert_eq!(
        styles.get_style(find_by_id(&dom, "light_btn")).unwrap().color,
        Rgba::new(0x11, 0x11, 0x11, 255)
    );
}

#[test]
fn inline_grid_min_content_button_keeps_icon_label_and_counter_on_one_line() {
    let html = r#"<html><body style="margin:0;">
        <a id="btn" style="display:inline-flex; height:28px; padding:0 8px;">
            <span style="display:grid; grid-template-columns: min-content minmax(0, auto) min-content; column-gap:6px; align-items:center;">
                <span id="ico" style="display:inline-block; width:16px; height:16px;">I</span>
                <span id="lbl">Fork<span id="cnt" style="display:inline-block; text-align:center; padding:0 6px; margin-left:4px;">16.6k</span></span>
            </span>
        </a>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(390, 400);
    engine.load_html(html, None);
    engine.render();

    fn find_box<'a>(b: &'a nirvana_layout::box_type::LayoutBox, target: nirvana_dom::NodeId) -> Option<&'a nirvana_layout::box_type::LayoutBox> {
        if b.node_id() == Some(target) {
            return Some(b);
        }
        for c in &b.children {
            if let Some(found) = find_box(c, target) {
                return Some(found);
            }
        }
        None
    }

    let dom = engine.dom().unwrap();
    let root = engine.layout_root().unwrap();
    let ico_bb = find_box(root, find_by_id(dom, "ico")).unwrap().dimensions.border_box();
    let cnt_bb = find_box(root, find_by_id(dom, "cnt")).unwrap().dimensions.border_box();
    let btn_bb = find_box(root, find_by_id(dom, "btn")).unwrap().dimensions.border_box();

    // Counter badge must sit to the right of the icon on the SAME horizontal row inside the button!
    assert!(
        cnt_bb.x() > ico_bb.right(),
        "counter badge should be to the right of icon: ico_right={} cnt_x={}",
        ico_bb.right(),
        cnt_bb.x()
    );
    assert!(
        cnt_bb.bottom() <= btn_bb.bottom() + 2.0,
        "counter badge spilled below button: cnt_bottom={} btn_bottom={}",
        cnt_bb.bottom(),
        btn_bb.bottom()
    );
}

fn find_layout_box<'a>(
    b: &'a nirvana_layout::box_type::LayoutBox,
    target: nirvana_dom::NodeId,
) -> Option<&'a nirvana_layout::box_type::LayoutBox> {
    if b.node_id() == Some(target) {
        return Some(b);
    }
    for c in &b.children {
        if let Some(found) = find_layout_box(c, target) {
            return Some(found);
        }
    }
    None
}

#[test]
fn box_sizing_inherit_propagates_border_box_and_prevents_overflow() {
    let html = r#"<html><head><style>
        html { box-sizing: border-box; }
        *, *::before, *::after { box-sizing: inherit; }
        body { margin: 0; }
        #hero { width: 100%; padding: 0 24px; }
    </style></head><body><div id="hero">Content</div></body></html>"#;
    let mut engine = NirvanaEngine::new(390, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let hero_id = find_by_id(dom, "hero");
    let st = engine.style_tree().unwrap().get_style(hero_id).unwrap();
    assert!(st.box_sizing_border_box, "box-sizing: inherit must inherit border-box from html");

    let bb = find_layout_box(engine.layout_root().unwrap(), hero_id)
        .unwrap()
        .dimensions
        .border_box();
    assert!(
        bb.width() <= 390.5,
        "width:100% + padding:0 24px with inherited border-box must not overflow viewport: got {}",
        bb.width()
    );
}

#[test]
fn background_shorthand_resets_ua_button_background_including_minified_zero_zero() {
    let html = r#"<html><head><style>
        #b_zero { background: 0 0; border-style: none; }
        #b_url  { background: no-repeat center url("data:image/png;base64,iVBORw0KGgo="); border: 0; }
        #b_all  { all: unset; }
    </style></head><body>
        <button id="b_zero">Menu</button>
        <button id="b_url">Icon</button>
        <button id="b_all">Unset</button>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(390, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let styles = engine.style_tree().unwrap();
    for id_name in ["b_zero", "b_url", "b_all"] {
        let st = styles.get_style(find_by_id(dom, id_name)).unwrap();
        assert_eq!(
            st.background_color.a, 0,
            "{id_name} must clear UA button background to transparent, got {:?}",
            st.background_color
        );
        assert_eq!(st.border_width, 0.0, "{id_name} must clear UA button border");
    }
}

#[test]
fn var_with_fallback_prefers_defined_custom_property_over_fallback() {
    let html = r#"<html><body>
        <div id="defined" class="a">Hi</div>
        <div id="missing" class="b">Hi</div>
    </body></html>"#;
    let css = r#"
        :root { --brand: #10b981; }
        .a { color: var(--brand, #ff0000); }
        .b { color: var(--undefined-token, #ff0000); }
    "#;
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);

    assert_eq!(
        styles.get_style(find_by_id(&dom, "defined")).unwrap().color,
        Rgba::new(0x10, 0xb9, 0x81, 255)
    );
    assert_eq!(
        styles.get_style(find_by_id(&dom, "missing")).unwrap().color,
        Rgba::new(0xff, 0x00, 0x00, 255)
    );
}

#[test]
fn color_currentcolor_inherits_parent_color_over_ua_link_blue() {
    let html = r#"<html><head><style>
        .card { color: #ffffff; background: #0a892c; }
        .card a { color: currentColor; }
    </style></head><body><div class="card"><a id="lnk" href="/">Headline</a></div></body></html>"#;
    let mut engine = NirvanaEngine::new(390, 300);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let st = engine.style_tree().unwrap().get_style(find_by_id(dom, "lnk")).unwrap();
    assert_eq!(st.color, Rgba::new(255, 255, 255, 255));
}

#[test]
fn offscreen_drawers_and_clip_rect_sr_only_are_hidden() {
    let html = r#"<html><head><style>
        #sr1 { position: absolute; clip: rect(0, 0, 0, 0); }
        #sr2 { clip-path: inset(50%); }
        #dr1 { position: fixed; transform: translateX(100%); }
        #dr2 { position: fixed; translate: -100% 0; }
        #dr3 { position: fixed; --tw-translate-x: -100%; transform: translate(var(--tw-translate-x), 0); }
    </style></head><body>
        <span id="sr1">Screen reader</span>
        <span id="sr2">Visually hidden</span>
        <aside id="dr1">Right drawer</aside>
        <aside id="dr2">Left drawer v4</aside>
        <aside id="dr3">Left drawer tw</aside>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(390, 300);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let styles = engine.style_tree().unwrap();
    for id_name in ["sr1", "sr2", "dr1", "dr2", "dr3"] {
        let st = styles.get_style(find_by_id(dom, id_name)).unwrap();
        assert!(st.offscreen_hidden, "{id_name} should be offscreen_hidden");
    }
}

#[test]
fn dark_theme_headings_inherit_white_from_body_without_ua_override() {
    let html = r#"<html><body style="background:#111111; color:#ffffff;">
        <h1 id="title">Enterprise Linux</h1>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(390, 300);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let st = engine.style_tree().unwrap().get_style(find_by_id(dom, "title")).unwrap();
    assert_eq!(st.color, Rgba::new(255, 255, 255, 255));
}

#[test]
fn horizontal_scroll_flex_nav_and_min_width_fit_content_cards_never_crush_items() {
    let html = r#"<html><body style="margin:0;">
        <ul style="display:flex; overflow-x:auto; list-style:none; padding:0; margin:0; gap:12px;">
            <li id="n1" style="white-space:nowrap;">Home</li>
            <li id="n2" style="white-space:nowrap;">Investigations</li>
            <li id="n3" style="white-space:nowrap;">Politics</li>
            <li id="n4" style="white-space:nowrap;">Business</li>
            <li id="n5" style="white-space:nowrap;">International</li>
            <li id="n6" style="white-space:nowrap;">Technology</li>
        </ul>
        <div style="display:flex; overflow-x:scroll;">
            <div id="c1" style="min-width:fit-content;"><div style="width:280px;height:80px;">Card 1</div></div>
            <div id="c2" style="min-width:fit-content;"><div style="width:280px;height:80px;">Card 2</div></div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(390, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let root = engine.layout_root().unwrap();
    let n1 = find_layout_box(root, find_by_id(dom, "n1")).unwrap().dimensions.border_box();
    let n2 = find_layout_box(root, find_by_id(dom, "n2")).unwrap().dimensions.border_box();
    let n3 = find_layout_box(root, find_by_id(dom, "n3")).unwrap().dimensions.border_box();
    assert!(n2.x() >= n1.right() + 10.0, "nav items must not overlap: n1_right={} n2_x={}", n1.right(), n2.x());
    assert!(n3.x() >= n2.right() + 10.0, "nav items must not overlap: n2_right={} n3_x={}", n2.right(), n3.x());

    let c1 = find_layout_box(root, find_by_id(dom, "c1")).unwrap().dimensions.border_box();
    let c2 = find_layout_box(root, find_by_id(dom, "c2")).unwrap().dimensions.border_box();
    assert!(c1.width() >= 275.0, "min-width:fit-content card must not be crushed: {}", c1.width());
    assert!(c2.x() >= c1.right() - 1.0, "cards must sit side-by-side without overlap: c1_right={} c2_x={}", c1.right(), c2.x());
}

#[test]
fn grid_template_areas_repeated_single_area_stays_single_column() {
    let html = r#"<html><head><style>
        #card { display: grid; grid-template-areas: "photo photo photo" "title title title"; }
    </style></head><body><div id="card"><div>Img</div><h3 id="hl">Full width headline</h3></div></body></html>"#;
    let mut engine = NirvanaEngine::new(390, 300);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let st = engine.style_tree().unwrap().get_style(find_by_id(dom, "card")).unwrap();
    assert_eq!(st.grid_cols, 1, "repeated single area name in row 1 must not split into 3 narrow columns");
}
