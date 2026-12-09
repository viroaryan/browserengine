//! The engine's own WOFF / WOFF2 decoder. WOFF 1.0 is round-tripped from the bundled
//! font; WOFF2 files (with transformed glyf/loca/hmtx) found in `WOFF2_EXTRA_DIR` are
//! compared with the `wuff` reference: every table, every glyph outline and metric.

use nirvana_font::font::DEFAULT_FONT_BYTES;
use nirvana_font::woff::{decode_woff1, decode_woff2};
use rustybuzz::ttf_parser::{self, Face, GlyphId, OutlineBuilder, Tag};

const LIMIT: usize = 32 << 20;

fn tables(sfnt: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let n = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
    (0..n)
        .map(|i| {
            let e = 12 + i * 16;
            let tag: [u8; 4] = sfnt[e..e + 4].try_into().unwrap();
            let off = u32::from_be_bytes(sfnt[e + 8..e + 12].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(sfnt[e + 12..e + 16].try_into().unwrap()) as usize;
            let mut d = sfnt[off..off + len].to_vec();
            if &tag == b"head" {
                d[8..12].fill(0); // checksum adjustment depends on layout
            }
            (tag, d)
        })
        .collect()
}

#[test]
fn woff1_round_trips_the_bundled_font() {
    let ttf = DEFAULT_FONT_BYTES;
    let src = tables(ttf);
    let n = src.len();
    // A WOFF 1.0 file with stored (uncompressed) tables.
    let mut w = Vec::new();
    w.extend_from_slice(b"wOFF");
    w.extend_from_slice(&ttf[..4]);
    w.extend_from_slice(&[0; 4]);
    w.extend_from_slice(&(n as u16).to_be_bytes());
    w.extend_from_slice(&[0; 2 + 4 + 4 + 20]);
    let mut off = 44 + 20 * n;
    let mut body = Vec::new();
    for (tag, d) in &src {
        w.extend_from_slice(tag);
        w.extend_from_slice(&(off as u32).to_be_bytes());
        w.extend_from_slice(&(d.len() as u32).to_be_bytes());
        w.extend_from_slice(&(d.len() as u32).to_be_bytes());
        w.extend_from_slice(&[0; 4]);
        body.extend_from_slice(d);
        body.resize(body.len().div_ceil(4) * 4, 0);
        off = 44 + 20 * n + body.len();
    }
    w.extend_from_slice(&body);
    let out = decode_woff1(&w, LIMIT).unwrap();
    assert_eq!(tables(&out), src);
    assert!(Face::parse(&out, 0).is_ok());
    // Whole-font checksum must come out as the magic constant.
    let sum = out.chunks(4).fold(0u32, |a, c| {
        let mut b = [0u8; 4];
        b[..c.len()].copy_from_slice(c);
        a.wrapping_add(u32::from_be_bytes(b))
    });
    assert_eq!(sum, 0xB1B0_AFBA);
}

#[test]
fn garbage_is_rejected_without_panicking() {
    assert!(decode_woff2(b"wOF2\0\0\0\0", LIMIT).is_err());
    assert!(decode_woff1(b"wOFF", LIMIT).is_err());
    let mut seed = 0x1234_5678u32;
    for len in [48usize, 64, 200, 1000] {
        let mut b = vec![0u8; len];
        b[..4].copy_from_slice(b"wOF2");
        for x in b.iter_mut().skip(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *x = seed as u8;
        }
        let _ = decode_woff2(&b, LIMIT);
    }
}

#[derive(Default, PartialEq, Debug)]
struct Path(Vec<(char, i32, i32)>);

impl OutlineBuilder for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(('M', x as i32, y as i32));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(('L', x as i32, y as i32));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.push(('Q', x1 as i32, y1 as i32));
        self.0.push(('q', x as i32, y as i32));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.push(('C', x1 as i32, y1 as i32));
        self.0.push(('c', x2 as i32, y2 as i32));
        self.0.push(('c', x as i32, y as i32));
    }
    fn close(&mut self) {
        self.0.push(('Z', 0, 0));
    }
}

#[test]
fn woff2_matches_reference() {
    let Some(dir) = std::env::var_os("WOFF2_EXTRA_DIR") else { return };
    let mut checked = 0;
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "woff2") {
            continue;
        }
        let bytes = std::fs::read(&p).unwrap();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let t = std::time::Instant::now();
        let reference = wuff::decompress_woff2(&bytes).unwrap();
        let ref_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let ours = decode_woff2(&bytes, LIMIT).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let (a, b) = (Face::parse(&ours, 0).unwrap(), Face::parse(&reference, 0).unwrap());
        assert_eq!(a.number_of_glyphs(), b.number_of_glyphs(), "{name}");
        // Untransformed tables are byte-identical.
        for (tag, data) in tables(&reference) {
            if matches!(&tag, b"glyf" | b"loca" | b"hmtx") {
                continue;
            }
            let mine = a.raw_face().table(Tag::from_bytes(&tag)).unwrap_or_else(|| panic!("{name}: missing {tag:?}"));
            let mut mine = mine.to_vec();
            if &tag == b"head" {
                mine[8..12].fill(0);
            }
            assert!(mine == data, "{name}: table {} differs", String::from_utf8_lossy(&tag));
        }
        // Rebuilt glyphs: same outlines, boxes and metrics.
        for g in 0..a.number_of_glyphs() {
            let id = GlyphId(g);
            let (mut pa, mut pb) = (Path::default(), Path::default());
            let ba = a.outline_glyph(id, &mut pa);
            let bb = b.outline_glyph(id, &mut pb);
            assert_eq!(ba, bb, "{name}: glyph {g} bbox");
            assert_eq!(pa, pb, "{name}: glyph {g} outline");
            assert_eq!(a.glyph_hor_advance(id), b.glyph_hor_advance(id), "{name}: glyph {g} advance");
            assert_eq!(a.glyph_hor_side_bearing(id), b.glyph_hor_side_bearing(id), "{name}: glyph {g} lsb");
        }
        let _ = ttf_parser::Width::Normal;
        // The engine's face draws real glyphs (variable fonts at their default instance).
        let font = nirvana_font::font::Font::from_bytes(&ours).unwrap();
        if font.has_glyph('H') {
            let g = font.rasterize_glyph('H', 24.0);
            assert!(g.alpha_mask.iter().any(|&a| a > 0), "{name}: 'H' rasterizes empty");
        }
        eprintln!("{name}: {} glyphs, {} -> {} bytes in {ms:.2} ms (reference {ref_ms:.2} ms)", a.number_of_glyphs(), bytes.len(), ours.len());
        checked += 1;
    }
    eprintln!("checked {checked} WOFF2 fonts");
}

fn brotli_store_single_block(payload: &[u8]) -> Vec<u8> {
    assert!(!payload.is_empty() && payload.len() <= (1 << 20));
    // WBITS=16 (0, bit 0), ISLAST=0 (bit 1), MNIBBLES=5 (0b01, bits 2..3),
    // MLEN-1 (20 bits, bits 4..23), ISUNCOMPRESSED=1 (bit 24), 7 zero pad bits -> 32 bits total.
    let mut header: u32 = 0;
    header |= 0b01 << 2; // MNIBBLES = 5 (20 bits)
    header |= ((payload.len() as u32) - 1) << 4;
    header |= 1 << 24; // ISUNCOMPRESSED
    let mut out = Vec::with_capacity(4 + payload.len() + 1);
    out.extend_from_slice(&header.to_le_bytes());
    out.extend_from_slice(payload);
    out.push(0x03); // ISLAST=1, ISLASTEMPTY=1
    out
}

fn push_u255(out: &mut Vec<u8>, v: u16) {
    if v < 253 {
        out.push(v as u8);
    } else if v < 253 + 256 {
        out.push(255);
        out.push((v - 253) as u8);
    } else {
        out.push(254);
        out.push((v - 506) as u8);
    }
}

fn push_base128(out: &mut Vec<u8>, v: u32) {
    let mut tmp = [0u8; 5];
    let mut n = 0usize;
    let mut val = v;
    loop {
        tmp[n] = (val & 0x7f) as u8;
        n += 1;
        val >>= 7;
        if val == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        let cont = if i > 0 { 0x80 } else { 0 };
        out.push(tmp[i] | cont);
    }
}

#[test]
fn ttcf_woff2_collection_decodes_both_faces() {
    use nirvana_font::font::Font;
    use nirvana_font::webfont::decode_web_font_bytes;

    let src = tables(DEFAULT_FONT_BYTES);
    // Build a 2-face WOFF2 `ttcf` collection sharing all tables except a modified `head` for face 1.
    let mut stream = Vec::new();
    let mut dir = Vec::new();
    let mut face0_idx = Vec::with_capacity(src.len());
    let mut face1_idx = Vec::with_capacity(src.len());

    let mut head_alt = None;
    for (i, (tag, data)) in src.iter().enumerate() {
        // WOFF2 version bits: glyf/loca untransformed = version 3, others untransformed = version 0.
        let version: u8 = if tag == b"glyf" || tag == b"loca" { 3 } else { 0 };
        let flags = 0x3f | (version << 6);
        dir.push(flags);
        dir.extend_from_slice(tag);
        push_base128(&mut dir, data.len() as u32);
        // Only transformed tables include the second (transformLength) field.
        stream.extend_from_slice(data);
        face0_idx.push(i as u16);
        if tag == b"head" {
            let mut h = data.clone();
            h[45] ^= 0x02; // macStyle bit difference for face 1
            head_alt = Some(h);
            face1_idx.push(src.len() as u16);
        } else {
            face1_idx.push(i as u16);
        }
    }
    let alt = head_alt.expect("head table present");
    dir.push(0x3f);
    dir.extend_from_slice(b"head");
    push_base128(&mut dir, alt.len() as u32);
    stream.extend_from_slice(&alt);

    let total_tables = (src.len() + 1) as u16;
    let compressed = brotli_store_single_block(&stream);

    // CollectionHeader: version = 1.0, numFonts = 2
    let mut coll = Vec::new();
    coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    push_u255(&mut coll, 2);
    for idxs in [&face0_idx, &face1_idx] {
        push_u255(&mut coll, idxs.len() as u16);
        coll.extend_from_slice(&DEFAULT_FONT_BYTES[..4]);
        for &idx in idxs {
            push_u255(&mut coll, idx);
        }
    }

    let mut w2 = Vec::with_capacity(48 + dir.len() + coll.len() + compressed.len());
    w2.extend_from_slice(b"wOF2");
    w2.extend_from_slice(b"ttcf");
    w2.extend_from_slice(&0u32.to_be_bytes()); // length patched below
    w2.extend_from_slice(&total_tables.to_be_bytes());
    w2.extend_from_slice(&0u16.to_be_bytes()); // reserved
    w2.extend_from_slice(&(stream.len() as u32).to_be_bytes()); // totalSfntSize
    w2.extend_from_slice(&(compressed.len() as u32).to_be_bytes()); // totalCompressedSize
    w2.extend_from_slice(&[0u8; 24]); // major/minor/meta/priv
    w2.extend_from_slice(&dir);
    w2.extend_from_slice(&coll);
    w2.extend_from_slice(&compressed);
    let total_len = w2.len() as u32;
    w2[8..12].copy_from_slice(&total_len.to_be_bytes());

    let ttc = decode_woff2(&w2, LIMIT).expect("decode_woff2 should accept ttcf collections");
    assert_eq!(&ttc[..4], b"ttcf");
    let f0 = Face::parse(&ttc, 0).expect("face 0");
    let f1 = Face::parse(&ttc, 1).expect("face 1");
    assert_eq!(f0.number_of_glyphs(), f1.number_of_glyphs());
    assert!(Font::from_bytes_index(&ttc, 0).is_ok());
    assert!(Font::from_bytes_index(&ttc, 1).is_ok());
    assert!(decode_web_font_bytes(&ttc).is_some());
    assert!(decode_web_font_bytes(&w2).is_some());
}
