//! WOFF 1.0 (zlib) and WOFF 2.0 (Brotli) to SFNT, with the engine's own inflate and
//! Brotli. WOFF2's transformed `glyf`/`loca` (triplet-encoded points, separate streams)
//! and transformed `hmtx` (side bearings taken from glyph boxes) are rebuilt into plain
//! TrueType tables, and the SFNT gets correct table and font checksums.
//! Font collections (`ttcf`) are not supported.

/// Why a web font could not be unwrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoffError(pub &'static str);

type Result<T> = std::result::Result<T, WoffError>;

fn bad(msg: &'static str) -> WoffError {
    WoffError(msg)
}

fn u16_at(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(b.get(i..i + 2).ok_or_else(|| bad("truncated"))?.try_into().unwrap_or_default()))
}

fn u32_at(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(b.get(i..i + 4).ok_or_else(|| bad("truncated"))?.try_into().unwrap_or_default()))
}

fn checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let (words, rest) = data.as_chunks::<4>();
    for w in words {
        sum = sum.wrapping_add(u32::from_be_bytes(*w));
    }
    if !rest.is_empty() {
        let mut last = [0u8; 4];
        last[..rest.len()].copy_from_slice(rest);
        sum = sum.wrapping_add(u32::from_be_bytes(last));
    }
    sum
}

/// Writes an SFNT from (tag, data) tables, sorted by tag, with checksums and the
/// `head` checksum adjustment recomputed.
fn build_sfnt(flavor: u32, mut tables: Vec<([u8; 4], Vec<u8>)>, limit: usize) -> Result<Vec<u8>> {
    tables.sort_by_key(|t| t.0);
    let n = tables.len();
    let mut size = 12 + 16 * n;
    for (_, d) in &tables {
        size += d.len().div_ceil(4) * 4;
    }
    if size > limit {
        return Err(bad("font too large"));
    }
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    let pow = if n == 0 { 0 } else { 1usize << (usize::BITS - 1 - n.leading_zeros()) };
    let search = (pow * 16) as u16;
    let selector = pow.max(1).trailing_zeros() as u16;
    out.extend_from_slice(&search.to_be_bytes());
    out.extend_from_slice(&selector.to_be_bytes());
    out.extend_from_slice(&((n * 16) as u16).wrapping_sub(search).to_be_bytes());
    let mut offset = 12 + 16 * n;
    let mut head_at = None;
    for (tag, d) in &mut tables {
        if tag == b"head" && d.len() >= 12 {
            d[8..12].fill(0);
            head_at = Some(offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(d).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(d.len() as u32).to_be_bytes());
        offset += d.len().div_ceil(4) * 4;
    }
    for (_, d) in &tables {
        out.extend_from_slice(d);
        out.resize(out.len().div_ceil(4) * 4, 0);
    }
    if let Some(h) = head_at {
        let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[h + 8..h + 12].copy_from_slice(&adj.to_be_bytes());
    }
    Ok(out)
}

/// WOFF 1.0: per-table zlib streams.
pub fn decode_woff1(b: &[u8], limit: usize) -> Result<Vec<u8>> {
    if b.get(..4) != Some(b"wOFF") {
        return Err(bad("not WOFF"));
    }
    let flavor = u32_at(b, 4)?;
    if flavor == u32::from_be_bytes(*b"ttcf") {
        return Err(bad("font collections are not supported"));
    }
    let n = u16_at(b, 12)? as usize;
    let mut tables = Vec::with_capacity(n);
    let mut total = 0usize;
    for i in 0..n {
        let e = 44 + i * 20;
        let tag: [u8; 4] = b.get(e..e + 4).ok_or_else(|| bad("truncated directory"))?.try_into().unwrap_or_default();
        let off = u32_at(b, e + 4)? as usize;
        let comp = u32_at(b, e + 8)? as usize;
        let orig = u32_at(b, e + 12)? as usize;
        total = total.saturating_add(orig);
        if orig > limit || total > limit {
            return Err(bad("font too large"));
        }
        let src = b.get(off..off.saturating_add(comp)).ok_or_else(|| bad("table outside file"))?;
        let data = if comp < orig {
            let d = nirvana_core::inflate::zlib_decompress(src, orig).map_err(|_| bad("bad zlib table"))?;
            if d.len() != orig {
                return Err(bad("table length mismatch"));
            }
            d
        } else if comp == orig {
            src.to_vec()
        } else {
            return Err(bad("compressed table larger than original"));
        };
        tables.push((tag, data));
    }
    build_sfnt(flavor, tables, limit)
}

const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm", b"glyf", b"loca", b"prep", b"CFF ",
    b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern", b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS",
    b"GSUB", b"EBSC", b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar", b"bdat", b"bloc",
    b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty", b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop",
    b"trak", b"Zapf", b"Silf", b"Glat", b"Gloc", b"Feat", b"Sill",
];

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }

    fn u8(&mut self) -> Result<u8> {
        let v = *self.b.get(self.pos).ok_or_else(|| bad("truncated stream"))?;
        self.pos += 1;
        Ok(v)
    }

    fn u16(&mut self) -> Result<u16> {
        let v = u16_at(self.b, self.pos)?;
        self.pos += 2;
        Ok(v)
    }

    fn u32(&mut self) -> Result<u32> {
        let v = u32_at(self.b, self.pos)?;
        self.pos += 4;
        Ok(v)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self.b.get(self.pos..self.pos.checked_add(n).ok_or_else(|| bad("overflow"))?).ok_or_else(|| bad("truncated stream"))?;
        self.pos += n;
        Ok(s)
    }

    fn base128(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if i == 0 && b == 0x80 {
                return Err(bad("UIntBase128 with leading zero"));
            }
            if v & 0xfe00_0000 != 0 {
                return Err(bad("UIntBase128 overflow"));
            }
            v = (v << 7) | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(bad("UIntBase128 too long"))
    }

    fn u255(&mut self) -> Result<u16> {
        Ok(match self.u8()? {
            253 => self.u16()?,
            255 => u16::from(self.u8()?) + 253,
            254 => u16::from(self.u8()?) + 506,
            c => u16::from(c),
        })
    }
}

/// WOFF 2.0: one Brotli stream holding all tables, some of them transformed.
pub fn decode_woff2(b: &[u8], limit: usize) -> Result<Vec<u8>> {
    if b.get(..4) != Some(b"wOF2") {
        return Err(bad("not WOFF2"));
    }
    let flavor = u32_at(b, 4)?;
    if flavor == u32::from_be_bytes(*b"ttcf") {
        return Err(bad("font collections are not supported"));
    }
    let n = u16_at(b, 12)? as usize;
    let compressed_size = u32_at(b, 20)? as usize;
    let mut r = Reader::new(b);
    r.pos = 48;
    // (tag, transformed, stored length, original length)
    let mut dir = Vec::with_capacity(n);
    for _ in 0..n {
        let flags = r.u8()?;
        let tag: [u8; 4] = if flags & 0x3f == 0x3f { r.bytes(4)?.try_into().unwrap_or_default() } else { *KNOWN_TAGS[(flags & 0x3f) as usize] };
        let version = flags >> 6;
        let orig = r.base128()? as usize;
        let transformed = if &tag == b"glyf" || &tag == b"loca" { version == 0 } else { version != 0 };
        let stored = if transformed { r.base128()? as usize } else { orig };
        if transformed && !(&tag == b"glyf" || &tag == b"loca" || (&tag == b"hmtx" && version == 1)) {
            return Err(bad("unknown table transform"));
        }
        dir.push((tag, transformed, stored, orig));
    }
    let total: usize = dir.iter().map(|d| d.2).try_fold(0usize, |a, x| a.checked_add(x)).ok_or_else(|| bad("overflow"))?;
    if total > limit {
        return Err(bad("font too large"));
    }
    let stream = b.get(r.pos..r.pos.saturating_add(compressed_size)).ok_or_else(|| bad("truncated compressed data"))?;
    let data = nirvana_core::brotli::decompress(stream, total).map_err(|_| bad("bad Brotli stream"))?;
    if data.len() != total {
        return Err(bad("decompressed size mismatch"));
    }
    let mut raw: Vec<([u8; 4], bool, &[u8], usize)> = Vec::with_capacity(n);
    let mut off = 0;
    for (tag, transformed, stored, orig) in &dir {
        raw.push((*tag, *transformed, &data[off..off + stored], *orig));
        off += stored;
    }
    let find = |t: &[u8; 4]| raw.iter().find(|x| &x.0 == t);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(n);
    let mut glyph_x_min: Option<Vec<i16>> = None;
    if let Some(&(_, true, glyf, _)) = find(b"glyf") {
        if !matches!(find(b"loca"), Some(&(_, true, _, _))) {
            return Err(bad("transformed glyf without transformed loca"));
        }
        let (glyf_out, loca_out, x_min) = rebuild_glyf(glyf, limit)?;
        let loca_orig = find(b"loca").map(|x| x.3).unwrap_or(0);
        if loca_out.len() != loca_orig {
            return Err(bad("loca size mismatch"));
        }
        tables.push((*b"glyf", glyf_out));
        tables.push((*b"loca", loca_out));
        glyph_x_min = Some(x_min);
    }
    for &(tag, transformed, d, orig) in &raw {
        if (&tag == b"glyf" || &tag == b"loca") && transformed {
            continue;
        }
        if &tag == b"hmtx" && transformed {
            let x_min = glyph_x_min.as_deref().ok_or_else(|| bad("hmtx transform needs glyf"))?;
            let hhea = find(b"hhea").ok_or_else(|| bad("missing hhea"))?.2;
            let num_h = u16_at(hhea, 34)? as usize;
            tables.push((tag, rebuild_hmtx(d, num_h, x_min)?));
            continue;
        }
        if d.len() != orig {
            return Err(bad("table length mismatch"));
        }
        tables.push((tag, d.to_vec()));
    }
    build_sfnt(flavor, tables, limit)
}

/// Rebuilds `glyf` and `loca` from the transformed glyf table. Also returns each glyph's
/// xMin (for the hmtx transform).
fn rebuild_glyf(t: &[u8], limit: usize) -> Result<(Vec<u8>, Vec<u8>, Vec<i16>)> {
    let mut h = Reader::new(t);
    let _version = h.u16()?;
    let options = h.u16()?;
    let num_glyphs = h.u16()? as usize;
    let index_format = h.u16()?;
    let mut sizes = [0usize; 7];
    for s in &mut sizes {
        *s = h.u32()? as usize;
    }
    let mut streams = Vec::with_capacity(7);
    for &s in &sizes {
        streams.push(h.bytes(s)?);
    }
    let overlap = if options & 1 != 0 { Some(h.bytes(num_glyphs.div_ceil(8))?) } else { None };
    let mut n_contours = Reader::new(streams[0]);
    let mut n_points = Reader::new(streams[1]);
    let mut flags = Reader::new(streams[2]);
    let mut glyphs = Reader::new(streams[3]);
    let mut composites = Reader::new(streams[4]);
    let bbox_bitmap_len = 4 * num_glyphs.div_ceil(32);
    let bbox_bitmap = streams[5].get(..bbox_bitmap_len).ok_or_else(|| bad("truncated bbox bitmap"))?;
    let mut bboxes = Reader::new(&streams[5][bbox_bitmap_len..]);
    let mut instructions = Reader::new(streams[6]);

    let mut glyf = Vec::new();
    let mut offsets = Vec::with_capacity(num_glyphs + 1);
    let mut x_mins = vec![0i16; num_glyphs];
    for (g, x_min_out) in x_mins.iter_mut().enumerate() {
        offsets.push(glyf.len());
        let has_bbox = bbox_bitmap[g >> 3] & (0x80 >> (g & 7)) != 0;
        let nc = n_contours.u16()? as i16;
        if nc == 0 {
            if has_bbox {
                return Err(bad("empty glyph with bbox"));
            }
            continue;
        }
        if nc > 0 {
            // Simple glyph.
            let mut end_pts = Vec::with_capacity(nc as usize);
            let mut total = 0usize;
            for _ in 0..nc {
                total += n_points.u255()? as usize;
                end_pts.push(total.checked_sub(1).ok_or_else(|| bad("contour without points"))?);
            }
            if total > 0xffff {
                return Err(bad("too many points"));
            }
            let mut pts: Vec<(i32, i32, bool)> = Vec::with_capacity(total);
            let (mut x, mut y) = (0i32, 0i32);
            for _ in 0..total {
                let fb = flags.u8()?;
                let f = u32::from(fb & 0x7f);
                let on = fb & 0x80 == 0;
                let sign = |flag: u32, v: i32| if flag & 1 != 0 { v } else { -v };
                let (dx, dy) = if f < 10 {
                    (0, sign(f, (((f & 14) << 7) as i32) + i32::from(glyphs.u8()?)))
                } else if f < 20 {
                    (sign(f, ((((f - 10) & 14) << 7) as i32) + i32::from(glyphs.u8()?)), 0)
                } else if f < 84 {
                    let b0 = (f - 20) as i32;
                    let b1 = i32::from(glyphs.u8()?);
                    (sign(f, 1 + (b0 & 0x30) + (b1 >> 4)), sign(f >> 1, 1 + ((b0 & 0x0c) << 2) + (b1 & 0x0f)))
                } else if f < 120 {
                    let b0 = (f - 84) as i32;
                    let (p, q) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, 1 + ((b0 / 12) << 8) + p), sign(f >> 1, 1 + (((b0 % 12) >> 2) << 8) + q))
                } else if f < 124 {
                    let (p, q, r) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, (p << 4) + (q >> 4)), sign(f >> 1, ((q & 0x0f) << 8) + r))
                } else {
                    let (p, q, r, s) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, (p << 8) + q), sign(f >> 1, (r << 8) + s))
                };
                x += dx;
                y += dy;
                pts.push((x, y, on));
            }
            let ilen = glyphs.u255()? as usize;
            let instr = instructions.bytes(ilen)?;
            let bbox = if has_bbox {
                [bboxes.u16()? as i16, bboxes.u16()? as i16, bboxes.u16()? as i16, bboxes.u16()? as i16]
            } else if pts.is_empty() {
                [0; 4]
            } else {
                let clamp = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                let (mut a, mut b, mut c, mut d) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                for &(px, py, _) in &pts {
                    a = a.min(px);
                    b = b.min(py);
                    c = c.max(px);
                    d = d.max(py);
                }
                [clamp(a), clamp(b), clamp(c), clamp(d)]
            };
            *x_min_out = bbox[0];
            glyf.extend_from_slice(&nc.to_be_bytes());
            for v in bbox {
                glyf.extend_from_slice(&v.to_be_bytes());
            }
            for e in &end_pts {
                glyf.extend_from_slice(&(*e as u16).to_be_bytes());
            }
            glyf.extend_from_slice(&(ilen as u16).to_be_bytes());
            glyf.extend_from_slice(instr);
            let overlap_first = overlap.is_some_and(|m| m[g >> 3] & (0x80 >> (g & 7)) != 0);
            // Flags, then x and y deltas in the compact TrueType encoding.
            let (mut px, mut py) = (0i32, 0i32);
            let mut xs = Vec::new();
            let mut ys = Vec::new();
            for (k, &(x, y, on)) in pts.iter().enumerate() {
                let (dx, dy) = (x - px, y - py);
                px = x;
                py = y;
                let mut fl = u8::from(on);
                if k == 0 && overlap_first {
                    fl |= 0x40;
                }
                if dx == 0 {
                    fl |= 0x10;
                } else if dx.abs() < 256 {
                    fl |= 0x02 | if dx > 0 { 0x10 } else { 0 };
                    xs.push(dx.unsigned_abs() as u8);
                } else {
                    xs.extend_from_slice(&(dx as i16).to_be_bytes());
                }
                if dy == 0 {
                    fl |= 0x20;
                } else if dy.abs() < 256 {
                    fl |= 0x04 | if dy > 0 { 0x20 } else { 0 };
                    ys.push(dy.unsigned_abs() as u8);
                } else {
                    ys.extend_from_slice(&(dy as i16).to_be_bytes());
                }
                glyf.push(fl);
            }
            glyf.extend_from_slice(&xs);
            glyf.extend_from_slice(&ys);
        } else {
            // Composite glyph: components are stored verbatim.
            if !has_bbox {
                return Err(bad("composite glyph without bbox"));
            }
            let bbox = [bboxes.u16()?, bboxes.u16()?, bboxes.u16()?, bboxes.u16()?];
            *x_min_out = bbox[0] as i16;
            let start = composites.pos;
            let mut have_instructions = false;
            loop {
                let fl = composites.u16()?;
                let _glyph = composites.u16()?;
                let mut skip = if fl & 0x0001 != 0 { 4 } else { 2 };
                if fl & 0x0008 != 0 {
                    skip += 2;
                } else if fl & 0x0040 != 0 {
                    skip += 4;
                } else if fl & 0x0080 != 0 {
                    skip += 8;
                }
                composites.bytes(skip)?;
                have_instructions |= fl & 0x0100 != 0;
                if fl & 0x0020 == 0 {
                    break;
                }
            }
            let comp = &composites.b[start..composites.pos];
            glyf.extend_from_slice(&(-1i16).to_be_bytes());
            for v in bbox {
                glyf.extend_from_slice(&v.to_be_bytes());
            }
            glyf.extend_from_slice(comp);
            if have_instructions {
                let ilen = glyphs.u255()? as usize;
                glyf.extend_from_slice(&(ilen as u16).to_be_bytes());
                glyf.extend_from_slice(instructions.bytes(ilen)?);
            }
        }
        glyf.resize(glyf.len().div_ceil(4) * 4, 0);
        if glyf.len() > limit {
            return Err(bad("font too large"));
        }
    }
    offsets.push(glyf.len());
    let mut loca = Vec::with_capacity(offsets.len() * 4);
    for o in offsets {
        if index_format == 0 {
            loca.extend_from_slice(&((o / 2) as u16).to_be_bytes());
        } else {
            loca.extend_from_slice(&(o as u32).to_be_bytes());
        }
    }
    if index_format == 0 && glyf.len() / 2 > 0xffff {
        return Err(bad("glyf too large for short loca"));
    }
    Ok((glyf, loca, x_mins))
}

/// Rebuilds `hmtx`: advance widths, with left side bearings either stored or equal to
/// each glyph's xMin.
fn rebuild_hmtx(t: &[u8], num_h: usize, x_min: &[i16]) -> Result<Vec<u8>> {
    let num_glyphs = x_min.len();
    if num_h == 0 || num_h > num_glyphs {
        return Err(bad("bad numberOfHMetrics"));
    }
    let mut r = Reader::new(t);
    let flags = r.u8()?;
    let mut adv = Vec::with_capacity(num_h);
    for _ in 0..num_h {
        adv.push(r.u16()?);
    }
    let mut lsb = Vec::with_capacity(num_glyphs);
    for &xm in &x_min[..num_h] {
        lsb.push(if flags & 1 == 0 { r.u16()? as i16 } else { xm });
    }
    for &xm in &x_min[num_h..] {
        lsb.push(if flags & 2 == 0 { r.u16()? as i16 } else { xm });
    }
    let mut out = Vec::with_capacity(num_h * 4 + (num_glyphs - num_h) * 2);
    for i in 0..num_glyphs {
        if i < num_h {
            out.extend_from_slice(&adv[i].to_be_bytes());
        }
        out.extend_from_slice(&lsb[i].to_be_bytes());
    }
    Ok(out)
}
