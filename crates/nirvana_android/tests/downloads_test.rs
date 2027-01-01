//! A response that is a file to save is offered for download and the page stays;
//! a video or audio address opens in a player page.

use nirvana_engine::document_viewer::{disposition_filename, download_offer, safe_file_name};
use nirvana_engine::engine::NirvanaEngine;
use nirvana_url::Url;
use std::io::{Read, Write};
use std::net::TcpListener;

/// A path, its response headers and its body.
type Page = (&'static str, Vec<(&'static str, &'static str)>, Vec<u8>);

fn serve(pages: Vec<Page>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let Some((_, headers, body)) = pages.iter().find(|(p, _, _)| *p == path) else {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                continue;
            };
            let mut head = String::from("HTTP/1.1 200 OK\r\n");
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    format!("http://{addr}")
}

#[test]
fn which_responses_are_downloads() {
    let url = Url::parse("https://example.com/files/report%202026.zip?x=1").unwrap();
    let zip = download_offer(&url, Some("application/zip"), None, Some(1234), b"PK\x03\x04").unwrap();
    assert_eq!(zip, r#"{"url":"https://example.com/files/report%202026.zip?x=1","filename":"report 2026.zip","mime":"application/zip","size":1234}"#);
    // An attachment is saved whatever its type, under the header's name.
    let page = Url::parse("https://example.com/export").unwrap();
    let csv = download_offer(&page, Some("text/csv"), Some("attachment; filename=\"sales.csv\""), None, b"a,b").unwrap();
    assert!(csv.contains(r#""filename":"sales.csv""#) && csv.contains(r#""size":-1"#), "{csv}");
    // Shown, not saved: pages, pictures, text, PDFs and sniffable binary.
    assert_eq!(download_offer(&page, Some("text/html"), None, None, b"<p>"), None);
    assert_eq!(download_offer(&page, Some("image/png"), None, None, b""), None);
    assert_eq!(download_offer(&page, Some("application/pdf"), Some("inline"), None, b"%PDF-1.7"), None);
    assert_eq!(download_offer(&page, Some("application/octet-stream"), None, None, b"%PDF-1.4"), None);
    assert!(download_offer(&page, Some("application/octet-stream"), None, None, b"\x00\x01\x02").is_some());
    assert!(download_offer(&page, Some("application/vnd.android.package-archive"), None, None, b"PK").is_some());
    // Only web addresses are downloaded.
    let file = Url::parse("file:///sdcard/a.zip").unwrap();
    assert_eq!(download_offer(&file, Some("application/zip"), None, None, b""), None);
}

#[test]
fn file_names_are_read_and_made_safe() {
    assert_eq!(disposition_filename("attachment; filename*=UTF-8''%E0%A4%A8%E0%A4%AE%E0%A4%B8%E0%A5%8D%E0%A4%A4%E0%A5%87.txt; filename=\"x.txt\"").as_deref(), Some("नमस्ते.txt"));
    assert_eq!(disposition_filename("attachment; filename=\"a \\\"b\\\".txt\"").as_deref(), Some("a \"b\".txt"));
    assert_eq!(disposition_filename("inline"), None);
    assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
    assert_eq!(safe_file_name("C:\\Users\\x\\evil?.exe"), "evil_.exe");
    assert_eq!(safe_file_name(".hidden"), "hidden");
}

#[test]
fn a_download_keeps_the_current_page() {
    let origin = serve(vec![
        ("/", vec![("Content-Type", "text/html")], b"<title>Shop</title><p>Hello".to_vec()),
        ("/app.apk", vec![("Content-Type", "application/vnd.android.package-archive")], b"PK\x03\x04data".to_vec()),
        ("/clip.mp4", vec![("Content-Type", "video/mp4")], b"\x00\x00\x00\x18ftypmp42".to_vec()),
    ]);
    let mut e = NirvanaEngine::new(400, 400);
    e.navigate(&format!("{origin}/")).unwrap();
    assert_eq!(e.take_download_offer(), None);
    e.navigate(&format!("{origin}/app.apk")).unwrap();
    let offer = e.take_download_offer().expect("the app file is offered for download");
    assert!(offer.contains(r#""filename":"app.apk""#) && offer.contains(r#""size":8"#), "{offer}");
    assert_eq!(e.evaluate_js("document.title").unwrap(), "Shop", "the page stays");
    assert_eq!(e.take_download_offer(), None, "offered once");

    e.navigate(&format!("{origin}/clip.mp4")).unwrap();
    assert_eq!(e.evaluate_js("document.querySelector('video').getAttribute('src')").unwrap(), format!("{origin}/clip.mp4"));
    assert_eq!(e.evaluate_js("document.title").unwrap(), "clip.mp4");
}
