#![forbid(unsafe_code)]
//! Nirvana PDF (`nirvana_pdf`):
//! - Sovereign Pure-Rust PDF 1.7 Document Writer (`writer`)
//! - Direct `nirvana_gfx::DisplayList` -> Multi-Page PDF 1.7 Renderer (`renderer`)
//! - Pure-Rust PDFium-Grade ISO 32000-1 PDF 1.7 Reader, Stream Decoder,
//!   ToUnicode Text Extractor & Vector Content-Stream Rasterizer (`pdf_reader_renderer`).

pub mod pdf_reader_renderer;
pub mod renderer;
pub mod writer;

pub use pdf_reader_renderer::{
    ClipMask, DecodeParams, ExtractedTextSpan, FillRule, PdfBlendMode, PdfCanvas, PdfColorSpace,
    PdfContentInterpreter, PdfDict, PdfDocument as ParsedPdfDocument, PdfDocumentInfo,
    PdfFontInfo, PdfGraphicsState, PdfLinkInfo, PdfMatrix, PdfObjRef, PdfObject, PdfOutlineItem,
    PdfPageNode, PdfPageRenderer, PdfPath, PdfPoint, PdfReadError, PdfRect, PdfResult, PdfRgba,
    PdfStream as ParsedPdfStream, PdfStreamFilter, PdfTextExtractor, PdfToken, PdfTokenizer,
    PdfXrefTable, RenderOptions, RenderedPage, StrokeLineCap, StrokeLineJoin, StrokeStyle,
    TextSearchMatch, ToUnicodeCMap, XrefEntry, decode_pdf_stream,
};
pub use renderer::{
    CSS_PX_TO_PDF_PT, HeaderFooterConfig, PDF_PT_TO_CSS_PX, PageMargins, PageSize,
    PdfExportLink, PdfExportOptions, PdfExportStats, compute_display_list_height_px,
    export_display_list_to_document, export_display_list_to_pdf, map_resolved_font,
    render_display_list_to_pdf_default,
};
pub use writer::{
    ExtGStateKey, PdfColor, PdfDocument, PdfError, PdfFont, PdfImage, PdfImageId, PdfLineCap,
    PdfLineJoin, PdfLinkAnnotation, PdfMetadata, PdfPage, PdfStream, PdfValidationReport,
    StreamEncoding, adler32, encode_ascii_hex, encode_ascii85, encode_zlib_flate,
    validate_pdf_structure,
};
