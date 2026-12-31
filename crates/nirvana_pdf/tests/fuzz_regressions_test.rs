//! Inputs found by `fuzz/fuzz_targets/pdf_document.rs` that used to blow up memory.

use nirvana_pdf::{ParsedPdfDocument, PdfPageRenderer, RenderOptions};

/// A dashed stroke along a path with a 10^120 coordinate asked the dasher for an endless
/// number of 10-point dashes; a 358-byte PDF used over 2 GB. Such a stroke is now drawn
/// solid once it would need more than 100,000 dashes.
#[test]
fn dashed_stroke_on_a_huge_path_stays_bounded() {
    let pdf = include_bytes!("fixtures/fuzz/pdf_dash_huge_path.pdf");
    let doc = ParsedPdfDocument::parse(pdf).expect("fixture parses");
    let options = RenderOptions { dpi: 18.0, max_dimension: 128, ..RenderOptions::default() };
    for page in 0..doc.page_count() {
        let _ = PdfPageRenderer::render_page(&doc, page, &options);
    }
}
