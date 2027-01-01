//! Addresses that serve a picture, text or a PDF open in the browser's own viewer
//! documents instead of being parsed as HTML.

use nirvana_engine::document_viewer::{ViewerKind, classify, pretty_json};
use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

type Pages = Vec<(&'static str, &'static str, Vec<u8>)>;

/// Serves `pages` on loopback and counts the requests for each path.
fn serve(pages: Pages) -> (String, Arc<Vec<AtomicUsize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    let hits: Arc<Vec<AtomicUsize>> = Arc::new(pages.iter().map(|_| AtomicUsize::new(0)).collect());
    let counts = hits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let found = pages.iter().position(|(p, _, _)| *p == path);
            let (status, ctype, body) = match found {
                Some(i) => {
                    counts[i].fetch_add(1, Ordering::SeqCst);
                    ("200 OK", pages[i].1, pages[i].2.clone())
                }
                None => ("404 Not Found", "text/plain", b"missing".to_vec()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    (format!("http://{addr}"), hits)
}

fn open(url: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 700);
    let nav = fetch_navigation_offline_safe(url, &e.create_nav_snapshot(url)).expect("fetch");
    e.apply_prepared_navigation(nav);
    for _ in 0..5 {
        e.step_timers(16);
        e.render();
    }
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).expect("script runs")
}

fn pixel(e: &NirvanaEngine, x: u32, y: u32) -> [u8; 4] {
    let (w, _) = e.dimensions();
    let i = ((y * w + x) * 4) as usize;
    let p = e.pixels();
    [p[i], p[i + 1], p[i + 2], p[i + 3]]
}

fn png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[test]
fn responses_are_classified_by_type_and_signature() {
    assert_eq!(classify(Some("image/png"), b""), Some(ViewerKind::Image));
    assert_eq!(classify(Some("image/svg+xml"), b"<svg/>"), Some(ViewerKind::Image));
    assert_eq!(classify(Some("text/plain; charset=utf-8"), b"hi"), Some(ViewerKind::Text));
    assert_eq!(classify(Some("application/json"), b"{}"), Some(ViewerKind::Text));
    assert_eq!(classify(Some("application/ld+json"), b"{}"), Some(ViewerKind::Text));
    assert_eq!(classify(Some("application/rss+xml"), b"<rss/>"), Some(ViewerKind::Text));
    assert_eq!(classify(Some("application/pdf"), b"%PDF-1.7"), Some(ViewerKind::Pdf));
    assert_eq!(classify(Some("TEXT/HTML"), b"<p>"), None);
    assert_eq!(classify(Some("application/xhtml+xml"), b"<html/>"), None);
    // No type, or a generic one: the bytes decide, and anything else stays a page.
    assert_eq!(classify(None, b"%PDF-1.4\n..."), Some(ViewerKind::Pdf));
    assert_eq!(classify(Some("application/octet-stream"), b"\x89PNG\r\n\x1a\nrest"), Some(ViewerKind::Image));
    assert_eq!(classify(None, b"\xFF\xD8\xFF\xE0"), Some(ViewerKind::Image));
    assert_eq!(classify(None, b"<!doctype html><p>hi"), None);
    assert_eq!(classify(Some("application/octet-stream"), b"\x00\x13binary"), None);
}

#[test]
fn json_is_reindented_only_when_valid() {
    assert_eq!(
        pretty_json(r#"{"a":[1,2.5e3,{"b":null}],"s":"x\"y\u00e9","e":{},"l":[]}"#).as_deref(),
        Some("{\n  \"a\": [\n    1,\n    2.5e3,\n    {\n      \"b\": null\n    }\n  ],\n  \"s\": \"x\\\"y\\u00e9\",\n  \"e\": {},\n  \"l\": []\n}")
    );
    assert_eq!(pretty_json(" true ").as_deref(), Some("true"));
    for bad in ["{", "{\"a\":}", "[1,]", "01", "\"tab\there\"", "[1] 2", "{a:1}", "-", "1."] {
        assert_eq!(pretty_json(bad), None, "{bad:?} is not JSON");
    }
    let deep = "[".repeat(600) + &"]".repeat(600);
    assert_eq!(pretty_json(&deep), None, "nesting is bounded");
}

#[test]
fn a_picture_opens_centred_on_a_dark_page_without_a_second_download() {
    let (origin, hits) = serve(vec![("/photo.png", "image/png", png(120, 80, [0, 200, 0]))]);
    let mut e = open(&format!("{origin}/photo.png"));
    assert_eq!(js(&mut e, "document.title"), "photo.png (120\u{00d7}80)");
    assert_eq!(js(&mut e, "document.images.length + ':' + document.images[0].naturalWidth"), "1:120");
    // 400 device px = 400 CSS px here; the picture sits in the middle of the screen.
    let c = pixel(&e, 200, 350);
    assert!(c[1] > 180 && c[0] < 30 && c[2] < 30, "picture painted in the middle: {c:?}");
    let bg = pixel(&e, 5, 5);
    assert!(bg[0] < 30 && bg[1] < 30 && bg[2] < 30, "dark backdrop: {bg:?}");
    assert_eq!(hits[0].load(Ordering::SeqCst), 1, "the navigation's bytes are reused for the picture");
}

#[test]
fn text_and_json_are_shown_as_text_not_parsed_as_markup() {
    let (origin, _) = serve(vec![
        ("/notes.txt", "text/plain", b"line one\n<b>not bold</b> & <script>x=1</script>".to_vec()),
        ("/data.json", "application/json", br#"{"name":"Aryan","items":[1,2]}"#.to_vec()),
    ]);
    let mut e = open(&format!("{origin}/notes.txt"));
    assert_eq!(js(&mut e, "document.title"), "notes.txt");
    assert_eq!(js(&mut e, "document.querySelectorAll('b, script').length"), "0");
    assert_eq!(
        js(&mut e, "document.querySelector('pre').textContent"),
        "line one\n<b>not bold</b> & <script>x=1</script>"
    );
    let mut e = open(&format!("{origin}/data.json"));
    assert_eq!(
        js(&mut e, "document.querySelector('pre').textContent"),
        "{\n  \"name\": \"Aryan\",\n  \"items\": [\n    1,\n    2\n  ]\n}"
    );
}

/// A two-page PDF: a red heading, body text, a link and a blue block on page 1.
fn sample_pdf() -> Vec<u8> {
    use nirvana_pdf::{PdfColor, PdfDocument, PdfFont, PdfMetadata, PdfPage};
    let mut doc = PdfDocument::new();
    doc.set_metadata(PdfMetadata { title: "Quarterly report".into(), ..PdfMetadata::default() });
    let mut page = PdfPage::new(300.0, 400.0);
    page.stream.draw_text(PdfFont::HelveticaBold, 20.0, 20.0, 360.0, PdfColor { r: 0.8, g: 0.0, b: 0.0, a: 1.0 }, "Quarterly report");
    page.stream.draw_text(PdfFont::Helvetica, 11.0, 20.0, 330.0, PdfColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, "Revenue grew in every region.");
    page.stream.draw_text(PdfFont::Helvetica, 11.0, 20.0, 300.0, PdfColor { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }, "Read more");
    page.add_link(20.0, 296.0, 60.0, 14.0, "https://example.com/more");
    page.stream.set_fill_color(PdfColor { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }).rect(20.0, 100.0, 260.0, 120.0).fill();
    doc.add_page(page);
    let mut second = PdfPage::new(300.0, 400.0);
    second.stream.draw_text(PdfFont::TimesRoman, 14.0, 20.0, 360.0, PdfColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, "Appendix");
    doc.add_page(second);
    doc.to_bytes()
}

#[test]
fn a_pdf_opens_in_the_viewer_with_real_text_links_and_graphics() {
    let (origin, _) = serve(vec![
        ("/report.pdf", "application/pdf", sample_pdf()),
        ("/broken.pdf", "application/pdf", b"%PDF-1.7 this is not a PDF".to_vec()),
    ]);
    let mut e = open(&format!("{origin}/report.pdf"));
    // The document's own title names it.
    assert_eq!(js(&mut e, "document.title"), "Quarterly report");
    assert_eq!(js(&mut e, "document.querySelectorAll('.page').length"), "2");
    assert_eq!(js(&mut e, "document.querySelector('.bar .count').textContent"), "2 pages");
    // The page's words are text in the document: Find in page reaches them.
    let text = js(&mut e, "document.querySelector('.page').textContent");
    assert!(text.contains("Quarterly report") && text.contains("Revenue grew"), "text layer: {text:?}");
    assert_eq!(js(&mut e, "document.getElementById('page-2').textContent"), "Appendix");
    assert_eq!(js(&mut e, "getComputedStyle(document.querySelector('#page-2 span')).fontFamily"), "serif");
    assert!(e.find_in_page("Revenue", 0) >= 1, "Find in page finds PDF text");
    // The heading keeps its colour.
    let heading_color = js(
        &mut e,
        "Array.from(document.querySelectorAll('.page span')).find(s => s.textContent.includes('Quarterly')).style.color",
    );
    assert_eq!(heading_color, "rgb(204, 0, 0)");
    assert_eq!(
        js(&mut e, "Array.from(document.querySelectorAll('.page span')).find(s => s.textContent.includes('Quarterly')).style.fontWeight"),
        "bold"
    );
    // The link annotation is a link.
    assert_eq!(
        js(&mut e, "Array.from(document.querySelectorAll('.page a')).map(a => a.href).join(',')"),
        "https://example.com/more"
    );
    // The blue block comes from the page bitmap, which was placed in the image cache.
    let found_blue = (0..700).step_by(4).any(|y| {
        let p = pixel(&e, 200, y);
        p[2] > 200 && p[0] < 40 && p[1] < 40
    });
    assert!(found_blue, "the page's graphics are painted");

    let mut e = open(&format!("{origin}/broken.pdf"));
    assert!(js(&mut e, "document.body.textContent").contains("This PDF could not be opened"));
}

#[test]
fn files_opened_from_the_device_use_the_same_viewers() {
    let dir = std::env::temp_dir().join(format!("nirvana-viewer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("report.pdf"), sample_pdf()).unwrap();
    std::fs::write(dir.join("todo.md"), "# Todo\n- <ship> it").unwrap();
    std::fs::write(dir.join("dot.gif"), b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;").unwrap();
    let url = |name: &str| format!("file://{}", dir.join(name).display());
    let mut e = NirvanaEngine::new(400, 700);
    e.navigate(&url("report.pdf")).unwrap();
    assert_eq!(js(&mut e, "document.querySelectorAll('.page').length"), "2");
    e.navigate(&url("todo.md")).unwrap();
    assert_eq!(js(&mut e, "document.querySelector('pre').textContent"), "# Todo\n- <ship> it");
    e.navigate(&url("dot.gif")).unwrap();
    assert_eq!(js(&mut e, "document.title"), "dot.gif (1\u{00d7}1)");
    let _ = std::fs::remove_dir_all(&dir);
}
