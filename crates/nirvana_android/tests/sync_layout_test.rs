//! Forced synchronous layout: a script that changes the page and then reads geometry or
//! computed style sees the change in the same task, before any frame is drawn, as in
//! browsers. Reads with nothing changed cost nothing, and a page that alternates writes
//! and reads in a loop runs out of its per-frame allowance instead of stalling.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(
        r#"<!DOCTYPE html><style>body {{ margin: 0 }} * {{ box-sizing: content-box }}</style>{body}"#
    );
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn a_style_write_is_seen_by_the_next_read() {
    let mut e = engine(r#"<div id="k" style="width: 100px; height: 10px"></div>"#);
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); k.style.width = '250px'; k.offsetWidth"), "250");
    assert_eq!(js(&mut e, "k.style.paddingLeft = '5px'; k.getBoundingClientRect().width"), "255");
}

#[test]
fn appended_content_grows_the_parent_at_once() {
    let mut e = engine(r#"<div id="p"><div style="height: 40px"></div></div>"#);
    let got = js(
        &mut e,
        "var p = document.getElementById('p'); var c = document.createElement('div'); \
         c.style.height = '60px'; p.appendChild(c); p.offsetHeight + ',' + c.offsetTop",
    );
    assert_eq!(got, "100,40");
}

#[test]
fn a_new_element_has_a_box_before_any_frame() {
    let mut e = engine("<div id=\"p\"></div>");
    let got = js(
        &mut e,
        "var n = document.createElement('span'); n.style.display = 'inline-block'; n.style.width = '33px'; \
         n.style.height = '7px'; document.getElementById('p').appendChild(n); \
         var r = n.getBoundingClientRect(); r.width + 'x' + r.height",
    );
    assert_eq!(got, "33x7");
}

#[test]
fn hiding_an_element_empties_its_box_at_once() {
    let mut e = engine(r#"<div id="k" style="width: 40px; height: 40px"></div>"#);
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); k.style.display = 'none'; k.offsetWidth + ',' + k.getBoundingClientRect().height"), "0,0");
    assert_eq!(js(&mut e, "k.style.display = ''; k.offsetWidth"), "40");
}

#[test]
fn a_parse_time_script_measures_the_content_above_it() {
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(
        r#"<!DOCTYPE html><style>body { margin: 0 } #a { width: 120px; height: 30px; padding: 4px }</style>
           <div id="a"></div>
           <script>window.measured = document.getElementById('a').offsetWidth + ',' + document.getElementById('a').offsetHeight;</script>"#,
        None,
    );
    assert_eq!(js(&mut e, "window.measured"), "128,38");
}

#[test]
fn a_class_change_shows_in_computed_style() {
    let mut e = engine(r#"<style>.on { color: rgb(1, 2, 3); width: 70px }</style><div id="k" style="width: 10px; height: 5px">x</div>"#);
    let got = js(
        &mut e,
        "var k = document.getElementById('k'); k.removeAttribute('style'); k.className = 'on'; getComputedStyle(k).color",
    );
    assert_eq!(got, "rgb(1, 2, 3)");
    assert_eq!(js(&mut e, "k.offsetWidth"), "70");
}

#[test]
fn an_inserted_style_element_applies_to_the_next_read() {
    let mut e = engine(r#"<div id="k" style="height: 5px"></div>"#);
    let got = js(
        &mut e,
        "var st = document.createElement('style'); st.textContent = '#k { width: 321px; color: rgb(9, 8, 7) }'; \
         document.head.appendChild(st); var k = document.getElementById('k'); \
         k.offsetWidth + ' ' + getComputedStyle(k).color",
    );
    assert_eq!(got, "321 rgb(9, 8, 7)");
    // Removing it takes the rules away again.
    assert_eq!(js(&mut e, "st.remove(); k.offsetWidth"), "800");
}

#[test]
fn editing_a_style_element_restyles() {
    let mut e = engine(r#"<style id="s">#k { width: 50px }</style><div id="k" style="height: 5px"></div>"#);
    assert_eq!(js(&mut e, "document.getElementById('k').offsetWidth"), "50");
    assert_eq!(
        js(&mut e, "document.getElementById('s').textContent = '#k { width: 75px }'; document.getElementById('k').offsetWidth"),
        "75"
    );
}

#[test]
fn a_scroller_that_grew_accepts_the_new_scroll_offset() {
    let mut e = engine(r#"<div id="sc" style="overflow: auto; width: 100px; height: 100px"><div id="in" style="height: 100px"></div></div>"#);
    let got = js(
        &mut e,
        "var sc = document.getElementById('sc'); document.getElementById('in').style.height = '500px'; \
         sc.scrollTop = 300; sc.scrollHeight + ',' + sc.scrollTop",
    );
    assert_eq!(got, "500,300");
}

#[test]
fn growing_text_widens_its_inline_block() {
    let mut e = engine(r#"<span id="t" style="display: inline-block; font-size: 16px">a</span>"#);
    let got = js(
        &mut e,
        "var t = document.getElementById('t'); var w1 = t.offsetWidth; t.textContent = 'aaaaaaaaaaaaaaaaaaaa'; t.offsetWidth > w1 * 10",
    );
    assert_eq!(got, "true");
}

#[test]
fn a_container_query_follows_a_resize_in_the_same_script() {
    let mut e = engine(
        r#"<style>#c { container-type: inline-size; width: 500px } #k { color: rgb(0, 0, 0) }
                  @container (max-width: 300px) { #k { color: rgb(200, 0, 0) } }</style>
           <div id="c"><div id="k">x</div></div>"#,
    );
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('k')).color"), "rgb(0, 0, 0)");
    let got = js(
        &mut e,
        "document.getElementById('c').style.width = '200px'; document.getElementById('c').offsetWidth; \
         getComputedStyle(document.getElementById('k')).color",
    );
    assert_eq!(got, "rgb(200, 0, 0)");
}

#[test]
fn reads_without_a_change_force_nothing() {
    let mut e = engine(r#"<div id="k" style="width: 60px; height: 10px"></div>"#);
    let before = e.forced_layout_total();
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); [k.offsetWidth, k.clientWidth, k.scrollHeight, getComputedStyle(k).width].join()"), "60,60,10,60px");
    assert_eq!(e.forced_layout_total(), before);
}

#[test]
fn one_change_forces_one_pass() {
    let mut e = engine(r#"<div id="k" style="width: 60px; height: 10px"></div>"#);
    let before = e.forced_layout_total();
    js(&mut e, "var k = document.getElementById('k'); k.style.width = '61px'; k.offsetWidth; k.offsetHeight; k.clientWidth; getComputedStyle(k).width");
    assert_eq!(e.forced_layout_total() - before, 1);
}

#[test]
fn a_style_read_then_a_layout_read_share_the_style_pass() {
    let mut e = engine(r#"<div id="k" style="width: 60px; height: 10px"></div>"#);
    let before = e.forced_layout_total();
    let got = js(&mut e, "var k = document.getElementById('k'); k.style.width = '90px'; getComputedStyle(k).display + ',' + k.offsetWidth");
    assert_eq!(got, "block,90");
    assert_eq!(e.forced_layout_total() - before, 2);
}

#[test]
fn a_used_width_read_forces_one_layout_pass() {
    let mut e = engine(r#"<div id="k" style="width: 60px; height: 10px"></div>"#);
    let before = e.forced_layout_total();
    let got = js(&mut e, "var k = document.getElementById('k'); k.style.width = '90px'; getComputedStyle(k).width + ',' + k.offsetWidth");
    assert_eq!(got, "90px,90");
    assert_eq!(e.forced_layout_total() - before, 1);
}

#[test]
fn layout_thrashing_runs_out_of_allowance_then_catches_up_on_the_next_frame() {
    let mut e = engine(r#"<div id="k" style="width: 1px; height: 10px"></div>"#);
    let before = e.forced_layout_total();
    // Each read sees the write before it until the allowance runs out.
    let seen = js(&mut e, "var k = document.getElementById('k'); var ok = 0; for (var i = 2; i <= 600; i++) { k.style.width = i + 'px'; if (k.offsetWidth === i) ok++; } ok");
    let forced = e.forced_layout_total() - before;
    assert!(forced >= 10, "forced {forced}");
    assert!(forced <= u64::from(nirvana_engine::sync_layout::MAX_FORCED_PER_FRAME), "forced {forced}");
    assert_eq!(seen.parse::<u64>().unwrap(), forced);
    // The frame after the script catches up.
    assert_eq!(e.forced_layout_passes(), 0);
    assert_eq!(js(&mut e, "k.offsetWidth"), "600");
}

#[test]
fn a_frame_after_a_forced_pass_agrees_with_it() {
    let mut e = engine(r#"<div id="p" style="width: 300px"><div id="k" style="height: 10px; margin: 0 7px"></div></div>"#);
    let forced = js(&mut e, "var k = document.getElementById('k'); document.getElementById('p').style.width = '240px'; var r = k.getBoundingClientRect(); r.x + ',' + r.width");
    assert_eq!(forced, "7,226");
    e.render();
    let framed = js(&mut e, "var r = k.getBoundingClientRect(); r.x + ',' + r.width");
    assert_eq!(forced, framed);
}
