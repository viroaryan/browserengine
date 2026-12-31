//! `Selection.modify` moves or extends the selection by characters, words, sentences,
//! paragraphs and boundaries, as editors and caret-navigation scripts use it. Before, it
//! did nothing.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn rt() -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(
        "<div id=ed contenteditable><p id=a>Hello brave world. Next one!</p><p id=b>Second <b>bold</b> line</p></div><p id=out>outside</p>",
    ))));
    rt.set_url("https://x.example/");
    rt.eval("var s = getSelection(), a = document.getElementById('a').firstChild;
             function at(n, o) { s.collapse(n, o); }
             function where() { return (s.focusNode.nodeType === 3 ? s.focusNode.data.slice(0, 4) : s.focusNode.nodeName) + '@' + s.focusOffset; }")
        .unwrap();
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("{code}: {e}")).trim_matches('"').to_string()
}

#[test]
fn moves_by_character_and_word() {
    let mut rt = rt();
    assert_eq!(eval(&mut rt, "at(a, 0); s.modify('move', 'forward', 'character'); where()"), "Hell@1");
    assert_eq!(eval(&mut rt, "s.modify('move', 'forward', 'word'); where()"), "Hell@5");
    assert_eq!(eval(&mut rt, "s.modify('move', 'forward', 'word'); where()"), "Hell@11");
    assert_eq!(eval(&mut rt, "s.modify('move', 'backward', 'word'); where()"), "Hell@6");
    assert_eq!(eval(&mut rt, "s.modify('extend', 'forward', 'word'); s.modify('extend', 'forward', 'word'); s.toString()"), "brave world");
    // Moving a range by a character collapses it to that side.
    assert_eq!(eval(&mut rt, "s.modify('move', 'left', 'character'); where() + '|' + s.isCollapsed"), "Hell@6|true");
}

#[test]
fn sentences_paragraphs_and_boundaries() {
    let mut rt = rt();
    assert_eq!(eval(&mut rt, "at(a, 0); s.modify('move', 'forward', 'sentence'); where()"), "Hell@19");
    assert_eq!(eval(&mut rt, "s.modify('move', 'forward', 'paragraph'); where()"), "Seco@0");
    assert_eq!(eval(&mut rt, "s.modify('extend', 'forward', 'paragraphboundary'); s.toString()"), "Second bold line");
    assert_eq!(eval(&mut rt, "at(a, 3); s.modify('move', 'forward', 'documentboundary'); where()"), " lin@5");
    // It stays inside the editing host: the paragraph after it is not reached.
    assert_eq!(eval(&mut rt, "s.modify('move', 'forward', 'character'); where()"), " lin@5");
    assert_eq!(eval(&mut rt, "s.modify('move', 'backward', 'documentboundary'); where()"), "Hell@0");
    // Unknown words do nothing.
    assert_eq!(eval(&mut rt, "s.modify('jump', 'forward', 'word'); s.modify('move', 'up', 'word'); where()"), "Hell@0");
}
