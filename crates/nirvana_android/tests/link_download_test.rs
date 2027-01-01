//! Links with a `download` attribute save their file instead of opening it: a web app's
//! Export button (`a.download = ...; a.click()` on a `blob:` address), a tapped
//! same-site `<a download>`, and a `data:` link. A link to another site's file is
//! followed, as in browsers.

use nirvana_engine::document_viewer::link_download_offer;
use nirvana_engine::engine::NirvanaEngine;
use nirvana_url::Url;
use std::io::{Read, Write};
use std::net::TcpListener;

fn serve(html: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                html.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(html.as_bytes());
        }
    });
    format!("http://{addr}")
}

const PAGE: &str = r#"<!doctype html><title>Sales</title>
<style>body{margin:0} a,button{display:block;width:300px;height:50px;margin:0;border:0;padding:0}</style>
<button id="export" onclick="
  var blob = new Blob(['region,total\nNorth,12\nSouth,30\n'], {type: 'text/csv'});
  var url = URL.createObjectURL(blob);
  var a = document.createElement('a');
  a.href = url; a.download = 'sales.csv';
  document.body.appendChild(a); a.click(); a.remove();
  URL.revokeObjectURL(url);
">Export CSV</button>
<a id="zip" href="/files/report.zip" download>report</a>
<a id="named" href="/files/r?id=7" download="Report 2026.pdf">named</a>
<a id="other" href="https://example.org/file.zip" download>other site</a>
<a id="data" href="data:text/plain,hello%20there" download>data</a>"#;

/// Taps the middle of the element the hit test finds with this text (screen pixels are
/// not CSS pixels, so it is found on the screen).
fn tap(e: &mut NirvanaEngine, text: &str) -> Option<nirvana_engine::hit_test::HitTestResult> {
    let y = (0..400).map(|y| y as f32).filter(|&y| e.hit_test(20.0, y).and_then(|h| h.text).as_deref() == Some(text)).collect::<Vec<_>>();
    let mid = y.get(y.len() / 2).copied()?;
    e.handle_click(20.0, mid)
}

fn engine(origin: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 400);
    e.navigate(&format!("{origin}/")).unwrap();
    e
}

#[test]
fn export_button_saves_the_blob_the_page_made() {
    let origin = serve(PAGE);
    let mut e = engine(&origin);
    let hit = tap(&mut e, "Export CSV").expect("the Export button is tapped");
    assert_eq!(hit.href, None);
    let offer = e.take_script_download().expect("the CSV is offered for saving");
    assert_eq!(offer, r#"{"url":"","filename":"sales.csv","mime":"text/csv","size":31,"inline":true}"#);
    let bytes = e.take_script_download_bytes().expect("its bytes were read before the page revoked the blob");
    assert_eq!(String::from_utf8(bytes).unwrap(), "region,total\nNorth,12\nSouth,30\n");
    assert_eq!(e.take_script_download(), None, "offered once");
    assert_eq!(e.evaluate_js("document.title").unwrap(), "Sales", "the page stays");
}

#[test]
fn tapped_download_links_save_the_file_and_stay_on_the_page() {
    let origin = serve(PAGE);
    let mut e = engine(&origin);
    let hit = tap(&mut e, "report").expect("the report link is tapped");
    assert_eq!(hit.href, None, "the app does not open the file as a page");
    let offer = e.take_script_download().expect("the zip is offered");
    assert_eq!(offer, format!(r#"{{"url":"{origin}/files/report.zip","filename":"report.zip","mime":"application/zip","size":-1,"inline":false}}"#));
    assert_eq!(e.take_script_download_bytes(), None, "the app downloads the address itself");

    tap(&mut e, "named").unwrap();
    let named = e.take_script_download().unwrap();
    assert!(named.contains(r#""filename":"Report 2026.pdf","mime":"application/pdf""#), "{named}");

    // Another site's file: followed like any link.
    let other = tap(&mut e, "other site").unwrap();
    assert_eq!(other.href.as_deref(), Some("https://example.org/file.zip"));
    assert_eq!(e.take_script_download(), None);

    tap(&mut e, "data").unwrap();
    let data = e.take_script_download().expect("the data: file is offered");
    assert_eq!(data, r#"{"url":"","filename":"download.txt","mime":"text/plain","size":11,"inline":true}"#);
    assert_eq!(e.take_script_download_bytes().as_deref(), Some(&b"hello there"[..]));
}

#[test]
fn script_click_on_a_download_link_does_not_navigate() {
    let origin = serve(PAGE);
    let mut e = engine(&origin);
    e.evaluate_js("document.getElementById('zip').click()").unwrap();
    assert_eq!(e.take_script_navigation(), None);
    assert!(e.take_script_download().unwrap().contains("report.zip"));
    e.evaluate_js("document.getElementById('other').click()").unwrap();
    assert_eq!(e.take_script_navigation().as_deref(), Some("https://example.org/file.zip"));
}

#[test]
fn offer_names_and_types() {
    let url = Url::parse("https://example.com/dl/").unwrap();
    assert!(link_download_offer(&url, "", None).unwrap().contains(r#""filename":"dl""#));
    let json = (b"{}".to_vec(), "application/json".to_string());
    let blob = Url::parse("blob:https://example.com/1234").unwrap();
    assert!(link_download_offer(&blob, "../data", Some(&json)).unwrap().contains(r#""filename":"data.json""#));
    assert_eq!(link_download_offer(&Url::parse("ftp://x/y").unwrap(), "y", None), None);
}
