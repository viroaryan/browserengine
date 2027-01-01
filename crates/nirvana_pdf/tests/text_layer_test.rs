//! `RenderOptions::text_layer`: upright text is left out of the bitmap and reported as
//! spans with their colour, for a viewer that lays it out as real text.

use nirvana_pdf::{ParsedPdfDocument, PdfColor, PdfDocument, PdfFont, PdfPage, PdfPageRenderer, RenderOptions};

fn page_with_text() -> Vec<u8> {
    let mut doc = PdfDocument::new();
    let mut page = PdfPage::new(200.0, 100.0);
    page.stream.draw_text(PdfFont::Helvetica, 20.0, 10.0, 50.0, PdfColor { r: 0.0, g: 0.5, b: 0.0, a: 1.0 }, "Hello");
    doc.add_page(page);
    doc.to_bytes()
}

fn dark_pixels(px: &[u8]) -> usize {
    px.chunks(4).filter(|p| p[0] < 200 || p[1] < 200 || p[2] < 200).count()
}

#[test]
fn a_text_layer_render_reports_upright_text_instead_of_painting_it() {
    let doc = ParsedPdfDocument::parse(&page_with_text()).unwrap();
    let painted = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();
    assert!(dark_pixels(&painted.pixels) > 0, "text is painted by default");

    let layered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions { text_layer: true, ..RenderOptions::default() }).unwrap();
    assert_eq!(dark_pixels(&layered.pixels), 0, "upright text is left for the text layer");
    let span = layered.text_spans.iter().find(|s| s.text == "Hello").expect("span reported");
    assert!(span.upright && !span.invisible);
    assert_eq!(span.color.to_u8(), [0, 128, 0, 255]);
    // Device space: 72 dpi, y down from the top; the baseline sits 50 pt above the bottom.
    assert!((span.origin.x - 10.0).abs() < 0.01 && (span.origin.y - 50.0).abs() < 0.01, "{:?}", span.origin);
    assert!((span.font_size - 20.0).abs() < 0.01);
}
