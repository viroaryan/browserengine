//! ElementInternals for form-associated custom elements. Before, setFormValue and
//! setValidity were no-ops and validity was always valid.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn run(body: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(&format!("<html><body>{body}</body></html>")))))
        .unwrap();
    let define = "class XRating extends HTMLElement {
          static formAssociated = true;
          constructor() { super(); this.internals = this.attachInternals(); }
        }
        customElements.define('x-rating', XRating);";
    rt.eval(&format!("{define}{code}")).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn validity_follows_set_validity() {
    let out = run(
        "<form id=f><x-rating id=r name=stars></x-rating></form>",
        "var r = document.getElementById('r'), i = r.internals, fired = 0;
         r.addEventListener('invalid', function () { fired++; });
         var a = [i.validity.valid, i.willValidate, i.form === document.getElementById('f')];
         i.setValidity({ valueMissing: true }, 'Pick a rating');
         a.push(i.validity.valid, i.validity.valueMissing, i.validationMessage, i.checkValidity(), fired,
                document.getElementById('f').checkValidity());
         i.setValidity({});
         a.push(i.validity.valid, i.validationMessage === '');
         var threw = false; try { i.setValidity({ customError: true }); } catch (e) { threw = e instanceof TypeError; }
         a.push(threw);
         a.join('|')",
    );
    assert_eq!(out, "true|true|true|false|true|Pick a rating|false|1|false|true|true|true");
}

#[test]
fn set_form_value_takes_part_in_form_data() {
    let out = run(
        "<form id=f action=/s><x-rating id=r name=stars></x-rating><input name=q value=a></form>",
        "var r = document.getElementById('r'); r.internals.setFormValue('4');
         var fd = new FormData(document.getElementById('f'));
         [fd.get('stars'), fd.get('q')].join('|')",
    );
    assert_eq!(out, "4|a");
}

#[test]
fn attach_twice_and_non_form_associated_elements_throw() {
    let out = run(
        "<x-rating id=r></x-rating>",
        "var r = document.getElementById('r'), e1, e2;
         try { r.attachInternals(); } catch (e) { e1 = e.name; }
         class Plain extends HTMLElement {} customElements.define('x-plain', Plain);
         var p = document.createElement('x-plain'), pi = p.attachInternals();
         try { pi.setFormValue('x'); } catch (e) { e2 = e.name; }
         [e1, e2, pi instanceof ElementInternals].join('|')",
    );
    assert_eq!(out, "NotSupportedError|NotSupportedError|true");
}
