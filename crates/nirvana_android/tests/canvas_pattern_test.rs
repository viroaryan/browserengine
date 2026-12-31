//! `createPattern()` fills. Before, every pattern painted flat grey (#808080), its
//! repetition was ignored and `CanvasPattern.setTransform()` did nothing.

use nirvana_engine::engine::NirvanaEngine;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(
        "<html><body><canvas id=tile width=4 height=4></canvas><canvas id=c width=40 height=30></canvas>\
<script>var t = tile.getContext('2d'); t.fillStyle = 'red'; t.fillRect(0, 0, 2, 4); t.fillStyle = 'blue'; t.fillRect(2, 0, 2, 4);\
var ctx = c.getContext('2d');\
function px(x, y) { var d = ctx.getImageData(x, y, 1, 1).data; return d[0] + ',' + d[1] + ',' + d[2] + ',' + d[3]; }</script></body></html>",
        None,
    );
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn repeat_pattern_tiles_the_image() {
    let mut e = page();
    js(&mut e, "ctx.fillStyle = ctx.createPattern(tile, 'repeat'); ctx.fillRect(0, 0, 40, 30); 1");
    assert_eq!(js(&mut e, "px(0, 0)"), "255,0,0,255");
    assert_eq!(js(&mut e, "px(3, 0)"), "0,0,255,255");
    assert_eq!(js(&mut e, "px(4, 9)"), "255,0,0,255", "the tile repeats");
    assert_eq!(js(&mut e, "px(39, 29)"), "0,0,255,255");
}

#[test]
fn no_repeat_and_repeat_x_cover_only_their_band() {
    let mut e = page();
    js(&mut e, "ctx.fillStyle = ctx.createPattern(tile, 'no-repeat'); ctx.fillRect(0, 0, 40, 30); 1");
    assert_eq!(js(&mut e, "px(1, 1)"), "255,0,0,255");
    assert_eq!(js(&mut e, "px(10, 1) + '|' + px(1, 10)"), "0,0,0,0|0,0,0,0", "nothing outside the single tile");
    js(&mut e, "ctx.clearRect(0, 0, 40, 30); ctx.fillStyle = ctx.createPattern(tile, 'repeat-x'); ctx.fillRect(0, 0, 40, 30); 1");
    assert_eq!(js(&mut e, "px(10, 1) + '|' + px(1, 10)"), "0,0,255,255|0,0,0,0", "repeat-x repeats across only");
}

#[test]
fn pattern_set_transform_and_the_context_transform_apply() {
    let mut e = page();
    // Shifted by 2px, the blue half starts at x=0.
    js(&mut e, "var p = ctx.createPattern(tile, 'repeat'); p.setTransform(new DOMMatrix([1, 0, 0, 1, 2, 0])); ctx.fillStyle = p; ctx.fillRect(0, 0, 40, 30); 1");
    assert_eq!(js(&mut e, "px(0, 0)"), "0,0,255,255");
    // Scaled up 2x, each colour is 4px wide.
    js(&mut e, "ctx.setTransform(2, 0, 0, 2, 0, 0); var q = ctx.createPattern(tile, 'repeat'); ctx.fillStyle = q; ctx.fillRect(0, 0, 20, 15); 1");
    assert_eq!(js(&mut e, "px(1, 0) + '|' + px(6, 0)"), "255,0,0,255|0,0,255,255");
}

#[test]
fn create_pattern_checks_its_arguments() {
    let mut e = page();
    assert_eq!(js(&mut e, "try { ctx.createPattern(tile, 'diagonal'); 'no' } catch (err) { err.name }"), "SyntaxError");
    assert_eq!(js(&mut e, "String(ctx.createPattern(new Image(), 'repeat'))"), "null", "an image with no pixels gives no pattern");
    assert_eq!(js(&mut e, "ctx.createPattern(tile, null) instanceof CanvasPattern"), "true");
}
