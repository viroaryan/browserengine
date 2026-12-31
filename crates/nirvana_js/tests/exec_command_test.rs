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

#[test]
fn undo_and_redo_walk_the_edit_history() {
    let out = run(
        "<div id=ed contenteditable>hello world</div>",
        &format!("{SELECT_WORLD} var types = []; ed.addEventListener('input', function (e) {{ types.push(e.inputType); }});
          var r0 = [document.queryCommandSupported('undo'), document.queryCommandEnabled('undo')].join();
          document.execCommand('bold');
          var bolded = ed.innerHTML;
          var t2 = ed.querySelector('b,strong').firstChild, r2 = document.createRange(); r2.setStart(t2, 0); r2.setEnd(t2, 5);
          getSelection().removeAllRanges(); getSelection().addRange(r2);
          document.execCommand('insertText', false, 'there');
          var typed = ed.textContent;
          var u1 = document.execCommand('undo'), after1 = ed.innerHTML === bolded;
          var u2 = document.execCommand('undo'), after2 = ed.innerHTML;
          var u3 = document.execCommand('undo');
          var redoOn = document.queryCommandEnabled('redo');
          document.execCommand('redo'); var again = ed.innerHTML === bolded;
          document.execCommand('redo'); var final = ed.textContent;
          [r0, typed, u1, after1, u2, after2, u3, redoOn, again, final, types.join(' ')].join('|')"),
    );
    assert_eq!(
        out,
        "true,false|hello there|true|true|true|hello world|false|true|true|hello there|formatBold insertText historyUndo historyUndo historyRedo historyRedo"
    );
}

#[test]
fn a_script_change_drops_the_history() {
    let out = run(
        "<div id=ed contenteditable>hello world</div>",
        &format!("{SELECT_WORLD} document.execCommand('bold'); ed.textContent = 'replaced by script';
          [document.execCommand('undo'), ed.textContent, document.queryCommandEnabled('undo')].join('|')"),
    );
    assert_eq!(out, "false|replaced by script|false");
}
