//! WebP container: simple lossy (`VP8 `), lossless (`VP8L`) and extended (`VP8X`)
//! files, including the `ALPH` alpha chunk (raw or VP8L-compressed, with its spatial
//! filters) and full multi-frame animations (`ANIM` + all `ANMF` frames with compositing
//! and disposal).

use super::{CodecError, Rgba8Image, vp8, vp8l};

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

pub fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

struct Chunk<'a> {
    id: [u8; 4],
    data: &'a [u8],
}

/// Splits RIFF chunks; a truncated last chunk keeps what arrived.
fn chunks(mut b: &[u8]) -> Vec<Chunk<'_>> {
    let mut out = Vec::new();
    while b.len() >= 8 {
        let id = [b[0], b[1], b[2], b[3]];
        let size = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
        let end = (8 + size).min(b.len());
        out.push(Chunk { id, data: &b[8..end] });
        let next = 8 + size + (size & 1);
        if next >= b.len() {
            break;
        }
        b = &b[next..];
    }
    out
}

fn u24(b: &[u8], i: usize) -> usize {
    usize::from(b[i]) | (usize::from(b[i + 1]) << 8) | (usize::from(b[i + 2]) << 16)
}

/// One composited canvas frame from a WebP animation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebpFrame {
    pub image: Rgba8Image,
    pub duration_ms: u32,
}

/// Complete decoded WebP animation (or single-frame fallback for static WebP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimatedWebp {
    pub width: u32,
    pub height: u32,
    /// Loop count (`0` = infinite loop).
    pub loop_count: u16,
    /// Clear background color in RGBA byte order.
    pub background_rgba: [u8; 4],
    pub frames: Vec<WebpFrame>,
}

/// Decodes all frames of an animated WebP (or returns 1 frame for a static WebP).
pub fn decode_animated(bytes: &[u8], max_pixels: usize) -> Result<AnimatedWebp, CodecError> {
    if !is_webp(bytes) {
        return Err(err("not a WebP file"));
    }
    let riff_end = (u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize).saturating_add(8).min(bytes.len());
    let list = chunks(&bytes[12..riff_end.max(12)]);
    let first = list.first().ok_or_else(|| err("empty WebP"))?;
    if &first.id != b"VP8X" {
        let img = decode_frame(&list, max_pixels)?;
        return Ok(AnimatedWebp {
            width: img.width,
            height: img.height,
            loop_count: 0,
            background_rgba: [0; 4],
            frames: vec![WebpFrame { image: img, duration_ms: 0 }],
        });
    }
    let x = first.data;
    if x.len() < 10 {
        return Err(err("truncated VP8X"));
    }
    let animated = x[0] & 0x02 != 0;
    if !animated {
        let img = decode_frame(&list[1..], max_pixels)?;
        return Ok(AnimatedWebp {
            width: img.width,
            height: img.height,
            loop_count: 0,
            background_rgba: [0; 4],
            frames: vec![WebpFrame { image: img, duration_ms: 0 }],
        });
    }
    let cw = u24(x, 4) + 1;
    let ch = u24(x, 7) + 1;
    if cw.checked_mul(ch).is_none_or(|px| px > max_pixels) {
        return Err(err("WebP too large"));
    }
    let (bg_rgba, loop_count) = list
        .iter()
        .find(|c| &c.id == b"ANIM")
        .filter(|c| c.data.len() >= 6)
        .map(|c| {
            // ANIM chunk stores background color in BGRA byte order.
            let bg = [c.data[2], c.data[1], c.data[0], c.data[3]];
            let loops = u16::from_le_bytes([c.data[4], c.data[5]]);
            (bg, loops)
        })
        .unwrap_or(([0; 4], 0));

    // Each frame's bitstream decodes on its own, so the frames decode on the thread pool;
    // only compositing them onto the canvas has to go in order. An error is reported for
    // the first bad frame in file order, as a one-by-one decode would.
    let anmf: Vec<&[u8]> = list.iter().filter(|c| &c.id == b"ANMF").map(|c| c.data).collect();
    let decoded: Vec<Result<Rgba8Image, CodecError>> = {
        use rayon::prelude::*;
        let one = |f: &&[u8]| {
            if f.len() < 16 { Err(err("truncated ANMF")) } else { decode_frame(&chunks(&f[16..]), max_pixels) }
        };
        if anmf.len() > 1 { anmf.par_iter().map(one).collect() } else { anmf.iter().map(one).collect() }
    };

    let mut canvas = vec![0u8; cw * ch * 4];
    let mut frames = Vec::new();
    let mut prev_dispose: Option<(usize, usize, usize, usize)> = None;

    for (f, img) in anmf.iter().zip(decoded) {
        if let Some((px, py, pw, ph)) = prev_dispose.take() {
            clear_rect(&mut canvas, cw, px, py, pw, ph);
        }
        let img = img?;
        let fx = u24(f, 0) * 2;
        let fy = u24(f, 3) * 2;
        let duration_ms = u24(f, 12) as u32;
        let flags = f[15];
        let dispose_bg = flags & 1 != 0;
        let blend = flags & 2 == 0;
        let iw = img.width as usize;
        let ih = img.height as usize;
        let cols = iw.min(cw.saturating_sub(fx));
        let rows = ih.min(ch.saturating_sub(fy));
        composite_frame(&mut canvas, cw, fx, fy, &img.pixels, iw, cols, rows, blend);
        frames.push(WebpFrame {
            image: Rgba8Image {
                width: cw as u32,
                height: ch as u32,
                pixels: canvas.clone(),
            },
            duration_ms,
        });
        if dispose_bg && cols > 0 && rows > 0 {
            prev_dispose = Some((fx, fy, cols, rows));
        }
    }
    if frames.is_empty() {
        return Err(err("animated WebP has no frames"));
    }
    Ok(AnimatedWebp {
        width: cw as u32,
        height: ch as u32,
        loop_count,
        background_rgba: bg_rgba,
        frames,
    })
}

fn clear_rect(canvas: &mut [u8], cw: usize, x: usize, y: usize, w: usize, h: usize) {
    for row in 0..h {
        let start = ((y + row) * cw + x) * 4;
        canvas[start..start + w * 4].fill(0);
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_frame(
    canvas: &mut [u8],
    cw: usize,
    fx: usize,
    fy: usize,
    src: &[u8],
    iw: usize,
    cols: usize,
    rows: usize,
    blend: bool,
) {
    for y in 0..rows {
        let src_row = &src[y * iw * 4..][..cols * 4];
        let dst_row = &mut canvas[((fy + y) * cw + fx) * 4..][..cols * 4];
        if !blend {
            dst_row.copy_from_slice(src_row);
            continue;
        }
        for (dp, sp) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(src_row.as_chunks::<4>().0) {
            let sa = u32::from(sp[3]);
            if sa == 255 {
                *dp = *sp;
            } else if sa > 0 {
                let da = u32::from(dp[3]);
                if da == 0 {
                    *dp = *sp;
                } else {
                    // Standard non-premultiplied Porter-Duff "source over":
                    // blendA = sa * 255 + da * (255 - sa), resultA = blendA / 255.
                    let inv_sa = 255 - sa;
                    let blend_a = sa * 255 + da * inv_sa;
                    let out_a = (blend_a + 127) / 255;
                    if out_a == 0 {
                        *dp = [0; 4];
                    } else {
                        for c in 0..3 {
                            let num = u32::from(sp[c]) * sa * 255 + u32::from(dp[c]) * da * inv_sa;
                            dp[c] = ((num + blend_a / 2) / blend_a).min(255) as u8;
                        }
                        dp[3] = out_a.min(255) as u8;
                    }
                }
            }
        }
    }
}

pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_webp(bytes) {
        return Err(err("not a WebP file"));
    }
    let riff_end = (u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize).saturating_add(8).min(bytes.len());
    let list = chunks(&bytes[12..riff_end.max(12)]);
    let first = list.first().ok_or_else(|| err("empty WebP"))?;
    match &first.id {
        b"VP8X" => decode_extended(&list, max_pixels),
        _ => decode_frame(&list, max_pixels),
    }
}

/// Decodes the image in a list of chunks: an optional `ALPH` then `VP8 ` or `VP8L`.
fn decode_frame(list: &[Chunk], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let mut alpha = None;
    for c in list {
        match &c.id {
            b"ALPH" => alpha = Some(c.data),
            b"VP8L" => {
                let (w, h, argb) = vp8l::decode(c.data, max_pixels)?;
                return Ok(Rgba8Image { width: w, height: h, pixels: argb_to_rgba(&argb) });
            }
            b"VP8 " => {
                let frame = vp8::decode(c.data, max_pixels)?;
                let (w, h) = (frame.width, frame.height);
                let mut pixels = frame.to_rgba();
                if let Some(a) = alpha {
                    // A broken alpha plane leaves the image opaque rather than failing it.
                    if let Ok(plane) = decode_alpha(a, w, h) {
                        for (p, a) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(plane) {
                            p[3] = a;
                        }
                    }
                }
                return Ok(Rgba8Image { width: w as u32, height: h as u32, pixels });
            }
            _ => {}
        }
    }
    Err(err("WebP has no image data"))
}

fn decode_extended(list: &[Chunk], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let x = list[0].data;
    if x.len() < 10 {
        return Err(err("truncated VP8X"));
    }
    let animated = x[0] & 0x02 != 0;
    let cw = u24(x, 4) + 1;
    let ch = u24(x, 7) + 1;
    if !animated {
        return decode_frame(&list[1..], max_pixels);
    }
    if cw * ch > max_pixels {
        return Err(err("WebP too large"));
    }
    // First frame of the animation, placed on a transparent canvas.
    let frame = list.iter().find(|c| &c.id == b"ANMF").ok_or_else(|| err("animated WebP has no frames"))?;
    let f = frame.data;
    if f.len() < 16 {
        return Err(err("truncated ANMF"));
    }
    let (fx, fy) = (u24(f, 0) * 2, u24(f, 3) * 2);
    let img = decode_frame(&chunks(&f[16..]), max_pixels)?;
    if fx == 0 && fy == 0 && img.width as usize == cw && img.height as usize == ch {
        return Ok(img);
    }
    let mut pixels = vec![0u8; cw * ch * 4];
    for y in 0..img.height as usize {
        let ty = fy + y;
        if ty >= ch {
            break;
        }
        let n = (img.width as usize).min(cw.saturating_sub(fx));
        let src = &img.pixels[y * img.width as usize * 4..][..n * 4];
        pixels[(ty * cw + fx) * 4..][..n * 4].copy_from_slice(src);
    }
    Ok(Rgba8Image { width: cw as u32, height: ch as u32, pixels })
}

fn argb_to_rgba(argb: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(argb.len() * 4);
    for &p in argb {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]);
    }
    out
}

/// The `ALPH` chunk: one header byte (compression, filter, pre-processing) then the
/// plane, raw or as a headerless VP8L image whose green channel is the alpha.
fn decode_alpha(data: &[u8], w: usize, h: usize) -> Result<Vec<u8>, CodecError> {
    let (&hdr, body) = data.split_first().ok_or_else(|| err("empty ALPH"))?;
    let compression = hdr & 3;
    let filter = (hdr >> 2) & 3;
    let mut a = match compression {
        0 => {
            let mut v = body.get(..w * h).ok_or_else(|| err("truncated ALPH"))?.to_vec();
            v.resize(w * h, 255);
            v
        }
        1 => vp8l::decode_headerless(body, w as u32, h as u32)?.iter().map(|p| (p >> 8) as u8).collect(),
        _ => return Err(err("unknown ALPH compression")),
    };
    // Undo the prediction filter (1 horizontal, 2 vertical, 3 gradient).
    if filter != 0 {
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let pred = if x == 0 && y == 0 {
                    0
                } else if y == 0 {
                    a[i - 1]
                } else if x == 0 {
                    a[i - w]
                } else {
                    match filter {
                        1 => a[i - 1],
                        2 => a[i - w],
                        _ => {
                            let g = i32::from(a[i - 1]) + i32::from(a[i - w]) - i32::from(a[i - w - 1]);
                            g.clamp(0, 255) as u8
                        }
                    }
                };
                a[i] = a[i].wrapping_add(pred);
            }
        }
    }
    Ok(a)
}
