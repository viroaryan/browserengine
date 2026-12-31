//! `<select>` and `<option>` keep their selection apart from the `selected` attribute,
//! as HTML says: the attribute is only the default (`defaultSelected`), a single select
//! shows its first enabled option when none is selected, and `form.reset()` restores
//! the defaults. Before, every change rewrote the attribute and `select.value` read the
//! select's own (absent) `value` attribute.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

const PAGE: &str = r#"<form id=f>
  <select id=s name=fruit>
    <option disabled>Pick one</option>
    <option value=a>Apple</option>
    <optgroup label=Citrus><option>  Blood
      orange </option><option value=l selected>Lime</option></optgroup>
  </select>
  <select id=m name=tags multiple><option value=x selected>X</option><option value=y>Y</option><option value=z selected>Z</option></select>
  <select id=e name=empty><option disabled>none</option><option value=v>V</option></select>
</form>"#;

fn page() -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(PAGE))));
    rt.set_url("https://shop.example/");
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("{code}: {e}")).trim_matches('"').to_string()
}

#[test]
fn defaults_and_reads() {
    let mut rt = page();
    assert_eq!(
        eval(&mut rt, "var s = document.getElementById('s'); [s.value, s.selectedIndex, s.length, s.options[2].value, s.options[2].text, s.type].join('|')"),
        "l|3|4|Blood orange|Blood orange|select-one"
    );
    // No option selected: the first enabled one shows.
    assert_eq!(eval(&mut rt, "var e = document.getElementById('e'); e.value + '|' + e.selectedIndex"), "v|1");
    assert_eq!(eval(&mut rt, "Array.prototype.map.call(document.getElementById('m').selectedOptions, function (o) { return o.value; }).join()"), "x,z");
    assert_eq!(eval(&mut rt, "document.querySelectorAll('#s option:checked').length + ',' + document.querySelector('#s option:checked').value"), "1,l");
}

#[test]
fn changes_leave_the_default_alone_and_reset_restores_it() {
    let mut rt = page();
    assert_eq!(
        eval(&mut rt, "var s = document.getElementById('s'); s.value = 'a'; [s.selectedIndex, s.options[3].selected, s.options[3].defaultSelected, s.options[1].hasAttribute('selected')].join()"),
        "1,false,true,false"
    );
    assert_eq!(eval(&mut rt, "s.selectedIndex = 2; s.value"), "Blood orange");
    assert_eq!(eval(&mut rt, "s.options[1].selected = true; s.value + ',' + s.options[2].selected"), "a,false");
    assert_eq!(eval(&mut rt, "s.value = 'nope'; s.selectedIndex + ',' + (s.value === '')"), "-1,true");
    // Multiple: options toggle on their own.
    assert_eq!(eval(&mut rt, "var m = document.getElementById('m'); m.options[1].selected = true; m.options[0].selected = false; m.selectedOptions.length + ',' + m.value"), "2,y");
    // FormData sends every selected option; reset brings the defaults back.
    assert_eq!(eval(&mut rt, "var fd = new FormData(document.getElementById('f')); fd.getAll('tags').join() + '|' + fd.get('fruit')"), "y,z|null");
    assert_eq!(eval(&mut rt, "document.getElementById('f').reset(); [s.value, m.selectedOptions.length, m.value].join()"), "l,2,x");
}
