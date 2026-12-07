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
