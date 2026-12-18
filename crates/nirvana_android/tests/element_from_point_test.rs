//! `document.elementFromPoint` and `elementsFromPoint` (CSSOM View 5.1): hit testing on
//! the painted page, so paint order, clips, transforms, `pointer-events` and
//! `visibility` count, and on fresh layout, so an element a script just added is hit.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(r#"<!DOCTYPE html><style>body {{ margin: 0 }} div {{ box-sizing: border-box }}</style>{body}"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

fn id_at(e: &mut NirvanaEngine, x: i32, y: i32) -> String {
    js(e, &format!("var el = document.elementFromPoint({x}, {y}); el ? (el.id || el.tagName) : 'null'"))
}

#[test]
fn the_topmost_box_wins() {
    let mut e = engine(
        r#"<div id="a" style="position: absolute; left: 0; top: 0; width: 200px; height: 200px; z-index: 2"></div>
           <div id="b" style="position: absolute; left: 100px; top: 100px; width: 200px; height: 200px; z-index: 1"></div>"#,
    );
    assert_eq!(id_at(&mut e, 150, 150), "a");
    assert_eq!(id_at(&mut e, 250, 250), "b");
    assert_eq!(id_at(&mut e, 50, 50), "a");
}

#[test]
fn elements_from_point_lists_the_stack_topmost_first() {
    let mut e = engine(r#"<div id="outer" style="width: 300px; height: 300px"><div id="inner" style="width: 100px; height: 100px"></div></div>"#);
    let got = js(&mut e, "document.elementsFromPoint(50, 50).map(function (el) { return el.id || el.tagName; }).join()");
    assert_eq!(got, "inner,outer,BODY,HTML");
}

#[test]
fn points_outside_the_viewport_hit_nothing() {
    let mut e = engine(r#"<div style="width: 100px; height: 100px"></div>"#);
    assert_eq!(id_at(&mut e, -1, 10), "null");
    assert_eq!(id_at(&mut e, 10, 5000), "null");
    assert_eq!(js(&mut e, "document.elementsFromPoint(900, 10).length"), "0");
}

#[test]
fn empty_space_lands_on_the_root_element() {
    let mut e = engine(r#"<div style="width: 100px; height: 100px"></div>"#);
    assert_eq!(id_at(&mut e, 700, 500), "HTML");
}

#[test]
fn text_hits_report_its_element() {
    let mut e = engine(r#"<p id="p" style="margin: 0; font-size: 20px">Hello there</p>"#);
    assert_eq!(id_at(&mut e, 10, 10), "p");
}

#[test]
fn pointer_events_none_and_hidden_boxes_are_skipped() {
    let mut e = engine(
        r#"<div id="under" style="position: absolute; left: 0; top: 0; width: 300px; height: 300px"></div>
           <div id="ghost" style="position: absolute; left: 0; top: 0; width: 100px; height: 100px; pointer-events: none"></div>
           <div id="hid" style="position: absolute; left: 150px; top: 0; width: 100px; height: 100px; visibility: hidden"></div>"#,
    );
    assert_eq!(id_at(&mut e, 50, 50), "under");
    assert_eq!(id_at(&mut e, 200, 50), "under");
}

#[test]
fn an_element_added_by_the_script_is_hit_at_once() {
    let mut e = engine(r#"<div id="base" style="width: 400px; height: 400px"></div>"#);
    let got = js(
        &mut e,
        "var n = document.createElement('div'); n.id = 'fresh'; \
         n.style.cssText = 'position: absolute; left: 20px; top: 20px; width: 50px; height: 50px'; \
         document.body.appendChild(n); document.elementFromPoint(30, 30).id",
    );
    assert_eq!(got, "fresh");
    // Moving it away is seen the same way.
    assert_eq!(js(&mut e, "n.style.left = '300px'; document.elementFromPoint(30, 30).id"), "base");
}

#[test]
fn clipped_overflow_is_not_hit() {
    let mut e = engine(
        r#"<div id="clip" style="overflow: hidden; width: 100px; height: 100px">
             <div id="wide" style="width: 400px; height: 50px"></div></div>"#,
    );
    assert_eq!(id_at(&mut e, 50, 20), "wide");
    // The body's box, not the clipped child.
    assert_eq!(id_at(&mut e, 200, 20), "BODY");
}

#[test]
fn transforms_move_the_hit_area() {
    let mut e = engine(r#"<div id="t" style="width: 100px; height: 100px; transform: translate(300px, 0)"></div>"#);
    assert_eq!(id_at(&mut e, 350, 50), "t");
    assert_ne!(id_at(&mut e, 50, 50), "t");
}

#[test]
fn the_page_scroll_is_applied() {
    let mut e = engine(r#"<div id="top" style="height: 1000px"></div><div id="low" style="height: 1000px"></div>"#);
    js(&mut e, "window.scrollTo(0, 1000)");
    e.render();
    assert_eq!(id_at(&mut e, 10, 10), "low");
}

#[test]
fn shadow_tree_hits_are_retargeted_to_the_host() {
    let mut e = engine(r#"<div id="host"></div>"#);
    let got = js(
        &mut e,
        "var root = document.getElementById('host').attachShadow({ mode: 'open' }); \
         root.innerHTML = '<div style=\"width: 120px; height: 120px\"></div>'; \
         document.elementFromPoint(60, 60).id",
    );
    assert_eq!(got, "host");
}

#[test]
fn both_coordinates_are_required() {
    let mut e = engine("<div></div>");
    let got = js(&mut e, "try { document.elementFromPoint(1); 'no' } catch (err) { err instanceof TypeError ? 'TypeError' : String(err) }");
    assert_eq!(got, "TypeError");
}

#[test]
fn non_finite_coordinates_are_a_type_error() {
    let mut e = engine(r#"<div style="width: 100px; height: 100px"></div>"#);
    let got = js(
        &mut e,
        "[NaN, Infinity, -Infinity, undefined, 'x'].map(function (v) { try { document.elementFromPoint(v, 10); return 'no'; } catch (err) { return err instanceof TypeError ? 'T' : 'other'; } }).join()",
    );
    assert_eq!(got, "T,T,T,T,T");
    let got = js(&mut e, "try { document.elementsFromPoint(10, NaN); 'no' } catch (err) { err.name }");
    assert_eq!(got, "TypeError");
    // Numeric strings convert like any WebIDL double.
    assert_eq!(js(&mut e, "document.elementFromPoint('50', '50').tagName"), "DIV");
}

#[test]
fn the_methods_live_on_the_prototypes() {
    let mut e = engine("<div></div>");
    assert_eq!(
        js(&mut e, "[document.hasOwnProperty('elementFromPoint'), 'elementFromPoint' in Document.prototype, 'elementsFromPoint' in ShadowRoot.prototype].join()"),
        "false,true,true"
    );
}

#[test]
fn a_shadow_root_sees_its_own_nodes() {
    let mut e = engine(r#"<div id="host" style="width: 200px; height: 200px"></div>"#);
    let got = js(
        &mut e,
        r#"var host = document.getElementById('host');
           var sr = host.attachShadow({ mode: 'open' });
           var inner = document.createElement('span');
           inner.id = 'inner';
           inner.style.display = 'block';
           inner.style.width = '50px';
           inner.style.height = '50px';
           sr.appendChild(inner);
           var a = sr.elementFromPoint(10, 10);
           var b = document.elementFromPoint(10, 10);
           var c = sr.elementsFromPoint(10, 10).map(function (el) { return el.id || el.tagName; }).join();
           [a && a.id, b && b.id, c].join('|')"#,
    );
    assert_eq!(got, "inner|host|inner,host,BODY,HTML");
}

#[test]
fn an_outside_list_bullet_hits_its_list_item() {
    let mut e = engine(
        r#"<ul id="list" style="margin: 0; padding-left: 60px; font-size: 20px"><li id="item">One</li></ul>"#,
    );
    // The bullet sits just left of the item's content box.
    let got = js(
        &mut e,
        r#"var r = document.getElementById('item').getBoundingClientRect();
           var el = document.elementFromPoint(r.left - 10, r.top + 8);
           el ? (el.id || el.tagName) : 'null'"#,
    );
    assert_eq!(got, "item");
    // Further left, inside the list's padding but away from the bullet, it is the list.
    assert_eq!(id_at(&mut e, 5, 8), "list");
}
