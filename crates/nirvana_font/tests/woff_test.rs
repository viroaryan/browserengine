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
        eprintln!("{name}: {} glyphs, {} -> {} bytes in {ms:.2} ms (reference {ref_ms:.2} ms)", a.number_of_glyphs(), bytes.len(), ours.len());
        checked += 1;
    }
    eprintln!("checked {checked} WOFF2 fonts");
}
