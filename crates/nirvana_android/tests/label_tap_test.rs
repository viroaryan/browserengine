//! Tapping a `<label>` activates the control inside it (HTML §4.10.4). Before the fix only
//! `<label for=…>` worked: tapping "Remember me" in `<label><input type=checkbox> Remember
//! me</label>`, or the text of a radio option, did nothing, and a tapped label never sent
//! the page's `click` listener on the control.

use nirvana_engine::NirvanaEngine;

const PAGE: &str = r##"<!doctype html><html><head><style>
body{margin:0;font-size:16px} label{display:block;padding:10px}
</style></head><body>
<label id=remember><input type=checkbox id=cb> Remember me</label>
<label id=monthly><input type=radio name=plan id=r1 checked> Monthly</label>
<label id=yearly><input type=radio name=plan id=r2> Yearly</label>
<label id=agree><input type=checkbox id=terms> I agree to the <a id=lnk href="#t">terms</a></label>
<script>
window.ev = [];
var cb = document.getElementById('cb');
['click', 'input', 'change'].forEach(function (t) { cb.addEventListener(t, function () { ev.push(t); }); });
</script>
</body></html>"##;

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(412, 800);
    e.load_html(PAGE, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, s: &str) -> String {
    e.evaluate_js(s).unwrap().trim_matches('"').to_string()
}

/// The viewport point 30px in from the left of `id`'s box, halfway down: on the label's
/// text, past the 13px box.
fn text_point(e: &mut NirvanaEngine, id: &str) -> (f32, f32) {
    let r = js(e, &format!(
        "(function(){{var r=document.getElementById('{id}').getBoundingClientRect();return (r.left+30)+','+(r.top+r.height/2)}})()"
    ));
    let v: Vec<f32> = r.split(',').map(|s| s.parse().unwrap()).collect();
    (v[0], v[1])
}

#[test]
fn tapping_a_labels_text_ticks_the_box_inside_and_fires_click_input_change() {
    let mut e = engine();
    let (x, y) = text_point(&mut e, "remember");
    e.handle_click(x, y);
    assert_eq!(js(&mut e, "String(cb.checked)"), "true");
    assert_eq!(js(&mut e, "ev.join(',')"), "click,input,change");
    e.handle_click(x, y);
    assert_eq!(js(&mut e, "String(cb.checked)"), "false", "a second tap unticks it");
}

#[test]
fn tapping_a_radio_options_text_selects_it() {
    let mut e = engine();
    let (x, y) = text_point(&mut e, "yearly");
    e.handle_click(x, y);
    assert_eq!(js(&mut e, "String(document.getElementById('r2').checked)"), "true");
    assert_eq!(js(&mut e, "String(document.getElementById('r1').checked)"), "false");
}

#[test]
fn a_link_inside_a_label_does_not_tick_the_box() {
    let mut e = engine();
    let r = js(&mut e, "(function(){var r=document.getElementById('lnk').getBoundingClientRect();return (r.left+r.width/2)+','+(r.top+r.height/2)})()");
    let v: Vec<f32> = r.split(',').map(|s| s.parse().unwrap()).collect();
    e.handle_click(v[0], v[1]);
    assert_eq!(js(&mut e, "String(document.getElementById('terms').checked)"), "false");
}
