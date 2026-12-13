#![forbid(unsafe_code)]
//! Nirvana PDF (`nirvana_pdf`):
//! - Sovereign Pure-Rust PDF 1.7 Document Writer (`writer`)
//! - Direct `nirvana_gfx::DisplayList` -> Multi-Page PDF 1.7 Renderer (`renderer`).

pub mod renderer;
pub mod writer;

pub use renderer::{
    CSS_PX_TO_PDF_PT, HeaderFooterConfig, PDF_PT_TO_CSS_PX, PageMargins, PageSize,
    PdfExportOptions, PdfExportStats, compute_display_list_height_px,
    export_display_list_to_document, export_display_list_to_pdf, map_resolved_font,
    render_display_list_to_pdf_default,
};
pub use writer::{
    ExtGStateKey, PdfColor, PdfDocument, PdfError, PdfFont, PdfImage, PdfImageId, PdfLineCap,
    PdfLineJoin, PdfLinkAnnotation, PdfMetadata, PdfPage, PdfStream, PdfValidationReport,
    StreamEncoding, adler32, encode_ascii_hex, encode_ascii85, encode_zlib_flate,
    validate_pdf_structure,
};
