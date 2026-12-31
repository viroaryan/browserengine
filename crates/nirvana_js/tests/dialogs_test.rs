//! `alert`, `confirm` and `prompt` reach the embedder's dialog and return the user's
//! answer. They were no-ops (confirm always false, prompt always null).

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::dom::{DialogAnswer, DialogKind};
use nirvana_js::JsRuntime;

fn page() -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html("<p>hi</p>"))));
    rt.set_url("https://site.example/");
    rt
}

#[test]
fn dialogs_ask_the_embedder_and_return_its_answer() {
    let rt_calls: Rc<RefCell<Vec<(DialogKind, String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let calls = rt_calls.clone();
    let mut rt = page();
    rt.set_dialog_handler(Rc::new(move |kind, message: &str, default: &str| {
        calls.borrow_mut().push((kind, message.to_string(), default.to_string()));
        Some(match kind {
            DialogKind::Alert => DialogAnswer { ok: true, text: String::new() },
            DialogKind::Confirm => DialogAnswer { ok: message.contains("yes"), text: String::new() },
            DialogKind::Prompt => DialogAnswer { ok: !message.contains("cancel"), text: format!("{default}!") },
        })
    }));
    let out = rt
        .eval(
            "alert('Saved ' + 3); [confirm('say yes'), confirm('say no'), prompt('Your name?', 'Aryan'),
              prompt('cancel me', 'x'), prompt('no default')].map(String).join('|')",
        )
        .unwrap();
    assert_eq!(out.trim_matches('"'), "true|false|Aryan!|null|!");
    let calls = rt_calls.borrow();
    assert_eq!(calls[0], (DialogKind::Alert, "Saved 3".into(), String::new()));
    assert_eq!(calls[3], (DialogKind::Prompt, "Your name?".into(), "Aryan".into()));
    assert_eq!(calls.len(), 6);
}

#[test]
fn without_an_embedder_dialogs_answer_as_dismissed() {
    let mut rt = page();
    let out = rt.eval("alert('x'); [confirm('ok?'), prompt('name?')].map(String).join('|')").unwrap();
    assert_eq!(out.trim_matches('"'), "false|null");
}
