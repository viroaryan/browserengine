//! Canvas `wordSpacing` (it was missing) and `fontKerning` value checks.

use nirvana_engine::engine::NirvanaEngine;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(
        "<html><body><canvas id=c width=200 height=40></canvas>\
<script>var ctx = c.getContext('2d');\
function rightmost() { var d = ctx.getImageData(0, 0, 200, 40).data, r = -1;\
  for (var y = 0; y < 40; y++) for (var x = 0; x < 200; x++) if (d[(y * 200 + x) * 4 + 3] > 128 && x > r) r = x; return r; }</script></body></html>",
        None,
    );
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn word_spacing_widens_measured_text() {
    let mut e = page();
    js(&mut e, "ctx.font = '20px sans-serif'; window.base = ctx.measureText('a b c').width; 1");
    assert_eq!(js(&mut e, "ctx.wordSpacing"), "0px");
    js(&mut e, "ctx.wordSpacing = '15px'; 1");
    let d: f64 = js(&mut e, "ctx.measureText('a b c').width - base").parse().unwrap();
    assert!((d - 30.0).abs() < 0.01, "two spaces, 15px each: {d}");
    js(&mut e, "ctx.wordSpacing = 'wide'; 1");
    assert_eq!(js(&mut e, "ctx.wordSpacing"), "15px", "a value that is not a length is ignored");
    js(&mut e, "ctx.wordSpacing = '1em'; 1");
    let d: f64 = js(&mut e, "ctx.measureText('a b c').width - base").parse().unwrap();
    assert!((d - 40.0).abs() < 0.01, "1em is the 20px font size, twice: {d}");
}

#[test]
fn word_spacing_moves_the_drawn_words() {
    let mut e = page();
    js(&mut e, "ctx.font = '20px sans-serif'; ctx.fillText('II II', 2, 30); 1");
    let base: i64 = js(&mut e, "rightmost()").parse().unwrap();
    js(&mut e, "ctx.clearRect(0, 0, 200, 40); ctx.wordSpacing = '40px'; ctx.fillText('II II', 2, 30); 1");
    let spaced: i64 = js(&mut e, "rightmost()").parse().unwrap();
    assert!(base > 0, "text was drawn");
    assert!((spaced - base - 40).abs() <= 1, "the second word moved 40px: {base} -> {spaced}");
    js(&mut e, "ctx.reset(); 1");
    assert_eq!(js(&mut e, "ctx.wordSpacing"), "0px", "reset() restores the default");
}

#[test]
fn font_kerning_only_takes_its_keywords() {
    let mut e = page();
    assert_eq!(js(&mut e, "ctx.fontKerning"), "auto");
    js(&mut e, "ctx.fontKerning = 'none'; ctx.fontKerning = 'bogus'; 1");
    assert_eq!(js(&mut e, "ctx.fontKerning"), "none");
}
