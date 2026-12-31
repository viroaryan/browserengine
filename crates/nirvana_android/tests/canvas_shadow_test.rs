//! Canvas shadows, `imageSmoothingEnabled` and gradient or pattern text. Before, the
//! shadow properties were stored and never drawn, smoothing could not be turned off,
//! and text filled with a pattern was not drawn at all (a gradient used its first colour).

use nirvana_engine::engine::NirvanaEngine;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(
        "<html><body><canvas id=c width=60 height=40></canvas><canvas id=tile width=2 height=1></canvas>\
<script>var ctx = c.getContext('2d'); var t = tile.getContext('2d'); t.fillStyle = 'red'; t.fillRect(0, 0, 1, 1); t.fillStyle = 'blue'; t.fillRect(1, 0, 1, 1);\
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
fn a_hard_shadow_is_drawn_at_its_offset() {
    let mut e = page();
    js(&mut e, "ctx.shadowColor = 'rgb(0, 128, 0)'; ctx.shadowOffsetX = 20; ctx.shadowOffsetY = 10; ctx.fillStyle = 'red'; ctx.fillRect(0, 0, 10, 10); 1");
    assert_eq!(js(&mut e, "px(5, 5)"), "255,0,0,255", "the shape itself");
    assert_eq!(js(&mut e, "px(25, 15)"), "0,128,0,255", "its shadow, moved by the offsets");
    assert_eq!(js(&mut e, "px(15, 5)"), "0,0,0,0", "nothing between");
    // The offsets ignore the transform.
    js(&mut e, "ctx.clearRect(0, 0, 60, 40); ctx.setTransform(2, 0, 0, 2, 0, 0); ctx.fillRect(0, 0, 5, 5); 1");
    assert_eq!(js(&mut e, "px(25, 15)"), "0,128,0,255");
}

#[test]
fn a_blurred_shadow_fades_out_and_transparent_colour_casts_none() {
    let mut e = page();
    js(&mut e, "ctx.shadowColor = 'black'; ctx.shadowBlur = 8; ctx.fillStyle = 'white'; ctx.fillRect(20, 10, 20, 20); 1");
    let edge = js(&mut e, "ctx.getImageData(18, 20, 1, 1).data[3]").parse::<u32>().unwrap();
    let far = js(&mut e, "ctx.getImageData(10, 20, 1, 1).data[3]").parse::<u32>().unwrap();
    assert!(edge > far && edge > 40 && far < edge, "blur spreads past the edge and fades: {edge} {far}");
    js(&mut e, "ctx.reset(); ctx.shadowOffsetX = 20; ctx.fillRect(0, 0, 10, 10); 1");
    assert_eq!(js(&mut e, "px(25, 5)"), "0,0,0,0", "the default shadow colour is transparent");
    assert_eq!(js(&mut e, "ctx.shadowBlur = -1; ctx.shadowBlur = NaN; ctx.shadowBlur"), "0", "bad values are ignored");
}

#[test]
fn image_smoothing_can_be_turned_off() {
    let mut e = page();
    // The 2x1 red|blue tile scaled to 60x40: without smoothing the middle stays pure.
    js(&mut e, "ctx.imageSmoothingEnabled = false; ctx.drawImage(tile, 0, 0, 60, 40); 1");
    assert_eq!(js(&mut e, "px(28, 20) + '|' + px(31, 20)"), "255,0,0,255|0,0,255,255");
    js(&mut e, "ctx.imageSmoothingEnabled = true; ctx.drawImage(tile, 0, 0, 60, 40); 1");
    let mid = js(&mut e, "px(29, 20)");
    assert!(mid != "255,0,0,255" && mid != "0,0,255,255", "smoothing blends at the seam: {mid}");
    assert_eq!(js(&mut e, "ctx.imageSmoothingEnabled = 0; ctx.imageSmoothingEnabled"), "false");
}

#[test]
fn text_takes_a_pattern_or_gradient_fill() {
    let mut e = page();
    js(&mut e, "ctx.font = '30px sans-serif'; ctx.fillStyle = ctx.createPattern(tile, 'repeat'); ctx.fillText('MMMM', 0, 30); 1");
    let d = js(&mut e, "var d = ctx.getImageData(0, 0, 60, 40).data, r = 0, b = 0; for (var i = 0; i < d.length; i += 4) { if (d[i+3] > 200) { if (d[i] > 150) r++; if (d[i+2] > 150) b++; } } r + ',' + b");
    let (r, b) = d.split_once(',').unwrap();
    let (r, b): (u32, u32) = (r.parse().unwrap(), b.parse().unwrap());
    assert!(r > 20 && b > 20, "pattern text has both tile colours: {d}");
    js(&mut e, "ctx.clearRect(0, 0, 60, 40); var gr = ctx.createLinearGradient(0, 0, 60, 0); gr.addColorStop(0, 'red'); gr.addColorStop(1, 'blue'); ctx.fillStyle = gr; ctx.fillText('MMMM', 0, 30); 1");
    let d = js(&mut e, "var d = ctx.getImageData(0, 0, 60, 40).data, l = 0, rt = 0; for (var y = 0; y < 40; y++) { var a = (y*60+3)*4, z = (y*60+56)*4; if (d[a+3] > 100 && d[a] > d[a+2]) l++; if (d[z+3] > 100 && d[z+2] > d[z]) rt++; } l + ',' + rt");
    assert!(!d.starts_with("0,") && !d.ends_with(",0"), "red on the left, blue on the right: {d}");
}
