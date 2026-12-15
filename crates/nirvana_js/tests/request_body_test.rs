//! Request bodies reach the network byte for byte: binary data, Blobs and
//! `multipart/form-data` forms.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_js::{JsRuntime, StorageBackend};

fn runtime() -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://body.example",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://body.example/app",
    )
}

/// Runs `code`, which leaves a promise in `globalThis.p`, and returns what it settles to.
fn settle(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(&format!("globalThis.out = '(pending)'; globalThis.p = ({code}); p.then((v) => {{ out = String(v); }}, (e) => {{ out = 'error ' + e; }});"))
        .expect("eval");
    rt.eval("out").expect("out")
}

#[test]
fn a_blob_keeps_every_byte() {
    let mut rt = runtime();
    let got = settle(
        &mut rt,
        "new Blob([new Uint8Array([0, 255, 128]), 'é']).arrayBuffer().then((b) => Array.from(new Uint8Array(b)).join(','))",
    );
    assert_eq!(got, "0,255,128,195,169");
    assert_eq!(rt.eval("new Blob([new Uint8Array([1, 2]), 'ab']).size").expect("size"), "4");
    assert_eq!(rt.eval("new File(['x'], 'a.txt').name + ' ' + (new File(['x'], 'a.txt') instanceof Blob)").expect("file"), "a.txt true");
}

#[test]
fn a_form_is_sent_as_multipart_form_data() {
    let mut rt = runtime();
    rt.eval(
        "globalThis.fd = new FormData(); fd.append('name', 'Nirvana');\n\
         fd.append('file', new Blob([new Uint8Array([0, 255])], { type: 'application/x-bin' }), 'x.bin');\n\
         globalThis.req = new Request('https://body.example/up', { method: 'POST', body: fd });",
    )
    .expect("eval");
    let ctype = rt.eval("req.headers.get('content-type')").expect("ctype");
    let boundary = ctype.strip_prefix("multipart/form-data; boundary=").expect("multipart content type").to_string();
    let body = settle(&mut rt, "req.arrayBuffer().then((b) => Array.from(new Uint8Array(b), (c) => c < 32 || c > 126 ? '<' + c + '>' : String.fromCharCode(c)).join(''))");
    assert_eq!(
        body,
        format!(
            "--{b}<13><10>Content-Disposition: form-data; name=\"name\"<13><10><13><10>Nirvana<13><10>\
             --{b}<13><10>Content-Disposition: form-data; name=\"file\"; filename=\"x.bin\"<13><10>Content-Type: application/x-bin<13><10><13><10><0><255><13><10>\
             --{b}--<13><10>",
            b = boundary
        )
    );
}

#[test]
fn typed_array_bodies_stay_binary() {
    let mut rt = runtime();
    let got = settle(
        &mut rt,
        "new Request('https://body.example/', { method: 'POST', body: new Uint16Array([0xffff]) }).arrayBuffer().then((b) => Array.from(new Uint8Array(b)).join(','))",
    );
    assert_eq!(got, "255,255");
}
