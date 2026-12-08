//! VP8L: the lossless WebP bitstream (prefix-coded ARGB with LZ77 back-references, a
//! colour cache and four reversible transforms).

use super::CodecError;

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

/// Least-significant-bit-first reader.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut b = Self { data, pos: 0, buf: 0, count: 0 };
        b.refill();
        b
    }

    #[inline]
    fn refill(&mut self) {
        while self.count <= 56 {
            // Past the end the stream reads as zeros; `eof` reports it.
            let byte = self.data.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.buf |= u64::from(byte) << self.count;
            self.count += 8;
        }
    }

    #[inline]
    fn peek(&mut self, n: u32) -> u32 {
        if self.count < n {
            self.refill();
        }
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    fn consume(&mut self, n: u32) {
        self.buf >>= n;
        self.count -= n;
    }

    #[inline]
    fn read(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek(n);
        self.consume(n);
        v
    }

    /// Whether more bits were consumed than the data holds.
    fn eof(&self) -> bool {
        (self.pos as u64) * 8 - u64::from(self.count) > (self.data.len() as u64) * 8
    }
}

const PRIMARY_BITS: u32 = 10;

/// Canonical prefix code with a 10-bit lookup table and a slow path for longer codes.
struct Huffman {
    /// (symbol, length); length 0 = not a primary-table entry.
    table: Vec<(u16, u8)>,
    /// Symbols sorted by (length, value), and the first code / index per length.
    sorted: Vec<u16>,
    first_code: [u32; 16],
    first_index: [u32; 16],
    count: [u16; 16],
    /// A code with a single symbol takes zero bits.
    single: Option<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Result<Self, CodecError> {
        let mut count = [0u16; 16];
        let mut nonzero = 0;
        let mut last = 0u16;
        for (s, &l) in lengths.iter().enumerate() {
            if l > 0 {
                count[l as usize] += 1;
                nonzero += 1;
                last = s as u16;
            }
        }
        if nonzero == 0 {
            return Err(err("empty prefix code"));
        }
        let mut h = Self {
            table: Vec::new(),
            sorted: Vec::new(),
            first_code: [0; 16],
            first_index: [0; 16],
            count,
            single: None,
        };
        if nonzero == 1 {
            h.single = Some(last);
            return Ok(h);
        }
        // Kraft check: the code must be complete.
        let mut left: i32 = 1;
        for &c in count.iter().skip(1) {
            left = left * 2 - i32::from(c);
            if left < 0 {
                return Err(err("over-subscribed prefix code"));
            }
        }
        if left != 0 {
            return Err(err("incomplete prefix code"));
        }
        let mut code = 0u32;
        let mut index = 0u32;
        for len in 1..16 {
            code = (code + u32::from(count[len - 1])) << 1;
            h.first_code[len] = code;
            h.first_index[len] = index;
            index += u32::from(count[len]);
        }
        let mut offsets = h.first_index;
        h.sorted = vec![0; nonzero];
        for (s, &l) in lengths.iter().enumerate() {
            if l > 0 {
                h.sorted[offsets[l as usize] as usize] = s as u16;
                offsets[l as usize] += 1;
            }
        }
        // Primary table indexed by the next PRIMARY_BITS bits (LSB first = code reversed).
        h.table = vec![(0, 0); 1 << PRIMARY_BITS];
        let mut next = h.first_code;
        for &s in &h.sorted {
            let l = lengths[s as usize] as u32;
            let c = next[l as usize];
            next[l as usize] += 1;
            if l <= PRIMARY_BITS {
                let rev = c.reverse_bits() >> (32 - l);
                let mut i = rev;
                while i < (1 << PRIMARY_BITS) {
                    h.table[i as usize] = (s, l as u8);
                    i += 1 << l;
                }
            }
        }
        Ok(h)
    }

    #[inline]
    fn read(&self, br: &mut Bits) -> u16 {
        if let Some(s) = self.single {
            return s;
        }
        let peek = br.peek(15);
        let (s, l) = self.table[(peek & ((1 << PRIMARY_BITS) - 1)) as usize];
        if l > 0 {
            br.consume(u32::from(l));
            return s;
        }
        // Slow path: walk lengths past the table.
        let mut code = 0u32;
        for len in 1..16u32 {
            code = (code << 1) | ((peek >> (len - 1)) & 1);
            let c = u32::from(self.count[len as usize]);
            if code < self.first_code[len as usize] + c && code >= self.first_code[len as usize] {
                br.consume(len);
                return self.sorted[(self.first_index[len as usize] + code - self.first_code[len as usize]) as usize];
            }
        }
        br.consume(15);
        0
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

fn read_code(br: &mut Bits, alphabet: usize) -> Result<Huffman, CodecError> {
    let mut lengths = vec![0u8; alphabet];
    if br.read(1) == 1 {
        // Simple code: one or two symbols.
        let n = br.read(1) + 1;
        let first_bits = if br.read(1) == 1 { 8 } else { 1 };
        let s0 = br.read(first_bits) as usize;
        if s0 >= alphabet {
            return Err(err("bad simple code symbol"));
        }
        lengths[s0] = 1;
        if n == 2 {
            let s1 = br.read(8) as usize;
            if s1 >= alphabet {
                return Err(err("bad simple code symbol"));
            }
            lengths[s1] = 1;
        }
        // One distinct symbol becomes a zero-bit code inside `from_lengths`.
        return Huffman::from_lengths(&lengths);
    }
    let n = br.read(4) as usize + 4;
    if n > 19 {
        return Err(err("too many code length codes"));
    }
    let mut cl = [0u8; 19];
    for &i in CODE_LENGTH_ORDER.iter().take(n) {
        cl[i] = br.read(3) as u8;
    }
    let cl_code = Huffman::from_lengths(&cl)?;
    let mut max_symbol = if br.read(1) == 1 {
        let nbits = 2 + 2 * br.read(3);
        let m = 2 + br.read(nbits) as usize;
        if m > alphabet {
            return Err(err("bad max symbol"));
        }
        m
    } else {
        alphabet
    };
    let mut prev = 8u8;
    let mut s = 0;
    while s < alphabet {
        if max_symbol == 0 {
            break;
        }
        max_symbol -= 1;
        if br.eof() {
            return Err(err("truncated code lengths"));
        }
        let c = cl_code.read(br) as u8;
        if c < 16 {
            lengths[s] = c;
            s += 1;
            if c != 0 {
                prev = c;
            }
            continue;
        }
        let (extra, base, value) = match c {
            16 => (2, 3, prev),
            17 => (3, 3, 0),
            _ => (7, 11, 0),
        };
        let repeat = base + br.read(extra) as usize;
        if s + repeat > alphabet {
            return Err(err("code length repeat overflows"));
        }
        lengths[s..s + repeat].fill(value);
        s += repeat;
    }
    Huffman::from_lengths(&lengths)
}

struct Group {
    codes: [Huffman; 5],
}

/// Distance codes 1..=120 map to nearby 2D offsets (dx, dy).
const DISTANCE_MAP: [(i8, u8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0),
    (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1),
    (3, 3), (-3, 3), (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0), (1, 5), (-1, 5),
    (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1), (4, 6), (-4, 6), (6, 4), (-6, 4),
    (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7), (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7),
    (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

fn prefix_value(br: &mut Bits, prefix: u32) -> u32 {
    if prefix < 4 {
        return prefix + 1;
    }
    let extra = (prefix - 2) >> 1;
    let offset = (2 + (prefix & 1)) << extra;
    offset + br.read(extra) + 1
}

#[inline]
fn sub_size(size: u32, bits: u32) -> u32 {
    (size + (1 << bits) - 1) >> bits
}

/// A transform and the image width it applies to (colour indexing narrows the width
/// seen by transforms read after it).
enum Transform {
    Predictor { w: u32, bits: u32, data: Vec<u32> },
    CrossColor { w: u32, bits: u32, data: Vec<u32> },
    SubtractGreen,
    ColorIndexing { w: u32, bits: u32, palette: Vec<u32> },
}

/// Decodes a complete VP8L stream (with its 5-byte header) to ARGB pixels.
pub fn decode(data: &[u8], max_pixels: usize) -> Result<(u32, u32, Vec<u32>), CodecError> {
    if data.len() < 5 || data[0] != 0x2f {
        return Err(err("bad VP8L signature"));
    }
    let mut br = Bits::new(&data[1..]);
    let w = br.read(14) + 1;
    let h = br.read(14) + 1;
    let _alpha = br.read(1);
    if br.read(3) != 0 {
        return Err(err("unknown VP8L version"));
    }
    if w as usize * h as usize > max_pixels {
        return Err(err("WebP too large"));
    }
    let px = decode_body(&mut br, w, h)?;
    Ok((w, h, px))
}

/// Decodes the transforms and the main image of a headerless VP8L stream (as used by
/// the ALPH chunk) whose size is known.
pub fn decode_headerless(data: &[u8], w: u32, h: u32) -> Result<Vec<u32>, CodecError> {
    let mut br = Bits::new(data);
    decode_body(&mut br, w, h)
}

fn decode_body(br: &mut Bits, w: u32, h: u32) -> Result<Vec<u32>, CodecError> {
    let mut transforms = Vec::new();
    let mut seen = 0u8;
    let mut xsize = w;
    while br.read(1) == 1 {
        let kind = br.read(2);
        if seen & (1 << kind) != 0 {
            return Err(err("repeated VP8L transform"));
        }
        seen |= 1 << kind;
        match kind {
            0 | 1 => {
                let bits = br.read(3) + 2;
                let data = decode_image(br, sub_size(xsize, bits), sub_size(h, bits), false)?;
                let w = xsize;
                transforms.push(if kind == 0 { Transform::Predictor { w, bits, data } } else { Transform::CrossColor { w, bits, data } });
            }
            2 => transforms.push(Transform::SubtractGreen),
            _ => {
                let size = br.read(8) + 1;
                let mut palette = decode_image(br, size, 1, false)?;
                for i in 1..palette.len() {
                    palette[i] = add_pixels(palette[i], palette[i - 1]);
                }
                let bits = match size {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                transforms.push(Transform::ColorIndexing { w: xsize, bits, palette });
                xsize = sub_size(xsize, bits);
            }
        }
        if br.eof() {
            return Err(err("truncated VP8L transforms"));
        }
    }
    let mut px = decode_image(br, xsize, h, true)?;
    for t in transforms.iter().rev() {
        match t {
            Transform::Predictor { w, bits, data } => inverse_predictor(&mut px, *w, h, *bits, data),
            Transform::CrossColor { w, bits, data } => inverse_cross_color(&mut px, *w, h, *bits, data),
            Transform::SubtractGreen => {
                for p in &mut px {
                    let g = (*p >> 8) & 0xff;
                    let rb = (*p & 0x00ff_00ff).wrapping_add((g << 16) | g) & 0x00ff_00ff;
                    *p = (*p & 0xff00_ff00) | rb;
                }
            }
            Transform::ColorIndexing { w, bits, palette } => {
                px = inverse_color_indexing(&px, *w, h, *bits, palette);
            }
        }
    }
    Ok(px)
}

#[inline]
fn add_pixels(a: u32, b: u32) -> u32 {
    let ag = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00;
    let rb = (a & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff) & 0x00ff_00ff;
    ag | rb
}

fn decode_image(br: &mut Bits, w: u32, h: u32, level0: bool) -> Result<Vec<u32>, CodecError> {
    let cache_bits = if br.read(1) == 1 {
        let b = br.read(4);
        if !(1..=11).contains(&b) {
            return Err(err("bad colour cache size"));
        }
        b
    } else {
        0
    };
    let mut meta_bits = 0;
    let mut meta: Vec<u32> = Vec::new();
    let mut groups_n = 1;
    if level0 && br.read(1) == 1 {
        meta_bits = br.read(3) + 2;
        let entropy = decode_image(br, sub_size(w, meta_bits), sub_size(h, meta_bits), false)?;
        meta = entropy.iter().map(|p| (p >> 8) & 0xffff).collect();
        groups_n = meta.iter().copied().max().unwrap_or(0) as usize + 1;
    }
    let cache_size = if cache_bits > 0 { 1usize << cache_bits } else { 0 };
    let mut groups = Vec::with_capacity(groups_n);
    for _ in 0..groups_n {
        let green = read_code(br, 256 + 24 + cache_size)?;
        let red = read_code(br, 256)?;
        let blue = read_code(br, 256)?;
        let alpha = read_code(br, 256)?;
        let dist = read_code(br, 40)?;
        groups.push(Group { codes: [green, red, blue, alpha, dist] });
        if br.eof() {
            return Err(err("truncated VP8L codes"));
        }
    }
    let (wu, total) = (w as usize, w as usize * h as usize);
    let mut out = vec![0u32; total];
    let mut cache = vec![0u32; cache_size];
    let cache_shift = 32 - cache_bits;
    let meta_w = sub_size(w, meta_bits) as usize;
    let mask = if meta_bits == 0 { u32::MAX } else { (1 << meta_bits) - 1 };
    let mut i = 0;
    let mut last_cached = 0;
    let mut group = &groups[0];
    let group_at = |i: usize| -> usize {
        if meta.is_empty() {
            0
        } else {
            let (x, y) = (i % wu, i / wu);
            meta[(y >> meta_bits) * meta_w + (x >> meta_bits)] as usize
        }
    };
    while i < total {
        if (i % wu) as u32 & mask == 0 {
            group = &groups[group_at(i)];
        }
        if br.eof() {
            return Err(err("truncated VP8L image"));
        }
        let s = group.codes[0].read(br) as u32;
        if s < 256 {
            let r = u32::from(group.codes[1].read(br));
            let b = u32::from(group.codes[2].read(br));
            let a = u32::from(group.codes[3].read(br));
            out[i] = (a << 24) | (r << 16) | (s << 8) | b;
            i += 1;
        } else if s < 256 + 24 {
            let len = prefix_value(br, s - 256) as usize;
            let dsym = u32::from(group.codes[4].read(br));
            let dcode = prefix_value(br, dsym) as usize;
            let dist = if dcode > 120 {
                dcode - 120
            } else {
                let (dx, dy) = DISTANCE_MAP[dcode - 1];
                let d = i64::from(dx) + i64::from(dy) * wu as i64;
                d.max(1) as usize
            };
            if dist > i || i + len > total {
                return Err(err("bad VP8L back-reference"));
            }
            for k in 0..len {
                out[i + k] = out[i + k - dist];
            }
            // The group may change inside a copy; re-check at the next pixel.
            let end = i + len;
            if cache_bits > 0 {
                for p in &out[last_cached.max(i)..end] {
                    cache[(0x1e35_a7bd_u32.wrapping_mul(*p) >> cache_shift) as usize] = *p;
                }
                last_cached = end;
            }
            i = end;
            if i < total {
                group = &groups[group_at(i)];
            }
            continue;
        } else {
            let idx = (s - 256 - 24) as usize;
            if idx >= cache_size {
                return Err(err("bad colour cache index"));
            }
            out[i] = cache[idx];
            i += 1;
        }
        if cache_bits > 0 {
            for p in &out[last_cached..i] {
                cache[(0x1e35_a7bd_u32.wrapping_mul(*p) >> cache_shift) as usize] = *p;
            }
            last_cached = i;
        }
    }
    Ok(out)
}

#[inline]
fn avg2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

#[inline]
fn channel(p: u32, shift: u32) -> i32 {
    ((p >> shift) & 0xff) as i32
}

fn select(l: u32, t: u32, tl: u32) -> u32 {
    let mut pl = 0;
    let mut pt = 0;
    for s in [24, 16, 8, 0] {
        pl += (channel(t, s) - channel(tl, s)).abs();
        pt += (channel(l, s) - channel(tl, s)).abs();
    }
    if pl < pt { l } else { t }
}

fn clamp_add_sub_full(a: u32, b: u32, c: u32) -> u32 {
    let mut out = 0;
    for s in [24, 16, 8, 0] {
        let v = (channel(a, s) + channel(b, s) - channel(c, s)).clamp(0, 255) as u32;
        out |= v << s;
    }
    out
}

fn clamp_add_sub_half(a: u32, b: u32) -> u32 {
    let mut out = 0;
    for s in [24, 16, 8, 0] {
        let (x, y) = (channel(a, s), channel(b, s));
        let v = (x + (x - y) / 2).clamp(0, 255) as u32;
        out |= v << s;
    }
    out
}

fn inverse_predictor(px: &mut [u32], w: u32, h: u32, bits: u32, data: &[u32]) {
    let (w, h) = (w as usize, h as usize);
    let bw = sub_size(w as u32, bits) as usize;
    if w == 0 || h == 0 {
        return;
    }
    px[0] = add_pixels(px[0], 0xff00_0000);
    for x in 1..w {
        px[x] = add_pixels(px[x], px[x - 1]);
    }
    for y in 1..h {
        let row = y * w;
        px[row] = add_pixels(px[row], px[row - w]);
        for x in 1..w {
            let i = row + x;
            let mode = (data[(y >> bits) * bw + (x >> bits)] >> 8) & 0xf;
            let (l, t, tl, tr) = (px[i - 1], px[i - w], px[i - w - 1], px[i - w + 1]);
            let pred = match mode {
                0 => 0xff00_0000,
                1 => l,
                2 => t,
                3 => tr,
                4 => tl,
                5 => avg2(avg2(l, tr), t),
                6 => avg2(l, tl),
                7 => avg2(l, t),
                8 => avg2(tl, t),
                9 => avg2(t, tr),
                10 => avg2(avg2(l, tl), avg2(t, tr)),
                11 => select(l, t, tl),
                12 => clamp_add_sub_full(l, t, tl),
                13 => clamp_add_sub_half(avg2(l, t), tl),
                _ => 0xff00_0000,
            };
            px[i] = add_pixels(px[i], pred);
        }
    }
}

#[inline]
fn color_delta(t: u32, c: u32) -> i32 {
    (i32::from(t as u8 as i8) * i32::from(c as u8 as i8)) >> 5
}

fn inverse_cross_color(px: &mut [u32], w: u32, h: u32, bits: u32, data: &[u32]) {
    let (w, h) = (w as usize, h as usize);
    let bw = sub_size(w as u32, bits) as usize;
    for y in 0..h {
        for x in 0..w {
            let m = data[(y >> bits) * bw + (x >> bits)];
            let (g2r, g2b, r2b) = (m & 0xff, (m >> 8) & 0xff, (m >> 16) & 0xff);
            let p = px[y * w + x];
            let g = (p >> 8) & 0xff;
            let r = (((p >> 16) & 0xff) as i32 + color_delta(g2r, g)) as u32 & 0xff;
            let b = ((p & 0xff) as i32 + color_delta(g2b, g) + color_delta(r2b, r)) as u32 & 0xff;
            px[y * w + x] = (p & 0xff00_ff00) | (r << 16) | b;
        }
    }
}

fn inverse_color_indexing(px: &[u32], w: u32, h: u32, bits: u32, palette: &[u32]) -> Vec<u32> {
    let (w, h) = (w as usize, h as usize);
    let packed_w = sub_size(w as u32, bits) as usize;
    let per = 1usize << bits;
    let bpp = 8 >> bits;
    let mask = (1u32 << bpp) - 1;
    let mut out = vec![0u32; w * h];
    for y in 0..h {
        for x in 0..w {
            let p = px[y * packed_w + x / per];
            let idx = ((p >> 8) >> ((x % per) * bpp)) & mask;
            out[y * w + x] = palette.get(idx as usize).copied().unwrap_or(0);
        }
    }
    out
}
