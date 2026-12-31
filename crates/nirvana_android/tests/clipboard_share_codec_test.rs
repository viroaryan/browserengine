//! Clipboard writes, Web Share, TextDecoder encodings and XHR overrideMimeType.
//! Before: navigator.clipboard.writeText said it worked and copied nothing (so pages
//! showed "Copied!" falsely), execCommand('copy') did nothing, navigator.share always
//! failed, TextDecoder read every encoding as UTF-8, and overrideMimeType was empty.

use std::io::{Read, Write};

use nirvana_engine::engine::NirvanaEngine;

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<button id=b style="display:block;width:100px;height:40px">copy</button>
<p id=p>Hello world</p><input id=i value="abcdef">
<script>
var log = [];
b.onclick = function () {
  var mode = window.mode;
  if (mode === 'api') navigator.clipboard.writeText('from api').then(function () { log.push('ok'); }, function (e) { log.push(e.name); });
  if (mode === 'cmd') { var r = document.createRange(); r.selectNodeContents(p); getSelection().removeAllRanges(); getSelection().addRange(r); log.push(document.execCommand('copy')); }
  if (mode === 'event') { document.addEventListener('copy', function (e) { e.clipboardData.setData('text/plain', 'custom'); e.preventDefault(); }, { once: true }); log.push(document.execCommand('copy')); }
  if (mode === 'share') navigator.share({ title: 'T', text: 'Look', url: 'https://example.com/x?a=1' }).then(function () { log.push('shared'); }, function (e) { log.push(e.name); });
};
</script>"#;

fn tap(e: &mut NirvanaEngine, mode: &str) {
    js(e, &format!("window.mode = '{mode}'; log = []; 1"));
    e.handle_click(50.0, 20.0);
    for _ in 0..3 {
        e.step_timers(16);
    }
}

#[test]
fn clipboard_writes_reach_the_app_only_after_a_tap() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    e.render();
    // No tap: refused, nothing copied.
    js(&mut e, "navigator.clipboard.writeText('sneaky').then(function () { log.push('ok'); }, function (e) { log.push(e.name); }); 1");
    e.step_timers(16);
    assert_eq!(js(&mut e, "log.join()"), "NotAllowedError");
    assert_eq!(e.take_clipboard_write(), None);

    tap(&mut e, "api");
    assert_eq!(js(&mut e, "log.join()"), "ok");
    assert_eq!(e.take_clipboard_write().as_deref(), Some("from api"));

    tap(&mut e, "cmd");
    assert_eq!(js(&mut e, "log.join()"), "true");
    assert_eq!(e.take_clipboard_write().as_deref(), Some("Hello world"), "execCommand('copy') copies the selection");

    tap(&mut e, "event");
    assert_eq!(e.take_clipboard_write().as_deref(), Some("custom"), "a copy handler can set the data");
    assert_eq!(js(&mut e, "navigator.clipboard.readText().catch(function (e) { log.push(e.name); }); document.queryCommandSupported('copy')"), "true");
}

#[test]
fn share_opens_the_app_sheet_after_a_tap() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    e.render();
    assert_eq!(js(&mut e, "navigator.canShare({ url: 'https://a.example/' }) + ',' + navigator.canShare({}) + ',' + navigator.canShare({ url: 'ftp://x/' })"), "true,false,false");
    tap(&mut e, "share");
    assert_eq!(js(&mut e, "log.join()"), "shared");
    assert_eq!(e.take_share_request().as_deref(), Some(r#"{"title":"T","text":"Look","url":"https://example.com/x?a=1"}"#));
    js(&mut e, "navigator.share({ text: 'no tap' }).catch(function (e) { log.push(e.name); }); 1");
    e.step_timers(16);
    assert!(js(&mut e, "log.join()").ends_with("NotAllowedError"), "a second share needs another tap");
    assert_eq!(e.take_share_request(), None);
}

#[test]
fn text_decoder_decodes_the_encoding_it_names() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html("<p>x</p>", None);
    assert_eq!(js(&mut e, "new TextDecoder('latin1').encoding + '|' + new TextDecoder('latin1').decode(new Uint8Array([0x80, 0xe9]))"), "windows-1252|€é");
    assert_eq!(js(&mut e, "new TextDecoder('utf-16be').decode(new Uint8Array([0, 0x41, 0xd8, 0x3d, 0xde, 0x00]))"), "A😀");
    assert_eq!(js(&mut e, "try { new TextDecoder('nope'); 'no' } catch (e) { e.name }"), "RangeError");
    assert_eq!(js(&mut e, "try { new TextDecoder('utf-8', { fatal: true }).decode(new Uint8Array([0xff])); 'no' } catch (e) { e.name }"), "TypeError");
    // A character split across stream chunks survives.
    assert_eq!(js(&mut e, "var d = new TextDecoder(); d.decode(new Uint8Array([0xe2, 0x82]), { stream: true }) + d.decode(new Uint8Array([0xac]))"), "€");
    assert_eq!(js(&mut e, "new TextDecoder().decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x41])).length + ',' + new TextDecoder('utf-8', { ignoreBOM: true }).decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x41])).length"), "1,2");
    assert_eq!(js(&mut e, "new TextDecoder('x-user-defined').decode(new Uint8Array([0x41, 0xff])).charCodeAt(1).toString(16)"), "f7ff");
}

/// Serves `body` with `ctype` at every path.
fn serve(body: Vec<u8>, ctype: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
        }
    });
    port
}

#[test]
fn xhr_decodes_the_response_charset_and_honours_override_mime_type() {
    let port = serve(vec![b'c', b'a', b'f', 0xe9], "text/plain; charset=windows-1252");
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html("<p>x</p>", Some(&format!("http://127.0.0.1:{port}/")));
    let url = format!("http://127.0.0.1:{port}/t");
    assert_eq!(js(&mut e, &format!("var x = new XMLHttpRequest(); x.open('GET', '{url}', false); x.send(); x.responseText")), "café");
    let codes = js(&mut e, &format!("var y = new XMLHttpRequest(); y.open('GET', '{url}', false); y.overrideMimeType('text/plain; charset=x-user-defined'); y.send(); Array.from(y.responseText).map(function (c) {{ return c.charCodeAt(0) & 0xff; }}).join()"));
    assert_eq!(codes, "99,97,102,233", "x-user-defined gives the raw bytes");
    assert_eq!(js(&mut e, "try { y.overrideMimeType('text/xml'); 'no' } catch (e) { e.name }"), "InvalidStateError");
}
