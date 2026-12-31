//! A frame whose display list is the one already on the canvas paints nothing again;
//! every change that can alter a pixel still paints.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><html><head><style>
body{margin:0;background:#fff} #box{width:120px;height:60px;background:rgb(0,0,255)}
p{font:16px sans-serif;margin:8px}
</style></head><body><div id="box"></div><p id="t">hello</p>
<div style="height:2000px"></div></body></html>"#;

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(200, 200);
    e.load_html(PAGE, None);
    e.render();
    e
}

fn pixel(e: &NirvanaEngine, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * e.dimensions().0 + x) * 4) as usize;
    let p = e.pixels();
    [p[i], p[i + 1], p[i + 2]]
}

#[test]
fn the_same_frame_again_paints_nothing() {
    let mut e = engine();
    let before = e.pixels().to_vec();
    let n = e.unchanged_frames();
    e.render();
    assert_eq!(e.unchanged_frames(), n + 1, "an identical frame must not be painted again");
    assert_eq!(e.pixels(), &before[..]);
}

#[test]
fn a_script_change_is_painted() {
    let mut e = engine();
    assert_eq!(pixel(&e, 10, 10), [0, 0, 255]);
    let n = e.unchanged_frames();
    e.evaluate_js("document.getElementById('box').style.background = 'rgb(255,0,0)'").unwrap();
    e.render();
    assert_eq!(pixel(&e, 10, 10), [255, 0, 0]);
    // The render after the change painted; only the extra one found nothing to do.
    assert!(e.unchanged_frames() <= n + 1);
}

#[test]
fn a_script_that_changes_nothing_visible_leaves_the_canvas_alone() {
    let mut e = engine();
    let before = e.pixels().to_vec();
    let n = e.unchanged_frames();
    e.evaluate_js("document.getElementById('t').setAttribute('data-x', '1')").unwrap();
    e.render();
    assert!(e.unchanged_frames() > n);
    assert_eq!(e.pixels(), &before[..]);
}

#[test]
fn scrolling_scale_and_size_changes_are_painted() {
    let mut e = engine();
    e.scroll_to(0.0, 40.0);
    e.render();
    assert_eq!(pixel(&e, 10, 5), [0, 0, 255], "box still covers the top after 40 px");
    e.scroll_to(0.0, 100.0);
    e.render();
    assert_eq!(pixel(&e, 10, 5), [255, 255, 255], "box scrolled out of view");

    let mut e = engine();
    e.set_scale_factor(2.0);
    e.render();
    // At 2x the 120 px box covers 240 device px: the right edge is blue now.
    assert_eq!(pixel(&e, 190, 10), [0, 0, 255]);

    let mut e = engine();
    e.resize(300, 300);
    e.render();
    assert_eq!(e.pixels().len(), 300 * 300 * 4);
    assert_eq!(pixel(&e, 10, 10), [0, 0, 255]);
}

#[test]
fn a_released_framebuffer_is_painted_again() {
    let mut e = engine();
    e.release_framebuffer();
    e.ensure_framebuffer();
    assert_eq!(pixel(&e, 10, 10), [0, 0, 255]);
    e.release_framebuffer();
    e.render();
    assert_eq!(pixel(&e, 10, 10), [0, 0, 255]);
}

#[test]
fn dark_mode_is_painted() {
    let mut e = engine();
    e.set_force_dark_mode(true);
    e.render();
    assert_ne!(pixel(&e, 150, 150), [255, 255, 255], "the white page is darkened");
}

#[test]
fn a_new_canvas_colour_is_painted() {
    // The body's background colours the whole canvas, not a box in the display list.
    let mut e = engine();
    assert_eq!(pixel(&e, 150, 150), [255, 255, 255]);
    e.evaluate_js("document.body.style.background = 'rgb(0,128,0)'").unwrap();
    e.render();
    assert_eq!(pixel(&e, 150, 150), [0, 128, 0]);
}
