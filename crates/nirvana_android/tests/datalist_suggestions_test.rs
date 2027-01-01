//! A field's `<datalist>` offers its options as the user types, and a pick fills it.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = "<input id=city list=cities style='width:200px;height:30px'>\
<input id=plain style='width:200px;height:30px'>\
<datalist id=cities><option value='New Delhi'><option value='Mumbai'><option value='Navi Mumbai'>\
<option value='Pune' label='Poona'><option value='Nagpur' disabled><option value='São Paulo'></datalist>\
<script>var log = []; document.getElementById('city').addEventListener('input', function (e) { log.push(e.inputType + ':' + this.value); });</script>";

fn tap(e: &mut NirvanaEngine, id: &str) {
    let r = e
        .evaluate_js(&format!("var r = document.getElementById('{id}').getBoundingClientRect(); (r.left + 5) + ',' + (r.top + r.height / 2)"))
        .unwrap();
    let (x, y) = r.split_once(',').unwrap();
    e.handle_click(x.parse().unwrap(), y.parse().unwrap());
}

fn values(json: Option<String>) -> Vec<String> {
    let Some(json) = json else { return Vec::new() };
    json.split("\"value\":\"").skip(1).map(|s| s.split('"').next().unwrap().to_string()).collect()
}

#[test]
fn suggestions_follow_what_is_typed_best_first() {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(PAGE, None);
    e.render();
    tap(&mut e, "city");
    // An empty field offers every enabled option, in document order.
    assert_eq!(values(e.datalist_suggestions()), ["New Delhi", "Mumbai", "Navi Mumbai", "Pune", "São Paulo"]);
    e.insert_text("mum");
    // A prefix match comes before a match at a word start.
    assert_eq!(values(e.datalist_suggestions()), ["Mumbai", "Navi Mumbai"]);
    e.delete_backward();
    e.delete_backward();
    e.delete_backward();
    e.insert_text("poo");
    // The label matches too, and is sent with the value.
    assert_eq!(e.datalist_suggestions().as_deref(), Some(r#"[{"value":"Pune","label":"Poona"}]"#));
    for _ in 0..3 {
        e.delete_backward();
    }
    e.insert_text("SÃO");
    assert_eq!(values(e.datalist_suggestions()), ["São Paulo"], "case-insensitive beyond ASCII");
    tap(&mut e, "plain");
    assert_eq!(e.datalist_suggestions(), None, "a field without a list offers nothing");
}

#[test]
fn a_pick_fills_the_field_and_tells_the_page() {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(PAGE, None);
    e.render();
    tap(&mut e, "city");
    e.insert_text("nav");
    assert!(e.choose_datalist_suggestion("Navi Mumbai"));
    assert_eq!(e.evaluate_js("document.getElementById('city').value").unwrap(), "Navi Mumbai");
    assert_eq!(e.focused_caret(), Some(11));
    assert_eq!(e.evaluate_js("log[log.length - 1]").unwrap(), "insertReplacementText:Navi Mumbai");
    // The whole value is now an option: nothing more to suggest.
    assert_eq!(e.datalist_suggestions(), None);
}
