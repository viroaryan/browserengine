//! BMP and ICO/CUR decoding.
//!
//! BMP: OS/2 core and Windows info headers (12, 16, 40, 52, 56, 64, 108, 124 bytes),
//! 1/2/4/8-bit palettes, 16/24/32-bit direct colour with or without bit fields, RLE4
//! and RLE8, top-down and bottom-up rows. Like Chrome, a 32-bit image whose alpha bytes
//! are all zero is shown opaque, and pixels an RLE stream skips stay transparent.
//!
//! ICO/CUR: the largest entry is chosen (deeper colour wins a tie). Entries are either a
//! PNG stream or a headerless BMP followed by a 1-bit AND mask.

use super::{CodecError, Rgba8Image};

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

pub fn is_bmp(bytes: &[u8]) -> bool {
    bytes.len() >= 18 && &bytes[..2] == b"BM" && matches!(u32_at(bytes, 14), Some(12 | 16 | 40 | 52 | 56 | 64 | 108 | 124))
}

pub fn is_ico(bytes: &[u8]) -> bool {
    bytes.len() >= 22
        && bytes[0] == 0
        && bytes[1] == 0
        && matches!(bytes[2], 1 | 2)
        && bytes[3] == 0
        && u16_at(bytes, 4).is_some_and(|n| n > 0)
        // The first entry's reserved byte is zero and its data lies after the directory.
        && bytes[9] == 0
        && u32_at(bytes, 18).is_some_and(|off| off as usize >= 6 + 16 * u16_at(bytes, 4).unwrap_or(0) as usize)
}

/// Decodes a `.bmp` file.
pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_bmp(bytes) {
        return Err(err("not a BMP file"));
    }
    let data_offset = u32_at(bytes, 10).ok_or_else(|| err("truncated BMP header"))? as usize;
    decode_dib(&bytes[14..], Some(data_offset.saturating_sub(14)), false, max_pixels)
}

/// Decodes an `.ico` or `.cur` file, choosing its largest image.
pub fn decode_ico(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_ico(bytes) {
        return Err(err("not an ICO file"));
    }
    let count = u16_at(bytes, 4).unwrap_or(0) as usize;
    let mut best: Option<(u64, u16, usize, usize)> = None;
    for i in 0..count {
        let e = 6 + i * 16;
        let Some(entry) = bytes.get(e..e + 16) else { break };
        let w = if entry[0] == 0 { 256 } else { u64::from(entry[0]) };
        let h = if entry[1] == 0 { 256 } else { u64::from(entry[1]) };
        let bpp = u16::from_le_bytes([entry[6], entry[7]]);
        let size = u32_at(entry, 8).unwrap_or(0) as usize;
        let offset = u32_at(entry, 12).unwrap_or(0) as usize;
        if size == 0 || offset >= bytes.len() {
            continue;
        }
        let key = (w * h, bpp);
        if best.is_none_or(|(a, b, _, _)| key > (a, b)) {
            best = Some((key.0, key.1, offset, size));
        }
    }
    let (_, _, offset, size) = best.ok_or_else(|| err("ICO has no images"))?;
    let end = offset.saturating_add(size).min(bytes.len());
    let data = &bytes[offset..end];
    if super::png::is_png(data) {
        return super::png::decode(data, max_pixels);
    }
    decode_dib(data, None, true, max_pixels)
}

#[derive(Clone, Copy)]
struct Field {
    mask: u32,
    shift: u32,
    max: u32,
}

impl Field {
    fn new(mask: u32) -> Self {
        if mask == 0 {
            return Self { mask: 0, shift: 0, max: 0 };
        }
        let shift = mask.trailing_zeros();
        Self { mask, shift, max: mask >> shift }
    }

    #[inline]
    fn get(self, v: u32) -> u8 {
        if self.max == 0 {
            return 0;
        }
        let x = (v & self.mask) >> self.shift;
        if self.max == 255 { x as u8 } else { ((u64::from(x) * 255 + u64::from(self.max) / 2) / u64::from(self.max)) as u8 }
    }
}

/// Decodes a device-independent bitmap: an info header, optional masks and palette,
/// then pixels. `pixel_offset` is where the pixels start relative to `dib` (from the BMP
/// file header); without it they follow the palette. `icon` means the height counts
/// the AND mask too, and the mask follows the pixels.
fn decode_dib(dib: &[u8], pixel_offset: Option<usize>, icon: bool, max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let header_size = u32_at(dib, 0).ok_or_else(|| err("truncated DIB header"))? as usize;
    let (width, raw_height, bpp, compression, colors_used, core) = if header_size == 12 {
        let w = i64::from(u16_at(dib, 4).ok_or_else(|| err("truncated DIB header"))?);
        let h = i64::from(u16_at(dib, 6).ok_or_else(|| err("truncated DIB header"))? as i16);
        (w, h, u16_at(dib, 10).unwrap_or(0), 0, 0, true)
    } else if header_size >= 16 && dib.len() >= header_size.min(40) {
        let w = i64::from(u32_at(dib, 4).unwrap_or(0) as i32);
        let h = i64::from(u32_at(dib, 8).unwrap_or(0) as i32);
        let bpp = u16_at(dib, 14).unwrap_or(0);
        let compression = if header_size >= 20 { u32_at(dib, 16).unwrap_or(0) } else { 0 };
        let colors_used = if header_size >= 36 { u32_at(dib, 32).unwrap_or(0) } else { 0 };
        (w, h, bpp, compression, colors_used, false)
    } else {
        return Err(err("unsupported DIB header"));
    };
    let mut height = raw_height;
    if icon {
        height /= 2;
    }
    let top_down = height < 0;
    let (w, h) = (width, height.abs());
    if w <= 0 || h <= 0 || w > 32768 || h > 32768 {
        return Err(err("invalid BMP dimensions"));
    }
    let (w, h) = (w as usize, h as usize);
    if w * h > max_pixels {
        return Err(err("BMP too large"));
    }
    // 0 = RGB, 1 = RLE8, 2 = RLE4, 3 = BITFIELDS, 6 = ALPHABITFIELDS.
    if !matches!(compression, 0..=3 | 6) {
        return Err(err("unsupported BMP compression"));
    }
    if !matches!(bpp, 1 | 2 | 4 | 8 | 16 | 24 | 32) {
        return Err(err("unsupported BMP bit depth"));
    }

    // Colour masks: inside the header from 52 bytes on, else after a 40-byte header.
    let mut pos = header_size;
    let mut masks = match bpp {
        16 => [0x7c00, 0x03e0, 0x001f, 0],
        _ => [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0],
    };
    let mut has_alpha_mask = false;
    if matches!(compression, 3 | 6) {
        let n = if compression == 6 { 4 } else { 3 };
        let at = if header_size >= 52 { 40 } else { pos };
        for (i, m) in masks.iter_mut().enumerate().take(n) {
            *m = u32_at(dib, at + i * 4).ok_or_else(|| err("truncated BMP masks"))?;
        }
        if header_size >= 56 || compression == 6 {
            masks[3] = if header_size >= 56 { u32_at(dib, 52).unwrap_or(0) } else { masks[3] };
            has_alpha_mask = masks[3] != 0;
        }
        if header_size < 52 {
            pos += n * 4;
        }
    } else if header_size >= 56 && bpp == 32 {
        // V4/V5 headers may name an alpha mask even for BI_RGB.
        let a = u32_at(dib, 52).unwrap_or(0);
        if a != 0 {
            masks[3] = a;
            has_alpha_mask = true;
        }
    }

    // Palette.
    let mut palette = Vec::new();
    if bpp <= 8 {
        let entry = if core { 3 } else { 4 };
        let max = 1usize << bpp;
        let n = if colors_used == 0 { max } else { (colors_used as usize).min(max) };
        for i in 0..n {
            let Some(c) = dib.get(pos + i * entry..pos + i * entry + 3) else { break };
            palette.push([c[2], c[1], c[0], 255]);
        }
        pos += n * entry;
        palette.resize(max, [0, 0, 0, 255]);
    }
    let start = pixel_offset.unwrap_or(pos).min(dib.len());
    let data = &dib[start..];

    let mut out = vec![0u8; w * h * 4];
    let row_of = |y: usize| if top_down { y } else { h - 1 - y };

    if compression == 1 || compression == 2 {
        decode_rle(data, compression == 2, w, h, &palette, &mut |x, y, c| {
            let o = (row_of(y) * w + x) * 4;
            out[o..o + 4].copy_from_slice(&c);
        });
        return Ok(Rgba8Image { width: w as u32, height: h as u32, pixels: out });
    }

    let stride = (w * bpp as usize).div_ceil(32) * 4;
    let fields = [Field::new(masks[0]), Field::new(masks[1]), Field::new(masks[2]), Field::new(masks[3])];
    let mut any_alpha = false;
    for y in 0..h {
        let src_off = y * stride;
        let Some(row) = data.get(src_off..src_off + stride).or_else(|| data.get(src_off..)) else { break };
        let dst = &mut out[row_of(y) * w * 4..(row_of(y) + 1) * w * 4];
        for x in 0..w {
            let px: [u8; 4] = match bpp {
                1 | 2 | 4 | 8 => {
                    let bit = x * bpp as usize;
                    let Some(&byte) = row.get(bit / 8) else { break };
                    let idx = (byte >> (8 - bpp as usize - bit % 8)) & ((1u16 << bpp) - 1) as u8;
                    palette[idx as usize]
                }
                24 => {
                    let Some(p) = row.get(x * 3..x * 3 + 3) else { break };
                    [p[2], p[1], p[0], 255]
                }
                16 | 32 => {
                    let n = bpp as usize / 8;
                    let Some(p) = row.get(x * n..x * n + n) else { break };
                    let v = if n == 2 { u32::from(u16::from_le_bytes([p[0], p[1]])) } else { u32::from_le_bytes([p[0], p[1], p[2], p[3]]) };
                    let a = if has_alpha_mask {
                        fields[3].get(v)
                    } else if bpp == 32 && compression == 0 {
                        (v >> 24) as u8
                    } else {
                        255
                    };
                    [fields[0].get(v), fields[1].get(v), fields[2].get(v), a]
                }
                _ => unreachable!(),
            };
            any_alpha |= px[3] != 0;
            dst[x * 4..x * 4 + 4].copy_from_slice(&px);
        }
    }
    let alpha_from_data = bpp == 32 && (has_alpha_mask || compression == 0);
    if alpha_from_data && !any_alpha {
        // All-zero alpha means the file never meant to use it.
        for p in out.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }

    if icon && !(alpha_from_data && any_alpha) {
        // The 1-bit AND mask follows the colour rows: a set bit is transparent.
        let mask_stride = w.div_ceil(32) * 4;
        let mask = data.get(stride * h..).unwrap_or(&[]);
        for y in 0..h {
            let Some(row) = mask.get(y * mask_stride..y * mask_stride + mask_stride) else { break };
            let dst = &mut out[row_of(y) * w * 4..(row_of(y) + 1) * w * 4];
            for x in 0..w {
                if row[x / 8] >> (7 - x % 8) & 1 == 1 {
                    dst[x * 4 + 3] = 0;
                }
            }
        }
    }
    Ok(Rgba8Image { width: w as u32, height: h as u32, pixels: out })
}

/// RLE8 / RLE4: runs and literal spans with end-of-line, end-of-bitmap and delta escapes.
/// Rows are counted from the bottom as stored; `put` receives stored-row coordinates.
fn decode_rle(data: &[u8], four: bool, w: usize, h: usize, palette: &[[u8; 4]], put: &mut dyn FnMut(usize, usize, [u8; 4])) {
    let (mut x, mut y) = (0usize, 0usize);
    let mut i = 0;
    let color = |idx: usize| palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
    while i + 1 < data.len() && y < h {
        let (n, v) = (data[i] as usize, data[i + 1]);
        i += 2;
        if n > 0 {
            for k in 0..n {
                let idx = if four { if k % 2 == 0 { v >> 4 } else { v & 15 } } else { v };
                if x < w {
                    put(x, y, color(idx as usize));
                }
                x += 1;
            }
            continue;
        }
        match v {
            0 => {
                x = 0;
                y += 1;
            }
            1 => break,
            2 => {
                let (Some(&dx), Some(&dy)) = (data.get(i), data.get(i + 1)) else { break };
                i += 2;
                x += dx as usize;
                y += dy as usize;
            }
            count => {
                let count = count as usize;
                let bytes = if four { count.div_ceil(2) } else { count };
                for k in 0..count {
                    let Some(&b) = data.get(i + if four { k / 2 } else { k }) else { break };
                    let idx = if four { if k % 2 == 0 { b >> 4 } else { b & 15 } } else { b };
                    if x < w {
                        put(x, y, color(idx as usize));
                    }
                    x += 1;
                }
                i += bytes + (bytes & 1);
            }
        }
    }
}
