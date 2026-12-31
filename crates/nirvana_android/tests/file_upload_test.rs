//! File upload: tapping an `<input type=file>` (or a tap's script calling its `click()`)
//! asks the app for a file chooser; the chosen files show up in `input.files`, `value`,
//! FileReader and FormData, fire `input`/`change`, and a multipart form sends their
//! bytes. Before, the tap did nothing, `files` was missing, and file fields were sent as
//! empty text.

use std::io::{Read, Write};
use std::sync::mpsc;

use nirvana_engine::engine::NirvanaEngine;

/// Serves one request and reports it as (request line, headers + body text).
fn one_request_server() -> (u16, mpsc::Receiver<(String, String)>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 4096];
            // Read until the headers end and Content-Length bytes of body arrived.
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&data).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if data.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&data).to_string();
            let line = text.lines().next().unwrap_or("").to_string();
            let page = "<html><body><p id=done>thanks</p></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = tx.send((line, text));
        }
    });
    (port, rx)
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err}")).trim_matches('"').to_string()
}

#[test]
fn chosen_files_reach_script_and_the_upload() {
    let (port, rx) = one_request_server();
    let mut e = NirvanaEngine::new(400, 300);
    let html = format!(
        r#"<html><body style="margin:0"><form id=f method=post enctype="multipart/form-data" action="http://127.0.0.1:{port}/up">
        <input name=title value="Trip"><input id=doc name=doc type=file multiple accept="image/*, .PDF" style="display:none">
        <button type=button id=pick style="display:block;width:200px;height:40px">Upload</button></form>
        <script>var log = []; var doc = document.getElementById('doc');
        document.getElementById('pick').addEventListener('click', function () {{ doc.click(); }});
        doc.addEventListener('change', function () {{ log.push('change:' + doc.files.length); }});
        doc.addEventListener('cancel', function () {{ log.push('cancel'); }});</script></body></html>"#
    );
    e.load_html(&html, Some("http://127.0.0.1/"));
    e.render();
    assert_eq!(js(&mut e, "[doc.files.length, doc.files instanceof FileList, doc.value === ''].join()"), "0,true,true");
    // A script click without a tap opens nothing.
    js(&mut e, "doc.click()");
    assert!(e.take_file_chooser().is_none(), "no tap, no chooser");
    // The tap on the button clicks the hidden input: the app is asked for a chooser.
    e.handle_click(50.0, 50.0);
    let req = e.take_file_chooser().expect("a chooser is asked for");
    assert_eq!(req, r#"{"accept":["image/*",".pdf"],"multiple":true,"capture":""}"#);
    e.add_chosen_file("/storage/emulated/0/Download/notes.txt", "text/plain", 1_700_000_000_000.0, b"hello upload".to_vec());
    e.add_chosen_file("photo.png", "IMAGE/PNG", 0.0, vec![0x89, b'P', b'N', b'G']);
    e.finish_file_choice(false);
    assert_eq!(
        js(&mut e, "var f = doc.files; [log.join(), f.length, f[0].name, f[0].size, f[0].type, f[0].lastModified, f[1].type, doc.value, f.item(1).name].join('|')"),
        "change:2|2|notes.txt|12|text/plain|1700000000000|image/png|C:\\fakepath\\notes.txt|photo.png"
    );
    js(&mut e, "var r = new FileReader(); r.onload = function () { log.push('read:' + r.result); }; r.readAsText(doc.files[0]);");
    e.step_timers(16);
    e.step_timers(16);
    assert!(js(&mut e, "log.join()").contains("read:hello upload"));
    assert_eq!(js(&mut e, "var fd = new FormData(document.getElementById('f')); fd.getAll('doc').map(function (x) { return x.name; }).join()"), "notes.txt,photo.png");
    // Submitting sends the file bytes in the multipart body.
    js(&mut e, "document.getElementById('f').submit()");
    let url = e.take_script_navigation().expect("submit navigates");
    e.navigate(&url).expect("post navigation");
    let (line, raw) = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("server got the upload");
    assert!(line.starts_with("POST /up "), "{line}");
    assert!(raw.contains("name=\"title\"\r\n\r\nTrip\r\n"), "{raw}");
    assert!(raw.contains("name=\"doc\"; filename=\"notes.txt\"\r\nContent-Type: text/plain\r\n\r\nhello upload\r\n"), "{raw}");
    assert!(raw.contains("filename=\"photo.png\"\r\nContent-Type: image/png\r\n\r\n\u{fffd}PNG"), "{raw}");
}

#[test]
fn cancel_value_and_a_direct_tap() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(
        r#"<html><body style="margin:0"><input id=one type=file style="display:block;width:300px;height:60px">
        <script>var log = []; var one = document.getElementById('one');
        one.addEventListener('cancel', function () { log.push('cancel'); });</script></body></html>"#,
        None,
    );
    e.render();
    e.handle_click(40.0, 30.0);
    assert_eq!(e.take_file_chooser().as_deref(), Some(r#"{"accept":[],"multiple":false,"capture":""}"#));
    e.finish_file_choice(true);
    assert_eq!(js(&mut e, "log.join() + '|' + one.files.length"), "cancel|0");
    e.handle_click(40.0, 30.0);
    e.take_file_chooser().unwrap();
    e.add_chosen_file("a.bin", "", 0.0, vec![1, 2, 3]);
    e.add_chosen_file("b.bin", "", 0.0, vec![4]);
    e.finish_file_choice(false);
    assert_eq!(js(&mut e, "one.files.length + ',' + one.files[0].name"), "1,a.bin", "a single-file input keeps the first");
    assert_eq!(js(&mut e, "try { one.value = 'x'; 'no' } catch (e) { e.name }"), "InvalidStateError");
    assert_eq!(js(&mut e, "one.value = ''; one.files.length"), "0");
}
