//! "Save as PDF" from the app: the whole page (not just the visible part) is printed,
//! long pages span several A4 pages, and Hindi text is kept (as images of the engine's
//! own rendering) instead of turning into question marks.

use nirvana_engine::engine::NirvanaEngine;

fn page_count(pdf: &[u8]) -> usize {
    String::from_utf8_lossy(pdf).matches("<< /Type /Page /Parent").count()
}

#[test]
fn a_long_page_prints_to_a_valid_multi_page_pdf() {
    let mut e = NirvanaEngine::new(412, 800);
    let paragraphs: String = (0..120).map(|i| format!("<p>Paragraph {i}: the quick brown fox jumps over the lazy dog.</p>")).collect();
    e.load_html(&format!("<html><head><title>Long page</title></head><body>{paragraphs}</body></html>"), None);
    e.render();
    let pdf = e.export_pdf().expect("export");
    assert!(pdf.starts_with(b"%PDF-1.7"), "PDF header");
    assert!(pdf.ends_with(b"%%EOF\n") || pdf.ends_with(b"%%EOF"), "PDF trailer");
    let report = nirvana_pdf::validate_pdf_structure(&pdf).expect("structurally valid PDF");
    // Object 0 is the free-list head; every other xref entry must point at its object.
    assert_eq!(report.verified_objects + 1, report.object_count);
    assert!(page_count(&pdf) >= 3, "120 paragraphs need several A4 pages, got {}", page_count(&pdf));
}

#[test]
fn hindi_text_is_printed_as_glyph_images_not_question_marks() {
    let mut e = NirvanaEngine::new(412, 800);
    e.load_html("<html><body><h1>नमस्ते दुनिया</h1><p>Hello</p></body></html>", None);
    e.render();
    let pdf = e.export_pdf().expect("export");
    let text = String::from_utf8_lossy(&pdf);
    assert!(
        text.contains("/Subtype /Image"),
        "the Devanagari run is embedded as an image (this needs a Devanagari font on the \
         machine, e.g. Noto Sans Devanagari: Android has it, CI installs fonts-noto-core)"
    );
    // Latin text still goes through the PDF fonts (searchable): its run must not be an image.
    assert!(text.contains("/Font"), "Latin text uses a PDF font");
}

#[test]
fn a_page_that_was_never_rendered_cannot_be_printed() {
    let e = NirvanaEngine::new(412, 800);
    assert!(e.export_pdf().is_err());
}

#[test]
fn every_hindi_run_gets_its_own_image() {
    // Regression: the image cache keyed images by address without keeping them alive, so
    // a freed text image's address was reused and later runs printed the wrong words.
    let mut e = NirvanaEngine::new(412, 800);
    let lines: String = (0..12).map(|i| format!("<p>पंक्ति संख्या {i} यहाँ है</p>")).collect();
    e.load_html(&format!("<html><body>{lines}</body></html>"), None);
    e.render();
    let pdf = e.export_pdf().expect("export");
    let images = String::from_utf8_lossy(&pdf).matches("/Subtype /Image").count();
    assert!(images >= 12, "12 different Hindi lines need 12 images, got {images}");
}
