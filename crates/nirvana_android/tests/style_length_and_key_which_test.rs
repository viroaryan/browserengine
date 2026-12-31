//! `element.style` lists its declared longhands (`length`, `item`, index access,
//! `getPropertyPriority`), and `KeyboardEvent.which` falls back to `keyCode`.
use nirvana_engine::engine::NirvanaEngine;

fn eval(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err:?}"))
}

#[test]
fn inline_style_lists_its_longhands() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html("<html><body><p id=p style='color: red; margin: 2px !important'>x</p></body></html>", None);
    let got = eval(&mut e, "var s=document.getElementById('p').style; [s.length, s[0], s[1], s.item(4), String(s[5]), s.item(9)].join('|')");
    assert_eq!(got, "5|color|margin-top|margin-left|undefined|");
    let got = eval(&mut e, "var s=document.getElementById('p').style; s.getPropertyPriority('margin-top') + '/' + s.getPropertyPriority('color')");
    assert_eq!(got, "important/");
}

#[test]
fn style_length_follows_changes() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html("<html><body><div id=d></div></body></html>", None);
    let got = eval(&mut e, "var s=document.getElementById('d').style; var a=s.length; s.width='10px'; s.setProperty('opacity','0.5'); var b=s.length; s.removeProperty('width'); a+','+b+','+s.length+','+s[0]");
    assert_eq!(got, "0,2,1,opacity");
}

#[test]
fn keyboard_event_which_defaults_to_key_code() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html("<html><body></body></html>", None);
    let got = eval(&mut e, "[new KeyboardEvent('keydown',{keyCode:13}).which, new KeyboardEvent('keypress',{charCode:97}).which, new KeyboardEvent('keydown',{keyCode:13, which:7}).which, new KeyboardEvent('keydown').which].join()");
    assert_eq!(got, "13,97,7,0");
}
