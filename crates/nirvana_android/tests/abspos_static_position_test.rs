//! Where an absolutely positioned box with no insets goes (CSS 2.1 §10.3.7, §10.6.4: its
//! static position), and boxes moved by `transform` staying on the page.

use nirvana_engine::engine::NirvanaEngine;

fn rect(engine: &mut NirvanaEngine, id: &str) -> (f32, f32, f32) {
    let s = engine
        .evaluate_js(&format!(
            "(function(){{var r=document.getElementById('{id}').getBoundingClientRect();return r.left+','+r.top+','+r.width}})()"
        ))
        .expect("script runs");
    let v: Vec<f32> = s.split(',').map(|x| x.parse().expect("number")).collect();
    (v[0], v[1], v[2])
}

fn load(body: &str) -> NirvanaEngine {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

const SETUP: &str = r#"<style>
.c { position: relative; width: 100px; height: 100px; }
.in { height: 50px; }
.f { float: left; width: 50px; height: 50px; }
.fr { float: right; width: 50px; height: 50px; }
.a { position: absolute; width: 50px; height: 50px; }
</style>"#;

#[test]
fn an_inline_absolute_box_sits_beside_a_float() {
    let mut e = load(&format!(
        r#"{SETUP}<div class="c"><div class="in"></div><div class="f"></div><div id="a" class="a" style="display:inline"></div></div>"#
    ));
    assert_eq!(rect(&mut e, "a"), (50.0, 50.0, 50.0));
}

#[test]
fn an_inline_absolute_box_follows_text_align() {
    let mut e = load(&format!(
        r#"{SETUP}<div class="c" style="text-align:center"><div class="in"></div><div class="f"></div><div id="a" class="a" style="display:inline"></div></div>
<div class="c" style="text-align:center"><div class="in"></div><div class="fr"></div><div id="b" class="a" style="display:inline"></div></div>"#
    ));
    assert_eq!(rect(&mut e, "a").0, 75.0, "centre of the 50..100 space beside a left float");
    assert_eq!(rect(&mut e, "b").0, 25.0, "centre of the 0..50 space beside a right float");
}

#[test]
fn a_block_absolute_box_ignores_floats() {
    let mut e = load(&format!(
        r#"{SETUP}<div class="c"><div class="in"></div><div class="f"></div><div id="a" class="a"></div></div>"#
    ));
    assert_eq!(rect(&mut e, "a"), (0.0, 50.0, 50.0));
}

#[test]
fn in_right_to_left_text_the_static_position_is_the_right_edge() {
    let mut e = load(&format!(
        r#"{SETUP}<div class="c" style="direction:rtl"><div id="a" class="a"></div></div>
<div class="c" style="direction:rtl">text <div id="b" class="a"></div></div>"#
    ));
    assert_eq!(rect(&mut e, "a").0, 50.0);
    assert_eq!(rect(&mut e, "b").0, 50.0);
}

#[test]
fn a_block_absolute_box_after_text_starts_below_the_line() {
    let mut e = load(r#"<div style="position:relative;font:16px/20px serif">Some text<div id="a" style="position:absolute;width:10px;height:10px"></div></div>"#);
    let (x, y, _) = rect(&mut e, "a");
    assert_eq!((x, y), (0.0, 20.0));
}

#[test]
fn a_box_slid_by_its_own_width_stays_on_the_page() {
    // `left: 100%; transform: translateX(-100%)` lines a box up with the right edge: it
    // used to be dropped from the page as if it were an off-canvas drawer.
    let mut e = load(
        r#"<div style="position:relative;width:200px;height:50px"><div id="t" style="position:absolute;left:100%;transform:translateX(-100%);width:40px;height:20px"></div></div>
<aside id="d" style="position:fixed;top:0;left:0;width:100px;height:100px;transform:translateX(-100%)">menu</aside>"#,
    );
    assert_eq!(rect(&mut e, "t").2, 40.0, "laid out, not removed");
    assert_eq!(rect(&mut e, "d").2, 0.0, "a fixed drawer slid out is still left out");
}
