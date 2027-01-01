//! VP8 key-frame decoding (RFC 6386) for lossy WebP: boolean entropy decoder, intra
//! prediction, DCT/WHT residuals, the normal and simple loop filters, and YUV 4:2:0 to
//! RGB with the same "fancy" chroma upsampling and fixed-point maths as libwebp.

// Loops index several spec tables by the same position, as RFC 6386 does.
#![allow(clippy::needless_range_loop)]

use super::CodecError;
use super::vp8_tables::{AC_QUANT, COEFF_PROBS, COEFF_UPDATE_PROBS, DC_QUANT, KEYFRAME_BPRED_MODE_PROBS};

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

/// Boolean entropy decoder. It keeps up to 56 bits of input in `value` and refills
/// seven bytes at a time (libwebp's layout), so most bits cost no memory read. Past the
/// end of the data it reads zero bytes, as the byte-at-a-time version did.
struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u64,
    /// Bits of `value` below the 8-bit window; negative means refill first.
    bits: i32,
    /// The range minus one.
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut d = Self { data, pos: 0, value: 0, bits: -8, range: 254 };
        d.refill();
        d
    }

    #[inline]
    fn byte(&mut self) -> u8 {
        let b = self.data.get(self.pos).copied().unwrap_or(0);
        self.pos += 1;
        b
    }

    #[inline]
    fn refill(&mut self) {
        if let Some(&chunk) = self.data.get(self.pos..).and_then(|rest| rest.first_chunk::<8>()) {
            self.value = (self.value << 56) | (u64::from_be_bytes(chunk) >> 8);
            self.pos += 7;
            self.bits += 56;
        } else {
            let b = self.byte();
            self.value = (self.value << 8) | u64::from(b);
            self.bits += 8;
        }
    }

    #[inline]
    fn bool(&mut self, prob: u8) -> bool {
        if self.bits < 0 {
            self.refill();
        }
        let pos = self.bits as u32;
        let split = (self.range * u32::from(prob)) >> 8;
        let bit = (self.value >> pos) as u32 > split;
        let mut range = if bit {
            self.value -= u64::from(split + 1) << pos;
            self.range - split
        } else {
            split + 1
        };
        // Normalise the range back to 128..=255.
        let shift = range.leading_zeros().saturating_sub(24);
        range <<= shift;
        self.bits -= shift as i32;
        self.range = range - 1;
        bit
    }

    #[inline]
    fn flag(&mut self) -> bool {
        self.bool(128)
    }

    fn literal(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.flag());
        }
        v
    }

    fn signed(&mut self, n: u32) -> i32 {
        let v = self.literal(n) as i32;
        if self.flag() { -v } else { v }
    }

    fn optional_signed(&mut self, n: u32) -> i32 {
        if self.flag() { self.signed(n) } else { 0 }
    }

    /// Whether reading ran well past the data (corrupt or truncated partition).
    fn overrun(&self) -> bool {
        // Bytes consumed so far, counting the ones still buffered as unread.
        let consumed = self.pos as i64 + 1 - (i64::from(self.bits) + 7).div_euclid(8);
        consumed > self.data.len() as i64 + 8
    }
}

// B_PRED sub-block modes, RFC order.
const B_DC: u8 = 0;
const B_TM: u8 = 1;
const B_VE: u8 = 2;
const B_HE: u8 = 3;
const B_LD: u8 = 4;
const B_RD: u8 = 5;
const B_VR: u8 = 6;
const B_VL: u8 = 7;
const B_HD: u8 = 8;
const B_HU: u8 = 9;

/// Tree for the B_PRED sub-block mode (leaves are `-mode`).
const BMODE_TREE: [i8; 18] = [
    -(B_DC as i8), 2, -(B_TM as i8), 4, -(B_VE as i8), 6, 8, 12, -(B_HE as i8), 10, -(B_RD as i8), -(B_VR as i8),
    -(B_LD as i8), 14, -(B_VL as i8), 16, -(B_HD as i8), -(B_HU as i8),
];

// 16x16 luma and chroma modes.
const DC_PRED: u8 = 0;
const V_PRED: u8 = 1;
const H_PRED: u8 = 2;
const TM_PRED: u8 = 3;

const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// Band of each coefficient position, plus a sentinel for position 16.
const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];
const CAT3: [u8; 3] = [173, 148, 140];
const CAT4: [u8; 4] = [176, 155, 140, 135];
const CAT5: [u8; 5] = [180, 157, 141, 134, 130];
const CAT6: [u8; 11] = [254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129];

type Probs = [[[u8; 11]; 3]; 8];
/// Token probabilities per coefficient position 0..=16 (position 16 is a sentinel).
type PosProbs = [[[u8; 11]; 3]; 17];

fn read_tree(d: &mut BoolDecoder, tree: &[i8], probs: &[u8]) -> u8 {
    let mut i = 0usize;
    loop {
        let next = tree[i + usize::from(d.bool(probs[i >> 1]))];
        if next <= 0 {
            return (-next) as u8;
        }
        i = next as usize;
    }
}

#[derive(Clone, Copy, Default)]
struct Quant {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

#[derive(Clone, Copy, Default)]
struct FilterInfo {
    limit: i32,
    ilevel: i32,
    hev: i32,
    inner: bool,
}

/// A decoded key frame: planes padded to whole macroblocks.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
}

pub fn decode(data: &[u8], max_pixels: usize) -> Result<Frame, CodecError> {
    if data.len() < 10 {
        return Err(err("truncated VP8 frame"));
    }
    let tag = u32::from(data[0]) | (u32::from(data[1]) << 8) | (u32::from(data[2]) << 16);
    if tag & 1 != 0 {
        return Err(err("VP8 frame is not a key frame"));
    }
    let first_size = (tag >> 5) as usize;
    if data[3..6] != [0x9d, 0x01, 0x2a] {
        return Err(err("bad VP8 start code"));
    }
    let width = (u16::from_le_bytes([data[6], data[7]]) & 0x3fff) as usize;
    let height = (u16::from_le_bytes([data[8], data[9]]) & 0x3fff) as usize;
    if width == 0 || height == 0 {
        return Err(err("bad VP8 dimensions"));
    }
    if width * height > max_pixels {
        return Err(err("WebP too large"));
    }
    let rest = &data[10..];
    if first_size > rest.len() {
        return Err(err("truncated VP8 first partition"));
    }
    let mut d = BoolDecoder::new(&rest[..first_size]);
    let _color_space = d.flag();
    let _clamp = d.flag();

    // Segmentation.
    let segmentation = d.flag();
    let mut update_map = false;
    let mut absolute = false;
    let mut seg_quant = [0i32; 4];
    let mut seg_filter = [0i32; 4];
    let mut seg_probs = [255u8; 3];
    if segmentation {
        update_map = d.flag();
        if d.flag() {
            absolute = d.flag();
            for q in &mut seg_quant {
                *q = d.optional_signed(7);
            }
            for f in &mut seg_filter {
                *f = d.optional_signed(6);
            }
        }
        if update_map {
            for p in &mut seg_probs {
                *p = if d.flag() { d.literal(8) as u8 } else { 255 };
            }
        }
    }

    // Loop filter.
    let simple = d.flag();
    let level = d.literal(6) as i32;
    let sharpness = d.literal(3) as i32;
    let mut ref_delta = 0;
    let mut mode_delta = 0;
    let use_delta = d.flag();
    if use_delta && d.flag() {
        for i in 0..4 {
            if d.flag() {
                let v = d.signed(6);
                if i == 0 {
                    ref_delta = v;
                }
            }
        }
        for i in 0..4 {
            if d.flag() {
                let v = d.signed(6);
                if i == 0 {
                    mode_delta = v;
                }
            }
        }
    }

    // Token partitions.
    let num_parts = 1usize << d.literal(2);
    let mut parts = Vec::with_capacity(num_parts);
    {
        let after = &rest[first_size..];
        let sizes_len = 3 * (num_parts - 1);
        if after.len() < sizes_len {
            return Err(err("truncated VP8 partition table"));
        }
        let mut start = sizes_len;
        for p in 0..num_parts {
            let size = if p + 1 < num_parts {
                let s = &after[p * 3..p * 3 + 3];
                usize::from(s[0]) | (usize::from(s[1]) << 8) | (usize::from(s[2]) << 16)
            } else {
                after.len().saturating_sub(start)
            };
            let end = start.saturating_add(size).min(after.len());
            parts.push(BoolDecoder::new(&after[start.min(end)..end]));
            start = end;
        }
    }

    // Quantisers.
    let base_q = d.literal(7) as i32;
    let dq_y1_dc = d.optional_signed(4);
    let dq_y2_dc = d.optional_signed(4);
    let dq_y2_ac = d.optional_signed(4);
    let dq_uv_dc = d.optional_signed(4);
    let dq_uv_ac = d.optional_signed(4);
    let mut quants = [Quant::default(); 4];
    for (s, q) in quants.iter_mut().enumerate() {
        let qi = if segmentation { if absolute { seg_quant[s] } else { base_q + seg_quant[s] } } else { base_q };
        let at = |table: &[i16; 128], i: i32, max: i32| i32::from(table[i.clamp(0, max) as usize]);
        q.y1 = [at(&DC_QUANT, qi + dq_y1_dc, 127), at(&AC_QUANT, qi, 127)];
        q.y2 = [at(&DC_QUANT, qi + dq_y2_dc, 127) * 2, ((at(&AC_QUANT, qi + dq_y2_ac, 127) * 101_581) >> 16).max(8)];
        q.uv = [at(&DC_QUANT, qi + dq_uv_dc, 117), at(&AC_QUANT, qi + dq_uv_ac, 127)];
    }

    let _refresh_probs = d.flag();
    let mut probs: [Probs; 4] = [[[[0; 11]; 3]; 8]; 4];
    for t in 0..4 {
        for b in 0..8 {
            for c in 0..3 {
                for p in 0..11 {
                    let i = ((t * 8 + b) * 3 + c) * 11 + p;
                    probs[t][b][c][p] = if d.bool(COEFF_UPDATE_PROBS[i]) { d.literal(8) as u8 } else { COEFF_PROBS[i] };
                }
            }
        }
    }
    // The same tables laid out by coefficient position (band lookup done once here).
    let probs: [PosProbs; 4] = std::array::from_fn(|t| std::array::from_fn(|n| probs[t][BANDS[n]]));
    let skip_prob = if d.flag() { Some(d.literal(8) as u8) } else { None };

    // Filter strengths per segment and per (not B_PRED, B_PRED).
    let filter_type = if level == 0 { 0 } else if simple { 1 } else { 2 };
    let mut strengths = [[FilterInfo::default(); 2]; 4];
    for (s, row) in strengths.iter_mut().enumerate() {
        let base = if segmentation { if absolute { seg_filter[s] } else { level + seg_filter[s] } } else { level };
        for (i4, info) in row.iter_mut().enumerate() {
            let mut l = base;
            if use_delta {
                l += ref_delta;
                if i4 == 1 {
                    l += mode_delta;
                }
            }
            let l = l.clamp(0, 63);
            if l > 0 {
                let mut il = l;
                if sharpness > 0 {
                    il >>= if sharpness > 4 { 2 } else { 1 };
                    il = il.min(9 - sharpness);
                }
                il = il.max(1);
                *info = FilterInfo { limit: 2 * l + il, ilevel: il, hev: if l >= 40 { 2 } else if l >= 15 { 1 } else { 0 }, inner: i4 == 1 };
            } else {
                *info = FilterInfo { inner: i4 == 1, ..FilterInfo::default() };
            }
        }
    }

    let mbw = width.div_ceil(16);
    let mbh = height.div_ceil(16);
    let y_stride = mbw * 16;
    let uv_stride = mbw * 8;
    let mut f = Frame {
        width,
        height,
        y: vec![0; y_stride * mbh * 16],
        u: vec![0; uv_stride * mbh * 8],
        v: vec![0; uv_stride * mbh * 8],
        y_stride,
        uv_stride,
    };
    let mut finfo = vec![FilterInfo::default(); mbw * mbh];

    // Per-column "above" contexts: B_PRED modes (4 per MB), non-zero flags.
    let mut top_modes = vec![B_DC; mbw * 4];
    let mut top_nz_y = vec![0u8; mbw * 4];
    let mut top_nz_u = vec![0u8; mbw * 2];
    let mut top_nz_v = vec![0u8; mbw * 2];
    let mut top_nz_dc = vec![0u8; mbw];

    for mby in 0..mbh {
        let mut left_modes = [B_DC; 4];
        let mut left_nz_y = [0u8; 4];
        let mut left_nz_u = [0u8; 2];
        let mut left_nz_v = [0u8; 2];
        let mut left_nz_dc = 0u8;
        let part = mby % num_parts;
        for mbx in 0..mbw {
            // --- modes (first partition) ---
            let segment = if update_map {
                if !d.bool(seg_probs[0]) { usize::from(d.bool(seg_probs[1])) } else { 2 + usize::from(d.bool(seg_probs[2])) }
            } else {
                0
            };
            let skip = skip_prob.is_some_and(|p| d.bool(p));
            let is_i4 = !d.bool(145);
            let mut bmodes = [B_DC; 16];
            let ymode;
            if !is_i4 {
                ymode = if d.bool(156) {
                    if d.bool(128) { TM_PRED } else { H_PRED }
                } else if d.bool(163) {
                    V_PRED
                } else {
                    DC_PRED
                };
                let implied = match ymode {
                    DC_PRED => B_DC,
                    V_PRED => B_VE,
                    H_PRED => B_HE,
                    _ => B_TM,
                };
                top_modes[mbx * 4..mbx * 4 + 4].fill(implied);
                left_modes = [implied; 4];
            } else {
                ymode = 4;
                for y in 0..4 {
                    let mut left = left_modes[y];
                    for x in 0..4 {
                        let above = top_modes[mbx * 4 + x];
                        let at = (usize::from(above) * 10 + usize::from(left)) * 9;
                        let m = read_tree(&mut d, &BMODE_TREE, &KEYFRAME_BPRED_MODE_PROBS[at..at + 9]);
                        bmodes[y * 4 + x] = m;
                        top_modes[mbx * 4 + x] = m;
                        left = m;
                    }
                    left_modes[y] = left;
                }
            }
            let uvmode = if !d.bool(142) {
                DC_PRED
            } else if !d.bool(114) {
                V_PRED
            } else if d.bool(183) {
                TM_PRED
            } else {
                H_PRED
            };

            // --- residuals (token partition) ---
            let q = quants[segment];
            let mut coeffs = [0i32; 384];
            let mut nonzero = false;
            if !skip {
                let br = &mut parts[part];
                let mut first = 0;
                let mut ytype = 3;
                if !is_i4 {
                    let mut dc = [0i32; 16];
                    let ctx = usize::from(top_nz_dc[mbx] + left_nz_dc);
                    let n = get_coeffs(br, &probs[1], ctx, q.y2, 0, &mut dc);
                    let nz = u8::from(n > 0);
                    top_nz_dc[mbx] = nz;
                    left_nz_dc = nz;
                    let mut out = [0i32; 16];
                    inverse_wht(&dc, &mut out);
                    for (b, v) in out.iter().enumerate() {
                        coeffs[b * 16] = (*v).clamp(-32768, 32767);
                    }
                    first = 1;
                    ytype = 0;
                }
                for y in 0..4 {
                    let mut l = left_nz_y[y];
                    for x in 0..4 {
                        let ctx = usize::from(l + top_nz_y[mbx * 4 + x]);
                        let b = y * 4 + x;
                        let n = get_coeffs(br, &probs[ytype], ctx, q.y1, first, &mut coeffs[b * 16..b * 16 + 16]);
                        l = u8::from(n > first);
                        top_nz_y[mbx * 4 + x] = l;
                        nonzero |= l != 0 || coeffs[b * 16] != 0;
                    }
                    left_nz_y[y] = l;
                }
                for (plane, (top, left)) in [(&mut top_nz_u, &mut left_nz_u), (&mut top_nz_v, &mut left_nz_v)].into_iter().enumerate() {
                    for y in 0..2 {
                        let mut l = left[y];
                        for x in 0..2 {
                            let ctx = usize::from(l + top[mbx * 2 + x]);
                            let b = 16 + plane * 4 + y * 2 + x;
                            let n = get_coeffs(br, &probs[2], ctx, q.uv, 0, &mut coeffs[b * 16..b * 16 + 16]);
                            l = u8::from(n > 0);
                            top[mbx * 2 + x] = l;
                            nonzero |= l != 0;
                        }
                        left[y] = l;
                    }
                }
            } else {
                left_nz_y = [0; 4];
                left_nz_u = [0; 2];
                left_nz_v = [0; 2];
                top_nz_y[mbx * 4..mbx * 4 + 4].fill(0);
                top_nz_u[mbx * 2..mbx * 2 + 2].fill(0);
                top_nz_v[mbx * 2..mbx * 2 + 2].fill(0);
                if !is_i4 {
                    top_nz_dc[mbx] = 0;
                    left_nz_dc = 0;
                }
            }

            if filter_type > 0 {
                let mut info = strengths[segment][usize::from(is_i4)];
                info.inner |= nonzero;
                finfo[mby * mbw + mbx] = info;
            }
            reconstruct(&mut f, mbx, mby, mbw, ymode, &bmodes, uvmode, &coeffs);
        }
        if d.overrun() || parts[part].overrun() {
            return Err(err("truncated VP8 data"));
        }
    }

    if filter_type > 0 {
        for mby in 0..mbh {
            for mbx in 0..mbw {
                loop_filter(&mut f, mbx, mby, &finfo[mby * mbw + mbx], filter_type == 1);
            }
        }
    }
    Ok(f)
}

/// Decodes one block's tokens; returns the position after the last token read.
fn get_coeffs(br: &mut BoolDecoder, probs: &PosProbs, ctx: usize, dq: [i32; 2], first: usize, out: &mut [i32]) -> usize {
    let out: &mut [i32; 16] = match out.first_chunk_mut() {
        Some(o) => o,
        None => return first,
    };
    let mut n = first.min(16);
    let mut p = &probs[n][ctx];
    while n < 16 {
        if !br.bool(p[0]) {
            return n;
        }
        while !br.bool(p[1]) {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = &probs[n][0];
        }
        let v;
        let next = &probs[n + 1];
        if !br.bool(p[2]) {
            v = 1;
            p = &next[1];
        } else {
            v = large_value(br, p);
            p = &next[2];
        }
        let signed = if br.flag() { -v } else { v };
        // Held to 16 bits, as libvpx stores coefficients: real streams stay well inside,
        // and a damaged one cannot overflow the transforms.
        out[ZIGZAG[n]] = (signed * dq[usize::from(n > 0)]).clamp(-32768, 32767);
        n += 1;
    }
    16
}

fn large_value(br: &mut BoolDecoder, p: &[u8; 11]) -> i32 {
    if !br.bool(p[3]) {
        if !br.bool(p[4]) { 2 } else { 3 + i32::from(br.bool(p[5])) }
    } else if !br.bool(p[6]) {
        if !br.bool(p[7]) {
            5 + i32::from(br.bool(159))
        } else {
            let mut v = 7 + 2 * i32::from(br.bool(165));
            v += i32::from(br.bool(145));
            v
        }
    } else {
        let b1 = usize::from(br.bool(p[8]));
        let b0 = usize::from(br.bool(p[9 + b1]));
        let cat = 2 * b1 + b0;
        let tab: &[u8] = match cat {
            0 => &CAT3,
            1 => &CAT4,
            2 => &CAT5,
            _ => &CAT6,
        };
        let mut v = 0i32;
        for &t in tab {
            v = v + v + i32::from(br.bool(t));
        }
        v + 3 + (8 << cat)
    }
}

fn inverse_wht(input: &[i32; 16], out: &mut [i32; 16]) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a0 = input[i] + input[12 + i];
        let a1 = input[4 + i] + input[8 + i];
        let a2 = input[4 + i] - input[8 + i];
        let a3 = input[i] - input[12 + i];
        tmp[i] = a0 + a1;
        tmp[8 + i] = a0 - a1;
        tmp[4 + i] = a3 + a2;
        tmp[12 + i] = a3 - a2;
    }
    for i in 0..4 {
        let dc = tmp[i * 4] + 3;
        let a0 = dc + tmp[3 + i * 4];
        let a1 = tmp[1 + i * 4] + tmp[2 + i * 4];
        let a2 = tmp[1 + i * 4] - tmp[2 + i * 4];
        let a3 = dc - tmp[3 + i * 4];
        out[i * 4] = (a0 + a1) >> 3;
        out[i * 4 + 1] = (a3 + a2) >> 3;
        out[i * 4 + 2] = (a0 - a1) >> 3;
        out[i * 4 + 3] = (a3 - a2) >> 3;
    }
}

#[inline]
fn mul1(a: i32) -> i32 {
    ((i64::from(a) * 20091) >> 16) as i32 + a
}

#[inline]
fn mul2(a: i32) -> i32 {
    ((i64::from(a) * 35468) >> 16) as i32
}

/// Inverse DCT of one 4x4 block, added to `dst` (row stride `stride`).
fn idct_add(input: &[i32], dst: &mut [u8], at: usize, stride: usize) {
    if input[1..16].iter().all(|&c| c == 0) {
        // DC only (the common case): every pixel gets the same offset, exactly what the
        // full transform gives.
        let dc = (input[0] + 4) >> 3;
        if dc != 0 {
            for r in 0..4 {
                for px in &mut dst[at + r * stride..at + r * stride + 4] {
                    *px = (i32::from(*px) + dc).clamp(0, 255) as u8;
                }
            }
        }
        return;
    }
    let mut c = [0i32; 16];
    for i in 0..4 {
        let a = input[i] + input[8 + i];
        let b = input[i] - input[8 + i];
        let cc = mul2(input[4 + i]) - mul1(input[12 + i]);
        let d = mul1(input[4 + i]) + mul2(input[12 + i]);
        c[i * 4] = a + d;
        c[i * 4 + 1] = b + cc;
        c[i * 4 + 2] = b - cc;
        c[i * 4 + 3] = a - d;
    }
    for i in 0..4 {
        let dc = c[i] + 4;
        let a = dc + c[8 + i];
        let b = dc - c[8 + i];
        let cc = mul2(c[4 + i]) - mul1(c[12 + i]);
        let d = mul1(c[4 + i]) + mul2(c[12 + i]);
        let row = at + i * stride;
        for (x, v) in [a + d, b + cc, b - cc, a - d].into_iter().enumerate() {
            dst[row + x] = (i32::from(dst[row + x]) + (v >> 3)).clamp(0, 255) as u8;
        }
    }
}

#[inline]
fn avg2(a: u8, b: u8) -> u8 {
    ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
}

#[inline]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
}

/// Work area for one macroblock's luma: row 0 is the row above (with top-left at
/// column 0 and four top-right pixels at 17..21), column 0 is the left edge.
const WS: usize = 21;

#[allow(clippy::too_many_arguments)]
fn reconstruct(f: &mut Frame, mbx: usize, mby: usize, mbw: usize, ymode: u8, bmodes: &[u8; 16], uvmode: u8, coeffs: &[i32; 384]) {
    let ys = f.y_stride;
    // ---- luma ----
    let mut b = [0u8; WS * 17];
    let (x0, y0) = (mbx * 16, mby * 16);
    if mby == 0 {
        b[..WS].fill(127);
    } else {
        let above = (y0 - 1) * ys;
        b[0] = if mbx == 0 { 129 } else { f.y[above + x0 - 1] };
        b[1..17].copy_from_slice(&f.y[above + x0..above + x0 + 16]);
        if mbx + 1 < mbw {
            b[17..21].copy_from_slice(&f.y[above + x0 + 16..above + x0 + 20]);
        } else {
            let last = f.y[above + x0 + 15];
            b[17..21].fill(last);
        }
    }
    for r in 0..16 {
        b[(r + 1) * WS] = if mbx == 0 { 129 } else { f.y[(y0 + r) * ys + x0 - 1] };
    }
    if ymode < 4 {
        predict_block(&mut b, WS, 1, 16, ymode, mbx > 0, mby > 0);
        for blk in 0..16 {
            let at = (1 + (blk / 4) * 4) * WS + 1 + (blk % 4) * 4;
            idct_add(&coeffs[blk * 16..blk * 16 + 16], &mut b, at, WS);
        }
    } else {
        for blk in 0..16 {
            let (sx, sy) = (blk % 4, blk / 4);
            let at = (1 + sy * 4) * WS + 1 + sx * 4;
            predict_sub(&mut b, at, sx == 3, bmodes[blk]);
            idct_add(&coeffs[blk * 16..blk * 16 + 16], &mut b, at, WS);
        }
    }
    for r in 0..16 {
        f.y[(y0 + r) * ys + x0..(y0 + r) * ys + x0 + 16].copy_from_slice(&b[(r + 1) * WS + 1..(r + 1) * WS + 17]);
    }

    // ---- chroma ----
    let cs = f.uv_stride;
    let (cx0, cy0) = (mbx * 8, mby * 8);
    for (pi, plane) in [&mut f.u, &mut f.v].into_iter().enumerate() {
        const CW: usize = 9;
        let mut c = [0u8; CW * 9];
        if mby == 0 {
            c[..CW].fill(127);
        } else {
            let above = (cy0 - 1) * cs;
            c[0] = if mbx == 0 { 129 } else { plane[above + cx0 - 1] };
            c[1..9].copy_from_slice(&plane[above + cx0..above + cx0 + 8]);
        }
        for r in 0..8 {
            c[(r + 1) * CW] = if mbx == 0 { 129 } else { plane[(cy0 + r) * cs + cx0 - 1] };
        }
        predict_block(&mut c, CW, 1, 8, uvmode, mbx > 0, mby > 0);
        for blk in 0..4 {
            let at = (1 + (blk / 2) * 4) * CW + 1 + (blk % 2) * 4;
            let o = (16 + pi * 4 + blk) * 16;
            idct_add(&coeffs[o..o + 16], &mut c, at, CW);
        }
        for r in 0..8 {
            plane[(cy0 + r) * cs + cx0..(cy0 + r) * cs + cx0 + 8].copy_from_slice(&c[(r + 1) * CW + 1..(r + 1) * CW + 9]);
        }
    }
}

/// 16x16 luma or 8x8 chroma prediction into a work area with a one-pixel border.
fn predict_block(b: &mut [u8], stride: usize, off: usize, size: usize, mode: u8, has_left: bool, has_top: bool) {
    let origin = stride + off;
    let top = |b: &[u8], x: usize| b[off + x];
    let left = |b: &[u8], y: usize| b[(y + 1) * stride + off - 1];
    let shift = if size == 16 { 4 } else { 3 };
    match mode {
        DC_PRED => {
            let mut sum = 0u32;
            let dc = match (has_top, has_left) {
                (true, true) => {
                    for i in 0..size {
                        sum += u32::from(top(b, i)) + u32::from(left(b, i));
                    }
                    (sum + size as u32) >> (shift + 1)
                }
                (true, false) => {
                    for i in 0..size {
                        sum += u32::from(top(b, i));
                    }
                    (sum + (size as u32 >> 1)) >> shift
                }
                (false, true) => {
                    for i in 0..size {
                        sum += u32::from(left(b, i));
                    }
                    (sum + (size as u32 >> 1)) >> shift
                }
                (false, false) => 128,
            } as u8;
            for y in 0..size {
                b[origin + y * stride..origin + y * stride + size].fill(dc);
            }
        }
        V_PRED => {
            for y in 0..size {
                b.copy_within(off..off + size, origin + y * stride);
            }
        }
        H_PRED => {
            for y in 0..size {
                let l = left(b, y);
                b[origin + y * stride..origin + y * stride + size].fill(l);
            }
        }
        _ => {
            let tl = i32::from(b[off - 1]);
            for y in 0..size {
                let l = i32::from(left(b, y));
                for x in 0..size {
                    b[origin + y * stride + x] = (l + i32::from(top(b, x)) - tl).clamp(0, 255) as u8;
                }
            }
        }
    }
}

/// 4x4 sub-block prediction at `at` inside the luma work area.
fn predict_sub(b: &mut [u8], at: usize, right_col: bool, mode: u8) {
    let s = WS;
    let p = b[at - s - 1];
    let mut a = [0u8; 8];
    a[..4].copy_from_slice(&b[at - s..at - s + 4]);
    if right_col {
        // Column 3 always uses the macroblock's top-right pixels.
        a[4..].copy_from_slice(&b[17..21]);
    } else {
        a[4..].copy_from_slice(&b[at - s + 4..at - s + 8]);
    }
    let l = [b[at - 1], b[at + s - 1], b[at + 2 * s - 1], b[at + 3 * s - 1]];
    let mut o = [[0u8; 4]; 4]; // o[y][x]
    match mode {
        B_DC => {
            let mut dc = 4u32;
            for i in 0..4 {
                dc += u32::from(a[i]) + u32::from(l[i]);
            }
            o = [[(dc >> 3) as u8; 4]; 4];
        }
        B_TM => {
            for y in 0..4 {
                for x in 0..4 {
                    o[y][x] = (i32::from(l[y]) + i32::from(a[x]) - i32::from(p)).clamp(0, 255) as u8;
                }
            }
        }
        B_VE => {
            let row = [avg3(p, a[0], a[1]), avg3(a[0], a[1], a[2]), avg3(a[1], a[2], a[3]), avg3(a[2], a[3], a[4])];
            o = [row; 4];
        }
        B_HE => {
            let col = [avg3(p, l[0], l[1]), avg3(l[0], l[1], l[2]), avg3(l[1], l[2], l[3]), avg3(l[2], l[3], l[3])];
            for y in 0..4 {
                o[y] = [col[y]; 4];
            }
        }
        B_LD => {
            for y in 0..4 {
                for x in 0..4 {
                    let i = x + y;
                    o[y][x] = avg3(a[i], a[i + 1], a[(i + 2).min(7)]);
                }
            }
        }
        B_RD => {
            let e = [l[3], l[2], l[1], l[0], p, a[0], a[1], a[2], a[3]];
            for y in 0..4 {
                for x in 0..4 {
                    let c = 4 + x - y;
                    o[y][x] = avg3(e[c - 1], e[c], e[c + 1]);
                }
            }
        }
        B_VR => {
            let (x_, i, j, k) = (p, l[0], l[1], l[2]);
            o[0][0] = avg2(x_, a[0]);
            o[2][1] = o[0][0];
            o[0][1] = avg2(a[0], a[1]);
            o[2][2] = o[0][1];
            o[0][2] = avg2(a[1], a[2]);
            o[2][3] = o[0][2];
            o[0][3] = avg2(a[2], a[3]);
            o[3][0] = avg3(k, j, i);
            o[2][0] = avg3(j, i, x_);
            o[1][0] = avg3(i, x_, a[0]);
            o[3][1] = o[1][0];
            o[1][1] = avg3(x_, a[0], a[1]);
            o[3][2] = o[1][1];
            o[1][2] = avg3(a[0], a[1], a[2]);
            o[3][3] = o[1][2];
            o[1][3] = avg3(a[1], a[2], a[3]);
        }
        B_VL => {
            o[0][0] = avg2(a[0], a[1]);
            o[0][1] = avg2(a[1], a[2]);
            o[2][0] = o[0][1];
            o[0][2] = avg2(a[2], a[3]);
            o[2][1] = o[0][2];
            o[0][3] = avg2(a[3], a[4]);
            o[2][2] = o[0][3];
            o[1][0] = avg3(a[0], a[1], a[2]);
            o[1][1] = avg3(a[1], a[2], a[3]);
            o[3][0] = o[1][1];
            o[1][2] = avg3(a[2], a[3], a[4]);
            o[3][1] = o[1][2];
            o[1][3] = avg3(a[3], a[4], a[5]);
            o[3][2] = o[1][3];
            o[2][3] = avg3(a[4], a[5], a[6]);
            o[3][3] = avg3(a[5], a[6], a[7]);
        }
        B_HD => {
            let (x_, i, j, k, ll) = (p, l[0], l[1], l[2], l[3]);
            o[0][0] = avg2(i, x_);
            o[1][2] = o[0][0];
            o[1][0] = avg2(j, i);
            o[2][2] = o[1][0];
            o[2][0] = avg2(k, j);
            o[3][2] = o[2][0];
            o[3][0] = avg2(ll, k);
            o[0][3] = avg3(a[0], a[1], a[2]);
            o[0][2] = avg3(x_, a[0], a[1]);
            o[0][1] = avg3(i, x_, a[0]);
            o[1][3] = o[0][1];
            o[1][1] = avg3(j, i, x_);
            o[2][3] = o[1][1];
            o[2][1] = avg3(k, j, i);
            o[3][3] = o[2][1];
            o[3][1] = avg3(ll, k, j);
        }
        _ => {
            // B_HU
            let (i, j, k, ll) = (l[0], l[1], l[2], l[3]);
            o[0][0] = avg2(i, j);
            o[0][2] = avg2(j, k);
            o[1][0] = o[0][2];
            o[1][2] = avg2(k, ll);
            o[2][0] = o[1][2];
            o[0][1] = avg3(i, j, k);
            o[0][3] = avg3(j, k, ll);
            o[1][1] = o[0][3];
            o[1][3] = avg3(k, ll, ll);
            o[2][1] = o[1][3];
            o[2][2] = ll;
            o[2][3] = ll;
            o[3] = [ll; 4];
        }
    }
    for (y, row) in o.iter().enumerate() {
        b[at + y * s..at + y * s + 4].copy_from_slice(row);
    }
}

// ---------------------------------------------------------------------------------
// Loop filter
// ---------------------------------------------------------------------------------

#[inline]
fn sclip1(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline]
fn sclip2(v: i32) -> i32 {
    v.clamp(-16, 15)
}

#[inline]
fn clip1(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// The 6-tap macroblock-edge filter on `p = [p3, p2, p1, p0, q0, q1, q2, q3]`.
#[inline]
fn filter6(p: &mut [i32; 8]) {
    let a = sclip1(3 * (p[4] - p[3]) + sclip1(p[2] - p[5]));
    let a1 = (27 * a + 63) >> 7;
    let a2 = (18 * a + 63) >> 7;
    let a3 = (9 * a + 63) >> 7;
    p[1] = i32::from(clip1(p[1] + a3));
    p[2] = i32::from(clip1(p[2] + a2));
    p[3] = i32::from(clip1(p[3] + a1));
    p[4] = i32::from(clip1(p[4] - a1));
    p[5] = i32::from(clip1(p[5] - a2));
    p[6] = i32::from(clip1(p[6] - a3));
}

/// The inner-edge filter: adjusts p1, p0, q0, q1.
#[inline]
fn filter4(p: &mut [i32; 8]) {
    let a = 3 * (p[4] - p[3]);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    let a3 = (a1 + 1) >> 1;
    p[2] = i32::from(clip1(p[2] + a3));
    p[3] = i32::from(clip1(p[3] + a2));
    p[4] = i32::from(clip1(p[4] - a1));
    p[5] = i32::from(clip1(p[5] - a3));
}

/// The 2-tap filter on `(p1, p0, q0, q1)`: returns the new `(p0, q0)`.
#[inline]
fn filter2(p1: i32, p0: i32, q0: i32, q1: i32) -> (u8, u8) {
    let a = 3 * (q0 - p0) + sclip1(p1 - q1);
    let a1 = sclip2((a + 4) >> 3);
    let a2 = sclip2((a + 3) >> 3);
    (clip1(p0 + a2), clip1(q0 - a1))
}

/// Filters `size` positions across an edge. `step` crosses the edge, `along` moves
/// along it. `mb` selects the 6-tap macroblock-edge filter. Each position's eight
/// pixels are read once into a small array, filtered there and written back.
#[allow(clippy::too_many_arguments)]
fn filter_edge(buf: &mut [u8], start: usize, step: usize, along: usize, size: usize, thresh: i32, ithresh: i32, hev_t: i32, mb: bool) {
    let t2 = 2 * thresh + 1;
    for k in 0..size {
        let base = start + k * along - 4 * step;
        let mut p: [i32; 8] = std::array::from_fn(|j| i32::from(buf[base + j * step]));
        let [p3, p2, p1, p0, q0, q1, q2, q3] = p;
        if 4 * (p0 - q0).abs() + (p1 - q1).abs() > t2 {
            continue;
        }
        if (p3 - p2).abs() > ithresh
            || (p2 - p1).abs() > ithresh
            || (p1 - p0).abs() > ithresh
            || (q3 - q2).abs() > ithresh
            || (q2 - q1).abs() > ithresh
            || (q1 - q0).abs() > ithresh
        {
            continue;
        }
        if (p1 - p0).abs() > hev_t || (q1 - q0).abs() > hev_t {
            let (np0, nq0) = filter2(p1, p0, q0, q1);
            buf[base + 3 * step] = np0;
            buf[base + 4 * step] = nq0;
            continue;
        }
        if mb {
            filter6(&mut p);
        } else {
            filter4(&mut p);
        }
        for j in 1..7 {
            buf[base + j * step] = p[j] as u8;
        }
    }
}

fn simple_edge(buf: &mut [u8], start: usize, step: usize, along: usize, thresh: i32) {
    let t2 = 2 * thresh + 1;
    for k in 0..16 {
        let base = start + k * along - 2 * step;
        let (p1, p0, q0, q1) =
            (i32::from(buf[base]), i32::from(buf[base + step]), i32::from(buf[base + 2 * step]), i32::from(buf[base + 3 * step]));
        if 4 * (p0 - q0).abs() + (p1 - q1).abs() <= t2 {
            let (np0, nq0) = filter2(p1, p0, q0, q1);
            buf[base + step] = np0;
            buf[base + 2 * step] = nq0;
        }
    }
}

fn loop_filter(f: &mut Frame, mbx: usize, mby: usize, info: &FilterInfo, simple: bool) {
    let limit = info.limit;
    if limit == 0 {
        return;
    }
    let ys = f.y_stride;
    let yo = mby * 16 * ys + mbx * 16;
    if simple {
        if mbx > 0 {
            simple_edge(&mut f.y, yo, 1, ys, limit + 4);
        }
        if info.inner {
            for k in 1..4 {
                simple_edge(&mut f.y, yo + 4 * k, 1, ys, limit);
            }
        }
        if mby > 0 {
            simple_edge(&mut f.y, yo, ys, 1, limit + 4);
        }
        if info.inner {
            for k in 1..4 {
                simple_edge(&mut f.y, yo + 4 * k * ys, ys, 1, limit);
            }
        }
        return;
    }
    let (il, hv) = (info.ilevel, info.hev);
    let cs = f.uv_stride;
    let co = mby * 8 * cs + mbx * 8;
    if mbx > 0 {
        filter_edge(&mut f.y, yo, 1, ys, 16, limit + 4, il, hv, true);
        filter_edge(&mut f.u, co, 1, cs, 8, limit + 4, il, hv, true);
        filter_edge(&mut f.v, co, 1, cs, 8, limit + 4, il, hv, true);
    }
    if info.inner {
        for k in 1..4 {
            filter_edge(&mut f.y, yo + 4 * k, 1, ys, 16, limit, il, hv, false);
        }
        filter_edge(&mut f.u, co + 4, 1, cs, 8, limit, il, hv, false);
        filter_edge(&mut f.v, co + 4, 1, cs, 8, limit, il, hv, false);
    }
    if mby > 0 {
        filter_edge(&mut f.y, yo, ys, 1, 16, limit + 4, il, hv, true);
        filter_edge(&mut f.u, co, cs, 1, 8, limit + 4, il, hv, true);
        filter_edge(&mut f.v, co, cs, 1, 8, limit + 4, il, hv, true);
    }
    if info.inner {
        for k in 1..4 {
            filter_edge(&mut f.y, yo + 4 * k * ys, ys, 1, 16, limit, il, hv, false);
        }
        filter_edge(&mut f.u, co + 4 * cs, cs, 1, 8, limit, il, hv, false);
        filter_edge(&mut f.v, co + 4 * cs, cs, 1, 8, limit, il, hv, false);
    }
}

// ---------------------------------------------------------------------------------
// YUV -> RGBA
// ---------------------------------------------------------------------------------

#[inline]
fn mult_hi(v: i32, c: i32) -> i32 {
    (v * c) >> 8
}

#[inline]
fn clip8(v: i32) -> u8 {
    if v & !16383 == 0 {
        (v >> 6) as u8
    } else if v < 0 {
        0
    } else {
        255
    }
}

#[inline]
fn yuv_to_rgb(y: u8, u: u8, v: u8, out: &mut [u8]) {
    let (y, u, v) = (i32::from(y), i32::from(u), i32::from(v));
    out[0] = clip8(mult_hi(y, 19077) + mult_hi(v, 26149) - 14234);
    out[1] = clip8(mult_hi(y, 19077) - mult_hi(u, 6419) - mult_hi(v, 13320) + 8708);
    out[2] = clip8(mult_hi(y, 19077) + mult_hi(u, 33050) - 17685);
}

impl Frame {
    /// Converts to RGBA (alpha 255) with libwebp's "fancy" bilinear chroma upsampling.
    /// Output rows come in pairs that share two chroma rows, so big frames convert their
    /// pairs on all cores.
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let mut out = vec![255u8; w * h * 4];
        if w == 0 || h == 0 {
            return out;
        }
        let cs = self.uv_stride;
        let uv = |k: usize| (&self.u[k * cs..(k + 1) * cs], &self.v[k * cs..(k + 1) * cs]);
        let y_row = |r: usize| &self.y[r * self.y_stride..r * self.y_stride + w];
        let (first, rest) = out.split_at_mut(w * 4);
        // Row 0 uses chroma row 0 on both sides.
        let (u0, v0) = uv(0);
        upsample_row(y_row(0), u0, v0, u0, v0, first, w, true);
        // Rows 2k-1 and 2k sit between chroma rows k-1 and k; a last odd row has only k-1.
        let pair = |k: usize, rows: &mut [u8]| {
            let (tu, tv) = uv(k - 1);
            let (top, bottom) = rows.split_at_mut((w * 4).min(rows.len()));
            if bottom.is_empty() {
                upsample_row(y_row(2 * k - 1), tu, tv, tu, tv, top, w, true);
            } else {
                let (cu, cv) = uv(k);
                upsample_row(y_row(2 * k - 1), tu, tv, cu, cv, top, w, true);
                upsample_row(y_row(2 * k), tu, tv, cu, cv, bottom, w, false);
            }
        };
        if w * h >= 1 << 18 {
            use rayon::prelude::*;
            rest.par_chunks_mut(2 * w * 4).enumerate().for_each(|(i, rows)| pair(i + 1, rows));
        } else {
            rest.chunks_mut(2 * w * 4).enumerate().for_each(|(i, rows)| pair(i + 1, rows));
        }
        out
    }
}

/// One output row from two chroma rows. `is_top` selects the row nearer `top_*`
/// (weights 3:1 towards top) versus nearer `cur_*`.
#[allow(clippy::too_many_arguments)]
fn upsample_row(y: &[u8], top_u: &[u8], top_v: &[u8], cur_u: &[u8], cur_v: &[u8], out: &mut [u8], len: usize, is_top: bool) {
    let load = |u: &[u8], v: &[u8], i: usize| u32::from(u[i]) | (u32::from(v[i]) << 16);
    // (near, far): for the top row the top chroma sample is near.
    let pick = |t: u32, c: u32| if is_top { (t, c) } else { (c, t) };
    let mut tl = load(top_u, top_v, 0);
    let mut l = load(cur_u, cur_v, 0);
    let emit = |out: &mut [u8], x: usize, uv: u32| yuv_to_rgb(y[x], (uv & 0xff) as u8, (uv >> 16) as u8, &mut out[x * 4..x * 4 + 3]);
    {
        let (near, far) = pick(tl, l);
        emit(out, 0, (3 * near + far + 0x0002_0002) >> 2);
    }
    let last_pair = (len - 1) >> 1;
    for x in 1..=last_pair {
        let t = load(top_u, top_v, x);
        let c = load(cur_u, cur_v, x);
        let avg = tl + t + l + c + 0x0008_0008;
        let diag_12 = (avg + 2 * (t + l)) >> 3;
        let diag_03 = (avg + 2 * (tl + c)) >> 3;
        if is_top {
            emit(out, 2 * x - 1, (diag_12 + tl) >> 1);
            emit(out, 2 * x, (diag_03 + t) >> 1);
        } else {
            emit(out, 2 * x - 1, (diag_03 + l) >> 1);
            emit(out, 2 * x, (diag_12 + c) >> 1);
        }
        tl = t;
        l = c;
    }
    if len & 1 == 0 {
        let (near, far) = pick(tl, l);
        emit(out, len - 1, (3 * near + far + 0x0002_0002) >> 2);
    }
}
