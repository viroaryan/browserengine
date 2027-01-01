//! Pictures inside a PDF: a JPEG stored with `DCTDecode` and a compressed inline image
//! are decoded before they are drawn, not painted from their compressed bytes.

use nirvana_pdf::{ParsedPdfDocument, PdfPageRenderer, RenderOptions, encode_zlib_flate};

fn jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

/// Writes a one-page 200x100 pt PDF with exact xref offsets.
fn pdf(content: &[u8], image_dict: &str, image_data: &[u8]) -> Vec<u8> {
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        [format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(), content, b"\nendstream"].concat(),
        [format!("<< {image_dict} /Length {} >>\nstream\n", image_data.len()).as_bytes(), image_data, b"\nendstream"].concat(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
    );
    out
}

fn render(bytes: &[u8]) -> (u32, Vec<u8>) {
    let doc = ParsedPdfDocument::parse(bytes).expect("parse");
    let page = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).expect("render");
    assert_eq!((page.width, page.height), (200, 100));
    (page.width, page.pixels)
}

fn at(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

#[test]
fn a_dct_encoded_jpeg_is_decoded_before_it_is_drawn() {
    let data = jpeg(16, 16, [220, 20, 20]);
    let dict = "/Type /XObject /Subtype /Image /Width 16 /Height 16 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode";
    // The picture fills the left half of the page.
    let bytes = pdf(b"q 100 0 0 100 0 0 cm /Im1 Do Q", dict, &data);
    let (w, px) = render(&bytes);
    for (x, y) in [(20, 20), (50, 50), (80, 80)] {
        let p = at(&px, w, x, y);
        assert!(p[0] > 190 && p[1] < 60 && p[2] < 60, "JPEG red at ({x},{y}): {p:?}");
    }
    let right = at(&px, w, 150, 50);
    assert_eq!(right, [255, 255, 255, 255], "the rest of the page stays white");
}

#[test]
fn a_flate_compressed_inline_image_is_decoded_before_it_is_drawn() {
    // A 2x2 green picture, compressed and named with the inline image's short keys.
    let samples = [0u8, 200, 0].repeat(4);
    let compressed = encode_zlib_flate(&samples);
    let content = [
        b"q 100 0 0 100 100 0 cm BI /W 2 /H 2 /CS /RGB /BPC 8 /F /Fl ID ".as_slice(),
        &compressed,
        b"\nEI Q",
    ]
    .concat();
    let dict = "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8";
    let (w, px) = render(&pdf(&content, dict, &[255]));
    for (x, y) in [(120, 20), (180, 80)] {
        let p = at(&px, w, x, y);
        assert_eq!(p, [0, 200, 0, 255], "inline picture green at ({x},{y})");
    }
}
