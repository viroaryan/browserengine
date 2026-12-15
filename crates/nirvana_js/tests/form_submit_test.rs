//! `form.submit()`, `form.requestSubmit()` and `form.elements.namedItem()`.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn page(html: &str) -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(html))));
    rt.set_url("https://forms.example/start?x=1");
    rt
}

const FORM: &str = r#"<form id="f" action="/search" method="get">
  <input name="q" value="rust lang">
  <input type="hidden" name="h" value="1">
  <input type="checkbox" name="c1" checked>
  <input type="checkbox" name="c2">
  <input name="off" value="x" disabled>
  <select name="s"><option value="a">A</option><option value="b" selected>B</option></select>
  <textarea name="t">hi there</textarea>
  <button name="go" value="yes">Go</button>
</form>"#;

#[test]
fn submit_navigates_to_the_action_with_the_entries() {
    let mut rt = page(FORM);
    rt.eval("document.getElementById('f').submit()").expect("submit");
    assert_eq!(
        rt.take_pending_navigation().as_deref(),
        Some("https://forms.example/search?q=rust+lang&h=1&c1=on&s=b&t=hi+there")
    );
}

#[test]
fn request_submit_includes_the_submitter_and_runs_onsubmit() {
    let mut rt = page(FORM);
    rt.eval(
        "const f = document.getElementById('f');\n\
         f.onsubmit = (e) => { e.target.appendChild(Object.assign(document.createElement('input'), { name: 'extra', type: 'hidden', value: 'z' })); };\n\
         f.requestSubmit(f.querySelector('button'));",
    )
    .expect("requestSubmit");
    assert_eq!(
        rt.take_pending_navigation().as_deref(),
        Some("https://forms.example/search?q=rust+lang&h=1&c1=on&s=b&t=hi+there&go=yes&extra=z")
    );
}

#[test]
fn a_cancelled_submit_event_stops_the_submission() {
    let mut rt = page(FORM);
    rt.eval("const f = document.getElementById('f'); f.addEventListener('submit', (e) => e.preventDefault()); f.requestSubmit();")
        .expect("requestSubmit");
    assert_eq!(rt.take_pending_navigation(), None);
}

#[test]
fn named_item_finds_controls_by_name_and_id() {
    let mut rt = page(r#"<form><input type="hidden" name="solution"><input id="k" value="v"></form>"#);
    let got = rt
        .eval(
            "const e = document.forms[0].elements; e.namedItem('solution').value = 'abc';\n\
             [e.namedItem('solution').getAttribute('name'), e.namedItem('k').value, e.namedItem('nope'), e.solution.value].join(' ')",
        )
        .expect("eval");
    assert_eq!(got, "solution v  abc");
}
