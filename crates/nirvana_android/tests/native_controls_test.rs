//! Checkboxes, radios, sliders, colour wells, `<progress>` and `<meter>` draw their native
//! widget. Before, a checked checkbox looked the same as an unchecked one (an empty white
//! square), a slider was an empty text box, and a progress bar showed its fallback text.
//! A tap or a sideways drag on a slider now moves its thumb (`input`, then `change`).

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 300;
const H: u32 = 200;

fn shot(html: &str) -> Vec<u8> {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(html, None);
    engine.render();
    engine.pixels().to_vec()
}

/// Pixels in the accent blue (#1a73e8 family).
fn accent(p: &[u8]) -> usize {
    p.chunks(4).filter(|c| c[2] > 180 && c[0] < 90 && c[1] > 80 && c[1] < 150).count()
}

fn red(p: &[u8]) -> usize {
    p.chunks(4).filter(|c| c[0] > 200 && c[1] < 60 && c[2] < 60).count()
}

#[test]
fn checked_controls_look_checked() {
    let base = "<!doctype html><body style='margin:0'>";
    let off = shot(&format!("{base}<input type=checkbox><input type=radio>"));
    let on = shot(&format!("{base}<input type=checkbox checked><input type=radio checked>"));
    assert_eq!(accent(&off), 0, "unchecked controls have no accent fill");
    assert!(accent(&on) > 40, "checked controls are filled with the accent: {}", accent(&on));
    // accent-color applies.
    let red_box = shot(&format!("{base}<input type=checkbox checked style='accent-color: rgb(230,0,0)'>"));
    assert!(red(&red_box) > 20, "accent-color paints the check box: {}", red(&red_box));
    // appearance: none leaves the drawing to the page.
    let plain = shot(&format!("{base}<input type=checkbox checked style='appearance:none'>"));
    assert_eq!(accent(&plain), 0);
}

#[test]
fn slider_progress_meter_and_colour_paint() {
    let base = "<!doctype html><body style='margin:0'>";
    assert!(accent(&shot(&format!("{base}<input type=range value=80>"))) > 30, "the slider's filled part and thumb");
    assert!(accent(&shot(&format!("{base}<progress value=70 max=100>loading</progress>"))) > 30);
    let none = shot(&format!("{base}<progress value=0 max=100>loading</progress>"));
    let dark_text = none.chunks(4).filter(|c| c[0] < 60 && c[1] < 60 && c[2] < 60).count();
    assert_eq!(dark_text, 0, "a progress bar does not show its fallback text");
    assert!(shot(&format!("{base}<meter value=0.6>60%</meter>")).chunks(4).any(|c| c[1] > 120 && c[0] < 100 && c[2] < 100), "a meter in its good range is green");
    assert!(red(&shot(&format!("{base}<input type=color value='#ff0000'>"))) > 200, "a colour well shows its colour");
}

#[test]
fn tapping_and_dragging_a_slider_moves_it() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(r#"<!doctype html><body style='margin:0'>
<input id=r type=range min=0 max=100 step=10 value=50 style='margin:0; width:200px; height:20px'>
<script>var log = []; r.oninput = function () { log.push('i' + r.value); }; r.onchange = function () { log.push('c' + r.value); };</script>"#, None);
    engine.render();
    let js = |e: &mut NirvanaEngine, c: &str| e.evaluate_js(c).unwrap().trim_matches('"').to_string();
    // Tap near the right end: the thumb jumps there.
    engine.handle_click(195.0, 10.0);
    assert_eq!(js(&mut engine, "log.join()"), "i100,c100");
    // Drag from the middle to the left quarter.
    assert_eq!(engine.drag_start(100.0, 10.0, 90.0, 11.0), 2, "the slider takes the drag");
    assert!(engine.drag_move(55.0, 12.0));
    engine.drag_end(55.0, 12.0, false);
    let log = js(&mut engine, "log.join()");
    assert_eq!(log, "i100,c100,i40,i30,c30", "input on each step of the drag, change once at the end");
    // A vertical drag on the slider scrolls the page instead.
    assert_ne!(engine.drag_start(100.0, 10.0, 101.0, 60.0), 2);
}

#[test]
fn select_draws_an_arrow_not_a_letter() {
    let p = shot("<!doctype html><body style='margin:0'><select style='margin:0'><option>Apple</option><option>Banana split</option></select>");
    // Dark pixels in the arrow strip at the box's end (the box is about 100px wide here).
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html("<!doctype html><body style='margin:0'><select id=s style='margin:0'><option>Apple</option><option>Banana split</option></select>", None);
    engine.render();
    let right = engine.evaluate_js("s.getBoundingClientRect().right").unwrap().parse::<f32>().unwrap() as u32;
    let dark_in = |x0: u32, x1: u32| (0..26u32).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| {
        let i = ((y * W + x) * 4) as usize;
        p[i] < 90 && p[i + 1] < 90 && p[i + 2] < 90
    }).count();
    assert!(dark_in(right - 18, right - 3) > 6, "an arrow at the end of the box");
}
