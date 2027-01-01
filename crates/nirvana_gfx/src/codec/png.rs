//! PNG decoder (ISO/IEC 15948): every colour type and bit depth, `tRNS` transparency,
//! Adam7 interlacing and all five scanline filters, plus animated PNG (APNG:
//! `acTL`/`fcTL`/`fdAT`) through `decode_animated`.

use super::inflate::zlib_decompress_into;
use super::{CodecError, Rgba8Image};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Whether `bytes` start with the PNG signature.
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&SIGNATURE)
}

#[derive(Clone, Copy)]
struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Header {
    /// Whether the bit depth is one the colour type allows (PNG spec, IHDR table).
    fn format_ok(&self) -> bool {
        match self.color {
            0 => matches!(self.depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(self.depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(self.depth, 8 | 16),
            _ => false,
        }
    }

    fn channels(&self) -> usize {
        match self.color {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }
    fn bits_per_pixel(&self) -> usize {
        self.channels() * usize::from(self.depth)
    }
    fn row_bytes(&self, w: u32) -> usize {
        (w as usize * self.bits_per_pixel()).div_ceil(8)
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Decodes a PNG into RGBA8, refusing images over `max_pixels`.
pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_png(bytes) {
        return Err(CodecError::new("not a PNG"));
    }
    let mut pos = 8;
    let mut header: Option<Header> = None;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut trns: Option<Vec<u8>> = None;
    let mut idat: Vec<u8> = Vec::new();
    while pos + 8 <= bytes.len() {
        let len = be32(&bytes[pos..]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let body_start = pos + 8;
        let Some(body) = bytes.get(body_start..body_start.saturating_add(len)) else {
            // Truncated download: keep the image data that did arrive.
            if kind == b"IDAT" {
                idat.extend_from_slice(&bytes[body_start.min(bytes.len())..]);
            }
            break;
        };
        match kind {
            b"IHDR" => {
                if len < 13 {
                    return Err(CodecError::new("short IHDR"));
                }
                let h = Header {
                    width: be32(body),
                    height: be32(&body[4..]),
                    depth: body[8],
                    color: body[9],
                    interlaced: body[12] == 1,
                };
                if !h.format_ok() || body[10] != 0 || body[11] != 0 {
                    return Err(CodecError::new("unsupported PNG format"));
                }
                if h.width == 0 || h.height == 0 || (h.width as usize).saturating_mul(h.height as usize) > max_pixels {
                    return Err(CodecError::new("PNG dimensions out of range"));
                }
                header = Some(h);
            }
            b"PLTE" => {
                palette = body.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2], 255]).collect();
            }
            b"tRNS" => trns = Some(body.to_vec()),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos = body_start + len + 4; // skip CRC
    }
    let h = header.ok_or_else(|| CodecError::new("missing IHDR"))?;
    if h.color == 3 {
        if palette.is_empty() {
            return Err(CodecError::new("missing palette"));
        }
        if let Some(t) = &trns {
            for (entry, &a) in palette.iter_mut().zip(t.iter()) {
                entry[3] = a;
            }
        }
    }
    render_stream(&h, &idat, &palette, trns.as_deref())
}

/// Decompresses one image stream (a frame's `IDAT`/`fdAT` bytes) and renders it at the
/// header's size. Both the whole image and an APNG frame's `w`x`h` region go through
/// here, the header carrying the region's dimensions.
fn render_stream(h: &Header, stream: &[u8], palette: &[[u8; 4]], trns: Option<&[u8]>) -> Result<Rgba8Image, CodecError> {
    // Raw size: one filter byte per row of every (sub-)image.
    let passes = adam7_passes(h);
    let raw_len: usize = passes.iter().map(|p| if p.w == 0 || p.h == 0 { 0 } else { (h.row_bytes(p.w) + 1) * p.h as usize }).sum();
    // The size is known up front: reserve it once instead of growing (and copying) the
    // buffer as the stream inflates.
    let mut raw = Vec::with_capacity(raw_len);
    if let Err(e) = zlib_decompress_into(stream, &mut raw, raw_len)
        && raw.is_empty()
    {
        return Err(CodecError::new(&e.to_string()));
    }
    if raw.len() < raw_len {
        raw.resize(raw_len, 0); // truncated data decodes as black rows, like browsers
    }

    let (w, hgt) = (h.width as usize, h.height as usize);
    let mut out = vec![0u8; w * hgt * 4];
    let bpp = h.bits_per_pixel().div_ceil(8).max(1);
    let mut off = 0;
    for p in &passes {
        if p.w == 0 || p.h == 0 {
            continue;
        }
        let rb = h.row_bytes(p.w);
        let mut prev = vec![0u8; rb];
        for row in 0..p.h as usize {
            let filter = raw[off];
            let line = &mut raw[off + 1..off + 1 + rb];
            unfilter(filter, line, &prev, bpp)?;
            let y = p.y0 + row * p.dy;
            write_row(h, line, palette, trns, &mut out, w, y, p.x0, p.dx, p.w as usize);
            prev.copy_from_slice(line);
            off += rb + 1;
        }
    }
    Ok(Rgba8Image { width: h.width, height: h.height, pixels: out })
}

/// One composited canvas frame from an APNG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PngFrame {
    pub image: Rgba8Image,
    pub duration_ms: u32,
}

/// A fully decoded APNG (one frame when the file is a plain PNG).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimatedPng {
    pub width: u32,
    pub height: u32,
    /// `num_plays` from `acTL` (`0` = loop indefinitely).
    pub loop_count: u16,
    pub frames: Vec<PngFrame>,
}

/// Cap on the memory the decoded animation may hold (sum of all frames).
const MAX_ANIMATION_BYTES: usize = 48 << 20;

/// Decodes an animated PNG: the default image (or the first `fcTL`'s region of it) is
/// the first frame, then every `fcTL` + `fdAT` pair is composited onto the canvas with
/// its disposal and blend ops. A PNG without `acTL` yields its single image.
pub fn decode_animated(bytes: &[u8], max_pixels: usize) -> Result<AnimatedPng, CodecError> {
    if !is_png(bytes) {
        return Err(CodecError::new("not a PNG"));
    }
    // Pass 1: collect chunks.
    let (mut header, mut palette, mut trns) = (None, Vec::new(), None);
    // `None` before the first fcTL: the next stream belongs to the default image.
    #[derive(Clone, Copy)]
    struct Fctl {
        seq: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        delay_num: u16,
        delay_den: u16,
        dispose: u8,
        blend: u8,
    }
    let mut actl_seen = false;
    let mut num_plays: u16 = 0;
    // Streams in order: (region-or-full header, compressed bytes, the `fcTL` that
    // framed it, if any). An `IDAT` that arrives before any `fcTL` is the default
    // image and carries no `fcTL` of its own.
    let mut streams: Vec<(Header, Vec<u8>, Option<Fctl>)> = Vec::new();
    let mut cur: Option<(Header, Vec<u8>, Option<Fctl>)> = None;
    let mut pos = 8;
    while pos + 8 <= bytes.len() {
        let len = be32(&bytes[pos..]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let body_start = pos + 8;
        let Some(body) = bytes.get(body_start..body_start.saturating_add(len)) else { break };
        match kind {
            b"IHDR" => {
                if len < 13 {
                    return Err(CodecError::new("short IHDR"));
                }
                let h = Header { width: be32(body), height: be32(&body[4..]), depth: body[8], color: body[9], interlaced: body[12] == 1 };
                // Same checks as a still PNG: a bit depth the colour type doesn't allow
                // (0, for one) gives zero-byte rows that the row writer can't index.
                if !h.format_ok() || body[10] != 0 || body[11] != 0 {
                    return Err(CodecError::new("unsupported PNG format"));
                }
                if h.width == 0 || h.height == 0 || (h.width as usize).saturating_mul(h.height as usize) > max_pixels {
                    return Err(CodecError::new("PNG dimensions out of range"));
                }
                header = Some(h);
            }
            b"acTL" => {
                actl_seen = true;
                if len >= 8 {
                    num_plays = be32(&body[4..]) as u16;
                }
            }
            b"fcTL" => {
                if len < 26 {
                    return Err(CodecError::new("short fcTL"));
                }
                // Flush the stream that belonged to the previous frame.
                if let Some(s) = cur.take() {
                    streams.push(s);
                }
                let f = Fctl {
                    seq: be32(body),
                    x: be32(&body[4..]),
                    y: be32(&body[8..]),
                    w: be32(&body[12..]),
                    h: be32(&body[16..]),
                    delay_num: u16::from_be_bytes([body[20], body[21]]),
                    delay_den: u16::from_be_bytes([body[22], body[23]]),
                    dispose: body[24].min(2),
                    blend: body[25].min(1),
                };
                let h = header.ok_or_else(|| CodecError::new("missing IHDR"))?;
                if f.w == 0 || f.h == 0 || (f.w as usize).saturating_mul(f.h as usize) > max_pixels {
                    return Err(CodecError::new("APNG frame dimensions out of range"));
                }
                let _ = f.seq;
                cur = Some((Header { width: f.w, height: f.h, ..h }, Vec::new(), Some(f)));
            }
            b"IDAT" => {
                // An IDAT before any fcTL renders the full image as the first frame.
                if cur.is_none() {
                    let h = header.ok_or_else(|| CodecError::new("missing IHDR"))?;
                    cur = Some((h, Vec::new(), None));
                }
                cur.as_mut().expect("stream open").1.extend_from_slice(body);
            }
            b"fdAT" => {
                // A malformed fdAT without an fcTL before it is skipped.
                if let Some(stream) = cur.as_mut()
                    && body.len() >= 4
                {
                    stream.1.extend_from_slice(&body[4..]);
                }
            }
            b"PLTE" => palette = body.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2], 255]).collect(),
            b"tRNS" => trns = Some(body.to_vec()),
            b"IEND" => break,
            _ => {}
        }
        pos = body_start + len + 4; // skip CRC
    }
    if let Some(s) = cur.take() {
        streams.push(s);
    }
    let h = header.ok_or_else(|| CodecError::new("missing IHDR"))?;
    if h.color == 3 {
        if palette.is_empty() {
            return Err(CodecError::new("missing palette"));
        }
        if let Some(t) = &trns {
            for (entry, &a) in palette.iter_mut().zip(t.iter()) {
                entry[3] = a;
            }
        }
    }

    if !actl_seen || streams.is_empty() {
        // A plain PNG (or an APNG whose data never arrived): its still image.
        let still = render_stream(&h, streams.first().map(|(_, s, _)| s.as_slice()).unwrap_or(&[]), &palette, trns.as_deref())?;
        return Ok(AnimatedPng { width: still.width, height: still.height, loop_count: 0, frames: vec![PngFrame { image: still, duration_ms: 0 }] });
    }

    // Pass 2: composite each stream onto the canvas with its own fcTL's timing and ops.
    let (cw, ch) = (h.width as usize, h.height as usize);
    let mut canvas = vec![0u8; cw * ch * 4];
    let mut prev_dispose = 0u8;
    let mut prev_rect = (0u32, 0u32, 0u32, 0u32);
    let mut canvas_before: Vec<u8> = Vec::new();
    let mut frames: Vec<PngFrame> = Vec::new();
    let mut bytes_held = 0usize;
    for (rh, stream, fctl) in streams.iter() {
        let fctl = *fctl;
        // Dispose of the previous frame, as its fcTL asked.
        if !frames.is_empty() {
            let (x, y, w, hh) = (prev_rect.0 as usize, prev_rect.1 as usize, prev_rect.2 as usize, prev_rect.3 as usize);
            if prev_dispose == 1 {
                clear_region(&mut canvas, cw, ch, x, y, w, hh);
            } else if prev_dispose == 2 && canvas_before.len() == canvas.len() {
                canvas.copy_from_slice(&canvas_before);
            }
        }
        canvas_before.clear();
        if let Some(f) = fctl
            && f.dispose == 2 {
                canvas_before.extend_from_slice(&canvas);
            }
        let region = render_stream(rh, stream, &palette, trns.as_deref())?;
        let (fw, fh) = (region.width as usize, region.height as usize);
        let (x0, y0) = match fctl {
            Some(f) => (f.x as usize, f.y as usize),
            None => (0, 0),
        };
        let blend = fctl.map_or(0, |f| f.blend);
        for y in 0..fh {
            let dy = y0 + y;
            if dy >= ch {
                break;
            }
            for x in 0..fw {
                let dx = x0 + x;
                if dx >= cw {
                    break;
                }
                let s = (y * fw + x) * 4;
                let d = (dy * cw + dx) * 4;
                if blend == 0 {
                    canvas[d..d + 4].copy_from_slice(&region.pixels[s..s + 4]);
                } else {
                    let a = region.pixels[s + 3] as u32;
                    if a == 255 {
                        canvas[d..d + 4].copy_from_slice(&region.pixels[s..s + 4]);
                    } else if a > 0 {
                        for k in 0..3 {
                            canvas[d + k] = ((region.pixels[s + k] as u32 * a + canvas[d + k] as u32 * (255 - a)) / 255) as u8;
                        }
                        canvas[d + 3] = (a + canvas[d + 3] as u32 * (255 - a) / 255) as u8;
                    }
                }
            }
        }
        let delay_ms = match fctl {
            Some(f) => {
                let num = u32::from(f.delay_num);
                let den = if f.delay_den == 0 { 100 } else { u32::from(f.delay_den) };
                (num * 1000 / den).max(10)
            }
            None => 0,
        };
        if let Some(f) = fctl {
            prev_dispose = f.dispose;
            prev_rect = (f.x, f.y, f.w, f.h);
        } else {
            prev_dispose = 0;
            prev_rect = (0, 0, h.width, h.height);
        }
        let pixels = canvas.clone();
        bytes_held = bytes_held.saturating_add(pixels.len());
        frames.push(PngFrame { image: Rgba8Image { width: cw as u32, height: ch as u32, pixels }, duration_ms: delay_ms });
        if bytes_held > MAX_ANIMATION_BYTES {
            break;
        }
    }
    let first = frames.first().ok_or_else(|| CodecError::new("APNG has no frames"))?;
    Ok(AnimatedPng { width: first.image.width, height: first.image.height, loop_count: num_plays, frames })
}

fn clear_region(canvas: &mut [u8], w: usize, h: usize, left: usize, top: usize, fw: usize, fh: usize) {
    if left >= w || top >= h {
        return;
    }
    let x_end = (left + fw).min(w);
    for y in top..(top + fh).min(h) {
        let row = y * w * 4;
        canvas[row + left * 4..row + x_end * 4].fill(0);
    }
}

struct Pass {
    x0: usize,
    y0: usize,
    dx: usize,
    dy: usize,
    w: u32,
    h: u32,
}

fn adam7_passes(h: &Header) -> Vec<Pass> {
    if !h.interlaced {
        return vec![Pass { x0: 0, y0: 0, dx: 1, dy: 1, w: h.width, h: h.height }];
    }
    const P: [(u32, u32, u32, u32); 7] =
        [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];
    P.iter()
        .map(|&(x0, y0, dx, dy)| Pass {
            x0: x0 as usize,
            y0: y0 as usize,
            dx: dx as usize,
            dy: dy as usize,
            w: (h.width + dx - 1 - x0) / dx,
            h: (h.height + dy - 1 - y0) / dy,
        })
        .map(|mut p| {
            if p.x0 as u32 >= h.width {
                p.w = 0;
            }
            if p.y0 as u32 >= h.height {
                p.h = 0;
            }
            p
        })
        .collect()
}

fn unfilter(filter: u8, line: &mut [u8], prev: &[u8], bpp: usize) -> Result<(), CodecError> {
    match filter {
        0 => {}
        1 => {
            for i in bpp..line.len() {
                line[i] = line[i].wrapping_add(line[i - bpp]);
            }
        }
        2 if prev.iter().all(|&p| p == 0) => {}
        2 => {
            for (b, &p) in line.iter_mut().zip(prev) {
                *b = b.wrapping_add(p);
            }
        }
        3 => {
            let n = bpp.min(line.len());
            for i in 0..n {
                line[i] = line[i].wrapping_add(prev[i] / 2);
            }
            for i in n..line.len() {
                line[i] = line[i].wrapping_add(((u16::from(line[i - bpp]) + u16::from(prev[i])) / 2) as u8);
            }
        }
        4 if bpp == 3 => paeth_pixels::<3>(line, prev),
        4 if bpp == 4 => paeth_pixels::<4>(line, prev),
        4 if bpp == 6 => paeth_pixels::<6>(line, prev),
        4 if bpp == 8 => paeth_pixels::<8>(line, prev),
        4 => {
            let n = bpp.min(line.len());
            for i in 0..n {
                line[i] = line[i].wrapping_add(prev[i]); // paeth(0, b, 0) = b
            }
            for i in n..line.len() {
                line[i] = line[i].wrapping_add(paeth(line[i - bpp], prev[i], prev[i - bpp]));
            }
        }
        _ => return Err(CodecError::new("bad PNG filter type")),
    }
    Ok(())
}

/// Paeth unfiltering a whole pixel at a time: the channels are independent, so keeping
/// the left and upper-left pixels in registers lets them run in parallel.
fn paeth_pixels<const N: usize>(line: &mut [u8], prev: &[u8]) {
    let (mut a, mut c) = ([0u8; N], [0u8; N]);
    for (x, b) in line.as_chunks_mut::<N>().0.iter_mut().zip(prev.as_chunks::<N>().0) {
        for k in 0..N {
            x[k] = x[k].wrapping_add(paeth(a[k], b[k], c[k]));
        }
        a = *x;
        c = *b;
    }
}

#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i16::from(a), i16::from(b), i16::from(c));
    // p - a = b - c, p - b = a - c, p - c = a + b - 2c
    let (pa, pb, pc) = ((ib - ic).abs(), (ia - ic).abs(), (ia + ib - 2 * ic).abs());
    // Branch-free selection: image data makes these comparisons unpredictable.
    let mask = |cond: bool| u8::from(cond).wrapping_neg();
    let m_bc = mask(pb <= pc);
    let bc = (b & m_bc) | (c & !m_bc);
    let m_a = mask(pa <= pb && pa <= pc);
    (a & m_a) | (bc & !m_a)
}

#[allow(clippy::too_many_arguments)]
fn write_row(
    h: &Header,
    line: &[u8],
    palette: &[[u8; 4]],
    trns: Option<&[u8]>,
    out: &mut [u8],
    width: usize,
    y: usize,
    x0: usize,
    dx: usize,
    count: usize,
) {
    if h.depth == 8 && dx == 1 {
        let dst = &mut out[(y * width + x0) * 4..(y * width + x0 + count) * 4];
        let px = dst.as_chunks_mut::<4>().0;
        match h.color {
            6 => dst.copy_from_slice(&line[..count * 4]),
            2 if trns.is_none_or(|t| t.len() < 6) => {
                for (d, s) in px.iter_mut().zip(line.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
            }
            0 if trns.is_none_or(|t| t.len() < 2) => {
                for (d, &g) in px.iter_mut().zip(line) {
                    *d = [g, g, g, 255];
                }
            }
            4 => {
                for (d, s) in px.iter_mut().zip(line.as_chunks::<2>().0) {
                    *d = [s[0], s[0], s[0], s[1]];
                }
            }
            3 => {
                for (d, &i) in px.iter_mut().zip(line) {
                    *d = palette.get(usize::from(i)).copied().unwrap_or([0, 0, 0, 255]);
                }
            }
            _ => write_row_generic(h, line, palette, trns, out, width, y, x0, dx, count),
        }
        return;
    }
    write_row_generic(h, line, palette, trns, out, width, y, x0, dx, count);
}

#[allow(clippy::too_many_arguments)]
fn write_row_generic(
    h: &Header,
    line: &[u8],
    palette: &[[u8; 4]],
    trns: Option<&[u8]>,
    out: &mut [u8],
    width: usize,
    y: usize,
    x0: usize,
    dx: usize,
    count: usize,
) {
    let depth = usize::from(h.depth);
    let sample = |i: usize| -> u16 {
        // i-th sample (channel value) in the row at the image's bit depth.
        match depth {
            16 => u16::from_be_bytes([line[i * 2], line[i * 2 + 1]]),
            8 => u16::from(line[i]),
            _ => {
                let bit = i * depth;
                let byte = line[bit / 8];
                let shift = 8 - depth - (bit % 8);
                u16::from((byte >> shift) & ((1u8 << depth) - 1))
            }
        }
    };
    let to8 = |v: u16| -> u8 {
        match depth {
            16 => ((u32::from(v) * 255 + 32_767) / 65_535) as u8,
            8 => v as u8,
            1 => if v != 0 { 255 } else { 0 },
            2 => (v * 85) as u8,
            _ => (v * 17) as u8,
        }
    };
    let key = |n: usize| -> Option<u16> {
        trns.filter(|t| t.len() >= n * 2).map(|t| u16::from_be_bytes([t[0], t[1]]))
    };
    let gray_key = if h.color == 0 { key(1) } else { None };
    let rgb_key = if h.color == 2 {
        trns.filter(|t| t.len() >= 6).map(|t| {
            [u16::from_be_bytes([t[0], t[1]]), u16::from_be_bytes([t[2], t[3]]), u16::from_be_bytes([t[4], t[5]])]
        })
    } else {
        None
    };
    for i in 0..count {
        let x = x0 + i * dx;
        let o = (y * width + x) * 4;
        let px: [u8; 4] = match h.color {
            0 => {
                let g = sample(i);
                let a = if gray_key == Some(g) { 0 } else { 255 };
                let v = to8(g);
                [v, v, v, a]
            }
            2 => {
                let (r, g, b) = (sample(i * 3), sample(i * 3 + 1), sample(i * 3 + 2));
                let a = if rgb_key == Some([r, g, b]) { 0 } else { 255 };
                [to8(r), to8(g), to8(b), a]
            }
            3 => palette.get(sample(i) as usize).copied().unwrap_or([0, 0, 0, 255]),
            4 => {
                let v = to8(sample(i * 2));
                [v, v, v, to8(sample(i * 2 + 1))]
            }
            _ => [to8(sample(i * 4)), to8(sample(i * 4 + 1)), to8(sample(i * 4 + 2)), to8(sample(i * 4 + 3))],
        };
        out[o..o + 4].copy_from_slice(&px);
    }
}
