use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn runtime_with(html: &str, url: &str) -> JsRuntime {
    let mut rt = JsRuntime::new();
    rt.set_url(url);
    rt.bind_dom(Rc::new(RefCell::new(parse_html(html)))).unwrap();
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn insert_adjacent_html_and_child_node_mixins() {
    let mut rt = runtime_with(
        "<html><body><div id=a><p id=p>mid</p></div></body></html>",
        "https://example.com/",
    );
    let out = eval(
        &mut rt,
        r#"
        var a = document.getElementById('a');
        var p = document.getElementById('p');
        p.insertAdjacentHTML('beforebegin', '<span>b</span>');
        p.insertAdjacentHTML('afterend', '<i>e</i>');
        a.prepend('start ');
        a.append(document.createElement('hr'), 'end');
        p.before('x');
        [a.childNodes.length, a.firstElementChild.tagName, a.lastElementChild.tagName,
         p.previousElementSibling.tagName, p.nextElementSibling.tagName, a.childElementCount].join(',')
        "#,
    );
    assert_eq!(out, "7,SPAN,HR,SPAN,I,4");
}

#[test]
fn wrappers_have_constructor_prototypes() {
    let mut rt = runtime_with("<html><body><a id=l href='/x?q=1'>x</a><video id=v></video></body></html>", "https://example.com/dir/");
    let out = eval(
        &mut rt,
        r#"
        var l = document.getElementById('l');
        var v = document.getElementById('v');
        [l instanceof HTMLAnchorElement, l instanceof HTMLElement, l instanceof Element, l instanceof Node,
         v instanceof HTMLMediaElement, typeof v.play, document.body.firstChild instanceof HTMLElement,
         document.createTextNode('t') instanceof Text, l.pathname, l.search].join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,true,true,function,true,true,/x,?q=1");
}

#[test]
fn polyfills_on_prototypes_reach_existing_nodes() {
    let mut rt = runtime_with("<html><body><div id=a></div></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        HTMLElement.prototype.hello = function () { return 'hi ' + this.id; };
        document.getElementById('a').hello()
        "#,
    );
    assert_eq!(out, "hi a");
}

#[test]
fn native_dom_methods_live_on_prototypes_and_can_be_wrapped() {
    // GitHub's popover polyfill does `let n = Element.prototype.querySelector;` and
    // redefines it to call `n`: the native methods must be reachable on the prototypes.
    let mut rt = runtime_with("<html><body><div id=a class=k><p>t</p></div></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var a = document.getElementById('a');
        var seen = 0;
        [Document.prototype, Element.prototype, DocumentFragment.prototype].forEach(function (P) {
            ['querySelector', 'querySelectorAll'].forEach(function (m) {
                var n = P[m];
                Object.defineProperty(P, m, { value: function (s) { seen++; return n.call(this, s); }, configurable: true, writable: true });
            });
        });
        var n2 = Element.prototype.closest;
        Object.defineProperty(Element.prototype, 'closest', { value: function (s) { seen++; return n2.call(this, s); }, configurable: true, writable: true });
        [typeof Element.prototype.matches, Object.prototype.hasOwnProperty.call(a, 'querySelector'),
         a.querySelector('p').tagName, document.querySelectorAll('div').length,
         a.querySelector('p').closest('.k').id, seen,
         document.createTextNode('x').nodeValue, a.nodeValue, typeof Node.prototype.appendChild].join(',')
        "#,
    );
    assert_eq!(out, "function,false,P,1,a,4,x,,function");
}

#[test]
fn dispatch_event_captures_and_bubbles() {
    let mut rt = runtime_with(
        "<html><body><div id=outer><button id=b>go</button></div></body></html>",
        "https://example.com/",
    );
    let out = eval(
        &mut rt,
        r#"
        var log = [];
        var outer = document.getElementById('outer');
        var b = document.getElementById('b');
        document.addEventListener('ping', function (e) { log.push('doc-capture'); }, true);
        outer.addEventListener('ping', function (e) { log.push('outer-bubble:' + (e.target === b)); });
        b.addEventListener('ping', function (e) { log.push('target:' + e.detail); });
        document.addEventListener('ping', function () { log.push('doc-bubble'); });
        var ok = b.dispatchEvent(new CustomEvent('ping', { bubbles: true, detail: 7 }));
        b.onclick = function () { log.push('onclick'); };
        b.click();
        log.join('|') + '|' + ok
        "#,
    );
    assert_eq!(
        out,
        "doc-capture|target:7|outer-bubble:true|doc-bubble|onclick|true"
    );
}

#[test]
fn plain_event_target_works_as_an_event_bus() {
    let mut rt = runtime_with("<html><body></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        class Bus extends EventTarget {}
        var bus = new Bus(), seen = [];
        bus.addEventListener('x', function (e) { seen.push(e.type); }, { once: true });
        bus.dispatchEvent(new Event('x'));
        bus.dispatchEvent(new Event('x'));
        seen.length
        "#,
    );
    assert_eq!(out, "1");
}

#[test]
fn document_extras_exist() {
    let mut rt = runtime_with("<html><body><input name=q></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        [document.visibilityState, document.hidden, document.getElementsByName('q').length,
         typeof document.fonts.ready.then, document.scrollingElement === document.documentElement,
         document.createEvent('MouseEvents') instanceof MouseEvent, typeof XMLHttpRequest,
         typeof fetch, document.body.getAttributeNames().length].join(',')
        "#,
    );
    assert_eq!(out, "visible,false,1,function,true,true,function,function,0");
}

#[test]
fn fetch_rejects_unsupported_schemes_and_filtered_urls() {
    let mut rt = runtime_with("<html><body></body></html>", "https://example.com/");
    rt.set_request_filter(Rc::new(|url: &nirvana_url::Url, _page: &str| {
        !url.as_str().contains("ads.")
    }));
    eval(
        &mut rt,
        r#"
        globalThis.r = [];
        fetch('ftp://example.com/x').catch(function (e) { r.push(e.name); });
        fetch('https://ads.example.net/t.js').catch(function (e) { r.push(String(e.message).indexOf('blocked') >= 0); });
        "#,
    );
    rt.flush_microtasks();
    assert_eq!(eval(&mut rt, "r.join(',')"), "TypeError,true");
}

/// Serves one canned HTTP response on a loopback port and returns the port.
fn one_shot_server(body: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Test: yes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

fn pump_until_idle(rt: &mut JsRuntime) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while rt.pending_network() > 0 && Instant::now() < deadline {
        rt.pump_network();
        std::thread::sleep(Duration::from_millis(10));
    }
    rt.pump_network();
    rt.flush_microtasks();
}

#[test]
fn fetch_reads_a_real_response() {
    let port = one_shot_server(r#"{"name":"nirvana","n":3}"#);
    let mut rt = runtime_with("<html><body></body></html>", &format!("http://127.0.0.1:{port}/"));
    eval(
        &mut rt,
        &format!(
            r#"
            globalThis.out = 'pending';
            fetch('http://127.0.0.1:{port}/data.json')
              .then(function (r) {{ globalThis.hdr = r.headers.get('x-test') + ':' + r.status + ':' + r.ok; return r.json(); }})
              .then(function (j) {{ globalThis.out = j.name + j.n; }})
              .catch(function (e) {{ globalThis.out = 'err ' + e; }});
            "#
        ),
    );
    pump_until_idle(&mut rt);
    assert_eq!(eval(&mut rt, "out + ' ' + hdr"), "nirvana3 yes:200:true");
}

#[test]
fn xhr_reads_a_real_response() {
    let port = one_shot_server("hello xhr");
    let mut rt = runtime_with("<html><body></body></html>", &format!("http://127.0.0.1:{port}/"));
    eval(
        &mut rt,
        r#"
        globalThis.states = [];
        var x = new XMLHttpRequest();
        x.onreadystatechange = function () { states.push(x.readyState); };
        x.onload = function () { globalThis.text = x.status + ' ' + x.responseText; };
        x.open('GET', '/greeting');
        x.send();
        "#,
    );
    pump_until_idle(&mut rt);
    assert_eq!(eval(&mut rt, "text + ' ' + states.join('')"), "200 hello xhr 1234");
}

#[test]
fn element_specific_properties_stay_on_their_elements() {
    let mut rt = runtime_with(
        "<html><body><div id=d></div><select id=s><option>a</option><option selected>b</option></select></body></html>",
        "https://example.com/",
    );
    let out = eval(
        &mut rt,
        r#"
        var d = document.getElementById('d'), s = document.getElementById('s');
        [typeof d.options, typeof d.submit, d.width, s.options.length, s.selectedIndex,
         'substr' in String.prototype, typeof DOMTokenList].join(',')
        "#,
    );
    assert_eq!(out, "undefined,undefined,,2,1,true,function");
}

#[test]
fn create_html_document_is_detached_from_the_page() {
    let mut rt = runtime_with("<html><body><header id=h>x</header></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var d = document.implementation.createHTMLDocument('');
        d.body.innerHTML = '<form></form><form></form>';
        var p = new DOMParser().parseFromString('<p id=q>hi</p>', 'text/html');
        [d.body.childNodes.length, !!document.getElementById('h').parentNode,
         document.body.childNodes.length, p.getElementById('q').textContent].join(',')
        "#,
    );
    assert_eq!(out, "2,true,1,hi");
}

#[test]
fn canvas_2d_records_commands_for_the_engine() {
    let mut rt = runtime_with("<html><body><canvas id=c width=50 height=40></canvas></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var c = document.getElementById('c'), x = c.getContext('2d');
        x.fillStyle = 'red'; x.translate(5, 5); x.fillRect(0, 0, 10, 10);
        x.beginPath(); x.arc(20, 20, 5, 0, Math.PI * 2); x.stroke();
        var w = x.measureText('abc').width;
        var dump = __nirvanaCanvasFlush();
        [typeof x, x instanceof CanvasRenderingContext2D, c.getContext('webgl'), c.width,
         c.getAttribute('data-nirvana-canvas'), w > 5, dump.split('\n')[0],
         dump.indexOf('M,5,5;L,15,5') > 0, __nirvanaCanvasFlush() === ''].join('|')
        "#,
    );
    assert_eq!(out, "object|true||50|nirvana-canvas:1|true|#canvas nirvana-canvas:1 50 40|true|true");
}

#[test]
fn offset_parent_and_parent_element_chains_end() {
    let mut rt = runtime_with(
        "<html><body><div id=a style='position:relative'><span id=s>x</span></div></body></html>",
        "https://example.com/",
    );
    let out = eval(
        &mut rt,
        r#"
        var s = document.getElementById('s'), n = s, hops = 0;
        while (n && hops < 20) { n = n.offsetParent; hops++; }
        var e = s, up = 0;
        while (e && up < 20) { e = e.parentElement; up++; }
        [hops < 20, up, document.body.offsetParent, document.documentElement.parentElement,
         document.createElement('i').offsetParent].join(',')
        "#,
    );
    assert_eq!(out, "true,4,,,");
}

#[test]
fn document_type_and_processing_instruction_webidl() {
    let mut rt = runtime_with("<!DOCTYPE html><html><body></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var dt = document.doctype;
        var dt2 = document.implementation.createDocumentType('svg', '-//W3C//DTD SVG 1.1//EN', 'http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd');
        var pi = document.createProcessingInstruction('xml-stylesheet', 'href="x.css"');
        var xmlDoc = new DOMParser().parseFromString('<svg viewBox="0 0 10 10"><circle id="c"/></svg>', 'image/svg+xml');
        [
            typeof DocumentType,
            dt instanceof DocumentType,
            dt instanceof Node,
            dt.nodeType,
            dt.name,
            document.implementation instanceof DOMImplementation,
            dt2 instanceof DocumentType,
            dt2.name + '|' + dt2.publicId,
            pi instanceof ProcessingInstruction,
            pi instanceof Node,
            pi.nodeType + ':' + pi.target + ':' + pi.data,
            xmlDoc.documentElement.tagName.toLowerCase(),
            !!xmlDoc.getElementById('c')
        ].join(',')
        "#,
    );
    assert_eq!(
        out,
        "function,true,true,10,html,true,true,svg|-//W3C//DTD SVG 1.1//EN,true,true,7:xml-stylesheet:href=\"x.css\",svg,true"
    );
}

#[test]
fn custom_elements_define_and_lifecycle_wire_dom_tree() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><x-widget id=pre attr='1'></x-widget></body></html>",
    )));
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(dom.clone()).unwrap();

    assert!(!dom.borrow().is_custom_element_defined("x-widget"));

    let out = eval(
        &mut rt,
        r#"
        var log = [];
        class XWidget extends HTMLElement {
            static get observedAttributes() { return ['attr', 'data-x']; }
            constructor() { super(); log.push('ctor'); }
            connectedCallback() { log.push('conn:' + this.id); }
            disconnectedCallback() { log.push('disc:' + this.id); }
            attributeChangedCallback(name, oldV, newV) { log.push('attr:' + name + '=' + oldV + '->' + newV); }
        }
        customElements.define('x-widget', XWidget);
        var dyn = document.createElement('x-widget');
        dyn.id = 'dyn';
        document.body.appendChild(dyn);
        dyn.setAttribute('data-x', '42');
        dyn.remove();
        [log.join('|'), dyn instanceof XWidget, dyn instanceof HTMLElement].join(';')
        "#,
    );
    assert!(dom.borrow().is_custom_element_defined("x-widget"));
    assert_eq!(
        out,
        "ctor|attr:attr=null->1|conn:pre|ctor|conn:dyn|attr:data-x=null->42|disc:dyn;true;true"
    );
}

#[test]
fn shadow_root_and_deduplicated_adopted_stylesheets() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><head></head><body><x-card id=c1></x-card><x-card id=c2></x-card></body></html>",
    )));
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(dom.clone()).unwrap();

    let out = eval(
        &mut rt,
        r#"
        var c1 = document.getElementById('c1');
        var c2 = document.getElementById('c2');
        var sr1 = c1.attachShadow({ mode: 'open' });
        var sr2 = c2.attachShadow({ mode: 'open' });
        var sheet = new CSSStyleSheet();
        sheet.replaceSync(':host { display: block; } :host(.hi, [active]) { color: red; }');
        sr1.adoptedStyleSheets = [sheet];
        sr2.adoptedStyleSheets = [sheet];
        var styles = document.head.querySelectorAll('style[data-nirvana-adopted]');
        [
            sr1 instanceof ShadowRoot,
            sr1.host === c1,
            c1.host === undefined,
            sr1.getRootNode() === sr1,
            c1.getRootNode() === document,
            styles.length,
            styles[0].textContent.indexOf('x-card { display: block; }') >= 0,
            styles[0].textContent.indexOf('x-card:is(.hi, [active])') >= 0
        ].join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,true,true,1,true,true");
    let tree = dom.borrow();
    let shadow_count = tree.nodes().filter(|&id| tree.is_shadow_host(id)).count();
    assert_eq!(shadow_count, 2);
}

#[test]
fn webcomponents_loader_feature_checks_and_template_clone() {
    let mut rt = runtime_with("<html><body></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var u1 = new URL('b', 'http://a');
        var u2 = new URL('http://a/');
        u2.pathname = 'c%20d';
        var tpl = document.createElement('template');
        tpl.innerHTML = '<div><template><span>nested</span></template></div>';
        var clone = tpl.cloneNode(true);
        var nested = clone.content.firstChild.firstChild;
        var link = document.createElement('link');
        [
            u1.href,
            u2.href,
            typeof NodeList.prototype.forEach,
            'content' in tpl,
            !!(nested && nested.content && nested.content.firstChild && nested.content.firstChild.textContent === 'nested'),
            link.relList.supports('modulepreload'),
            document.createElement('template').content.nodeType
        ].join(',')
        "#,
    );
    assert_eq!(out, "http://a/b,http://a/c%20d,function,true,true,true,11");
}

#[test]
fn botguard_web_apis_and_detached_query_isolation() {
    let mut rt = runtime_with(
        "<html><body><div id='live' class='item'>ok</div></body></html>",
        "https://www.youtube.com/watch?v=1",
    );
    let out = eval(
        &mut rt,
        r#"
        var frag = document.createDocumentFragment();
        var hidden = document.createElement('div');
        hidden.className = 'item';
        frag.appendChild(hidden);
        var enc = btoa('hello!');
        var dec = atob(enc);
        var tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
        [
            document.querySelectorAll('.item').length,
            enc + ':' + dec,
            escape('a b+c') + ':' + unescape('a%20b+c'),
            typeof tz === 'string' && tz.length > 0,
            typeof screen.colorDepth === 'number' && screen.colorDepth >= 24,
            typeof crypto.subtle.digest === 'function'
        ].join(',')
        "#,
    );
    assert_eq!(out, "1,aGVsbG8h:hello!,a%20b+c:a b+c,true,true,true");
}

#[test]
fn tree_walker_honours_current_node_and_live_mutation() {
    // lit-html walks a template's content by reassigning `currentNode` on a document walker.
    let mut rt = runtime_with("<html><body><p>x</p></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var t = document.createElement('template');
        t.innerHTML = '<b a="1"><!--m--></b><i>y</i>';
        var w = document.createTreeWalker(document, 129);
        w.currentNode = t.content;
        var seen = [], n;
        while ((n = w.nextNode())) {
            seen.push(n.nodeName);
            if (n.nodeType === 8) n.parentNode.insertBefore(document.createElement('u'), n.nextSibling);
        }
        var r = document.createTreeWalker(document.body, 1, { acceptNode: function (n) { return n.tagName === 'P' ? 2 : 1; } });
        var first = r.nextNode();
        var it = document.createNodeIterator(document.body, 1);
        [seen.join(','), first === null, it.nextNode() === document.body].join('|')
        "#,
    );
    assert_eq!(out, "B,#comment,U,I|true|true");
}

#[test]
fn style_in_operator_and_animate_api() {
    let mut rt = runtime_with("<html><body><div id=d></div></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var d = document.getElementById('d');
        var a = d.animate([{ opacity: 0 }, { opacity: 0.5 }], { duration: 10, fill: 'forwards' });
        window.done = 'no';
        a.finished.then(function () { window.done = d.style.opacity; });
        ['transform' in d.style, 'backgroundColor' in d.style, 'notAProp' in d.style, typeof a.cancel].join(',')
        "#,
    );
    assert_eq!(out, "true,true,false,function");
    rt.step_timers(50);
    assert_eq!(eval(&mut rt, "window.done"), "0.5");
}

#[test]
fn timers_fire_in_due_order_within_one_step() {
    let mut rt = runtime_with("<html><body></body></html>", "https://example.com/");
    eval(
        &mut rt,
        r#"
        window.order = [];
        setTimeout(function () { order.push('30'); }, 30);
        setTimeout(function () { order.push('10'); setTimeout(function () { order.push('10+5'); }, 5); }, 10);
        setTimeout(function () { order.push('20'); }, 20);
        "#,
    );
    rt.step_timers(50);
    assert_eq!(eval(&mut rt, "order.join(',')"), "10,10+5,20,30");
}

#[test]
fn shadow_children_and_slots_compose_for_rendering() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><x-h id=h><span slot=a>A</span><em>D</em></x-h></body></html>",
    )));
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(dom.clone()).unwrap();
    let out = eval(
        &mut rt,
        r#"
        var h = document.getElementById('h');
        var sr = h.attachShadow({ mode: 'open' });
        sr.innerHTML = '<div id=in><slot name=a></slot><slot></slot></div>';
        [sr.childNodes.length, h.childNodes.length, sr.firstChild.parentNode === sr].join(',')
        "#,
    );
    assert_eq!(out, "1,2,true");
    let tree = dom.borrow();
    let host = tree.nodes().find(|&id| tree.get_attribute(id, "id") == Some("h")).unwrap();
    let composed = tree.composed_children(host);
    assert_eq!(composed.len(), 1);
    assert_eq!(tree.get_attribute(composed[0], "id"), Some("in"));
}

#[test]
fn shadow_dom_siblings_inner_html_slots_and_declarative_shadow_work() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body>\
         <x-imp id=imp><span id=l1 slot=s>L1</span><b id=l2>L2</b></x-imp>\
         <x-decl id=dec><template shadowrootmode=\"open\"><div id=ds><slot name=t></slot></div></template><i id=dl slot=t>DL</i></x-decl>\
         </body></html>",
    )));
    dom.borrow_mut().promote_declarative_shadow_roots();

    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(dom.clone()).unwrap();
    let out = eval(
        &mut rt,
        r#"
        var imp = document.getElementById('imp');
        var sr = imp.attachShadow({ mode: 'open' });
        sr.innerHTML = '<div id=sh><slot name=s></slot></div><p id=sh2></p>';
        var l1 = document.getElementById('l1');
        var l2 = document.getElementById('l2');
        var slotEl = sr.querySelector('slot');
        var slotChanged = 0;
        slotEl.addEventListener('slotchange', function () { slotChanged++; });
        var l3 = document.createElement('u');
        l3.setAttribute('slot', 's');
        imp.appendChild(l3);

        var dec = document.getElementById('dec');
        var dsr = dec.shadowRoot;
        var dl = document.getElementById('dl');
        // Light siblings & innerHTML must exclude shadow nodes, and declarative shadowRoot must hydrate.
        [
          l2.nextSibling === l3,
          l1.previousSibling === null,
          imp.innerHTML.indexOf('id="sh"') === -1,
          slotEl.assignedElements().length,
          dl.assignedSlot === dsr.querySelector('slot'),
          dec.children.length,
          dsr !== null && dsr.firstChild.id === 'ds'
        ].join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,2,true,1,true");
    rt.step_timers(10);
    assert_eq!(eval(&mut rt, "slotChanged"), "1");
}

#[test]
fn live_nodelist_and_html_collection_reflect_mutations() {
    let mut rt = runtime_with("<html><body><div id='src'></div></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var src = document.getElementById('src');
        src.innerHTML = '<br><span>A</span><p class="hi">B</p>';
        var kids = src.childNodes;
        var elems = src.children;
        var byTag = document.getElementsByTagName('p');
        var byCls = document.getElementsByClassName('hi');
        src.removeChild(kids[0]);
        var frag = document.createDocumentFragment();
        var moved = 0;
        while (kids.length) {
            frag.appendChild(kids[0]);
            moved++;
        }
        var afterDrain = kids.length;
        var afterDrainElems = elems.length;
        document.body.appendChild(frag);
        [
            src.childNodes === kids,
            src.children === elems,
            kids instanceof NodeList,
            elems instanceof HTMLCollection,
            !Array.isArray(kids),
            moved,
            afterDrain,
            afterDrainElems,
            byTag.length,
            byCls.length,
            Array.prototype.slice.call(document.body.children).length
        ].join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,true,true,2,0,0,1,1,3");
}

#[test]
fn iframe_content_document_performance_mark_and_virtual_perf_clock() {
    let mut rt = runtime_with("<html><body></body></html>", "https://example.com/");
    let out = eval(
        &mut rt,
        r#"
        var f = document.createElement('iframe');
        document.body.appendChild(f);
        f.contentDocument.open();
        f.contentDocument.write('<p id="x">ok</p>');
        f.contentDocument.close();
        var pm = new PerformanceMark('m1', { detail: { a: 1 } });
        var mk = performance.mark('m2');
        var t0 = performance.now();
        globalThis.__rafTs = [];
        requestAnimationFrame(function (ts) { __rafTs.push(ts); });
        [
            'srcdoc' in f,
            f.contentDocument.getElementById('x').textContent,
            f.contentWindow.document === f.contentDocument,
            pm instanceof PerformanceEntry,
            pm.entryType,
            mk instanceof PerformanceMark,
            typeof t0
        ].join(',')
        "#,
    );
    assert_eq!(out, "true,ok,true,true,mark,true,number");
    rt.step_timers(25);
    let ts_ok = eval(&mut rt, "__rafTs.length === 1 && __rafTs[0] >= 16");
    assert_eq!(ts_ok, "true");
}

#[test]
fn response_body_lazy_stream_slot_cycle_guard_and_media_capabilities() {
    let mut rt = runtime_with(
        r#"<html><body><div id="host"><slot id="s1"></slot></div><video id="v" src="https://cdn.example/v.mp4"></video></body></html>"#,
        "https://example.com/",
    );
    let out = eval(
        &mut rt,
        r#"
        // 1. Reading Response.body must not eagerly mark bodyUsed=true before consumption
        var r = new Response('{"ok":42}', { status: 200, headers: { 'content-type': 'application/json' } });
        var hasBody = !!r.body;
        var usedBefore = r.bodyUsed;
        var cloned = r.clone();
        var clonedUsed = cloned.bodyUsed;

        // 2. Light-DOM <slot> inside an element with __shadowRootObj must not recurse infinitely
        var host = document.getElementById('host');
        host.__shadowRootObj = { nodeType: 11, host: host };
        var s1 = document.getElementById('s1');
        var assignedLen = s1.assignedNodes().length;

        // 3. Expanded video codec / HLS / DASH / ManagedMediaSource / mediaCapabilities / play() hook
        var v = document.getElementById('v');
        var canHevc = v.canPlayType('video/mp4; codecs="hvc1.1.6.L93.B0"');
        var canAv1 = v.canPlayType('video/mp4; codecs="av01.0.04M.08"');
        var canHls = v.canPlayType('application/vnd.apple.mpegurl');
        var canDash = v.canPlayType('application/dash+xml');
        var hasManagedMs = typeof ManagedMediaSource === 'function';
        var hasMc = !!(navigator.mediaCapabilities && typeof navigator.mediaCapabilities.decodingInfo === 'function');
        v.play();
        var played = JSON.parse(__nirvanaTakePlayedMedia() || '{}');
        [hasBody, usedBefore, clonedUsed, assignedLen, canHevc, canAv1, canHls, canDash, hasManagedMs, hasMc, played.url, played.tag].join(',')
        "#,
    );
    assert_eq!(
        out,
        "true,false,false,0,probably,probably,maybe,maybe,true,true,https://cdn.example/v.mp4,video"
    );
}
