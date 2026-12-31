//! A modal dialog or a showing popover paints above the whole page, whatever z-index
//! and stacking contexts are around it, sits on the viewport, and takes the taps. A modal
//! dialog's backdrop takes taps meant for the page under it, and a `method=dialog` form
//! tapped in the app closes its dialog. Before, `showModal()` only set `open`, so the
//! dialog painted under a `z-index` header and the page under it stayed tappable.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 400;
const H: u32 = 300;

fn px(engine: &NirvanaEngine, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    let p = engine.pixels();
    [p[i], p[i + 1], p[i + 2], p[i + 3]]
}

const PAGE: &str = r#"<!DOCTYPE html><html><head><style>
html, body { margin: 0; }
.cover { position: fixed; top: 0; left: 0; width: 400px; height: 300px; z-index: 1000; background: rgb(0, 0, 200); }
.trap { position: relative; z-index: 1; }
#d { width: 120px; height: 60px; padding: 0; border: 0; background: rgb(0, 200, 0); }
#p { width: 80px; height: 40px; padding: 0; border: 0; background: rgb(220, 20, 20); }
#ok { width: 120px; height: 60px; display: block; border: 0; background: rgb(0, 200, 0); }
</style></head><body>
<div class="trap"><dialog id="d"><form method="dialog"><button id="ok" value="yes"></button></form></dialog></div>
<div class="cover" id="cover"></div>
<div class="trap"><div id="p" popover>pop</div></div>
<script>var taps = []; document.getElementById('cover').addEventListener('click', function () { taps.push('cover'); });</script>
</body></html>"#;

fn js(engine: &mut NirvanaEngine, code: &str) -> String {
    engine.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

fn is_green(p: [u8; 4]) -> bool {
    p[1] > 150 && p[0] < 60 && p[2] < 60
}

fn is_red(p: [u8; 4]) -> bool {
    p[0] > 180 && p[1] < 60 && p[2] < 60
}

#[test]
fn modal_dialog_paints_on_top_and_takes_the_taps() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(PAGE, None);
    engine.render();
    assert!(!is_green(px(&engine, 200, 150)), "closed dialog not shown");

    js(&mut engine, "document.getElementById('d').showModal()");
    engine.render();
    assert!(is_green(px(&engine, 200, 150)), "modal dialog centred above a z-index 1000 fixed cover: {:?}", px(&engine, 200, 150));
    // The backdrop darkens the page around it a little.
    let edge = px(&engine, 10, 10);
    assert!(edge[2] < 195 && edge[2] > 150, "backdrop over the cover: {edge:?}");

    // A tap on the backdrop doesn't reach the cover under it.
    engine.handle_click(10.0, 10.0);
    assert_eq!(js(&mut engine, "taps.length"), "0");

    // Tapping the dialog's method=dialog button closes it with the button's value.
    engine.handle_click(200.0, 150.0);
    assert_eq!(js(&mut engine, "var d = document.getElementById('d'); d.open + ',' + d.returnValue"), "false,yes");
    engine.render();
    assert!(!is_green(px(&engine, 200, 150)), "closed again");
    engine.handle_click(10.0, 10.0);
    assert_eq!(js(&mut engine, "taps.join()"), "cover");
}

#[test]
fn showing_popover_paints_on_top_without_a_backdrop() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(PAGE, None);
    engine.render();
    assert!(!is_red(px(&engine, 200, 150)), "hidden popover not shown");
    js(&mut engine, "document.getElementById('p').showPopover()");
    engine.render();
    assert!(is_red(px(&engine, 200, 150)), "popover centred above the cover: {:?}", px(&engine, 200, 150));
    assert_eq!(px(&engine, 10, 10)[..3], [0, 0, 200], "no backdrop for a popover");
    // A tap outside light-dismisses it.
    engine.handle_click(10.0, 10.0);
    engine.render();
    assert!(!is_red(px(&engine, 200, 150)), "tap outside closes it");
}
