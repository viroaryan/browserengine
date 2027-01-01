//! Save as PDF puts text where the page shows it and keeps the page's links.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_pdf::{ParsedPdfDocument, PdfPageRenderer, PdfTextExtractor, RenderOptions};
use std::io::{Read, Write};
use std::net::TcpListener;

/// Serves `page` as HTML at every path on loopback.
fn serve(page: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
        }
    });
    format!("http://{addr}")
}

fn export(html: &str) -> ParsedPdfDocument {
    let mut e = NirvanaEngine::new(600, 800);
    e.load_html(html, None);
    e.render();
    ParsedPdfDocument::parse(&e.export_pdf().expect("export")).expect("the exported PDF reads back")
}

#[test]
fn text_sits_on_its_baseline_inside_its_box() {
    let doc = export(
        "<body style='margin:0'><div style='margin-top:40px;background:rgb(0,0,255);height:40px;\
font:20px sans-serif;line-height:40px'>Hello</div></body>",
    );
    // Rows of the blue box, in points from the top of the page (72 dpi raster).
    let page = PdfPageRenderer::render_page(&doc, 0, &RenderOptions { render_text: false, ..RenderOptions::default() }).unwrap();
    let w = page.width as usize;
    let blue_rows: Vec<usize> = (0..page.height as usize)
        .filter(|&y| {
            let i = (y * w + w / 2) * 4;
            page.pixels[i + 2] > 200 && page.pixels[i] < 60
        })
        .collect();
    let (box_top, box_bottom) = (*blue_rows.first().unwrap() as f64, *blue_rows.last().unwrap() as f64 + 1.0);

    let page_h = doc.page(0).unwrap().visible_box().height();
    let spans = PdfTextExtractor::extract_page_spans(&doc, 0).unwrap();
    let hello = spans.iter().find(|s| s.text.contains("Hello")).expect("the text is in the PDF");
    let baseline = page_h - hello.origin.y;
    let glyph_top = baseline - hello.font_size * 0.7;
    assert!(
        glyph_top >= box_top && baseline <= box_bottom,
        "text from {glyph_top:.1} to its baseline {baseline:.1} lies in the box {box_top}..{box_bottom}"
    );
    // Vertically centred by the 40px line height, give or take the font's metrics.
    let middle = (glyph_top + baseline) / 2.0;
    assert!((middle - (box_top + box_bottom) / 2.0).abs() < 4.0, "centred: {middle:.1} in {box_top}..{box_bottom}");
}

#[test]
fn links_on_the_page_become_pdf_links() {
    let page = "<body style='font:16px sans-serif'><p>Read <a href='/guide'>the guide</a> or \
<a href='mailto:team@example.com'>write to us</a>. <a href='javascript:alert(1)'>not this</a></p>\
<a href='https://example.com/card' style='display:block;height:50px;background:#eee'>card</a></body>";
    let origin = serve(page);
    let mut e = NirvanaEngine::new(600, 800);
    e.navigate(&format!("{origin}/docs/")).unwrap();
    e.render();
    let doc = ParsedPdfDocument::parse(&e.export_pdf().unwrap()).unwrap();
    let links = doc.page_links(0).unwrap();
    let uris: Vec<&str> = links.iter().filter_map(|l| l.uri.as_deref()).collect();
    assert_eq!(uris, [format!("{origin}/guide").as_str(), "mailto:team@example.com", "https://example.com/card"], "{links:?}");

    // Each link's area covers the words it links.
    let spans = PdfTextExtractor::extract_page_spans(&doc, 0).unwrap();
    let guide = format!("{origin}/guide");
    for (uri, words) in [(guide.as_str(), "the guide"), ("mailto:team@example.com", "write to us")] {
        let link = links.iter().find(|l| l.uri.as_deref() == Some(uri)).unwrap();
        let span = spans.iter().find(|s| s.text.contains(words)).unwrap_or_else(|| panic!("{words:?} in {spans:?}"));
        let r = link.rect;
        let (x0, x1, y0, y1) = (r.x0.min(r.x1), r.x0.max(r.x1), r.y0.min(r.y1), r.y0.max(r.y1));
        let (sx, sy) = (span.origin.x + 1.0, span.origin.y + 2.0);
        assert!(x0 <= sx && sx <= x1 && y0 <= sy && sy <= y1, "{words:?} at ({sx:.1},{sy:.1}) inside {r:?}");
    }
}
