//! WebP container: simple lossy (`VP8 `), lossless (`VP8L`) and extended (`VP8X`)
//! files, including the `ALPH` alpha chunk (raw or VP8L-compressed, with its spatial
//! filters) and animations, of which the first frame is shown.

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
