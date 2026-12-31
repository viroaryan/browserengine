//! A focused text field's ring is the `:focus-visible` outline from the UA stylesheet,
//! so the page's CSS can turn it off, and its caret follows `caret-color`. Before, the
//! painter drew a fixed blue ring around any focused control, even with `outline: none`
//! or `all: initial`, and the caret ignored `caret-color` (WPT
//! css-overflow/text-overflow-ellipsis-editing-input failed).

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 400;
const H: u32 = 200;

fn shot(html: &str, script: &str) -> Vec<u8> {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(html, None);
    engine.render();
    if !script.is_empty() {
        engine.evaluate_js(script).unwrap();
    }
    engine.render();
    engine.pixels().to_vec()
}

fn blue_pixels(p: &[u8]) -> usize {
    p.chunks(4).filter(|c| c[2] > 200 && c[0] < 60 && c[1] > 90 && c[1] < 160).count()
}

fn dark_pixels(p: &[u8]) -> usize {
    p.chunks(4).filter(|c| c[0] < 80 && c[1] < 80 && c[2] < 80).count()
}

// The WPT reftest, in the engine: the focused field (caret hidden, `all: initial`) must
// look like the unfocused reference.
#[test]
fn wpt_editing_input_matches_its_reference() {
    let test = r#"<!doctype html><style>input { all: initial; width: 100px; text-overflow: ellipsis; caret-color: transparent; }</style>
<p>You should not see an ellipsis for the text below.</p><input id="input_element" value="xxxxxxxxxxxxxxxxxxxx">"#;
    let reference = r#"<!doctype html><style>input { all: initial; width: 100px; }</style>
<p>You should not see an ellipsis for the text below.</p><input id="input_element" value="xxxxxxxxxxxxxxxxxxxx">"#;
    let a = shot(test, "input_element.offsetTop; input_element.focus();");
    let b = shot(reference, "");
    let diff = a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x != y).count();
    if diff > 0 {
        let (mut x0, mut y0, mut x1, mut y1) = (W, H, 0, 0);
        for (i, (x, y)) in a.chunks(4).zip(b.chunks(4)).enumerate() {
            if x != y {
                let (px, py) = (i as u32 % W, i as u32 / W);
                x0 = x0.min(px); y0 = y0.min(py); x1 = x1.max(px); y1 = y1.max(py);
            }
        }
        let i = ((y0 * W + x0) * 4) as usize;
        eprintln!("diff box ({x0},{y0})-({x1},{y1}) test {:?} ref {:?}", &a[i..i + 4], &b[i..i + 4]);
    }
    assert_eq!(diff, 0, "focused test page differs from the reference in {diff} pixels");
}

#[test]
fn focus_ring_comes_from_css_and_can_be_turned_off() {
    let page = |css: &str| format!(r#"<!doctype html><style>body {{ margin: 20px; }} {css}</style><input id=i value=hello>"#);
    let ringed = shot(&page(""), "i.focus()");
    let plain = shot(&page(""), "");
    assert!(blue_pixels(&ringed) > blue_pixels(&plain) + 40, "a focused text field shows its ring");
    let off = shot(&page("input:focus { outline: none; }"), "i.focus()");
    assert_eq!(blue_pixels(&off), blue_pixels(&plain), "outline: none removes the ring");
}

#[test]
fn caret_follows_caret_color() {
    let page = |css: &str| format!(r#"<!doctype html><style>body {{ margin: 20px; }} input {{ outline: none; border: 0; background: white; color: white; {css} }}</style><input id=i>"#);
    let auto = shot(&page(""), "i.focus()");
    assert_eq!(dark_pixels(&auto), dark_pixels(&shot(&page(""), "")), "auto caret takes the (white) text colour");
    let black = shot(&page("caret-color: black;"), "i.focus()");
    assert!(dark_pixels(&black) > dark_pixels(&auto) + 10, "a black caret-color paints a black caret");
}
