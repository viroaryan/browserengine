use nirvana_dom::DomTree;
use nirvana_js::runtime::JsRuntime;
use std::cell::RefCell;
use std::rc::Rc;

#[test]
fn test_modern_webapis_query_selector_all_classlist_and_shims() {
    let dom = Rc::new(RefCell::new(DomTree::new()));
    let root = dom.borrow().root_id();
    let html = dom.borrow_mut().create_element("html");
    let body = dom.borrow_mut().create_element("body");
    let div1 = dom.borrow_mut().create_element("div");
    let div2 = dom.borrow_mut().create_element("div");
    let _ = dom.borrow_mut().set_attribute(div1, "class", "card active");
    let _ = dom.borrow_mut().set_attribute(div2, "class", "card");
    let _ = dom.borrow_mut().append_child(root, html);
    let _ = dom.borrow_mut().append_child(html, body);
    let _ = dom.borrow_mut().append_child(body, div1);
    let _ = dom.borrow_mut().append_child(body, div2);

    let mut rt = JsRuntime::new();
    rt.bind_dom(dom.clone()).expect("bind_dom");
    let res = rt
        .eval(
            r#"
        const cards = document.querySelectorAll('.card');
        cards[1].classList.add('highlighted');
        const hasHi = cards[1].classList.contains('highlighted');
        cards[0].classList.toggle('active');
        const stillActive = cards[0].classList.contains('active');
        const isCard = cards[1].matches('div.card');
        const params = new URLSearchParams('?q=rust&page=2');
        history.pushState({ p: 2 }, '', '/search');
        const ev = new CustomEvent('ready', { detail: 42 });
        [cards.length, hasHi, stillActive, isCard, params.get('q'), typeof fetch, ev.detail].join('|')
        "#,
        )
        .expect("WebAPI script should evaluate cleanly");
    assert_eq!(res, "2|true|false|true|rust|function|42");
    assert!(rt.has_mutated());
}
