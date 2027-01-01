//! JPEG decoder (ITU-T T.81): baseline and progressive Huffman coding, 8-bit samples,
//! any chroma subsampling, restart intervals, grayscale / YCbCr / Adobe RGB, CMYK and YCCK.
//! Arithmetic coding and 12-bit lossless JPEGs are rare on the web and are rejected.

use super::{CodecError, Rgba8Image};

/// Whether `bytes` start with a JPEG SOI marker.
pub fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.len() > 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
}

/// Zig-zag order: coefficient `k` of the scan is stored at `ZIGZAG[k]` in natural order.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52,
    45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

#[derive(Clone)]
struct HuffTable {
    /// `(length << 8) | value` for the next 9 bits; 0 = needs the slow path.
    fast: Vec<u16>,
    /// For AC tables: `(value << 8) | (run << 4) | total_bits` when the code and its
    /// magnitude bits both fit in the 9-bit lookahead; 0 otherwise (stb_image's trick).
    fast_ac: Vec<i16>,
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    values: Vec<u8>,
}

impl HuffTable {
    fn new(counts: &[u8; 16], values: Vec<u8>) -> Result<Self, CodecError> {
        let mut fast = vec![0u16; 512];
        let mut maxcode = [-1i32; 18];
        let mut valptr = [0i32; 17];
        let mut mincode = [0i32; 17];
        let mut code = 0i32;
        let mut k = 0i32;
        for len in 1..=16usize {
            let n = i32::from(counts[len - 1]);
            valptr[len] = k;
            mincode[len] = code;
            if n > 0 {
                for i in 0..n {
                    let c = code + i;
                    if len <= 9 {
                        let Some(&v) = values.get((k + i) as usize) else {
                            return Err(err("short Huffman table"));
                        };
                        let shift = 9 - len;
                        let base = (c as usize) << shift;
                        for f in fast.iter_mut().skip(base).take(1 << shift) {
                            *f = ((len as u16) << 8) | u16::from(v);
                        }
                    }
                }
                code += n;
                k += n;
                maxcode[len] = code - 1;
            }
            if code > (1 << len) {
                return Err(err("bad Huffman table"));
            }
            code <<= 1;
        }
        maxcode[17] = i32::MAX;
        if values.len() < k as usize {
            return Err(err("short Huffman table"));
        }
        let mut fast_ac = vec![0i16; 512];
        for (i, slot) in fast_ac.iter_mut().enumerate() {
            let e = fast[i];
            if e == 0 {
                continue;
            }
            let len = u32::from(e >> 8);
            let rs = e & 0xFF;
            let (run, mag) = (i32::from(rs >> 4), u32::from(rs & 15));
            if mag != 0 && len + mag <= 9 {
                let mut k = (((i << len) & 511) >> (9 - mag)) as i32;
                if k < (1 << (mag - 1)) {
                    k += (-1i32 << mag) + 1;
                }
                if (-128..=127).contains(&k) {
                    *slot = (k * 256 + run * 16 + (len + mag) as i32) as i16;
                }
            }
        }
        Ok(Self { fast, fast_ac, maxcode, valptr, mincode, values })
    }
}

/// Entropy-coded segment reader: removes 0xFF00 stuffing and stops at markers.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    nbits: u32,
    hit_marker: bool,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, buf: 0, nbits: 0, hit_marker: false }
    }

    fn fill(&mut self) {
        while self.nbits <= 56 {
            let mut byte = 0u64;
            if !self.hit_marker {
                match self.data.get(self.pos) {
                    Some(&0xFF) => {
                        let next = self.data.get(self.pos + 1).copied().unwrap_or(0xD9);
                        if next == 0x00 {
                            byte = 0xFF;
                            self.pos += 2;
                        } else if next == 0xFF {
                            self.pos += 1; // fill byte before a marker
                            continue;
                        } else {
                            self.hit_marker = true;
                        }
                    }
                    Some(&b) => {
                        byte = u64::from(b);
                        self.pos += 1;
                    }
                    None => self.hit_marker = true,
                }
            }
            self.buf |= byte << (56 - self.nbits);
            self.nbits += 8;
        }
    }

    #[inline]
    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.nbits < n {
            self.fill();
        }
        let v = (self.buf >> (64 - n)) as u32;
        self.buf <<= n;
        self.nbits -= n;
        v
    }

    #[inline]
    fn bit(&mut self) -> bool {
        self.bits(1) == 1
    }

    fn decode(&mut self, t: &HuffTable) -> Result<u8, CodecError> {
        if self.nbits < 16 {
            self.fill();
        }
        let e = t.fast[(self.buf >> 55) as usize];
        if e != 0 {
            let len = u32::from(e >> 8);
            self.buf <<= len;
            self.nbits -= len;
            return Ok(e as u8);
        }
        let mut code = 0i32;
        for len in 1..=16usize {
            code = (code << 1) | self.bits(1) as i32;
            if code <= t.maxcode[len] {
                let idx = t.valptr[len] + code - t.mincode[len];
                return t.values.get(idx as usize).copied().ok_or_else(|| err("bad Huffman code"));
            }
        }
        Err(err("bad Huffman code"))
    }

    /// Reads `s` bits and sign-extends them per T.81 F.2.2.1.
    #[inline]
    fn receive_extend(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        // Valid 8-bit JPEGs never exceed 15 magnitude bits; corrupt tables can claim more.
        let s = s.min(16);
        let v = self.bits(s) as i32;
        if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
    }

    /// Skips to the byte after the next RSTn marker and resets the bit buffer.
    fn restart(&mut self) {
        self.buf = 0;
        self.nbits = 0;
        self.hit_marker = false;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return;
            }
            self.pos += 1;
        }
    }
}

#[derive(Clone)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Blocks across / down in this component's padded plane.
    bw: usize,
    bh: usize,
    /// Decoded samples (padded to whole MCUs).
    plane: Vec<u8>,
    /// Coefficients for progressive images (`bw * bh * 64`).
    coefs: Vec<i16>,
    dc_pred: i32,
    dc_table: usize,
    ac_table: usize,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    comps: Vec<Component>,
    hmax: usize,
    vmax: usize,
    mcux: usize,
    mcuy: usize,
}

/// Decodes a JPEG into RGBA8, refusing images over `max_pixels`.
pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_jpeg(bytes) {
        return Err(err("not a JPEG"));
    }
    if let Some(img) = decode_fast(bytes, max_pixels, None) {
        return Ok(img);
    }
    decode_own(bytes, max_pixels)
}

/// Decodes at 1/`denom` of the coded size (2, 4 or 8) straight from the DCT
/// coefficients, as libjpeg's scaled decoding does: for a big photo shown far smaller,
/// most of the inverse transform and colour work is skipped. `None` when the JPEG is one
/// [`decode`] leaves to the engine's own decoder (which has no reduced mode), or `denom`
/// is not 2, 4 or 8; the caller then decodes at full size.
pub fn decode_reduced(bytes: &[u8], max_pixels: usize, denom: u32) -> Option<Rgba8Image> {
    use zune_core::options::JpegScale;
    let scale = match denom {
        2 => JpegScale::Half,
        4 => JpegScale::Quarter,
        8 => JpegScale::Eighth,
        _ => return None,
    };
    if !is_jpeg(bytes) {
        return None;
    }
    decode_fast(bytes, max_pixels, Some(scale))
}

/// Grayscale and YCbCr JPEGs (nearly every JPEG on the web) through `zune-jpeg`, which has
/// SIMD paths (SSE/AVX2, NEON on phones): about twice as fast as [`decode_own`] per core.
/// `None` sends the image to [`decode_own`]: CMYK / YCCK / Adobe RGB, anything zune-jpeg
/// rejects (damaged, cut or unusual streams), and images over `max_pixels`, whose error
/// message comes from there.
fn decode_fast(bytes: &[u8], max_pixels: usize, scale: Option<zune_core::options::JpegScale>) -> Option<Rgba8Image> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default()
        .jpeg_set_scale(scale)
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        // Strict: a damaged or cut stream is an error here, so it goes to the engine's
        // decoder, which keeps what decoded (zune-jpeg would fill the rest with a
        // half-transparent grey).
        .set_strict_mode(true)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    dec.decode_headers().ok()?;
    if !matches!(dec.input_colorspace()?, ColorSpace::YCbCr | ColorSpace::Luma) {
        return None;
    }
    let info = dec.info()?;
    let (cw, ch) = (usize::from(info.width), usize::from(info.height));
    if cw == 0 || ch == 0 || cw.saturating_mul(ch) > max_pixels {
        return None;
    }
    let (w, h) = if scale.is_some() { dec.output_dimensions()? } else { (cw, ch) };
    let pixels = dec.decode().ok()?;
    (pixels.len() == w * h * 4).then_some(Rgba8Image { width: w as u32, height: h as u32, pixels })
}

/// The engine's own decoder: everything [`decode_fast`] leaves to it.
fn decode_own(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let mut qt = [[0u16; 64]; 4];
    let mut dc: [Option<HuffTable>; 4] = [None, None, None, None];
    let mut ac: [Option<HuffTable>; 4] = [None, None, None, None];
    let mut frame: Option<Frame> = None;
    let mut restart_interval = 0usize;
    let mut adobe_transform: Option<u8> = None;
    let mut pos = 2;
    loop {
        // Find the next marker.
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let Some(&marker) = bytes.get(pos) else { break };
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 || marker == 0x00 {
            continue;
        }
        let len = usize::from(u16::from_be_bytes([
            *bytes.get(pos).ok_or_else(|| err("truncated JPEG"))?,
            *bytes.get(pos + 1).ok_or_else(|| err("truncated JPEG"))?,
        ]));
        let seg = bytes.get(pos + 2..pos + len).ok_or_else(|| err("truncated JPEG segment"))?;
        let seg_end = pos + len;
        match marker {
            0xDB => {
                let mut i = 0;
                while i < seg.len() {
                    let pq = seg[i] >> 4;
                    let tq = usize::from(seg[i] & 3);
                    i += 1;
                    for &z in &ZIGZAG {
                        let v = if pq == 0 {
                            let v = u16::from(*seg.get(i).ok_or_else(|| err("short DQT"))?);
                            i += 1;
                            v
                        } else {
                            let v = u16::from_be_bytes([
                                *seg.get(i).ok_or_else(|| err("short DQT"))?,
                                *seg.get(i + 1).ok_or_else(|| err("short DQT"))?,
                            ]);
                            i += 2;
                            v
                        };
                        qt[tq][z] = v;
                    }
                }
            }
            0xC4 => {
                let mut i = 0;
                while i + 17 <= seg.len() {
                    let tc = seg[i] >> 4;
                    let th = usize::from(seg[i] & 3);
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[i + 1..i + 17]);
                    let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                    let vals = seg.get(i + 17..i + 17 + total).ok_or_else(|| err("short DHT"))?.to_vec();
                    let table = HuffTable::new(&counts, vals)?;
                    if tc == 0 {
                        dc[th] = Some(table);
                    } else {
                        ac[th] = Some(table);
                    }
                    i += 17 + total;
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = usize::from(u16::from_be_bytes([seg[0], seg[1]]));
                }
            }
            0xEE => {
                if seg.len() >= 12 && seg.starts_with(b"Adobe") {
                    adobe_transform = Some(seg[11]);
                }
            }
            0xC0..=0xC2 => {
                if seg.len() < 6 || seg[0] != 8 {
                    return Err(err("only 8-bit JPEGs are supported"));
                }
                let height = usize::from(u16::from_be_bytes([seg[1], seg[2]]));
                let width = usize::from(u16::from_be_bytes([seg[3], seg[4]]));
                let n = usize::from(seg[5]);
                if width == 0 || height == 0 || width.saturating_mul(height) > max_pixels {
                    return Err(err("JPEG dimensions out of range"));
                }
                if !matches!(n, 1 | 3 | 4) || seg.len() < 6 + n * 3 {
                    return Err(err("unsupported JPEG component count"));
                }
                let mut comps = Vec::with_capacity(n);
                for c in 0..n {
                    let b = &seg[6 + c * 3..9 + c * 3];
                    let (h, v) = (usize::from(b[1] >> 4), usize::from(b[1] & 15));
                    if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                        return Err(err("bad JPEG sampling factors"));
                    }
                    comps.push(Component {
                        id: b[0],
                        h,
                        v,
                        tq: usize::from(b[2] & 3),
                        bw: 0,
                        bh: 0,
                        plane: Vec::new(),
                        coefs: Vec::new(),
                        dc_pred: 0,
                        dc_table: 0,
                        ac_table: 0,
                    });
                }
                let hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                let vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                let mcux = width.div_ceil(8 * hmax);
                let mcuy = height.div_ceil(8 * vmax);
                let progressive = marker == 0xC2;
                for c in &mut comps {
                    c.bw = mcux * c.h;
                    c.bh = mcuy * c.v;
                    c.plane = vec![0u8; c.bw * 8 * c.bh * 8];
                    c.coefs = vec![0i16; c.bw * c.bh * 64];
                }
                frame = Some(Frame { width, height, progressive, comps, hmax, vmax, mcux, mcuy });
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(err("lossless / arithmetic-coded JPEG not supported"));
            }
            0xDA => {
                let f = frame.as_mut().ok_or_else(|| err("scan before frame header"))?;
                let ns = usize::from(*seg.first().ok_or_else(|| err("short SOS"))?);
                if seg.len() < 1 + ns * 2 + 3 {
                    return Err(err("short SOS"));
                }
                let mut scan = Vec::with_capacity(ns);
                for i in 0..ns {
                    let id = seg[1 + i * 2];
                    let t = seg[2 + i * 2];
                    let ci = f.comps.iter().position(|c| c.id == id).ok_or_else(|| err("unknown scan component"))?;
                    f.comps[ci].dc_table = usize::from(t >> 4) & 3;
                    f.comps[ci].ac_table = usize::from(t & 15) & 3;
                    scan.push(ci);
                }
                let ss = usize::from(seg[1 + ns * 2]);
                let se = usize::from(seg[2 + ns * 2]);
                let ah = u32::from(seg[3 + ns * 2] >> 4);
                let al = u32::from(seg[3 + ns * 2] & 15);
                let mut bits = Bits::new(bytes, seg_end);
                let mut eobrun = 0u32;
                decode_scan(f, &scan, &mut bits, &dc, &ac, restart_interval, ss, se.min(63), ah, al, &mut eobrun)?;
                pos = bits.pos;
                continue;
            }
            _ => {}
        }
        pos = seg_end;
    }
    let mut f = frame.ok_or_else(|| err("JPEG has no frame"))?;
    // Scans only gather coefficients (baseline and progressive alike); every block row is
    // independent, so the IDCT runs in bands on the shared thread pool for big images.
    for c in &mut f.comps {
        let q = qt[c.tq];
        let bw = c.bw;
        const BAND: usize = 8; // block rows per task
        let coefs = std::mem::take(&mut c.coefs);
        let band = |(band, plane): (usize, &mut [u8])| {
            idct_rows(&coefs[(band * BAND * bw * 64).min(coefs.len())..], plane, bw, &q);
        };
        if c.plane.len() >= 1 << 18 {
            use rayon::prelude::*;
            c.plane.par_chunks_mut(BAND * 64 * bw).enumerate().for_each(band);
        } else {
            c.plane.chunks_mut(BAND * 64 * bw).enumerate().for_each(band);
        }
    }
    Ok(color_convert(&f, adobe_transform))
}

/// IDCT of whole block rows: `coefs` starts at the band's first block, `plane` holds
/// the band's samples (`bw * 8` wide).
fn idct_rows(coefs: &[i16], plane: &mut [u8], bw: usize, q: &[u16; 64]) {
    let stride = bw * 8;
    for (by, band) in plane.chunks_mut(8 * stride).enumerate() {
        for bx in 0..bw {
            let base = (by * bw + bx) * 64;
            let Some(src) = coefs.get(base..base + 64) else { return };
            let blk: [i32; 64] = std::array::from_fn(|i| i32::from(src[i]) * i32::from(q[i]));
            idct_block(&blk, band, bx * 8, stride);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_scan(
    f: &mut Frame,
    scan: &[usize],
    bits: &mut Bits,
    dc: &[Option<HuffTable>; 4],
    ac: &[Option<HuffTable>; 4],
    restart_interval: usize,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
    eobrun: &mut u32,
) -> Result<(), CodecError> {
    for &ci in scan {
        f.comps[ci].dc_pred = 0;
    }
    // A single-component scan covers only that component's real blocks, not whole MCUs.
    let (units_x, units_y) = if scan.len() == 1 {
        let c = &f.comps[scan[0]];
        let cw = (f.width * c.h).div_ceil(f.hmax);
        let ch = (f.height * c.v).div_ceil(f.vmax);
        (cw.div_ceil(8), ch.div_ceil(8))
    } else {
        (f.mcux, f.mcuy)
    };
    let total = units_x * units_y;
    let progressive = f.progressive;
    for unit in 0..total {
        if restart_interval > 0 && unit > 0 && unit % restart_interval == 0 {
            bits.restart();
            for &ci in scan {
                f.comps[ci].dc_pred = 0;
            }
            *eobrun = 0;
        }
        let (ux, uy) = (unit % units_x, unit / units_x);
        for &ci in scan {
            let (hh, vv) = if scan.len() == 1 { (1, 1) } else { (f.comps[ci].h, f.comps[ci].v) };
            for y in 0..vv {
                for x in 0..hh {
                    let (bx, by) = if scan.len() == 1 { (ux, uy) } else { (ux * hh + x, uy * vv + y) };
                    let comp = &mut f.comps[ci];
                    if bx >= comp.bw || by >= comp.bh {
                        continue;
                    }
                    if progressive {
                        let base = (by * comp.bw + bx) * 64;
                        let blk = &mut comp.coefs[base..base + 64];
                        if ss == 0 {
                            if ah == 0 {
                                let t = dc[comp.dc_table].as_ref().ok_or_else(|| err("missing DC table"))?;
                                let s = u32::from(bits.decode(t)?);
                                comp.dc_pred = comp.dc_pred.wrapping_add(bits.receive_extend(s));
                                blk[0] = comp.dc_pred.wrapping_mul(1 << al) as i16;
                            } else if bits.bit() {
                                blk[0] |= (1 << al) as i16;
                            }
                        } else {
                            let t = ac[comp.ac_table].as_ref().ok_or_else(|| err("missing AC table"))?;
                            if ah == 0 {
                                ac_first(bits, t, blk, ss, se, al, eobrun)?;
                            } else {
                                ac_refine(bits, t, blk, ss, se, al, eobrun)?;
                            }
                        }
                    } else {
                        let dct = dc[comp.dc_table].as_ref().ok_or_else(|| err("missing DC table"))?;
                        let act = ac[comp.ac_table].as_ref().ok_or_else(|| err("missing AC table"))?;
                        // Raw (quantised) coefficients; the IDCT pass after the scans
                        // dequantises them.
                        let base = (by * comp.bw + bx) * 64;
                        let blk = &mut comp.coefs[base..base + 64];
                        let s = u32::from(bits.decode(dct)?);
                        comp.dc_pred = comp.dc_pred.wrapping_add(bits.receive_extend(s));
                        blk[0] = comp.dc_pred as i16;
                        let mut k = 1;
                        while k < 64 {
                            if bits.nbits < 16 {
                                bits.fill();
                            }
                            let c = act.fast_ac[(bits.buf >> 55) as usize];
                            if c != 0 {
                                let n = u32::from(c as u16 & 15);
                                bits.buf <<= n;
                                bits.nbits -= n;
                                k += usize::from((c as u16 >> 4) & 15);
                                if k > 63 {
                                    break;
                                }
                                blk[ZIGZAG[k]] = c >> 8;
                                k += 1;
                                continue;
                            }
                            let rs = bits.decode(act)?;
                            let (r, s) = (usize::from(rs >> 4), u32::from(rs & 15));
                            if s == 0 {
                                if r != 15 {
                                    break;
                                }
                                k += 16;
                                continue;
                            }
                            k += r;
                            if k > 63 {
                                break;
                            }
                            blk[ZIGZAG[k]] = bits.receive_extend(s) as i16;
                            k += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn ac_first(bits: &mut Bits, t: &HuffTable, blk: &mut [i16], ss: usize, se: usize, al: u32, eobrun: &mut u32) -> Result<(), CodecError> {
    if *eobrun > 0 {
        *eobrun -= 1;
        return Ok(());
    }
    let mut k = ss;
    while k <= se {
        let rs = bits.decode(t)?;
        let (r, s) = (u32::from(rs >> 4), u32::from(rs & 15));
        if s == 0 {
            if r < 15 {
                *eobrun = (1 << r) - 1;
                if r > 0 {
                    *eobrun += bits.bits(r);
                }
                break;
            }
            k += 16;
            continue;
        }
        k += r as usize;
        if k > 63 {
            break;
        }
        blk[ZIGZAG[k]] = (bits.receive_extend(s) * (1 << al)) as i16;
        k += 1;
    }
    Ok(())
}

fn ac_refine(bits: &mut Bits, t: &HuffTable, blk: &mut [i16], ss: usize, se: usize, al: u32, eobrun: &mut u32) -> Result<(), CodecError> {
    let p1 = (1i32 << al) as i16;
    let m1 = (-1i32 << al) as i16;
    let refine = |bits: &mut Bits, c: &mut i16| {
        if bits.bit() && (*c & p1) == 0 {
            *c = if *c >= 0 { c.wrapping_add(p1) } else { c.wrapping_add(m1) };
        }
    };
    let mut k = ss;
    if *eobrun == 0 {
        while k <= se {
            let rs = bits.decode(t)?;
            let mut r = i32::from(rs >> 4);
            let s = rs & 15;
            let mut val = 0i16;
            if s != 0 {
                val = if bits.bit() { p1 } else { m1 };
            } else if r != 15 {
                *eobrun = 1 << r;
                if r > 0 {
                    *eobrun += bits.bits(r as u32);
                }
                break;
            }
            while k <= se {
                let z = ZIGZAG[k];
                if blk[z] != 0 {
                    refine(bits, &mut blk[z]);
                } else {
                    if r == 0 {
                        break;
                    }
                    r -= 1;
                }
                k += 1;
            }
            if val != 0 && k <= se {
                blk[ZIGZAG[k]] = val;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        while k <= se {
            let z = ZIGZAG[k];
            if blk[z] != 0 {
                refine(bits, &mut blk[z]);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
    Ok(())
}

/// Fixed-point constant with 12 fractional bits.
const fn f2f(x: f64) -> i64 {
    (x * 4096.0 + 0.5) as i64
}

/// One 8-point inverse DCT (the accurate integer algorithm of IJG's jidctint.c, as
/// stb_image arranges it). Returns the even part `x0..x3` and odd part `t0..t3`.
#[inline(always)]
fn idct_1d(s: [i64; 8]) -> ([i64; 4], [i64; 4]) {
    let p1 = (s[2] + s[6]) * f2f(0.541_196_1);
    let t2 = p1 + s[6] * f2f(-1.847_759_065);
    let t3 = p1 + s[2] * f2f(0.765_366_865);
    let t0 = (s[0] + s[4]) * 4096;
    let t1 = (s[0] - s[4]) * 4096;
    let (x0, x3, x1, x2) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
    let (mut o0, mut o1, mut o2, mut o3) = (s[7], s[5], s[3], s[1]);
    let p3 = o0 + o2;
    let p4 = o1 + o3;
    let p1 = o0 + o3;
    let p2 = o1 + o2;
    let p5 = (p3 + p4) * f2f(1.175_875_602);
    o0 *= f2f(0.298_631_336);
    o1 *= f2f(2.053_119_869);
    o2 *= f2f(3.072_711_026);
    o3 *= f2f(1.501_321_110);
    let p1 = p5 + p1 * f2f(-0.899_976_223);
    let p2 = p5 + p2 * f2f(-2.562_915_447);
    let p3 = p3 * f2f(-1.961_570_560);
    let p4 = p4 * f2f(-0.390_180_644);
    o3 += p1 + p4;
    o2 += p2 + p3;
    o1 += p2 + p4;
    o0 += p1 + p3;
    ([x0, x1, x2, x3], [o0, o1, o2, o3])
}

/// 8x8 inverse DCT on dequantised coefficients (natural order), writing clamped samples
/// (+128 level shift) into `plane` at `off` with the given row `stride`. 64-bit
/// intermediates keep corrupt coefficients from overflowing.
fn idct_block(blk: &[i32; 64], plane: &mut [u8], off: usize, stride: usize) {
    if blk[1..].iter().all(|&v| v == 0) {
        let v = ((i64::from(blk[0]) + 4).div_euclid(8) + 128).clamp(0, 255) as u8;
        for y in 0..8 {
            plane[off + y * stride..off + y * stride + 8].fill(v);
        }
        return;
    }
    let mut tmp = [0i64; 64];
    for u in 0..8 {
        let col: [i64; 8] = std::array::from_fn(|v| i64::from(blk[v * 8 + u]));
        if col[1..].iter().all(|&x| x == 0) {
            for y in 0..8 {
                tmp[y * 8 + u] = col[0] * 4;
            }
            continue;
        }
        let ([x0, x1, x2, x3], [t0, t1, t2, t3]) = idct_1d(col);
        let (x0, x1, x2, x3) = (x0 + 512, x1 + 512, x2 + 512, x3 + 512);
        tmp[u] = (x0 + t3) >> 10;
        tmp[56 + u] = (x0 - t3) >> 10;
        tmp[8 + u] = (x1 + t2) >> 10;
        tmp[48 + u] = (x1 - t2) >> 10;
        tmp[16 + u] = (x2 + t1) >> 10;
        tmp[40 + u] = (x2 - t1) >> 10;
        tmp[24 + u] = (x3 + t0) >> 10;
        tmp[32 + u] = (x3 - t0) >> 10;
    }
    const BIAS: i64 = 65_536 + (128 << 17);
    let cl = |v: i64| (v >> 17).clamp(0, 255) as u8;
    for y in 0..8 {
        let row: [i64; 8] = tmp[y * 8..y * 8 + 8].try_into().unwrap_or([0; 8]);
        let ([x0, x1, x2, x3], [t0, t1, t2, t3]) = idct_1d(row);
        let (x0, x1, x2, x3) = (x0 + BIAS, x1 + BIAS, x2 + BIAS, x3 + BIAS);
        let d = &mut plane[off + y * stride..off + y * stride + 8];
        d[0] = cl(x0 + t3);
        d[7] = cl(x0 - t3);
        d[1] = cl(x1 + t2);
        d[6] = cl(x1 - t2);
        d[2] = cl(x2 + t1);
        d[5] = cl(x2 - t1);
        d[3] = cl(x3 + t0);
        d[4] = cl(x3 - t0);
    }
}

/// Upsamples each component to full size (bilinear, centred) and converts to RGBA8, one
/// output row at a time so subsampled planes are never expanded in memory.
fn color_convert(f: &Frame, adobe: Option<u8>) -> Rgba8Image {
    let (w, h) = (f.width, f.height);
    let mut out = vec![255u8; w * h * 4];
    let ups: Vec<Option<Upsampler>> = f
        .comps
        .iter()
        .map(|c| (c.h != f.hmax || c.v != f.vmax).then(|| Upsampler::new(c, f, w, h)))
        .collect();
    // Rows are independent: large images convert in bands on the shared thread pool.
    if w * h >= 1 << 18 {
        use rayon::prelude::*;
        const BAND: usize = 64;
        out.par_chunks_mut(BAND * w * 4).enumerate().for_each(|(i, chunk)| convert_rows(f, adobe, &ups, i * BAND, chunk));
    } else {
        convert_rows(f, adobe, &ups, 0, &mut out);
    }
    Rgba8Image { width: w as u32, height: h as u32, pixels: out }
}

/// Converts the output rows starting at `y0` that fit in `out`.
fn convert_rows(f: &Frame, adobe: Option<u8>, ups: &[Option<Upsampler>], y0: usize, out: &mut [u8]) {
    let w = f.width;
    let mut rows: Vec<Vec<u8>> = vec![vec![0u8; w]; f.comps.len()];
    let mut col = Vec::new();
    for (dy, dst) in out.chunks_exact_mut(w * 4).enumerate() {
        let y = y0 + dy;
        for (i, c) in f.comps.iter().enumerate() {
            match &ups[i] {
                None => {
                    let stride = c.bw * 8;
                    rows[i].copy_from_slice(&c.plane[y * stride..y * stride + w]);
                }
                Some(u) => u.row(c, y, &mut col, &mut rows[i]),
            }
        }
        match rows.len() {
            1 => {
                for (d, &g) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&rows[0]) {
                    d[..3].fill(g);
                }
            }
            3 if adobe == Some(0) => {
                for (i, d) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    d[..3].copy_from_slice(&[rows[0][i], rows[1][i], rows[2][i]]);
                }
            }
            3 => {
                let px = &mut dst.as_chunks_mut::<4>().0[..w];
                let (ys, cbs, crs) = (&rows[0][..w], &rows[1][..w], &rows[2][..w]);
                for i in 0..w {
                    let [r, g, bl] = ycc_to_rgb(ys[i], cbs[i], crs[i]);
                    px[i] = [r, g, bl, 255];
                }
            }
            _ => {
                for (i, d) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (a, b, c, k) = (rows[0][i], rows[1][i], rows[2][i], rows[3][i]);
                    let [cy, mg, ye] = if adobe == Some(2) { ycc_to_rgb(a, b, c) } else { [a, b, c] };
                    // Adobe writes CMYK inverted: each channel already is (255 - ink).
                    let mul = |x: u8| ((u16::from(x) * u16::from(k) + 127) / 255) as u8;
                    d[..3].copy_from_slice(&[mul(cy), mul(mg), mul(ye)]);
                }
            }
        }
    }
}

/// Source index pair and 8-bit weight for each output position of a centred resample.
fn taps(n_out: usize, n_in: usize, num: usize, den: usize) -> Vec<(usize, usize, u32)> {
    (0..n_out)
        .map(|x| {
            // ((x + 0.5) * num / den - 0.5) in 1/256 units, clamped at the left edge.
            let s = (((2 * x + 1) * num * 256) / (2 * den)).saturating_sub(128);
            let x0 = (s >> 8).min(n_in - 1);
            (x0, (x0 + 1).min(n_in - 1), (s & 255) as u32)
        })
        .collect()
}

/// Centred bilinear upsampling of one subsampled component.
struct Upsampler {
    cw: usize,
    ys: Vec<(usize, usize, u32)>,
    /// Horizontal taps, or `None` for the common exact 2x case.
    xs: Option<Vec<(usize, usize, u32)>>,
    /// Horizontal factor is 1 (only vertical subsampling).
    copy_x: bool,
}

impl Upsampler {
    fn new(c: &Component, f: &Frame, w: usize, h: usize) -> Self {
        let cw = (w * c.h).div_ceil(f.hmax).max(1);
        let ch = (h * c.v).div_ceil(f.vmax).max(1);
        let copy_x = c.h == f.hmax;
        let xs = (!copy_x && c.h * 2 != f.hmax).then(|| taps(w, cw, c.h, f.hmax));
        Self { cw, ys: taps(h, ch, c.v, f.vmax), xs, copy_x }
    }

    /// Writes output row `y`; `col` is scratch for the vertically blended source row
    /// (values scaled by 256).
    fn row(&self, c: &Component, y: usize, col: &mut Vec<u32>, dst: &mut [u8]) {
        let stride = c.bw * 8;
        let cw = self.cw;
        let (y0, y1, ty) = self.ys[y];
        let r0 = &c.plane[y0 * stride..y0 * stride + cw];
        let r1 = &c.plane[y1 * stride..y1 * stride + cw];
        col.clear();
        col.extend(r0.iter().zip(r1).map(|(&a, &b)| u32::from(a) * (256 - ty) + u32::from(b) * ty));
        let px = |v: u32| ((v + 32_768) >> 16) as u8;
        if self.copy_x {
            for (d, &v) in dst.iter_mut().zip(col.iter()) {
                *d = px(v * 256);
            }
            return;
        }
        match &self.xs {
            Some(xs) => {
                for (d, &(x0, x1, tx)) in dst.iter_mut().zip(xs) {
                    *d = px(col[x0] * (256 - tx) + col[x1] * tx);
                }
            }
            None => upsample_2x_row(&col[..cw], dst),
        }
    }
}

/// JFIF YCbCr to RGB in 16.16 fixed point.
#[inline]
fn ycc_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    const fn fix(x: f64) -> i32 {
        (x * 65_536.0 + 0.5) as i32
    }
    let y = (i32::from(y) << 16) + 32_768;
    let cb = i32::from(cb) - 128;
    let cr = i32::from(cr) - 128;
    let cl = |v: i32| (v >> 16).clamp(0, 255) as u8;
    [cl(y + fix(1.402) * cr), cl(y - fix(0.344_136) * cb - fix(0.714_136) * cr), cl(y + fix(1.772) * cb)]
}

/// Exact 2x horizontal upsampling of one vertically blended chroma row (`col`, values
/// scaled by 256): even outputs sit 1/4 left of a source sample, odd ones 1/4 right. The
/// first and last samples clamp; the middle runs without edge checks.
fn upsample_2x_row(col: &[u32], dst: &mut [u8]) {
    let px = |v: u32| ((v + 32_768) >> 16) as u8;
    let cw = col.len();
    let w = dst.len();
    let edge = |i: usize| {
        let here = col[i] * 192;
        let left = if i == 0 { col[0] * 256 } else { here + col[i - 1] * 64 };
        let right = if i + 1 < cw { here + col[i + 1] * 64 } else { col[i] * 256 };
        (px(left), px(right))
    };
    let put = |dst: &mut [u8], i: usize, (l, r): (u8, u8)| {
        if 2 * i < w {
            dst[2 * i] = l;
        }
        if 2 * i + 1 < w {
            dst[2 * i + 1] = r;
        }
    };
    if cw == 0 {
        return;
    }
    put(dst, 0, edge(0));
    if cw > 2 {
        let middle = (cw - 2).min(w.saturating_sub(2) / 2);
        for (pair, win) in dst[2..2 + 2 * middle].as_chunks_mut::<2>().0.iter_mut().zip(col.windows(3)) {
            let here = win[1] * 192;
            pair[0] = px(here + win[0] * 64);
            pair[1] = px(here + win[2] * 64);
        }
        for i in 1 + middle..cw - 1 {
            put(dst, i, edge(i));
        }
    }
    if cw > 1 {
        put(dst, cw - 1, edge(cw - 1));
    }
}

#[cfg(test)]
mod upsample_tests {
    use super::upsample_2x_row;

    /// The loop `upsample_2x_row` replaced (every sample with its edge checks).
    fn reference(col: &[u32], dst: &mut [u8]) {
        let px = |v: u32| ((v + 32_768) >> 16) as u8;
        let (cw, w) = (col.len(), dst.len());
        for i in 0..cw {
            let here = col[i] * 192;
            let left = if i == 0 { col[0] * 256 } else { here + col[i - 1] * 64 };
            let right = if i + 1 < cw { here + col[i + 1] * 64 } else { col[i] * 256 };
            if 2 * i < w {
                dst[2 * i] = px(left);
            }
            if 2 * i + 1 < w {
                dst[2 * i + 1] = px(right);
            }
        }
    }

    #[test]
    fn matches_the_per_sample_loop_for_every_width() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for cw in 1..70usize {
            for w in [2 * cw, 2 * cw - 1, (2 * cw).saturating_sub(3).max(1)] {
                let col: Vec<u32> = (0..cw)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed % (255 * 256 + 1)) as u32
                    })
                    .collect();
                let (mut a, mut b) = (vec![0u8; w], vec![0u8; w]);
                upsample_2x_row(&col, &mut a);
                reference(&col, &mut b);
                assert_eq!(a, b, "cw {cw}, w {w}");
            }
        }
    }
}

#[cfg(test)]
mod fast_path_tests {
    use super::*;

    fn fixtures() -> Vec<(String, Vec<u8>)> {
        let dir = std::env::var("JPEG_COMPARE_DIR")
            .unwrap_or_else(|_| format!("{}/tests/fixtures/codec", env!("CARGO_MANIFEST_DIR")));
        let mut v: Vec<_> = std::fs::read_dir(&dir)
            .expect("fixture dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
            .map(|p| (p.file_name().unwrap_or_default().to_string_lossy().into_owned(), std::fs::read(&p).expect("read")))
            .collect();
        v.sort();
        v
    }

    /// zune-jpeg and the engine's decoder agree on every JPEG the fast path takes, and the
    /// fast path leaves CMYK to the engine's decoder.
    #[test]
    fn fast_path_matches_the_engine_decoder() {
        for (name, bytes) in fixtures() {
            let Some(fast) = decode_fast(&bytes, 1 << 26, None) else {
                eprintln!("{name}: left to the engine's decoder");
                assert!(!name.contains("gray") && !name.starts_with('q') && !name.starts_with("prog"), "{name} should take the fast path");
                continue;
            };
            let own = decode_own(&bytes, 1 << 26).expect(&name);
            assert_eq!((fast.width, fast.height), (own.width, own.height), "{name}");
            let (mut sum, mut max) = (0u64, 0u8);
            for (a, b) in fast.pixels.iter().zip(&own.pixels) {
                let d = a.abs_diff(*b);
                sum += u64::from(d);
                max = max.max(d);
            }
            let mean = sum as f64 / fast.pixels.len() as f64;
            eprintln!("{name}: mean {mean:.3} max {max}");
            assert!(mean < 0.5 && max <= 8, "{name}: mean {mean} max {max}");
        }
    }

    #[test]
    fn cut_files_go_to_the_engine_decoder() {
        let bytes = std::fs::read(format!("{}/tests/fixtures/codec/q420.jpg", env!("CARGO_MANIFEST_DIR"))).expect("q420");
        let cut = &bytes[..bytes.len() / 2];
        assert!(decode_fast(cut, 1 << 26, None).is_none());
        assert_eq!(decode(cut, 1 << 26).ok().map(|i| i.pixels), decode_own(cut, 1 << 26).ok().map(|i| i.pixels));
    }

    #[test]
    fn cmyk_goes_to_the_engine_decoder() {
        let bytes = std::fs::read(format!("{}/tests/fixtures/codec/cmyk.jpg", env!("CARGO_MANIFEST_DIR"))).expect("cmyk");
        assert!(decode_fast(&bytes, 1 << 26, None).is_none());
        assert!(decode(&bytes, 1 << 26).is_ok());
    }

    #[test]
    fn oversized_images_get_the_engine_decoders_error() {
        let bytes = std::fs::read(format!("{}/tests/fixtures/codec/q420.jpg", env!("CARGO_MANIFEST_DIR"))).expect("q420");
        assert!(decode_fast(&bytes, 10, None).is_none());
        assert!(decode(&bytes, 10).is_err());
    }
}
