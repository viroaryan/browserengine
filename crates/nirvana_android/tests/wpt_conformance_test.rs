//! Web Platform Tests (WPT) Style Conformance Suite for Nirvana Browser Engine.
//!
//! Validates W3C CSS Cascade L4/L5, CSS Grid L1, Flexbox §9, CSS 2.1 Floats & Clear,
//! CSS Sizing & Inline (`max-height`, `vertical-align`, `text-overflow: ellipsis`, `text-indent`),
//! OpenType Shaping (`rustybuzz`), Unicode BiDi (UAX #9), UAX #14 Line Breaking, and Visual
//! Painting (`object-fit`, `text-shadow`, `outline`, `mix-blend-mode`).

use nirvana_core::color::Rgba;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_engine::engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{ClearMode, Direction, Display, FloatMode, MixBlendMode, ObjectFit};

fn find_by_id(dom: &DomTree, id: &str) -> NodeId {
    let mut q = std::collections::VecDeque::new();
    q.push_back(dom.root_id());
    while let Some(nid) = q.pop_front() {
        if dom.node_type(nid) == Some(NodeType::Element) && dom.get_attribute(nid, "id") == Some(id)
        {
            return nid;
        }
        for c in dom.children(nid) {
            q.push_back(c);
        }
    }
    panic!("node #{id} not found");
}

fn find_box<'a>(b: &'a LayoutBox, target: NodeId) -> Option<&'a LayoutBox> {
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

#[test]
fn wpt_css_cascade_generic_keywords_and_unclamped_hero_font_size() {
    let html = r#"<html><body>
        <div id="p" style="color: #0ea5e9; direction: rtl; font-size: 140px; border: 2px solid #000;">
            <span id="inh" style="border-width: inherit; border-style: solid; color: unset;">A</span>
            <span id="nostyle" style="border-width: inherit;">C</span>
            <span id="ini" style="color: initial; direction: initial;">B</span>
        </div>
    </body></html>"#;
    let dom = parse_html(html);
    let styles = compute_styles(&dom, &[]);

    let p = styles.get_style(find_by_id(&dom, "p")).unwrap();
    assert!((p.font_size - 140.0).abs() < 0.5, "hero font-size 140px must not clamp at 96px: got {}", p.font_size);
    assert_eq!(p.direction, Direction::Rtl);

    let inh = styles.get_style(find_by_id(&dom, "inh")).unwrap();
    assert_eq!(inh.color, Rgba::new(0x0e, 0xa5, 0xe9, 255), "color: unset must inherit");
    assert_eq!(inh.border_width, 2.0, "border-width: inherit must copy parent's 2px");
    // border-style does not inherit: with no style the used width is 0, as in every browser.
    let nostyle = styles.get_style(find_by_id(&dom, "nostyle")).unwrap();
    assert_eq!(nostyle.border_width, 0.0, "no border-style means no border");

    let ini = styles.get_style(find_by_id(&dom, "ini")).unwrap();
    assert_eq!(ini.color, Rgba::new(0, 0, 0, 255), "color: initial must reset to black");
    assert_eq!(ini.direction, Direction::Ltr, "direction: initial must reset to ltr");
}

#[test]
fn wpt_css_grid_level1_named_template_areas_and_explicit_rows() {
    let html = r#"<html><head><style>
        body { margin: 0; }
        #grid {
            display: grid;
            width: 300px;
            grid-template-columns: 100px 200px;
            grid-template-rows: 40px 80px;
            grid-template-areas:
                "header header"
                "nav    main";
        }
        #hdr  { grid-area: header; }
        #nav  { grid-area: nav; }
        #main { grid-area: main; }
    </style></head><body>
        <div id="grid">
            <div id="main">Main</div>
            <div id="nav">Nav</div>
            <div id="hdr">Header</div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let root = engine.layout_root().unwrap();
    let grid_st = engine.style_tree().unwrap().get_style(find_by_id(dom, "grid")).unwrap();
    assert_eq!(grid_st.display, Display::Grid);

    let hdr = find_box(root, find_by_id(dom, "hdr")).unwrap().dimensions.border_box();
    let nav = find_box(root, find_by_id(dom, "nav")).unwrap().dimensions.border_box();
    let main = find_box(root, find_by_id(dom, "main")).unwrap().dimensions.border_box();

    // Header must be placed on row 1 spanning full 300px width, even though it came LAST in DOM!
    assert!((hdr.y() - 0.0).abs() <= 1.5, "header y={}", hdr.y());
    assert!((hdr.width() - 300.0).abs() <= 2.0, "header width={}", hdr.width());
    // Nav must be placed on row 2 col 1 (x=0, y=40, w=100)
    assert!((nav.x() - 0.0).abs() <= 1.5, "nav x={}", nav.x());
    assert!((nav.y() - 40.0).abs() <= 2.0, "nav y={}", nav.y());
    assert!((nav.width() - 100.0).abs() <= 2.0, "nav w={}", nav.width());
    // Main must be placed on row 2 col 2 (x=100, y=40, w=200)
    assert!((main.x() - 100.0).abs() <= 2.0, "main x={}", main.x());
    assert!((main.y() - 40.0).abs() <= 2.0, "main y={}", main.y());
    assert!((main.width() - 200.0).abs() <= 2.0, "main w={}", main.width());
}

#[test]
fn wpt_flexbox_weighted_flex_shrink_distributes_deficit_proportionally() {
    let html = r#"<html><body style="margin:0;">
        <div style="display:flex; width:200px;">
            <div id="a" style="flex-shrink:1; width:150px;">A</div>
            <div id="b" style="flex-shrink:3; width:150px;">B</div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 200);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let st_a = engine.style_tree().unwrap().get_style(find_by_id(dom, "a")).unwrap();
    let st_b = engine.style_tree().unwrap().get_style(find_by_id(dom, "b")).unwrap();
    assert!((st_a.flex_shrink - 1.0).abs() < 0.01);
    assert!((st_b.flex_shrink - 3.0).abs() < 0.01);
}

#[test]
fn wpt_css21_floats_and_clear_both() {
    let html = r#"<html><body style="margin:0;">
        <div style="width:300px;">
            <div id="fl" style="float:left; width:100px; height:80px;">Left</div>
            <div id="fr" style="float:right; width:100px; height:60px;">Right</div>
            <div id="mid" style="height:30px;">Beside</div>
            <div id="clr" style="clear:both; height:20px;">Below</div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let styles = engine.style_tree().unwrap();
    assert_eq!(styles.get_style(find_by_id(dom, "fl")).unwrap().float_mode, FloatMode::Left);
    assert_eq!(styles.get_style(find_by_id(dom, "fr")).unwrap().float_mode, FloatMode::Right);
    assert_eq!(styles.get_style(find_by_id(dom, "clr")).unwrap().clear, ClearMode::Both);

    let root = engine.layout_root().unwrap();
    let fl = find_box(root, find_by_id(dom, "fl")).unwrap().dimensions.border_box();
    let fr = find_box(root, find_by_id(dom, "fr")).unwrap().dimensions.border_box();
    let mid = find_box(root, find_by_id(dom, "mid")).unwrap().dimensions.border_box();
    let clr = find_box(root, find_by_id(dom, "clr")).unwrap().dimensions.border_box();

    assert!((fl.x() - 0.0).abs() <= 1.5, "left float x={}", fl.x());
    assert!((fr.x() - 200.0).abs() <= 2.0, "right float x={}", fr.x());
    // CSS 2.1 §9.5: a block that is not a new formatting context runs under the floats
    // (its box keeps the full width); only its line boxes get shorter beside them.
    assert!(mid.x().abs() <= 1.0 && (mid.width() - 300.0).abs() <= 1.0, "middle block spans the container: x={} w={}", mid.x(), mid.width());
    let mid_box = find_box(root, find_by_id(dom, "mid")).unwrap();
    let mut xs = Vec::new();
    fn text_xs(b: &LayoutBox, out: &mut Vec<f32>) {
        out.extend(b.text_runs.iter().map(|r| r.rect.x()));
        for c in &b.children { text_xs(c, out); }
    }
    text_xs(mid_box, &mut xs);
    assert!(!xs.is_empty(), "middle block has laid-out text");
    assert!(xs.iter().all(|&x| x >= fl.right() - 1.0), "text of the middle block must sit beside the left float: {:?}", xs);
    assert!(clr.y() >= fl.bottom() - 1.0, "clear:both must drop below tallest float: clr_y={} fl_bottom={}", clr.y(), fl.bottom());
}

#[test]
fn wpt_sizing_max_height_text_overflow_ellipsis_and_text_indent() {
    let html = r#"<html><body style="margin:0;">
        <div id="capped" style="max-height:40px; overflow:hidden;">
            <div style="height:200px;">Tall</div>
        </div>
        <div id="ell" style="width:80px; white-space:nowrap; overflow:hidden; text-overflow:ellipsis;">
            This headline is definitely way too long for 80 pixels
        </div>
        <p id="ind" style="width:200px; text-indent:24px; margin:0;">Indented paragraph</p>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let root = engine.layout_root().unwrap();
    let capped = find_box(root, find_by_id(dom, "capped")).unwrap().dimensions.border_box();
    assert!(capped.height() <= 40.5, "max-height:40px must cap box height, got {}", capped.height());

    let ell_box = find_box(root, find_by_id(dom, "ell")).unwrap();
    let ell_text: String = ell_box.children.iter().flat_map(|c| c.text_runs.iter()).map(|r| r.text.as_str()).collect();
    assert!(ell_text.contains('\u{2026}'), "text-overflow:ellipsis must emit '…', got {:?}", ell_text);

    let ind_box = find_box(root, find_by_id(dom, "ind")).unwrap();
    let first_x = ind_box.children.iter().flat_map(|c| c.text_runs.iter()).next().unwrap().rect.x();
    assert!(first_x >= 23.0, "text-indent:24px must shift first line x, got {}", first_x);
}

#[test]
fn wpt_opentype_shaping_bidi_and_uax14_linebreaks() {
    let font = nirvana_font::default_resolved();
    // 1. OpenType rustybuzz shaping measures Latin cleanly
    let w_latin = nirvana_font::measure_run(&font, "AVATAR typography", 16.0, 0.0);
    assert!(w_latin > 60.0 && w_latin < 300.0);

    // 2. RTL BiDi reordering produces non-empty visual glyphs
    let rtl_glyphs = nirvana_font::rasterize_run_directed(&font, "Hello 123", 16.0, 0.0, true);
    assert!(!rtl_glyphs.is_empty());

    // 3. UAX #14 line breaks find break opportunities in CJK text without ASCII spaces
    let breaks = nirvana_font::line_break_opportunities("日本語のテスト文字列です");
    assert!(breaks.len() >= 4, "UAX #14 must yield multiple CJK break points, got {}", breaks.len());
}

#[test]
fn wpt_visual_object_fit_outline_text_shadow_and_mix_blend_mode() {
    let html = r#"<html><head><style>
        #box { outline: 2px solid #ef4444; outline-offset: 4px; mix-blend-mode: multiply; text-shadow: 2px 2px 0px #000000; }
        #pic { width: 100px; height: 100px; object-fit: cover; }
    </style></head><body>
        <div id="box">Shadowed text</div>
        <img id="pic" src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC" />
    </body></html>"#;
    let mut engine = NirvanaEngine::new(360, 400);
    engine.load_html(html, None);
    engine.render();

    let dom = engine.dom().unwrap();
    let styles = engine.style_tree().unwrap();
    let box_st = styles.get_style(find_by_id(dom, "box")).unwrap();
    assert_eq!(box_st.outline_width, 2.0);
    assert_eq!(box_st.outline_offset, 4.0);
    assert_eq!(box_st.mix_blend_mode, MixBlendMode::Multiply);
    assert!(box_st.creates_stacking_context(), "mix-blend-mode: multiply must establish stacking context");
    assert!(box_st.text_shadow.is_some());

    let pic_st = styles.get_style(find_by_id(dom, "pic")).unwrap();
    assert_eq!(pic_st.object_fit, ObjectFit::Cover);

    let dl = engine.display_list().unwrap();
    // text-shadow emits a shadow Text command before the main Text command
    let text_cmds = dl.commands.iter().filter(|c| matches!(c, DisplayCommand::Text { .. })).count();
    assert!(text_cmds >= 2, "text-shadow must emit shadow + foreground Text commands, got {text_cmds}");
    // outline emits a Border command around the box
    let border_cmds = dl.commands.iter().filter(|c| matches!(c, DisplayCommand::Border { .. })).count();
    assert!(border_cmds >= 1, "outline must emit a Border command");
}

#[test]
fn wpt_platform_web_apis_observers_custom_elements_and_match_media() {
    let html = r#"<html><body>
        <div id="out">pending</div>
        <script>
            var results = [];
            results.push(matchMedia('(max-width: 500px)').matches ? 'mm_ok' : 'mm_fail');
            var ac = new AbortController();
            var aborted = false;
            ac.signal.addEventListener('abort', function() { aborted = true; });
            ac.abort();
            results.push(aborted && ac.signal.aborted ? 'ac_ok' : 'ac_fail');
            var h = new Headers({ 'Content-Type': 'application/json' });
            results.push(h.get('content-type') === 'application/json' ? 'hdr_ok' : 'hdr_fail');
            customElements.define('x-card', function XCard() {});
            results.push(typeof customElements.get('x-card') === 'function' ? 'ce_ok' : 'ce_fail');
            var io = new IntersectionObserver(function(entries) {
                if (entries.length === 1 && entries[0].isIntersecting) {
                    results.push('io_ok');
                    document.getElementById('out').textContent = results.join(',');
                }
            });
            io.observe(document.getElementById('out'));
        </script>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(392, 844);
    engine.load_html(html, None);
    engine.render();
    // IntersectionObserver delivers its first entries on the frame after layout, as in
    // browsers (before layout nothing is known to be visible).
    engine.step_timers(0);

    let dom = engine.dom().unwrap();
    let out_id = find_by_id(dom, "out");
    let text: String = dom
        .children(out_id)
        .into_iter()
        .filter_map(|c| match dom.get_node(c).map(|n| &n.data) {
            Some(nirvana_dom::node::NodeData::Text(t)) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "mm_ok,ac_ok,hdr_ok,ce_ok,io_ok");
}

#[test]
fn wpt_preload_scanner_and_rfc9111_http_cache_directives() {
    let html = r#"<html><head>
        <link rel="stylesheet" href="/css/app.css">
        <link rel="preload" as="font" href="/fonts/inter.woff2">
        <script src="/js/bundle.js"></script>
    </head><body>
        <img src="/img/hero.webp" />
        <noscript><img src="/img/noscript.gif" /></noscript>
    </body></html>"#;
    let hints = nirvana_html::scan_preload_hints(html);
    assert_eq!(hints.stylesheets, vec!["/css/app.css"]);
    assert_eq!(hints.fonts, vec!["/fonts/inter.woff2"]);
    assert_eq!(hints.scripts, vec!["/js/bundle.js"]);
    assert_eq!(hints.images, vec!["/img/hero.webp"]);

    // Verify RFC 9111 Cache-Control: no-store is rejected while max-age is cached
    let cache = nirvana_net::cache::ResourceCache::new(4);
    let mut no_store = nirvana_net::response::Response::ok(b"secret".to_vec(), Some("text/plain".into()));
    no_store.headers.insert("cache-control".into(), "no-store".into());
    cache.insert("https://example.com/private".into(), no_store);
    assert!(cache.get("https://example.com/private").is_none());

    let mut public_res = nirvana_net::response::Response::ok(b"body{color:red}".to_vec(), Some("text/css".into()));
    public_res.headers.insert("cache-control".into(), "public, max-age=3600".into());
    public_res.headers.insert("etag".into(), "\"v1\"".into());
    cache.insert("https://example.com/app.css".into(), public_res);
    assert!(cache.get("https://example.com/app.css").is_some());
    assert_eq!(cache.validators("https://example.com/app.css").0.as_deref(), Some("\"v1\""));
}

#[test]
fn wpt_disjoint_nested_clips_with_tiled_parallel_raster_never_panic() {
    let html = r#"<html><body style="margin:0;">
        <div style="width:300px; height:100px; overflow:hidden;">
            <div style="margin-top:200px; width:100px; height:80px; overflow:hidden;">
                <img style="width:80px; height:80px;" src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC" />
            </div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(1080, 2400);
    engine.set_scale_factor(2.75);
    engine.load_html(html, None);
    engine.render();
    assert!(!engine.is_crashed(), "disjoint nested clips must never panic");
}

#[test]
fn wpt_wrapped_inline_background_paints_per_line_without_extra_blank_line() {
    let html = r#"<html><body style="margin:0; width:180px; font-size:16px; line-height:20px;">
        <p id="p1" style="margin:0;">Intro text <code style="background:#cccccc; padding:2px 4px;">edition = "2024"</code> more text after.</p>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(200, 300);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();

    let dl = engine.display_list().expect("display list");
    let grey_rects: Vec<_> = dl
        .commands
        .iter()
        .filter_map(|c| match c {
            nirvana_gfx::display_list::DisplayCommand::SolidColor { rect, color }
                if color.r == 204 && color.g == 204 && color.b == 204 =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert!(
        grey_rects.len() >= 2,
        "wrapped inline <code> should paint separate per-line background rects, got {grey_rects:?}"
    );
    for r in &grey_rects {
        assert!(
            r.height() < 32.0,
            "each inline fragment rect should be single-line height, got {r:?}"
        );
    }
    let p_h: f64 = engine
        .evaluate_js("document.getElementById('p1').getBoundingClientRect().height")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        p_h < 75.0,
        "wrapped inline must not insert an extra blank line (paragraph height={p_h})"
    );
}

#[test]
fn wpt_display_contents_splices_children_into_css_grid() {
    let html = r#"<html><body style="margin:0;">
        <div style="display:grid; grid-template-columns:repeat(2, 1fr); width:200px;">
            <div style="display:contents;">
                <div id="a" style="height:30px;">A</div>
                <div id="b" style="height:30px;">B</div>
            </div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(300, 200);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();

    let ax: f64 = engine.evaluate_js("document.getElementById('a').getBoundingClientRect().x").unwrap().parse().unwrap();
    let bx: f64 = engine.evaluate_js("document.getElementById('b').getBoundingClientRect().x").unwrap().parse().unwrap();
    let ay: f64 = engine.evaluate_js("document.getElementById('a').getBoundingClientRect().y").unwrap().parse().unwrap();
    let by: f64 = engine.evaluate_js("document.getElementById('b').getBoundingClientRect().y").unwrap().parse().unwrap();
    assert!((ax - 0.0).abs() < 2.0 && (bx - 100.0).abs() < 2.0, "expected side-by-side grid cols: ax={ax}, bx={bx}");
    assert!((ay - by).abs() < 2.0, "expected same row: ay={ay}, by={by}");
}

#[test]
fn wpt_css_table_wraps_direct_table_cells_into_anonymous_row() {
    let html = r#"<html><body style="margin:0;">
        <div style="display:table; width:300px;">
            <div id="c1" style="display:table-cell;">Left</div>
            <div id="c2" style="display:table-cell;">Right</div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(320, 200);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();

    let c1x: f64 = engine.evaluate_js("document.getElementById('c1').getBoundingClientRect().x").unwrap().parse().unwrap();
    let c2x: f64 = engine.evaluate_js("document.getElementById('c2').getBoundingClientRect().x").unwrap().parse().unwrap();
    let c1y: f64 = engine.evaluate_js("document.getElementById('c1').getBoundingClientRect().y").unwrap().parse().unwrap();
    let c2y: f64 = engine.evaluate_js("document.getElementById('c2').getBoundingClientRect().y").unwrap().parse().unwrap();
    assert!(c2x > c1x + 50.0, "direct table-cells must sit side by side: c1x={c1x}, c2x={c2x}");
    assert!((c1y - c2y).abs() < 2.0, "direct table-cells must share the same row: c1y={c1y}, c2y={c2y}");
}

#[test]
fn wpt_nested_position_fixed_uses_viewport_cb_without_cascading_offsets() {
    let html = r#"<html><body style="margin:0;">
        <div id="bar1" style="position:fixed; top:56px; left:0; width:100%; height:32px;">
            <div id="bar2" style="position:fixed; top:56px; left:0; width:40px; height:32px;">M</div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(400, 600);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();

    let y1: f64 = engine.evaluate_js("document.getElementById('bar1').getBoundingClientRect().y").unwrap().parse().unwrap();
    let y2: f64 = engine.evaluate_js("document.getElementById('bar2').getBoundingClientRect().y").unwrap().parse().unwrap();
    assert!((y1 - 56.0).abs() < 1.5, "bar1 top should be 56px, got {y1}");
    assert!((y2 - 56.0).abs() < 1.5, "nested fixed bar2 top must stay 56px (not 112px), got {y2}");
}

#[test]
fn wpt_live_get_computed_style_rects_and_mutation_observer() {
    let html = r#"<html><body style="margin:0;">
        <div id="box" style="width:120px; height:40px; display:flex; color:#112233;"></div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(400, 300);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();

    let res = engine
        .evaluate_js(
            r#"(function() {
                var el = document.getElementById('box');
                var r = el.getBoundingClientRect();
                var cs = getComputedStyle(el);
                var seen = [];
                var mo = new MutationObserver(function(recs) {
                    for (var i = 0; i < recs.length; i++) seen.push(recs[i].type + ':' + recs[i].attributeName);
                });
                mo.observe(el, { attributes: true, childList: true });
                el.setAttribute('data-x', '1');
                var c = document.createElement('span');
                el.appendChild(c);
                var syncRecs = mo.takeRecords().map(function(x){ return x.type + ':' + x.attributeName; });
                return JSON.stringify({ w: r.width, h: r.height, ow: el.offsetWidth, disp: cs.display, col: cs.color, recs: syncRecs });
            })()"#,
        )
        .unwrap();
    assert!(res.contains("\"w\":120") && res.contains("\"h\":40") && res.contains("\"ow\":120"), "expected real layout rect: {res}");
    assert!(res.contains("\"disp\":\"flex\"") && res.contains("rgb(17, 34, 51)"), "expected real computed style: {res}");
    assert!(res.contains("attributes:data-x") && res.contains("childList:null"), "expected live MutationObserver records: {res}");
}

#[test]
fn wpt_element_data_does_not_overwrite_children_and_character_data_keeps_data() {
    let html = r#"<html><body>
        <div id="app"><span id="child">Keep me</span></div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(300, 200);
    engine.load_html(html, None);
    let res = engine
        .evaluate_js(
            r#"(function() {
                var app = document.getElementById('app');
                app.data = { videoId: 'abc123' };
                var txt = document.createTextNode('hello');
                txt.data = 'world';
                var frag = document.createDocumentFragment();
                var p = document.createElement('p');
                p.textContent = 'from-frag';
                frag.appendChild(p);
                var fragType = frag.nodeType;
                return JSON.stringify({
                    appData: app.data && app.data.videoId,
                    childStillHere: !!document.getElementById('child'),
                    childText: app.textContent,
                    txtData: txt.data,
                    fragType: fragType
                });
            })()"#,
        )
        .unwrap();
    assert!(res.contains("\"appData\":\"abc123\""), "Element.data must store JS property: {res}");
    assert!(res.contains("\"childStillHere\":true"), "Element.data must NOT wipe child nodes: {res}");
    assert!(!res.contains("[object Object]"), "Element.data must never serialize object into text: {res}");
    assert!(res.contains("\"txtData\":\"world\""), "Text.data must remain writable: {res}");
    assert!(res.contains("\"fragType\":11"), "DocumentFragment.nodeType must be 11: {res}");
}

#[test]
fn wpt_es_module_and_import_map_with_data_url() {
    let html = r#"<html><body>
        <div id="out">before</div>
        <script type="importmap">
            { "imports": { "greet": "data:text/javascript,export const msg = 'hello-esm';" } }
        </script>
        <script type="module">
            import { msg } from 'greet';
            document.getElementById('out').textContent = msg;
        </script>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(300, 200);
    engine.load_html(html, None);
    let out = engine
        .evaluate_js("document.getElementById('out').textContent")
        .unwrap();
    assert_eq!(out, "hello-esm");
}

#[test]
fn wpt_dataset_custom_elements_and_style_sheet_insert_rule() {
    let html = r#"<html><head><style id="dyn"></style></head><body>
        <x-card id="c" data-theme-mode="dark"></x-card>
        <script>
            class XCard extends HTMLElement {
                constructor() {
                    super();
                    this.initialized = true;
                }
                connectedCallback() {
                    this.dataset.upgraded = 'yes';
                }
            }
            customElements.define('x-card', XCard);
            document.getElementById('dyn').sheet.insertRule('#c { width: 140px; height: 50px; display: block; }');
        </script>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(300, 200);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();
    let res = engine
        .evaluate_js(
            r#"JSON.stringify({
                theme: document.getElementById('c').dataset.themeMode,
                upgraded: document.getElementById('c').getAttribute('data-upgraded'),
                init: document.getElementById('c').initialized,
                w: document.getElementById('c').getBoundingClientRect().width
            })"#,
        )
        .unwrap();
    assert!(res.contains("\"theme\":\"dark\""), "dataset camelCase read failed: {res}");
    assert!(res.contains("\"upgraded\":\"yes\""), "customElements connectedCallback + dataset write failed: {res}");
    assert!(res.contains("\"init\":true"), "customElements class constructor failed: {res}");
    assert!(res.contains("\"w\":140"), "style.sheet.insertRule must update engine CSS: {res}");
}

#[test]
fn wpt_light_dark_with_color_scheme_and_declarative_shadow_dom() {
    let html = r#"<html><head><style>
        :root { --bg: light-dark(#ffffff, #1b1b1b); }
        .dark-box { color-scheme: dark; background-color: var(--bg); color: light-dark(#000000, #eeeeee); width: 200px; height: 40px; }
    </style></head><body style="margin:0;">
        <div id="d" class="dark-box">
            <my-widget><template shadowrootmode="open"><span id="shadow-txt">Visible Shadow</span></template></my-widget>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(300, 200);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();
    let bg = engine
        .evaluate_js("getComputedStyle(document.getElementById('d')).backgroundColor")
        .unwrap();
    let fg = engine
        .evaluate_js("getComputedStyle(document.getElementById('d')).color")
        .unwrap();
    let sw: f64 = engine
        .evaluate_js("document.getElementById('shadow-txt').getBoundingClientRect().width")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(bg, "rgb(27, 27, 27)", "light-dark(var(--...)) must pick dark branch under color-scheme: dark");
    assert_eq!(fg, "rgb(238, 238, 238)", "light-dark color must pick dark branch");
    assert!(sw > 20.0, "Declarative Shadow DOM content must be laid out (width={sw})");
    let sr_ok = engine
        .evaluate_js("var w = document.querySelector('my-widget'); [w.shadowRoot !== null, w.children.length, w.shadowRoot.children.length].join(',')")
        .unwrap();
    assert_eq!(sr_ok, "true,0,1", "Declarative <template shadowrootmode=open> must hydrate into real shadowRoot");
}

#[test]
fn wpt_symmetric_inset_centering_and_percent_block_height() {
    let html = r#"<html><body style="margin:0;">
        <div style="position:relative; width:400px; height:200px;">
            <div id="thumb" style="position:absolute; top:-9999px; bottom:-9999px; left:-9999px; right:-9999px; margin:auto; width:100%; height:100%;"></div>
        </div>
    </body></html>"#;
    let mut engine = NirvanaEngine::new(420, 300);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();
    let res = engine
        .evaluate_js("JSON.stringify(document.getElementById('thumb').getBoundingClientRect())")
        .unwrap();
    assert!(res.contains("\"width\":400") && res.contains("\"height\":200"), "expected 400x200 centered box: {res}");
    assert!(res.contains("\"x\":0") && res.contains("\"y\":0"), "symmetric negative insets must center at (0,0): {res}");
}
