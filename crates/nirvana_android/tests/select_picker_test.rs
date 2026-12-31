//! Tapping a `<select>` asks the app for its picker. Before, a tap on one did nothing,
//! so a page's dropdowns could not be changed on the phone. The pick comes back as
//! option indices, sets the selection and fires `input` then `change`.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!DOCTYPE html><html><head><style>
html, body { margin: 0; } select { display: block; width: 200px; height: 40px; }
</style></head><body>
<select id=s><option value=a>Apple</option><optgroup label="Citrus"><option value=l disabled>Lime</option><option value=o>Blood "orange"</option></optgroup></select>
<div style="height: 100px"></div>
<select id=d disabled><option>x</option></select>
<script>
var log = [];
var s = document.getElementById('s');
s.addEventListener('input', function () { log.push('input:' + s.value); });
s.addEventListener('change', function () { log.push('change:' + s.value); });
</script></body></html>"#;

fn js(engine: &mut NirvanaEngine, code: &str) -> String {
    engine.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn tap_opens_picker_and_the_pick_fires_input_and_change() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    assert!(engine.take_select_picker().is_none(), "no picker before a tap");

    engine.handle_click(50.0, 20.0);
    let json = engine.take_select_picker().expect("tapping a select opens its picker");
    assert_eq!(
        json,
        r#"{"multiple":false,"options":[{"label":"Apple","group":"","disabled":false,"selected":true},{"label":"Lime","group":"Citrus","disabled":true,"selected":false},{"label":"Blood \"orange\"","group":"Citrus","disabled":false,"selected":false}]}"#
    );
    assert!(engine.take_select_picker().is_none(), "one picker per tap");

    // A disabled option can't be picked; the enabled one can.
    assert!(!engine.choose_select_options(&[1]), "disabled option is ignored");
    assert_eq!(js(&mut engine, "log.join()"), "");
    engine.handle_click(50.0, 20.0);
    engine.take_select_picker().unwrap();
    assert!(engine.choose_select_options(&[2]));
    assert_eq!(js(&mut engine, "log.join() + '|' + s.selectedIndex"), "input:o,change:o|2");
    // The answer only counts once.
    assert!(!engine.choose_select_options(&[0]));
}

#[test]
fn disabled_select_and_cancel_open_nothing() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    engine.handle_click(50.0, 160.0);
    assert!(engine.take_select_picker().is_none(), "a disabled select opens no picker");

    engine.handle_click(50.0, 20.0);
    engine.take_select_picker().unwrap();
    engine.cancel_select_picker();
    assert!(!engine.choose_select_options(&[2]), "a cancelled picker takes no pick");
    assert_eq!(js(&mut engine, "s.value + '|' + log.length"), "a|0");
}

#[test]
fn show_picker_opens_it_only_from_a_tap() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(
        r#"<!DOCTYPE html><body style="margin:0"><button id=b style="display:block;width:200px;height:40px">pick</button>
        <select id=s2><option>one</option><option>two</option></select><script>
        var err = '';
        try { document.getElementById('s2').showPicker(); } catch (e) { err = e.name; }
        document.getElementById('b').addEventListener('click', function () { document.getElementById('s2').showPicker(); });
        </script></body>"#,
        None,
    );
    engine.render();
    assert_eq!(engine.evaluate_js("err").unwrap().trim_matches('"'), "NotAllowedError", "no tap, no picker");
    assert!(engine.take_select_picker().is_none());
    engine.handle_click(50.0, 20.0);
    let json = engine.take_select_picker().expect("a tap that calls showPicker opens the picker");
    assert!(json.contains("\"label\":\"two\""), "{json}");
}
