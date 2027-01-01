//! fetch() and XMLHttpRequest on `data:` URLs, as sites use them to turn a base64
//! picture or font into a Blob (`fetch(dataUrl).then(r => r.blob())`), to load an inline
//! WebAssembly module, or to read an inline JSON config. Both failed with
//! "unsupported URL scheme".
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn runtime() -> JsRuntime {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html("<html><body></body></html>")))).unwrap();
    rt
}

#[test]
fn fetch_reads_text_base64_and_binary_data_urls() {
    let mut rt = runtime();
    rt.eval(
        r#"
        globalThis.out = [];
        fetch('data:text/plain,hello%20world').then(function (r) {
          out.push(r.status + ' ' + r.ok + ' ' + r.headers.get('content-type'));
          return r.text();
        }).then(function (t) { out.push('text ' + t); });
        fetch('data:application/json;base64,eyJuIjogM30=').then(function (r) { return r.json(); })
          .then(function (j) { out.push('json ' + j.n); });
        // A 1x1 PNG's first bytes, as a Blob.
        fetch('data:image/png;base64,iVBORw0KGgo=').then(function (r) { return r.blob(); })
          .then(function (b) { out.push('blob ' + b.type + ' ' + b.size); return b.arrayBuffer(); })
          .then(function (ab) { out.push('bytes ' + Array.from(new Uint8Array(ab)).slice(0, 4).join('.')); });
        fetch('data:,').then(function (r) { out.push('empty ' + r.headers.get('content-type')); });
        fetch('data:nocomma').then(function () { out.push('bad ok?'); }, function (e) { out.push('bad ' + e.name); });
        fetch('data:text/plain,x', { method: 'POST', body: 'y' }).then(function () { out.push('post ok?'); }, function (e) { out.push('post ' + e.name); });
        "#,
    )
    .unwrap();
    for _ in 0..10 {
        rt.step_timers(10);
    }
    let got = rt.eval("out.sort().join('|')").unwrap();
    assert_eq!(
        got,
        "200 true text/plain|bad TypeError|blob image/png 8|bytes 137.80.78.71|empty text/plain;charset=US-ASCII|json 3|post TypeError|text hello world"
    );
}

#[test]
fn xhr_reads_data_urls_async_and_sync() {
    let mut rt = runtime();
    rt.eval(
        r#"
        globalThis.out = [];
        var x = new XMLHttpRequest();
        x.open('GET', 'data:application/json,{"ok":true}');
        x.responseType = 'json';
        x.onload = function () { out.push('async ' + x.status + ' ' + x.response.ok); };
        x.send();
        var s = new XMLHttpRequest();
        s.open('GET', 'data:text/plain;base64,aGk=', false);
        s.send();
        out.push('sync ' + s.status + ' ' + s.responseText);
        "#,
    )
    .unwrap();
    for _ in 0..10 {
        rt.step_timers(10);
    }
    assert_eq!(rt.eval("out.join('|')").unwrap(), "sync 200 hi|async 200 true");
}
