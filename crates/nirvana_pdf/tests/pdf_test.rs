use std::sync::Arc;

use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_css::ast::{Gradient, GradientStop};
use nirvana_gfx::border::{BorderLine, BorderSide};
use nirvana_gfx::display_list::{DisplayCommand, DisplayList};
use nirvana_gfx::image::DecodedImage;
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_pdf::{
    CSS_PX_TO_PDF_PT, HeaderFooterConfig, PageMargins, PageSize, PdfColor, PdfDocument, PdfFont,
    PdfImage, PdfMetadata, PdfPage, PdfExportOptions, StreamEncoding,
    compute_display_list_height_px, export_display_list_to_document, export_display_list_to_pdf,
    validate_pdf_structure,
};

fn make_rgba_image(w: u32, h: u32) -> Arc<DecodedImage> {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = 180u8;
            let a = if (x + y) % 2 == 0 { 255 } else { 180 };
            pixels.extend_from_slice(&[r, g, b, a]);
        }
    }
    Arc::new(DecodedImage {
        width: w,
        height: h,
        rgba_pixels: pixels,
        natural: None,
        vector: None,
        exif: None,
    })
}

#[test]
fn test_writer_valid_pdf_1_7_and_xref_offsets() {
    let mut doc = PdfDocument::new();
    doc.set_encoding(StreamEncoding::None);
    doc.set_metadata(PdfMetadata {
        title: "Nirvana PDF Unit Test".to_string(),
        author: "Nirvana Engine".to_string(),
        ..PdfMetadata::default()
    });

    let img = PdfImage::from_rgba8(
        2,
        2,
        &[
            255, 0, 0, 255, // red opaque
            0, 255, 0, 128, // green semi-transparent
            0, 0, 255, 255, // blue opaque
            255, 255, 0, 200, // yellow
        ],
    )
    .unwrap();
    assert!(img.has_alpha());
    let img_id = doc.add_image(img);

    let mut page = PdfPage::a4();
    page.stream
        .save_state()
        .set_fill_color(PdfColor::rgb(0.1, 0.3, 0.7))
        .rect(50.0, 700.0, 200.0, 60.0)
        .fill()
        .restore_state();
    page.stream.draw_text(
        PdfFont::HelveticaBold,
        16.0,
        50.0,
        780.0,
        PdfColor::BLACK,
        "Hello PDF 1.7",
    );
    page.stream.draw_image(img_id, 50.0, 600.0, 64.0, 64.0);
    page.add_link(50.0, 700.0, 200.0, 60.0, "https://example.com");
    doc.add_page(page);

    let bytes = doc.to_bytes();
    assert!(bytes.starts_with(b"%PDF-1.7\n"));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("Hello PDF 1.7"));
    assert!(text.contains("/SMask"));
    assert!(text.contains("https://example.com"));
    assert!(text.ends_with("%%EOF\n"));

    let report = validate_pdf_structure(&bytes).expect("PDF structure must be valid");
    assert_eq!(report.version, "%PDF-1.7");
    assert!(report.object_count >= 6);
    assert_eq!(report.verified_objects + 1, report.object_count);
    assert!(report.xref_offset > 0);
}

#[test]
fn test_display_list_export_multipage_pagination_and_y_flip() {
    let mut dl = DisplayList::new();
    let font = nirvana_font::registry::default_resolved();

    // A4 printable height is (841.89 - 72.0) / 0.75 = 1026.52 CSS px per page.
    // Place elements from y = 20 up to y = 2400 CSS px -> 3 pages.
    dl.push(DisplayCommand::SolidColor {
        rect: Rect::new(10.0, 20.0, 400.0, 120.0),
        color: Rgba::new(240, 245, 255, 255),
    });
    dl.push(DisplayCommand::Border {
        rect: Rect::new(10.0, 20.0, 400.0, 120.0),
        widths: EdgeSizes::new(2.0, 2.0, 2.0, 2.0),
        color: Rgba::new(30, 60, 140, 255),
    });
    dl.push(DisplayCommand::RoundedRect {
        rect: Rect::new(20.0, 160.0, 200.0, 50.0),
        radius: 8.0.into(),
        color: Rgba::new(200, 80, 80, 220),
    });
    dl.push(DisplayCommand::StyledBorder {
        rect: Rect::new(20.0, 230.0, 200.0, 40.0),
        radius: 0.0.into(),
        widths: EdgeSizes::new(2.0, 2.0, 2.0, 2.0),
        sides: [
            BorderSide {
                color: Rgba::new(0, 0, 0, 255),
                line: BorderLine::Dashed,
            },
            BorderSide {
                color: Rgba::new(0, 128, 0, 255),
                line: BorderLine::Dotted,
            },
            BorderSide {
                color: Rgba::new(0, 0, 255, 255),
                line: BorderLine::Double,
            },
            BorderSide {
                color: Rgba::new(128, 0, 128, 255),
                line: BorderLine::Solid,
            },
        ],
    });
    dl.push(DisplayCommand::Text {
        text: "Page 1 Header Text".to_string(),
        origin: Point::new(24.0, 60.0),
        color: Rgba::new(15, 23, 42, 255),
        font_size: 18.0,
        font: font.clone(),
        letter_spacing: 0.5,
        underline: true,
        rtl: false,
    });

    // Clip region + Gradient
    dl.push(DisplayCommand::PushClip {
        rect: Rect::new(20.0, 300.0, 300.0, 100.0),
    });
    dl.push(DisplayCommand::Gradient {
        rect: Rect::new(20.0, 300.0, 300.0, 100.0),
        gradient: Gradient::linear(
            90.0,
            vec![
                GradientStop {
                    color: Rgba::new(255, 0, 0, 255),
                    position: None,
                    current_color: false,
                    hint: false,
                },
                GradientStop {
                    color: Rgba::new(0, 0, 255, 255),
                    position: None,
                    current_color: false,
                    hint: false,
                },
            ],
        ),
    });
    dl.push(DisplayCommand::PopClip);

    // Image on page 2
    let img = make_rgba_image(8, 8);
    dl.push(DisplayCommand::DrawImage {
        rect: Rect::new(40.0, 1200.0, 160.0, 160.0),
        image: Arc::clone(&img),
    });
    // Same image reused on page 3 (tests ImageCache deduplication)
    dl.push(DisplayCommand::DrawImage {
        rect: Rect::new(40.0, 2250.0, 120.0, 120.0),
        image: img,
    });
    dl.push(DisplayCommand::Text {
        text: "Page 3 Footer Area".to_string(),
        origin: Point::new(40.0, 2390.0),
        color: Rgba::new(0, 0, 0, 255),
        font_size: 14.0,
        font,
        letter_spacing: 0.0,
        underline: false,
        rtl: false,
    });

    let total_h = compute_display_list_height_px(&dl);
    assert!(total_h >= 2390.0);

    let opts = PdfExportOptions {
        page_size: PageSize::A4,
        landscape: false,
        margins: PageMargins::uniform(36.0),
        scale: 1.0,
        background: Some(PdfColor::WHITE),
        header_footer: Some(HeaderFooterConfig {
            header_left: Some("Nirvana Document".to_string()),
            footer_right: Some("Page {page} of {pages}".to_string()),
            ..HeaderFooterConfig::default()
        }),
        metadata: PdfMetadata {
            title: "Multi-page DisplayList Export".to_string(),
            ..PdfMetadata::default()
        },
        encoding: StreamEncoding::None,
        max_pages: 50,
        links: Vec::new(),
    };

    let (doc, stats) = export_display_list_to_document(&dl, &opts).expect("export should succeed");
    assert_eq!(stats.page_count, 3);
    assert_eq!(stats.image_count, 1, "reused Arc<DecodedImage> must be deduplicated");
    assert_eq!(doc.page_count(), 3);

    // Check Y-flip math on page 1:
    // Page 1 height = 841.89 pt, top margin = 36.0 pt, CSS y=20..140 -> height 120px = 90pt,
    // y_bottom_pt = 841.89 - 36.0 - 140.0 * 0.75 = 700.89 pt.
    let p1_stream = doc.pages[0].stream.as_str();
    let expected_y_bottom = 841.89 - 36.0 - 140.0 * CSS_PX_TO_PDF_PT;
    let expected_y_str = format!("{expected_y_bottom:.2}");
    assert!(
        p1_stream.contains(&expected_y_str),
        "expected Y-flipped coordinate {expected_y_str} in page 1 stream"
    );
    assert!(p1_stream.contains("Page 1 of 3"));
    assert!(p1_stream.contains("Nirvana Document"));

    let p3_stream = doc.pages[2].stream.as_str();
    assert!(p3_stream.contains("Page 3 of 3"));
    assert!(p3_stream.contains("Page 3 Footer Area"));

    let bytes = doc.to_bytes();
    let report = validate_pdf_structure(&bytes).expect("multi-page PDF must pass structural validator");
    assert_eq!(report.version, "%PDF-1.7");
    assert_eq!(report.verified_objects + 1, report.object_count);

    // Also test compressed FlateDecode export entrypoint
    let mut flate_opts = opts;
    flate_opts.encoding = StreamEncoding::Flate;
    let flate_bytes = export_display_list_to_pdf(&dl, &flate_opts).expect("flate export should succeed");
    assert!(flate_bytes.len() < bytes.len());
    let flate_report = validate_pdf_structure(&flate_bytes).expect("flate PDF must pass structural validator");
    assert_eq!(flate_report.version, "%PDF-1.7");
}

#[test]
fn per_corner_radii_draw_only_the_rounded_corners() {
    let mut s = nirvana_pdf::writer::PdfStream::new();
    // A tab: rounded top corners, square bottom ones.
    s.rounded_rect_path_radii(0.0, 0.0, 100.0, 40.0, [(10.0, 10.0), (10.0, 10.0), (0.0, 0.0), (0.0, 0.0)]);
    let ops = s.as_str();
    assert_eq!(ops.matches(" c\n").count(), 2, "{ops}");
    // An oval corner reaches 30 along x and 8 along y.
    let mut s = nirvana_pdf::writer::PdfStream::new();
    s.rounded_rect_path_radii(0.0, 0.0, 100.0, 40.0, [(30.0, 8.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)]);
    let ops = s.as_str();
    assert!(ops.contains("30 40 l"), "the curve starts 30pt in from the left: {ops}");
    assert!(ops.contains("0 32 c"), "and ends 8pt below the top: {ops}");
    // No radius at all is a plain rectangle.
    let mut s = nirvana_pdf::writer::PdfStream::new();
    s.rounded_rect_path_radii(0.0, 0.0, 10.0, 10.0, [(0.0, 0.0); 4]);
    assert!(s.as_str().contains(" re\n"));
}

#[test]
fn rounded_borders_are_filled_rings_in_the_pdf() {
    let mut dl = DisplayList::new();
    dl.push(DisplayCommand::RoundedBorder {
        rect: Rect::new(20.0, 20.0, 200.0, 100.0),
        radius: nirvana_core::Radii([(20.0, 20.0), (40.0, 10.0), (0.0, 0.0), (5.0, 5.0)]),
        widths: EdgeSizes::new(2.0, 6.0, 2.0, 6.0),
        color: Rgba::new(10, 10, 10, 255),
    });
    let options = PdfExportOptions { encoding: StreamEncoding::None, ..Default::default() };
    let pdf = export_display_list_to_pdf(&dl, &options).expect("pdf");
    let text = String::from_utf8_lossy(&pdf);
    assert!(text.contains("f*\n"), "outer and inner edges filled even-odd");
    // Three rounded corners on the outer edge; on the inner edge the 5px bottom-left
    // radius is used up by the 6px left border, so two: five curves.
    let page = text.split("f*\n").next().unwrap_or("");
    assert_eq!(page.matches(" c\n").count(), 5, "corner curves: {page}");
    validate_pdf_structure(&pdf).expect("valid");
}
