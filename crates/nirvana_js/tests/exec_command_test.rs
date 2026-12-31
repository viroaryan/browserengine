//! `document.execCommand` / `queryCommand*` run the DOM crate's rich-text editor at the
//! document selection. Before, execCommand and queryCommandSupported always returned false.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn run(body: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(&format!("<html><body>{body}</body></html>")))))
        .unwrap();
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

const SELECT_WORLD: &str = "var ed = document.getElementById('ed'), t = ed.firstChild, r = document.createRange();
     r.setStart(t, 6); r.setEnd(t, 11); var s = getSelection(); s.removeAllRanges(); s.addRange(r);";

#[test]
fn bold_wraps_the_selection_and_reports_state() {
    let out = run(
        "<div id=ed contenteditable>hello world</div>",
        &format!("{SELECT_WORLD} var inputs = 0; ed.addEventListener('input', function () {{ inputs++; }});
          var ok = document.execCommand('bold');
          [ok, /<(b|strong)>world<\\/(b|strong)>/.test(ed.innerHTML), document.queryCommandState('bold'), inputs, ed.textContent].join('|')"),
    );
    assert_eq!(out, "true|true|true|1|hello world");
}

#[test]
fn insert_text_replaces_the_selection() {
    let out = run(
        "<div id=ed contenteditable>hello world</div>",
        &format!("{SELECT_WORLD} var ok = document.execCommand('insertText', false, 'there'); [ok, ed.textContent].join('|')"),
    );
    assert_eq!(out, "true|hello there");
}

#[test]
fn commands_outside_an_editing_host_do_nothing() {
    let out = run(
        "<div id=ed>hello world</div>",
        &format!("{SELECT_WORLD} [document.execCommand('bold'), ed.innerHTML, document.queryCommandEnabled('bold')].join('|')"),
    );
    assert_eq!(out, "false|hello world|false");
}

#[test]
fn supported_commands_are_reported() {
    let out = run(
        "",
        "['bold','insertText','createLink','insertOrderedList','formatBlock','fooBar'].map(function (c) { return document.queryCommandSupported(c); }).join()",
    );
    assert_eq!(out, "true,true,true,true,true,false");
}
