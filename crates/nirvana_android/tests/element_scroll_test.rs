//! Element scroll containers, touch gesture routing, scroll events and the hit testing that
//! reads the display list (what is painted on top is what a tap lands on).

use nirvana_engine::engine::NirvanaEngine;

const CSS: &str = "html, body { margin: 0; } .item { height: 50px; }";

fn page_with_scroll_box() -> NirvanaEngine {
    let mut items = String::new();
    for i in 0..10 {
        items.push_str(&format!(r#"<div class="item" id="it{i}">item {i}</div>"#));
    }
    let html = format!(
        r#"<html><body>
        <div id="box" style="height: 100px; overflow-y: auto">{items}</div>
        <div style="height: 2000px"></div>
        <script>
          window.__boxScrolls = 0;
          window.__pageScrolls = 0;
          document.getElementById('box').addEventListener('scroll', function () {{ window.__boxScrolls++; }});
          window.addEventListener('scroll', function () {{ window.__pageScrolls++; }});
        </script>
        </body></html>"#
    );
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(&html, Some(CSS));
    engine.render();
    engine
}

fn node(engine: &NirvanaEngine, id: &str) -> Option<nirvana_dom::NodeId> {
    let dom = engine.dom()?;
    dom.nodes().into_iter().find(|&n| dom.get_attribute(n, "id") == Some(id))
}

fn js(engine: &mut NirvanaEngine, code: &str) -> String {
    engine.evaluate_js(code).expect("script runs")
}

fn id_of(engine: &NirvanaEngine, x: f32, y: f32) -> String {
    let hit = engine.hit_test(x, y).expect("something is hit");
    let dom = engine.dom().expect("dom");
    dom.get_attribute(hit.node_id, "id").unwrap_or_default().to_string()
}

#[test]
fn a_gesture_inside_a_scroll_box_scrolls_the_box_not_the_page() {
    let mut engine = page_with_scroll_box();
    let box_id = node(&engine, "box").expect("box");
    engine.begin_scroll_gesture(10.0, 10.0);
    engine.scroll_by(0.0, 120.0);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 120.0));
    assert_eq!(engine.scroll_offset(), (0.0, 0.0), "page stays put");
    // 10px into the box now shows item 2 (100..150 in the box's content).
    assert_eq!(id_of(&engine, 10.0, 10.0), "it2");
    // Below the box, the page content is hit, not the box's hidden items.
    assert_ne!(id_of(&engine, 10.0, 150.0), "it3");
}

#[test]
fn the_box_stops_at_its_end_and_a_new_gesture_then_scrolls_the_page() {
    let mut engine = page_with_scroll_box();
    let box_id = node(&engine, "box").expect("box");
    engine.begin_scroll_gesture(10.0, 10.0);
    engine.scroll_by(0.0, 1000.0);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 400.0), "500px of items in a 100px box");
    assert_eq!(engine.scroll_offset().1, 0.0, "the same gesture does not spill into the page");
    engine.begin_scroll_gesture(10.0, 10.0);
    engine.scroll_by(0.0, 50.0);
    assert_eq!(engine.scroll_offset().1, 50.0);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 400.0));
}

#[test]
fn a_gesture_outside_the_box_scrolls_the_page() {
    let mut engine = page_with_scroll_box();
    let box_id = node(&engine, "box").expect("box");
    engine.begin_scroll_gesture(10.0, 200.0);
    engine.scroll_by(0.0, 80.0);
    assert_eq!(engine.scroll_offset().1, 80.0);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 0.0));
}

#[test]
fn scripts_see_real_scroll_metrics_and_offsets() {
    let mut engine = page_with_scroll_box();
    assert_eq!(js(&mut engine, "document.getElementById('box').scrollHeight"), "500");
    assert_eq!(js(&mut engine, "document.getElementById('box').clientHeight"), "100");
    engine.begin_scroll_gesture(10.0, 10.0);
    engine.scroll_by(0.0, 75.0);
    assert_eq!(js(&mut engine, "document.getElementById('box').scrollTop"), "75");
    // Children of a scrolled box move up in getBoundingClientRect.
    assert_eq!(js(&mut engine, "document.getElementById('it2').getBoundingClientRect().top"), "25");
    assert_eq!(js(&mut engine, "document.documentElement.clientHeight"), "300");
}

#[test]
fn setting_scroll_top_from_script_scrolls_the_box_and_clamps() {
    let mut engine = page_with_scroll_box();
    let box_id = node(&engine, "box").expect("box");
    js(&mut engine, "document.getElementById('box').scrollTop = 200;");
    assert_eq!(js(&mut engine, "document.getElementById('box').scrollTop"), "200", "reads back at once");
    engine.step_timers(16);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 200.0));
    assert_eq!(id_of(&engine, 10.0, 10.0), "it4");
    js(&mut engine, "document.getElementById('box').scrollTo({ top: 9999 });");
    assert_eq!(js(&mut engine, "document.getElementById('box').scrollTop"), "400");
    js(&mut engine, "document.getElementById('box').scrollBy(0, -100);");
    engine.step_timers(16);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 300.0));
}

#[test]
fn scroll_events_reach_the_box_and_the_window() {
    let mut engine = page_with_scroll_box();
    engine.begin_scroll_gesture(10.0, 10.0);
    engine.scroll_by(0.0, 30.0);
    engine.scroll_by(0.0, 30.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "window.__boxScrolls"), "1", "one event per frame");
    assert_eq!(js(&mut engine, "window.__pageScrolls"), "0", "element scroll events do not bubble");
    engine.begin_scroll_gesture(10.0, 250.0);
    engine.scroll_by(0.0, 140.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "window.__pageScrolls"), "1");
    assert_eq!(js(&mut engine, "window.scrollY"), "140");
    assert_eq!(js(&mut engine, "window.pageYOffset"), "140");
}

#[test]
fn window_scroll_to_from_a_timer_scrolls_the_page() {
    let mut engine = page_with_scroll_box();
    js(&mut engine, "setTimeout(function () { window.scrollTo(0, 250); }, 10);");
    engine.step_timers(16);
    engine.step_timers(16);
    assert_eq!(engine.scroll_offset().1, 250.0);
    js(&mut engine, "window.scrollBy(0, 50);");
    assert_eq!(js(&mut engine, "window.scrollY"), "300");
    engine.step_timers(16);
    assert_eq!(engine.scroll_offset().1, 300.0);
}

#[test]
fn a_fixed_header_takes_taps_after_the_page_scrolls() {
    let mut engine = NirvanaEngine::new(400, 300);
    let html = r#"<html><body>
        <header id="bar" style="position: fixed; top: 0; left: 0; right: 0; height: 50px; background: #333"></header>
        <div id="a" style="height: 400px"></div>
        <div id="b" style="height: 1000px"></div>
        </body></html>"#;
    engine.load_html(html, Some(CSS));
    engine.render();
    engine.scroll_by(0.0, 380.0);
    assert_eq!(id_of(&engine, 10.0, 10.0), "bar");
    assert_eq!(id_of(&engine, 10.0, 60.0), "b");
}

#[test]
fn pointer_events_none_overlays_let_taps_through() {
    let mut engine = NirvanaEngine::new(400, 300);
    let html = r#"<html><body>
        <a id="link" href="https://example.com/" style="display: block; height: 100px">go</a>
        <div id="shade" style="position: fixed; inset: 0; background: rgba(0,0,0,0.2); pointer-events: none">
          <span id="label">label</span>
        </div>
        <div id="cover" style="position: absolute; top: 150px; left: 0; width: 400px; height: 100px; z-index: 5"></div>
        </body></html>"#;
    engine.load_html(html, Some(CSS));
    engine.render();
    let hit = engine.hit_test(5.0, 5.0).expect("hit");
    assert_eq!(hit.tag, "a", "the overlay and its text are not hit");
    assert_eq!(id_of(&engine, 20.0, 160.0), "cover");
}

#[test]
fn a_visible_child_of_a_hidden_parent_is_painted_and_tappable() {
    let mut engine = NirvanaEngine::new(400, 300);
    let html = r#"<html><body>
        <div id="menu" style="visibility: hidden; height: 120px">
          <div id="item" style="visibility: visible; height: 40px; background: rgb(255, 0, 0)">shown</div>
        </div>
        </body></html>"#;
    engine.load_html(html, Some(CSS));
    engine.render();
    assert_eq!(id_of(&engine, 10.0, 10.0), "item");
    let menu_hit = engine.hit_test(10.0, 80.0).map(|h| h.node_id);
    assert_ne!(menu_hit, node(&engine, "menu"), "the hidden box takes no taps");
}

#[test]
fn intersection_observers_fire_when_the_user_scrolls() {
    let mut engine = NirvanaEngine::new(400, 300);
    let html = r#"<html><body>
        <div style="height: 1500px"></div>
        <div id="sentinel" style="height: 10px"></div>
        <div style="height: 500px"></div>
        <script>
          window.__seen = 0;
          new IntersectionObserver(function (entries) {
            entries.forEach(function (e) { if (e.isIntersecting) window.__seen++; });
          }).observe(document.getElementById('sentinel'));
        </script>
        </body></html>"#;
    engine.load_html(html, Some(CSS));
    engine.render();
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "window.__seen"), "0");
    engine.scroll_by(0.0, 1300.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "window.__seen"), "1", "the sentinel came on screen");
}

fn io_page(extra_script: &str) -> NirvanaEngine {
    let html = format!(
        r#"<html><body>
        <div style="height: 600px"></div>
        <div id="t" style="height: 100px"></div>
        <div id="box" style="height: 100px; overflow: auto"><div style="height: 300px"></div><div id="inner" style="height: 20px"></div></div>
        <div style="height: 2000px"></div>
        <script>window.__log = []; {extra_script}</script>
        </body></html>"#
    );
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(&html, Some(CSS));
    engine.render();
    engine.step_timers(16);
    engine
}

#[test]
fn an_observer_reports_each_target_once_at_first_then_only_on_change() {
    let mut engine = io_page(
        "new IntersectionObserver(function (es) { es.forEach(function (e) { __log.push(e.isIntersecting ? 'in' : 'out'); }); })
           .observe(document.getElementById('t'));",
    );
    assert_eq!(js(&mut engine, "__log.join(',')"), "out", "the first entry always comes");
    engine.scroll_by(0.0, 10.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "out", "no change, no entry");
    engine.scroll_by(0.0, 400.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "out,in");
    engine.scroll_by(0.0, 1000.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "out,in,out");
}

#[test]
fn root_margin_and_thresholds_are_honoured() {
    let mut engine = io_page(
        "new IntersectionObserver(function (es) { es.forEach(function (e) { __log.push('m' + e.isIntersecting); }); }, { rootMargin: '0px 0px 350px 0px' })
           .observe(document.getElementById('t'));
         new IntersectionObserver(function (es) { es.forEach(function (e) { __log.push('h' + Math.round(e.intersectionRatio * 10)); }); }, { threshold: [0.5, 1] })
           .observe(document.getElementById('t'));",
    );
    // `t` is at 600..700; the viewport bottom is 300, grown to 650 by the margin.
    assert_eq!(js(&mut engine, "__log.join(',')"), "mtrue,h0");
    engine.scroll_by(0.0, 360.0); // viewport 360..660: 60% of t
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "mtrue,h0,h6");
    engine.scroll_by(0.0, 10.0); // 70%: same band
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "mtrue,h0,h6");
    engine.scroll_by(0.0, 100.0); // fully in view
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "mtrue,h0,h6,h10");
}

#[test]
fn a_target_hidden_inside_a_scroll_box_is_not_intersecting_until_the_box_scrolls() {
    let mut engine = io_page(
        "new IntersectionObserver(function (es) { es.forEach(function (e) { __log.push(e.isIntersecting ? 'in' : 'out'); }); })
           .observe(document.getElementById('inner'));",
    );
    engine.scroll_by(0.0, 600.0); // the box (700..800) is on screen at 100..200
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "out", "inner sits below the box's visible area");
    js(&mut engine, "document.getElementById('box').scrollTop = 250;");
    engine.step_timers(16);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "out,in");
}

#[test]
fn resize_observer_reports_only_real_size_changes() {
    let mut engine = io_page(
        "new ResizeObserver(function (es) { es.forEach(function (e) { __log.push(Math.round(e.contentRect.height)); }); })
           .observe(document.getElementById('t'));",
    );
    assert_eq!(js(&mut engine, "__log.join(',')"), "100");
    engine.scroll_by(0.0, 50.0);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "100", "scrolling does not resize");
    js(&mut engine, "setTimeout(function () { document.getElementById('t').style.height = '140px'; }, 1);");
    engine.step_timers(16);
    engine.step_timers(16);
    assert_eq!(js(&mut engine, "__log.join(',')"), "100,140");
}

#[test]
fn inner_width_and_height_follow_the_real_viewport_and_resize_fires() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(
        r#"<html><body><script>
          window.__resizes = 0;
          window.addEventListener('resize', function () { window.__resizes++; });
        </script></body></html>"#,
        Some(CSS),
    );
    engine.render();
    let size = js(&mut engine, "innerWidth + 'x' + innerHeight");
    let (w, h) = size.split_once('x').expect("two numbers");
    let (w, h): (f32, f32) = (w.parse().unwrap(), h.parse().unwrap());
    assert!(w > 0.0 && h > 0.0, "{size}");
    assert_ne!(size, "392x844", "no longer a hard-coded phone size");
    assert!((w / h - 400.0 / 300.0).abs() < 0.02, "same shape as the surface: {size}");
    assert_eq!(js(&mut engine, "visualViewport.width === innerWidth && screen.width === innerWidth"), "true");
    assert_eq!(js(&mut engine, "screen.orientation.type"), "landscape-primary");

    engine.resize(300, 600);
    engine.render();
    engine.step_timers(0);
    assert_eq!(js(&mut engine, "String(window.__resizes)"), "1");
    assert_eq!(js(&mut engine, "screen.orientation.type"), "portrait-primary");
    assert_eq!(js(&mut engine, "String(matchMedia('(orientation: portrait)').matches)"), "true");
}

#[test]
fn scroll_top_set_while_parsing_lands_after_the_first_layout() {
    let mut items = String::new();
    for i in 0..10 {
        items.push_str(&format!(r#"<div class="item">item {i}</div>"#));
    }
    let html = format!(
        r#"<html><body><div id="box" style="height: 100px; overflow-y: auto">{items}</div>
        <script>document.getElementById('box').scrollTop = 9999;</script></body></html>"#
    );
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(&html, Some(CSS));
    engine.render();
    let box_id = node(&engine, "box").expect("box");
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 400.0), "clamped to the end");
    assert_eq!(js(&mut engine, "document.getElementById('box').scrollTop"), "400");
}

#[test]
fn scroll_top_set_just_before_a_frame_is_not_lost() {
    let mut engine = page_with_scroll_box();
    let box_id = node(&engine, "box").expect("box");
    js(&mut engine, "document.getElementById('box').scrollTop = 150;");
    engine.render();
    engine.step_timers(16);
    assert_eq!(engine.element_scroll_offset(box_id), (0.0, 150.0));
    assert_eq!(js(&mut engine, "window.__boxScrolls"), "1", "the box still gets its scroll event");
}
