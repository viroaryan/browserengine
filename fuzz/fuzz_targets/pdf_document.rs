#![no_main]
use libfuzzer_sys::fuzz_target;

// A PDF opened in the built-in viewer: parse, read the info, outline and links, pull the
// text, and render the first pages small with an operation cap.
fuzz_target!(|data: &[u8]| {
    use nirvana_pdf::{ParsedPdfDocument, PdfPageRenderer, PdfTextExtractor, RenderOptions};
    if data.len() > 262_144 {
        return;
    }
    let Ok(doc) = ParsedPdfDocument::parse(data) else {
        return;
    };
    let _ = doc.info();
    let _ = doc.outlines();
    let options = RenderOptions {
        dpi: 18.0,
        max_dimension: 128,
        max_ops: 20_000,
        ..RenderOptions::default()
    };
    for page in 0..doc.page_count().min(3) {
        let _ = doc.page_links(page);
        let _ = PdfTextExtractor::extract_page_text(&doc, page);
        let _ = PdfPageRenderer::render_page(&doc, page, &options);
    }
});
