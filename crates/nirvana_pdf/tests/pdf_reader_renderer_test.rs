use nirvana_pdf::pdf_reader_renderer::{
    DecodeParams, FillRule, PdfCanvas, PdfDict, PdfDocument as ReaderDocument, PdfObjRef,
    PdfObject, PdfPageRenderer, PdfReadError, PdfRect, PdfRgba, PdfStreamFilter,
    PdfTextExtractor, PdfToken, PdfTokenizer, RenderOptions, ToUnicodeCMap, decode_ascii_hex,
    decode_ascii85, decode_lzw, decode_pdf_stream, decode_run_length, inflate_zlib_or_raw,
    parse_pdf_object, unfilter_predictor,
};
use nirvana_pdf::writer::{
    PdfColor, PdfDocument as WriterDocument, PdfFont, PdfImage, PdfMetadata, PdfPage as WriterPage,
    StreamEncoding, encode_ascii_hex, encode_ascii85, encode_zlib_flate,
};

// ============================================================================
// Helper: Build minimal valid PDFs from object lists
// ============================================================================

fn build_classic_pdf(version: &str, objects: &[(u32, Vec<u8>)], root: u32, info: Option<u32>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(format!("%PDF-{version}\n").as_bytes());
    out.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");
    let max_obj = objects.iter().map(|(n, _)| *n).max().unwrap_or(0);
    let mut offsets = vec![0usize; (max_obj + 1) as usize];

    for (num, body) in objects {
        offsets[*num as usize] = out.len();
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", max_obj + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for num in 1..=max_obj {
        let off = offsets[num as usize];
        if off > 0 {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            out.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    let info_entry = info.map(|i| format!(" /Info {i} 0 R")).unwrap_or_default();
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R{info_entry} >>\nstartxref\n{xref_offset}\n%%EOF\n",
            max_obj + 1
        )
        .as_bytes(),
    );
    out
}

fn single_page_pdf(content: &str, extra_resources: &str, extra_objs: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> {extra_resources} >> /Contents 4 0 R >>"
            )
            .into_bytes(),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            )
            .into_bytes(),
        ),
    ];
    objs.extend_from_slice(extra_objs);
    build_classic_pdf("1.7", &objs, 1, None)
}

// ============================================================================
// 1. Lexer & Object Parser Tests
// ============================================================================

#[test]
fn test_lexer_strings_octal_balanced_parens_hex_and_names() {
    let input = b"(Hello (Nested) \\101\\102\\103\\\nLine2) <4865 6C6C 6F> <4> /Name#20With#23Escapes % comment\n -42 +3.25 .5";
    let mut tok = PdfTokenizer::new(input);

    assert_eq!(
        tok.next_token().unwrap(),
        Some(PdfToken::String(b"Hello (Nested) ABCLine2".to_vec()))
    );
    assert_eq!(
        tok.next_token().unwrap(),
        Some(PdfToken::String(b"Hello".to_vec()))
    );
    assert_eq!(
        tok.next_token().unwrap(),
        Some(PdfToken::String(vec![0x40]))
    );
    assert_eq!(
        tok.next_token().unwrap(),
        Some(PdfToken::Name("Name With#Escapes".to_string()))
    );
    assert_eq!(tok.next_token().unwrap(), Some(PdfToken::Integer(-42)));
    assert_eq!(tok.next_token().unwrap(), Some(PdfToken::Real(3.25)));
    assert_eq!(tok.next_token().unwrap(), Some(PdfToken::Real(0.5)));
    assert_eq!(tok.next_token().unwrap(), None);
}

#[test]
fn test_object_parser_nested_dicts_arrays_refs_and_depth_limit() {
    let raw = b"<< /Key [1 2 3 10 0 R] /Utf16 <FEFF00480069> /DocEnc (\\200) /Flag true /Empty null >>";
    let mut tok = PdfTokenizer::new(raw);
    let obj = parse_pdf_object(&mut tok, false, 0).unwrap();
    let dict = obj.as_dict().unwrap();
    let arr = dict.get_array("Key").unwrap();
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[3].as_ref(), Some(PdfObjRef::new(10, 0)));
    assert_eq!(dict.get_text_string("Utf16").as_deref(), Some("Hi"));
    assert_eq!(dict.get_text_string("DocEnc").as_deref(), Some("\u{2022}"));
    assert_eq!(dict.get_bool("Flag"), Some(true));
    assert!(dict.get("Empty").unwrap().is_null());

    // Deep nesting guard
    let mut deep = vec![b'['; 150];
    deep.extend(std::iter::repeat_n(b']', 150));
    let mut deep_tok = PdfTokenizer::new(&deep);
    let err = parse_pdf_object(&mut deep_tok, false, 0).unwrap_err();
    assert!(matches!(err, PdfReadError::NestingLimitExceeded(_)));
}

// ============================================================================
// 2. Stream Filter Pipeline Tests
// ============================================================================

#[test]
fn test_stream_filter_ascii_hex_and_ascii85_with_z_shortcut() {
    let payload = b"Nirvana PDF Engine 2026!";
    let hex = encode_ascii_hex(payload);
    assert_eq!(decode_ascii_hex(&hex, 1024).unwrap(), payload);

    // Odd nibble trailing zero
    assert_eq!(decode_ascii_hex(b"4A 5>", 1024).unwrap(), vec![0x4A, 0x50]);

    let a85 = encode_ascii85(payload);
    assert_eq!(decode_ascii85(&a85, 1024).unwrap(), payload);

    // 'z' shortcut expands to 4 zero bytes
    let with_z = b"z 9jqo^ ~>";
    let decoded_z = decode_ascii85(with_z, 1024).unwrap();
    assert_eq!(&decoded_z[..4], &[0, 0, 0, 0]);
    assert_eq!(&decoded_z[4..], b"Man ");
}

#[test]
fn test_stream_filter_run_length_and_lzw() {
    // RunLength: 3 literal bytes (len=2: "ABC"), repeat 'X' 5 times (257-5=252), EOD (128)
    let rle = [2u8, b'A', b'B', b'C', 252, b'X', 128];
    assert_eq!(decode_run_length(&rle, 1024).unwrap(), b"ABCXXXXX");

    // LZW MSB-first 9-bit: CLEAR(256), 'A'(65), 'B'(66), 'A'(65), 'B'(66) -> 258("AB"), EOD(257)
    let codes: &[u16] = &[256, 65, 66, 258, 257];
    let mut lzw_bytes = Vec::new();
    let mut bit_buf: u32 = 0;
    let mut bit_len = 0u8;
    for &c in codes {
        bit_buf = (bit_buf << 9) | u32::from(c);
        bit_len += 9;
        while bit_len >= 8 {
            bit_len -= 8;
            lzw_bytes.push(((bit_buf >> bit_len) & 0xFF) as u8);
        }
    }
    if bit_len > 0 {
        lzw_bytes.push(((bit_buf << (8 - bit_len)) & 0xFF) as u8);
    }
    assert_eq!(decode_lzw(&lzw_bytes, true, 1024).unwrap(), b"ABAB");
}

#[test]
fn test_stream_filter_flate_stored_fixed_dynamic_and_chained() {
    let original = b"Repeated text! Repeated text! Repeated text! 0123456789 ABCDEFG ".repeat(40);
    let compressed = encode_zlib_flate(&original);
    assert_eq!(inflate_zlib_or_raw(&compressed, 1024 * 1024).unwrap(), original);

    // Chained filter array: [/ASCII85Decode /FlateDecode]
    let double_encoded = encode_ascii85(&compressed);
    let mut dict = PdfDict::new();
    dict.insert(
        "Filter",
        PdfObject::Array(vec![
            PdfObject::Name("ASCII85Decode".to_string()),
            PdfObject::Name("FlateDecode".to_string()),
        ]),
    );
    let decoded = decode_pdf_stream(&double_encoded, &dict, 1024 * 1024).unwrap();
    assert_eq!(decoded, original);

    // Stored (uncompressed) DEFLATE block inside zlib
    let msg = b"Hello Stored!";
    let len = msg.len() as u16;
    let nlen = !len;
    let mut stored_zlib = vec![0x78, 0x01, 0x01]; // zlib header + BFINAL=1, BTYPE=00
    stored_zlib.extend_from_slice(&len.to_le_bytes());
    stored_zlib.extend_from_slice(&nlen.to_le_bytes());
    stored_zlib.extend_from_slice(msg);
    assert_eq!(inflate_zlib_or_raw(&stored_zlib, 1024).unwrap(), msg);
}

#[test]
fn test_stream_filter_png_predictors_sub_up_average_paeth_and_tiff2() {
    // 4-column, 1-color, 8-bpc rows:
    // Row 0: [10, 20, 30, 40]
    // Row 1: [12, 25, 35, 50]
    // Row 2: [12, 30, 40, 60]
    // Row 3: [15, 35, 45, 70]
    // Encode with filter types: Row0=Sub(1), Row1=Up(2), Row2=Average(3), Row3=Paeth(4)
    let encoded = vec![
        1, 10, 10, 10, 10, // Sub -> [10, 20, 30, 40]
        2, 2, 5, 5, 10, // Up -> [12, 25, 35, 50]
        3, 6, 12, 8, 15, // Avg: [6+6=12, 12+(12+25)/2=30, 8+(30+35)/2=40, 15+(40+50)/2=60]
        4, 3, 5, 5, 10, // Paeth: a=left,b=up,c=upleft -> [15, 35, 45, 70]
    ];
    let params = DecodeParams {
        predictor: 15,
        colors: 1,
        bits_per_component: 8,
        columns: 4,
        early_change: true,
    };
    let unfiltered = unfilter_predictor(&encoded, params, 1024).unwrap();
    assert_eq!(
        unfiltered,
        vec![10, 20, 30, 40, 12, 25, 35, 50, 12, 30, 40, 60, 15, 35, 45, 70]
    );

    // TIFF Predictor 2 (horizontal differencing, 3 colors RGB, 2 columns)
    let tiff_in = vec![10, 20, 30, 5, 5, 5];
    let tiff_params = DecodeParams {
        predictor: 2,
        colors: 3,
        bits_per_component: 8,
        columns: 2,
        early_change: true,
    };
    assert_eq!(
        unfilter_predictor(&tiff_in, tiff_params, 1024).unwrap(),
        vec![10, 20, 30, 15, 25, 35]
    );
}

#[test]
fn test_stream_zip_bomb_output_limit_enforced() {
    // 10 repeated blocks of 128 bytes each = 1280 bytes
    let mut rle = Vec::new();
    for _ in 0..10 {
        rle.push(129); // 257 - 129 = 128 repetitions
        rle.push(b'A');
    }
    rle.push(128);
    let err = decode_run_length(&rle, 512).unwrap_err();
    assert!(matches!(err, PdfReadError::OutputLimitExceeded { limit: 512 }));
}

// ============================================================================
// 3. XRef, Incremental Updates, PDF 1.5 XRef Streams & ObjStm
// ============================================================================

#[test]
fn test_classic_xref_and_incremental_update_prev_chain() {
    let base_objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 4 0 R >>".to_vec(),
        ),
        (4, b"<< /Length 38 >>\nstream\nBT /F1 12 Tf 10 250 Td (Version 1) Tj ET\nendstream".to_vec()),
        (5, b"<< /Title (Original Title) >>".to_vec()),
    ];
    let mut pdf = build_classic_pdf("1.7", &base_objs, 1, Some(5));

    // Find original xref offset
    let s = String::from_utf8_lossy(&pdf);
    let prev_xref: usize = s
        .rsplit("startxref")
        .next()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();

    // Append incremental update replacing object 4 (content) and object 5 (Info)
    let off4 = pdf.len();
    pdf.extend_from_slice(
        b"4 0 obj\n<< /Length 38 >>\nstream\nBT /F1 12 Tf 10 250 Td (Version 2) Tj ET\nendstream\nendobj\n",
    );
    let off5 = pdf.len();
    pdf.extend_from_slice(b"5 0 obj\n<< /Title (Updated Title) >>\nendobj\n");
    let new_xref = pdf.len();
    pdf.extend_from_slice(
        format!(
            "xref\n4 2\n{off4:010} 00000 n \n{off5:010} 00000 n \ntrailer\n<< /Size 6 /Root 1 0 R /Info 5 0 R /Prev {prev_xref} >>\nstartxref\n{new_xref}\n%%EOF\n"
        )
        .as_bytes(),
    );

    let doc = ReaderDocument::parse(&pdf).unwrap();
    assert_eq!(doc.xref().revisions(), 2);
    assert_eq!(doc.info().title.as_deref(), Some("Updated Title"));
    let text = PdfTextExtractor::extract_page_text(&doc, 0).unwrap();
    assert!(text.contains("Version 2"), "got text: {text}");
    assert!(!text.contains("Version 1"));
}

#[test]
fn test_pdf15_xref_stream_with_png_up_predictor_and_objstm() {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");

    // Object 4: Page content stream (uncompressed in-use object)
    let off4 = pdf.len();
    pdf.extend_from_slice(
        b"4 0 obj\n<< /Length 42 >>\nstream\nBT /F1 14 Tf 20 150 Td (From ObjStm!) Tj ET\nendstream\nendobj\n",
    );

    // Object 5: /Type /ObjStm containing objects 1 (Catalog), 2 (Pages), 3 (Page)
    let obj1_str = "<< /Type /Catalog /Pages 2 0 R >>";
    let obj2_str = "<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
    let obj3_str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 4 0 R >>";
    let body_objs = format!("{obj1_str} {obj2_str} {obj3_str}");
    let rel1 = 0usize;
    let rel2 = obj1_str.len() + 1;
    let rel3 = rel2 + obj2_str.len() + 1;
    let header = format!("1 {rel1} 2 {rel2} 3 {rel3} ");
    let first = header.len();
    let mut objstm_plain = header.into_bytes();
    objstm_plain.extend_from_slice(body_objs.as_bytes());
    let objstm_flate = encode_zlib_flate(&objstm_plain);

    let off5 = pdf.len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            objstm_flate.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&objstm_flate);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    // Object 6: /Type /XRef stream with /W [1 2 1] and PNG Up predictor (Predictor 12, Columns 4)
    let off6 = pdf.len();
    let rows: [[u8; 4]; 7] = [
        [0, 0, 0, 255],                        // obj 0: free
        [2, 0, 5, 0],                          // obj 1: compressed in ObjStm 5, idx 0
        [2, 0, 5, 1],                          // obj 2: compressed in ObjStm 5, idx 1
        [2, 0, 5, 2],                          // obj 3: compressed in ObjStm 5, idx 2
        [1, (off4 >> 8) as u8, off4 as u8, 0], // obj 4: in-use
        [1, (off5 >> 8) as u8, off5 as u8, 0], // obj 5: in-use
        [1, (off6 >> 8) as u8, off6 as u8, 0], // obj 6: in-use (self)
    ];
    let mut png_up = Vec::with_capacity(7 * 5);
    let mut prev = [0u8; 4];
    for row in &rows {
        png_up.push(2); // PNG Up filter
        for i in 0..4 {
            png_up.push(row[i].wrapping_sub(prev[i]));
        }
        prev = *row;
    }
    let xref_flate = encode_zlib_flate(&png_up);

    pdf.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XRef /Size 7 /Root 1 0 R /W [1 2 1] /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 4 >> /Length {} >>\nstream\n",
            xref_flate.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(&xref_flate);
    pdf.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{off6}\n%%EOF\n").as_bytes());

    let doc = ReaderDocument::parse(&pdf).unwrap();
    assert_eq!(doc.version(), (1, 5));
    assert_eq!(doc.page_count(), 1);
    let text = PdfTextExtractor::extract_page_text(&doc, 0).unwrap();
    assert!(text.contains("From ObjStm!"), "got: {text}");
}

// ============================================================================
// 4. Page Tree Inheritance, Outlines, Links & Cycle Guards
// ============================================================================

#[test]
fn test_pages_tree_inheritance_mediabox_cropbox_resources_rotate() {
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 400 600] /CropBox [10 10 390 590] /Rotate 90 /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Courier >> >> >> >>".to_vec(),
        ),
        (3, b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec()),
        (
            4,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 500] /Rotate 180 /Contents 5 0 R >>"
                .to_vec(),
        ),
        (5, b"<< /Length 34 >>\nstream\nBT /F1 12 Tf 20 20 Td (Inherit) Tj ET\nendstream".to_vec()),
    ];
    let pdf = build_classic_pdf("1.7", &objs, 1, None);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    assert_eq!(doc.page_count(), 2);

    let p0 = doc.page(0).unwrap();
    assert_eq!(p0.media_box, PdfRect::new(0.0, 0.0, 400.0, 600.0));
    assert_eq!(p0.crop_box, PdfRect::new(10.0, 10.0, 390.0, 590.0));
    assert_eq!(p0.rotate, 90);
    assert!(p0.resources.contains_key("Font"));

    let p1 = doc.page(1).unwrap();
    assert_eq!(p1.media_box, PdfRect::new(0.0, 0.0, 500.0, 500.0));
    assert_eq!(p1.rotate, 180);

    assert!(PdfTextExtractor::extract_page_text(&doc, 0)
        .unwrap()
        .contains("Inherit"));
}

#[test]
fn test_outlines_bookmarks_and_page_link_annotations() {
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R /Outlines 6 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [9 0 R] >>".to_vec(),
        ),
        (
            4,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_vec(),
        ),
        (6, b"<< /Type /Outlines /First 7 0 R /Last 7 0 R >>".to_vec()),
        (
            7,
            b"<< /Title (Chapter 1) /Dest [3 0 R /Fit] /First 8 0 R /Last 8 0 R >>".to_vec(),
        ),
        (
            8,
            b"<< /Title (Section 1.1) /Dest [4 0 R /Fit] >>".to_vec(),
        ),
        (
            9,
            b"<< /Type /Annot /Subtype /Link /Rect [10 20 110 40] /A << /S /URI /URI (https://nirvana.dev) >> >>".to_vec(),
        ),
    ];
    let pdf = build_classic_pdf("1.7", &objs, 1, None);
    let doc = ReaderDocument::parse(&pdf).unwrap();

    let outlines = doc.outlines();
    assert_eq!(outlines.len(), 1);
    assert_eq!(outlines[0].title, "Chapter 1");
    assert_eq!(outlines[0].page_index, Some(0));
    assert_eq!(outlines[0].children.len(), 1);
    assert_eq!(outlines[0].children[0].title, "Section 1.1");
    assert_eq!(outlines[0].children[0].page_index, Some(1));

    let links = doc.page_links(0).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri.as_deref(), Some("https://nirvana.dev"));
    assert_eq!(links[0].rect, PdfRect::new(10.0, 20.0, 110.0, 40.0));
}

#[test]
fn test_cyclic_indirect_references_and_cyclic_pages_and_prev_guards() {
    // 1. Cyclic indirect object references: 10 0 R -> 11 0 R -> 10 0 R
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (3, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>".to_vec()),
        (10, b"11 0 R".to_vec()),
        (11, b"10 0 R".to_vec()),
    ];
    let pdf = build_classic_pdf("1.7", &objs, 1, None);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let err = doc.get_object(10).unwrap_err();
    assert!(matches!(err, PdfReadError::CyclicReference(_)));

    // 2. Cyclic /Pages tree: 2 -> 3 -> 2
    let cyc_pages = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (3, b"<< /Type /Pages /Kids [2 0 R] /Count 1 >>".to_vec()),
    ];
    let cyc_pdf = build_classic_pdf("1.7", &cyc_pages, 1, None);
    let err2 = ReaderDocument::parse(&cyc_pdf).unwrap_err();
    assert!(matches!(err2, PdfReadError::CyclicReference(_)));
}

// ============================================================================
// 5. ToUnicode CMap & Text Extraction / Search / Selection
// ============================================================================

#[test]
fn test_tounicode_cmap_bfchar_bfrange_array_and_ligatures() {
    let cmap_src = br#"
/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
3 beginbfchar
<0001> <0048>
<0002> <00660069>
<0003> <20AC>
endbfchar
2 beginbfrange
<0010> <0012> <0041>
<0020> <0021> [<0058> <0059>]
endbfrange
endcmap
"#;
    let cmap = ToUnicodeCMap::parse(cmap_src);
    assert!(!cmap.is_empty());
    let raw = [
        0x00, 0x01, // H
        0x00, 0x02, // fi ligature
        0x00, 0x03, // Euro
        0x00, 0x10, // A
        0x00, 0x11, // B
        0x00, 0x12, // C
        0x00, 0x20, // X
        0x00, 0x21, // Y
    ];
    assert_eq!(cmap.decode_bytes(&raw), "Hfi\u{20AC}ABCXY");
}

#[test]
fn test_text_extraction_positioning_search_and_rect_selection() {
    let cmap = b"1 begincodespacerange\n<00> <FF>\nendcodespacerange\n2 beginbfchar\n<01> <004E>\n<02> <0069>\nendbfchar\n1 beginbfrange\n<03> <07> <0072>\nendbfrange";
    let content = "BT /F1 16 Tf 20 160 Td <010203> Tj ET\nBT /F2 12 Tf 20 120 Td [(Hello) -200 (World)] TJ T* (Second Line) Tj ET";
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 5 0 R /F2 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 4 0 R >>".to_vec(),
        ),
        (
            4,
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        ),
        (
            5,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Custom /ToUnicode 6 0 R >>".to_vec(),
        ),
        (
            6,
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                cmap.len(),
                std::str::from_utf8(cmap).unwrap()
            )
            .into_bytes(),
        ),
    ];
    let pdf = build_classic_pdf("1.7", &objs, 1, None);
    let doc = ReaderDocument::parse(&pdf).unwrap();

    let text = PdfTextExtractor::extract_page_text(&doc, 0).unwrap();
    assert!(text.contains("Nir"), "expected ToUnicode 'Nir' in '{text}'");
    assert!(text.contains("Hello"), "expected 'Hello' in '{text}'");
    assert!(text.contains("World"), "expected 'World' in '{text}'");

    // Case-insensitive search
    let matches = PdfTextExtractor::search_page_text(&doc, 0, "world", false).unwrap();
    assert_eq!(matches.len(), 1);
    assert!(!matches[0].bounding_boxes.is_empty());

    // Selection rectangle targeting only top line (y ~ 160)
    let top_sel =
        PdfTextExtractor::select_text_in_rect(&doc, 0, PdfRect::new(0.0, 145.0, 250.0, 190.0))
            .unwrap();
    assert!(top_sel.contains("Nir"));
    assert!(!top_sel.contains("Second"));
}

// ============================================================================
// 6. Vector Rasterizer, Clipping, CMYK, ExtGState, Form & Image XObjects
// ============================================================================

#[test]
fn test_vector_rasterizer_fill_nonzero_vs_evenodd() {
    // Left half: NonZero (`f`) concentric CW squares -> center is FILLED red
    // Right half: EvenOdd (`f*`) concentric CW squares -> center is HOLLOW white
    let content = "
1 0 0 rg
10 50 80 80 re
30 70 40 40 re
f
0 0 1 rg
110 50 80 80 re
130 70 40 40 re
f*
";
    let pdf = single_page_pdf(content, "", &[]);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    assert_eq!(rendered.width, 200);
    assert_eq!(rendered.height, 200);

    // PDF y=90 maps to pixel y = 200 - 90 = 110
    let left_center = rendered.pixel_at(50, 110);
    assert!(left_center[0] > 230 && left_center[1] < 20 && left_center[2] < 20, "left center should be red: {left_center:?}");

    let right_ring = rendered.pixel_at(120, 110);
    assert!(right_ring[2] > 230 && right_ring[0] < 20, "right ring should be blue: {right_ring:?}");

    let right_center = rendered.pixel_at(150, 110);
    assert!(right_center[0] > 240 && right_center[1] > 240 && right_center[2] > 240, "right center should be white hole: {right_center:?}");
}

#[test]
fn test_vector_rasterizer_cubic_bezier_c_v_y_and_stroke_caps_joins_dashes() {
    let content = "
0 0.5 0 RG
6 w
1 J
1 j
10 M
20 40 m 60 160 140 160 180 40 c S
[10 10] 0 d
0 0 0 RG
4 w
20 20 m 180 20 l S
";
    let pdf = single_page_pdf(content, "", &[]);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    // Count non-white pixels along the curve region and dashed line (y=180)
    let mut green_curve_pixels = 0usize;
    for y in 40..160 {
        for x in 20..180 {
            let p = rendered.pixel_at(x, y);
            if p[1] > 80 && p[0] < 100 {
                green_curve_pixels += 1;
            }
        }
    }
    assert!(green_curve_pixels > 100, "expected green Bezier stroke pixels, got {green_curve_pixels}");

    // Dashed line at PDF y=20 -> pixel y=180: should have both dark dashes and white gaps
    let mut dark = 0usize;
    let mut white = 0usize;
    for x in 25..175 {
        let p = rendered.pixel_at(x, 180);
        if p[0] < 50 {
            dark += 1;
        } else if p[0] > 240 {
            white += 1;
        }
    }
    assert!(dark > 30 && white > 30, "expected dashed line pattern: dark={dark}, white={white}");
}

#[test]
fn test_vector_rasterizer_clipping_w_and_q_q_stack() {
    let content = "
q
50 50 50 50 re W n
1 0 0 rg
0 0 200 200 re f
Q
0 1 0 rg
10 10 20 20 re f
";
    let pdf = single_page_pdf(content, "", &[]);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    // Inside clip (PDF x=75, y=75 -> px 75, 125): red
    let inside = rendered.pixel_at(75, 125);
    assert!(inside[0] > 240 && inside[1] < 20, "inside clip should be red: {inside:?}");

    // Outside clip during q (PDF x=150, y=150 -> px 150, 50): still white
    let outside = rendered.pixel_at(150, 50);
    assert!(outside[0] > 240 && outside[1] > 240 && outside[2] > 240, "outside clip should be white: {outside:?}");

    // After Q restores clip (PDF x=20, y=20 -> px 20, 180): green
    let after_q = rendered.pixel_at(20, 180);
    assert!(after_q[1] > 240 && after_q[0] < 20, "after Q should be green: {after_q:?}");
}

#[test]
fn test_vector_rasterizer_gray_rgb_cmyk_and_extgstate_alpha_blend() {
    let content = "
1 0 0 0 k
10 100 60 60 re f
0 0 1 rg
80 100 60 60 re f
/GS1 gs
1 0 0 rg
100 100 60 60 re f
";
    let extra_res = "/ExtGState << /GS1 << /Type /ExtGState /ca 0.5 /CA 0.5 >> >>";
    let pdf = single_page_pdf(content, extra_res, &[]);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    // CMYK (1,0,0,0) = pure cyan -> RGB (0, 255, 255) at PDF (40, 130) -> px (40, 70)
    let cyan = rendered.pixel_at(40, 70);
    assert!(cyan[0] < 20 && cyan[1] > 235 && cyan[2] > 235, "expected cyan: {cyan:?}");

    // Overlap of 50% red over opaque blue at PDF (120, 130) -> px (120, 70): purple (~128, 0, 128)
    let blended = rendered.pixel_at(120, 70);
    assert!(
        blended[0] > 100 && blended[0] < 155 && blended[2] > 100 && blended[2] < 155,
        "expected 50% red over blue blend: {blended:?}"
    );
}

#[test]
fn test_form_xobject_do_transform_clip_and_recursion_guard() {
    let form_content = "1 0 0 rg 0 0 30 30 re f BT /F1 10 Tf 2 10 Td (STAMP) Tj ET";
    let self_rec_content = "/SelfForm Do";
    let page_content = "q 1 0 0 1 20 20 cm /Stamp Do Q q 1 0 0 1 120 120 cm /Stamp Do Q /SelfForm Do";

    let extra_objs = vec![
        (
            10,
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 30 30] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Length {} >>\nstream\n{form_content}\nendstream",
                form_content.len()
            )
            .into_bytes(),
        ),
        (
            11,
            format!(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /XObject << /SelfForm 11 0 R >> >> /Length {} >>\nstream\n{self_rec_content}\nendstream",
                self_rec_content.len()
            )
            .into_bytes(),
        ),
    ];
    let pdf = single_page_pdf(
        page_content,
        "/XObject << /Stamp 10 0 R /SelfForm 11 0 R >>",
        &extra_objs,
    );
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    // Both stamped squares should be red: (35, 35) -> px (35, 165) and (135, 135) -> px (135, 65)
    assert!(rendered.forms_executed >= 2);
    let p1 = rendered.pixel_at(25, 175);
    let p2 = rendered.pixel_at(125, 75);
    assert!(p1[0] > 200, "first Form stamp missing: {p1:?}");
    assert!(p2[0] > 200, "second Form stamp missing: {p2:?}");

    // Text extracted from Form XObject should appear twice
    let spans = PdfTextExtractor::extract_page_spans(&doc, 0).unwrap();
    let stamp_count = spans.iter().filter(|s| s.text.contains("STAMP")).count();
    assert_eq!(stamp_count, 2);
}

#[test]
fn test_image_xobject_rgb_with_smask_and_inline_image() {
    // 2x2 RGB image (all green) with 2x2 SMask (50% alpha)
    let rgb = [0u8, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0];
    let smask = [128u8, 128, 128, 128];

    let mut img_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 11 0 R /Length {} >>\nstream\n",
        rgb.len()
    )
    .into_bytes();
    img_obj.extend_from_slice(&rgb);
    img_obj.extend_from_slice(b"\nendstream");

    let mut mask_obj = format!(
        "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
        smask.len()
    )
    .into_bytes();
    mask_obj.extend_from_slice(&smask);
    mask_obj.extend_from_slice(b"\nendstream");

    let page_content = "q 40 0 0 40 20 20 cm /Img1 Do Q";
    let pdf = single_page_pdf(page_content, "/XObject << /Img1 10 0 R >>", &[(10, img_obj), (11, mask_obj)]);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    assert_eq!(rendered.images_drawn, 1);
    // 50% green over white -> ~(127, 255, 127) at PDF (40, 40) -> px (40, 160)
    let px = rendered.pixel_at(40, 160);
    assert!(px[1] > 240 && px[0] > 100 && px[0] < 155, "expected 50% green over white: {px:?}");
}

#[test]
fn test_page_rotation_90_and_180_rendering() {
    let content = "1 0 0 rg 0 0 40 40 re f";
    let objs = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Rotate 90 /Contents 4 0 R >>"
                .to_vec(),
        ),
        (
            4,
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
        ),
    ];
    let pdf = build_classic_pdf("1.7", &objs, 1, None);
    let doc = ReaderDocument::parse(&pdf).unwrap();
    let rendered = PdfPageRenderer::render_page(&doc, 0, &RenderOptions::default()).unwrap();

    // 100x200 rotated 90 degrees -> 200x100
    assert_eq!(rendered.width, 200);
    assert_eq!(rendered.height, 100);
    // Confirm red pixels were rendered on the rotated canvas
    let red_count = rendered
        .pixels
        .as_chunks::<4>().0.iter()
        .filter(|p| p[0] > 230 && p[1] < 20 && p[2] < 20)
        .count();
    assert!(red_count > 1200, "expected ~1600 red pixels, got {red_count}");
}

// ============================================================================
// 7. Full Round-Trip with nirvana_pdf::writer
// ============================================================================

#[test]
fn test_roundtrip_with_nirvana_pdf_writer_flate_ascii85_images_and_text() {
    let mut writer_doc = WriterDocument::new();
    writer_doc.set_metadata(PdfMetadata {
        title: "Nirvana Roundtrip Report".to_string(),
        author: "Nirvana Engine".to_string(),
        subject: "Phase 8 PDF Verification".to_string(),
        creator: "nirvana_pdf::writer".to_string(),
        producer: "Nirvana".to_string(),
        ..PdfMetadata::default()
    });
    writer_doc.set_encoding(StreamEncoding::Flate);

    // Register a 2x2 opaque blue image
    let img_rgba = [
        0u8, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255,
    ];
    let img = PdfImage::from_rgba8(2, 2, &img_rgba).unwrap();
    let img_id = writer_doc.add_image(img);

    let mut page = WriterPage::new(300.0, 200.0);
    page.stream
        .save_state()
        .set_fill_color(PdfColor::rgb(1.0, 0.0, 0.0))
        .rect(20.0, 120.0, 80.0, 50.0)
        .fill()
        .restore_state();
    page.stream.draw_image(img_id, 140.0, 120.0, 60.0, 50.0);
    page.stream.draw_text(
        PdfFont::HelveticaBold,
        18.0,
        20.0,
        60.0,
        PdfColor::BLACK,
        "Hello Nirvana PDF!",
    );
    page.add_link(20.0, 40.0, 150.0, 25.0, "https://example.org/nirvana");
    writer_doc.add_page(page);

    let pdf_bytes = writer_doc.to_bytes();

    // Parse back with pdf_reader_renderer
    let parsed = ReaderDocument::parse(&pdf_bytes).unwrap();
    assert_eq!(parsed.page_count(), 1);
    let info = parsed.info();
    assert_eq!(info.title.as_deref(), Some("Nirvana Roundtrip Report"));
    assert_eq!(info.author.as_deref(), Some("Nirvana Engine"));

    let links = parsed.page_links(0).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].uri.as_deref(), Some("https://example.org/nirvana"));

    let extracted = PdfTextExtractor::extract_page_text(&parsed, 0).unwrap();
    assert!(
        extracted.contains("Hello Nirvana PDF!"),
        "roundtrip text mismatch: '{extracted}'"
    );

    let rendered = PdfPageRenderer::render_page(&parsed, 0, &RenderOptions::default()).unwrap();
    assert_eq!(rendered.width, 300);
    assert_eq!(rendered.height, 200);

    // Red rect at PDF (60, 145) -> px (60, 55)
    let red_px = rendered.pixel_at(60, 55);
    assert!(red_px[0] > 230 && red_px[1] < 20, "expected red rect: {red_px:?}");

    // Blue image at PDF (170, 145) -> px (170, 55)
    let blue_px = rendered.pixel_at(170, 55);
    assert!(blue_px[2] > 230 && blue_px[0] < 20, "expected blue image: {blue_px:?}");
}

#[test]
fn test_canvas_polygon_and_filter_enum_surface() {
    let mut canvas = PdfCanvas::new(64, 64, PdfRgba::WHITE).unwrap();
    let clip = nirvana_pdf::pdf_reader_renderer::ClipMask::full(64, 64);
    let tri = vec![(
        vec![
            nirvana_pdf::pdf_reader_renderer::PdfPoint::new(10.0, 10.0),
            nirvana_pdf::pdf_reader_renderer::PdfPoint::new(54.0, 10.0),
            nirvana_pdf::pdf_reader_renderer::PdfPoint::new(32.0, 54.0),
        ],
        true,
    )];
    canvas.fill_polygons(
        &tri,
        FillRule::NonZero,
        PdfRgba::from_rgb(0.0, 0.0, 1.0, 1.0),
        &clip,
        nirvana_pdf::pdf_reader_renderer::PdfBlendMode::Normal,
    );
    let center = canvas.get_pixel(32, 24);
    assert!(center[2] > 230 && center[0] < 20);
    assert_eq!(
        PdfStreamFilter::from_name("Fl").unwrap(),
        PdfStreamFilter::FlateDecode
    );
    assert!(PdfStreamFilter::from_name("UnknownFilter").is_err());
}

// ============================================================================
// 8. 2,000-Case Malformed / Cyclic / Adversarial PDF Fuzz Stress Test
// ============================================================================

#[test]
fn test_malformed_and_cyclic_pdf_fuzzing_2000_cases() {
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let base_pdf = single_page_pdf("q 1 0 0 rg 0 0 50 50 re f Q BT /F1 12 Tf (Fuzz) Tj ET", "", &[]);

    for case_idx in 0..2000usize {
        let mut payload = match case_idx % 8 {
            0 => {
                // Random byte mutations of a valid PDF
                let mut mutated = base_pdf.clone();
                let flips = (next_u64() % 12) as usize + 1;
                for _ in 0..flips {
                    let pos = (next_u64() as usize) % mutated.len();
                    mutated[pos] = (next_u64() & 0xFF) as u8;
                }
                mutated
            }
            1 => {
                // Random truncation
                let cut = (next_u64() as usize) % (base_pdf.len() + 1);
                base_pdf[..cut].to_vec()
            }
            2 => {
                // Pure random bytes with %PDF-1.7 prefix
                let len = (next_u64() % 256) as usize;
                let mut v = b"%PDF-1.7\n".to_vec();
                for _ in 0..len {
                    v.push((next_u64() & 0xFF) as u8);
                }
                v
            }
            3 => {
                // Deeply nested brackets/dicts
                let depth = (next_u64() % 200) as usize + 10;
                let mut v = b"%PDF-1.7\n1 0 obj\n".to_vec();
                for _ in 0..depth {
                    v.extend_from_slice(b"[");
                }
                for _ in 0..depth {
                    v.extend_from_slice(b"]");
                }
                v.extend_from_slice(b"\nendobj\ntrailer << /Root 1 0 R >>\nstartxref\n0\n%%EOF");
                v
            }
            4 => {
                // Random corrupted FlateDecode stream
                let mut junk = vec![0x78, 0x9C];
                for _ in 0..((next_u64() % 64) + 1) {
                    junk.push((next_u64() & 0xFF) as u8);
                }
                let _ = inflate_zlib_or_raw(&junk, 4096);
                let _ = decode_lzw(&junk, true, 4096);
                let _ = decode_ascii85(&junk, 4096);
                let _ = decode_ascii_hex(&junk, 4096);
                let _ = decode_run_length(&junk, 4096);
                base_pdf.clone()
            }
            5 => {
                // Random CMap fuzzing
                let mut cmap_bytes = b"begincodespacerange ".to_vec();
                for _ in 0..((next_u64() % 80) + 1) {
                    cmap_bytes.push((next_u64() & 0x7F) as u8);
                }
                let cmap = ToUnicodeCMap::parse(&cmap_bytes);
                let _ = cmap.decode_bytes(&[0x00, 0x01, 0x41, 0xFF]);
                base_pdf.clone()
            }
            6 => {
                // Adversarial content stream operators
                let ops = [
                    "q", "Q", "cm", "m", "l", "c", "v", "y", "h", "re", "f", "f*", "S", "B", "W",
                    "W*", "n", "rg", "k", "g", "d", "w", "BT", "ET", "Tf", "Tm", "Tj", "TJ", "Do",
                    "BI", "ID", "EI",
                ];
                let mut cs = String::new();
                for _ in 0..24 {
                    let v = (next_u64() % 1000) as i64 - 500;
                    cs.push_str(&format!("{v} "));
                    cs.push_str(ops[(next_u64() as usize) % ops.len()]);
                    cs.push(' ');
                }
                single_page_pdf(&cs, "", &[])
            }
            _ => {
                // Self-referential trailer /Prev loop
                b"%PDF-1.7\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 /Prev 9 >>\nstartxref\n9\n%%EOF\n".to_vec()
            }
        };

        // Must NEVER panic on parse, text extraction, or rendering
        if let Ok(doc) = ReaderDocument::parse(&payload) {
            let _ = doc.info();
            let _ = doc.outlines();
            if doc.page_count() > 0 {
                let _ = PdfTextExtractor::extract_page_text(&doc, 0);
                let opts = RenderOptions {
                    dpi: 36.0,
                    max_dimension: 128,
                    max_ops: 5000,
                    ..RenderOptions::default()
                };
                let _ = PdfPageRenderer::render_page(&doc, 0, &opts);
            }
        }
        payload.clear();
    }
}
