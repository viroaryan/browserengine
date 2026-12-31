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
        // about:blank has an opaque origin, so only a state (no new path) can be pushed.
        history.pushState({ p: 2 }, '');
        const ev = new CustomEvent('ready', { detail: 42 });
        [cards.length, hasHi, stillActive, isCard, params.get('q'), typeof fetch, ev.detail].join('|')
        "#,
        )
        .expect("WebAPI script should evaluate cleanly");
    assert_eq!(res, "2|true|false|true|rust|function|42");
    assert!(rt.has_mutated());
}

#[test]
fn streams_response_body_and_crypto_typed_arrays() {
    let mut rt = JsRuntime::new();
    let ok = rt
        .eval(
            r#"
        globalThis.__streamOut = '';
        (async function () {
            const resp = new Response('hello streams');
            const [s1, s2] = resp.body.tee();
            const r1 = s1.pipeThrough(new TextDecoderStream()).getReader();
            let text1 = '';
            while (true) {
                const { value, done } = await r1.read();
                if (done) break;
                text1 += value;
            }
            let text2 = '';
            for await (const chunk of s2.pipeThrough(new TextDecoderStream())) {
                text2 += chunk;
            }
            const u32 = new Uint32Array(4);
            crypto.getRandomValues(u32);
            const nonZero = u32.some(v => v !== 0);
            const uuid = crypto.randomUUID();
            const nullBody = new Response(null).body;
            let floatErr = false;
            try { crypto.getRandomValues(new Float32Array(2)); } catch (e) { floatErr = e instanceof TypeError; }
            globalThis.__streamOut = [text1, text2, nonZero, uuid.length === 36 && uuid[14] === '4', nullBody === null, floatErr].join('|');
        })();
        'scheduled'
        "#,
        )
        .expect("streams script");
    assert_eq!(ok, "scheduled");
    rt.flush_microtasks();
    let out = rt.eval("globalThis.__streamOut").expect("out");
    assert_eq!(out, "hello streams|hello streams|true|true|true|true");
}
