//! `:valid`, `:invalid`, `:user-invalid`, `:in-range` and `:out-of-range` style pages from
//! the control's real state, and script's `validity` agrees with them.
use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<html><head><style>
  input, form { border: 3px solid black; }
  input:valid { border-color: rgb(0, 128, 0); }
  input:invalid { border-color: rgb(255, 0, 0); }
  input:user-invalid { color: rgb(255, 0, 0); }
  input:out-of-range { background-color: rgb(255, 200, 200); }
  input:in-range { background-color: rgb(200, 255, 200); }
  form:invalid { border-color: rgb(255, 0, 0); }
  form:valid { border-color: rgb(0, 0, 255); }
</style></head><body>
<form id=f>
  <input id=email type=email required>
  <input id=zip pattern="[0-9]{6}" value="12ab">
  <input id=age type=number min=18 max=99 value=12>
  <input id=name value=ok>
  <input id=off type=email required disabled>
</form>
</body></html>"#;

fn eval(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err:?}"))
}

fn border(e: &mut NirvanaEngine, id: &str) -> String {
    eval(e, &format!("getComputedStyle(document.getElementById('{id}')).borderTopColor"))
}

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(PAGE, None);
    e.render();
    e
}

#[test]
fn invalid_controls_and_their_form_are_styled() {
    let mut e = engine();
    assert_eq!(border(&mut e, "email"), "rgb(255, 0, 0)", "required and empty");
    assert_eq!(border(&mut e, "zip"), "rgb(255, 0, 0)", "pattern mismatch");
    assert_eq!(border(&mut e, "age"), "rgb(255, 0, 0)", "below min");
    assert_eq!(border(&mut e, "name"), "rgb(0, 128, 0)");
    // Barred from validation: neither :valid nor :invalid.
    assert_eq!(border(&mut e, "off"), "rgb(0, 0, 0)");
    assert_eq!(border(&mut e, "f"), "rgb(255, 0, 0)");
    assert_eq!(
        eval(&mut e, "getComputedStyle(document.getElementById('age')).backgroundColor"),
        "rgb(255, 200, 200)"
    );
}

#[test]
fn fixing_the_values_makes_the_form_valid() {
    let mut e = engine();
    eval(&mut e, "document.getElementById('email').value = 'me@example.com'; document.getElementById('zip').value = '560001'; document.getElementById('age').value = '30'; ''");
    e.render();
    assert_eq!(border(&mut e, "email"), "rgb(0, 128, 0)");
    assert_eq!(border(&mut e, "zip"), "rgb(0, 128, 0)");
    assert_eq!(border(&mut e, "age"), "rgb(0, 128, 0)");
    assert_eq!(border(&mut e, "f"), "rgb(0, 0, 255)");
    assert_eq!(
        eval(&mut e, "getComputedStyle(document.getElementById('age')).backgroundColor"),
        "rgb(200, 255, 200)"
    );
    // A wrong email is a type mismatch.
    eval(&mut e, "document.getElementById('email').value = 'not an email'; ''");
    e.render();
    assert_eq!(border(&mut e, "email"), "rgb(255, 0, 0)");
    assert_eq!(eval(&mut e, "String(document.getElementById('email').validity.typeMismatch)"), "true");
}

#[test]
fn custom_validity_and_script_agree_with_css() {
    let mut e = engine();
    eval(&mut e, "document.getElementById('name').setCustomValidity('Taken'); ''");
    e.render();
    assert_eq!(border(&mut e, "name"), "rgb(255, 0, 0)");
    let got = eval(&mut e, "var n=document.getElementById('name'); [n.validity.customError, n.validationMessage, n.checkValidity(), document.querySelectorAll('input:invalid').length, document.getElementById('f').checkValidity()].join()");
    assert_eq!(got, "true,Taken,false,4,false");
    eval(&mut e, "document.getElementById('name').setCustomValidity(''); ''");
    e.render();
    assert_eq!(border(&mut e, "name"), "rgb(0, 128, 0)");
    // Disabled controls are barred: no custom error makes them fail checkValidity.
    assert_eq!(eval(&mut e, "var o=document.getElementById('off'); o.setCustomValidity('x'); [o.willValidate, o.checkValidity()].join()"), "false,true");
}

#[test]
fn user_invalid_waits_for_the_user_or_a_submit() {
    let mut e = engine();
    let color = |e: &mut NirvanaEngine| eval(e, "getComputedStyle(document.getElementById('email')).color");
    assert_eq!(color(&mut e), "rgb(0, 0, 0)", "not before the user touched it");
    // A submission attempt shows every control's state.
    eval(&mut e, "document.getElementById('f').reportValidity(); ''");
    e.render();
    assert_eq!(color(&mut e), "rgb(255, 0, 0)");
    // Reset clears it again.
    eval(&mut e, "document.getElementById('f').reset(); ''");
    e.render();
    assert_eq!(color(&mut e), "rgb(0, 0, 0)");
}
