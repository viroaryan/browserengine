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

#[test]
fn ctx_filter_applies_to_drawing() {
    let mut e = page();
    js(&mut e, "ctx.filter = 'grayscale(1)'; ctx.fillStyle = 'rgb(255, 0, 0)'; ctx.fillRect(0, 0, 10, 10); 1");
    let p = js(&mut e, "px(5, 5)");
    let v: Vec<u32> = p.split(',').map(|x| x.parse().unwrap()).collect();
    assert!(v[0] == v[1] && v[1] == v[2] && v[3] == 255, "grayscale makes red grey: {p}");
    js(&mut e, "ctx.filter = 'blur(3px)'; ctx.fillStyle = 'black'; ctx.fillRect(30, 10, 10, 10); 1");
    let a = js(&mut e, "ctx.getImageData(28, 15, 1, 1).data[3]").parse::<u32>().unwrap();
    assert!(a > 10 && a < 255, "blur spreads past the edge: {a}");
    js(&mut e, "ctx.filter = 'none'; ctx.fillStyle = 'rgb(255, 0, 0)'; ctx.fillRect(50, 0, 10, 10); 1");
    assert_eq!(js(&mut e, "px(55, 5)"), "255,0,0,255", "filter none draws as is");
    assert_eq!(js(&mut e, "ctx.filter = 'not a filter'; ctx.fillRect(0, 30, 5, 5); px(2, 32)"), "255,0,0,255", "an unparsable filter draws unfiltered");
}

#[test]
fn letter_spacing_widens_text_and_measure_text() {
    let mut e = page();
    let plain = js(&mut e, "ctx.font = '10px sans-serif'; ctx.measureText('abcd').width");
    let spaced = js(&mut e, "ctx.letterSpacing = '5px'; ctx.measureText('abcd').width");
    let (p, s): (f32, f32) = (plain.parse().unwrap(), spaced.parse().unwrap());
    assert!((s - p - 20.0).abs() < 0.01, "4 characters x 5px: {p} -> {s}");
    assert_eq!(js(&mut e, "ctx.letterSpacing = 'wide'; ctx.letterSpacing"), "5px", "a non-length is ignored");
    let em = js(&mut e, "ctx.letterSpacing = '1em'; ctx.letterSpacing = '0px'; var w0 = ctx.measureText('ab').width; ctx.letterSpacing = '1em'; ctx.measureText('ab').width - w0");
    assert!((em.parse::<f32>().unwrap() - 20.0).abs() < 0.01, "1em at 10px is 10px per character: {em}");
    // Drawn text gets wider too: the rightmost inked column moves right.
    let right = |e: &mut NirvanaEngine| js(e, "var d = ctx.getImageData(0, 0, 60, 40).data, r = 0; for (var i = 0; i < d.length; i += 4) if (d[i+3] > 0) r = Math.max(r, (i / 4) % 60); r").parse::<u32>().unwrap();
    js(&mut e, "ctx.reset(); ctx.font = '10px sans-serif'; ctx.fillText('iiii', 0, 20); 1");
    let r0 = right(&mut e);
    js(&mut e, "ctx.reset(); ctx.font = '10px sans-serif'; ctx.letterSpacing = '6px'; ctx.fillText('iiii', 0, 20); 1");
    let r1 = right(&mut e);
    assert!(r1 >= r0 + 15, "spaced text reaches further right: {r0} -> {r1}");
}

#[test]
fn stroke_text_outlines_instead_of_filling() {
    let mut e = page();
    // A wide letter: filled, its middle is inked; stroked, the middle stays empty.
    let count = |e: &mut NirvanaEngine| js(e, "var d = ctx.getImageData(0, 0, 60, 40).data, n = 0; for (var i = 3; i < d.length; i += 4) if (d[i] > 128) n++; n").parse::<u32>().unwrap();
    js(&mut e, "ctx.font = 'bold 36px sans-serif'; ctx.fillText('O', 5, 34); 1");
    let filled = count(&mut e);
    js(&mut e, "ctx.reset(); ctx.font = 'bold 36px sans-serif'; ctx.lineWidth = 1; ctx.strokeStyle = 'black'; ctx.strokeText('O', 5, 34); 1");
    let stroked = count(&mut e);
    assert!(stroked > 20 && stroked < filled, "an outline has fewer inked pixels than the fill: {stroked} vs {filled}");
    js(&mut e, "ctx.reset(); ctx.font = 'bold 36px sans-serif'; ctx.lineWidth = 6; ctx.strokeText('O', 5, 34); 1");
    assert!(count(&mut e) > stroked, "a wider line inks more");
}
