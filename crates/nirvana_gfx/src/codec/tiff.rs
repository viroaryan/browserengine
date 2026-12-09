//! TIFF (baseline and common extensions: LZW, Deflate, PackBits, JPEG-less strips/tiles),
//! decoded by the pure-Rust `tiff` crate. First image of the file only.

use super::{CodecError, Rgba8Image};
use tiff::ColorType as C;
use tiff::decoder::{Decoder, DecodingResult, Limits};

pub fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") || bytes.starts_with(b"II+\0") || bytes.starts_with(b"MM\0+")
}

pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let e = |m: String| CodecError(format!("tiff: {m}"));
    let mut limits = Limits::default();
    limits.decoding_buffer_size = max_pixels.saturating_mul(16);
    let mut dec = Decoder::new(std::io::Cursor::new(bytes)).map_err(|x| e(x.to_string()))?.with_limits(limits);
    let (w, h) = dec.dimensions().map_err(|x| e(x.to_string()))?;
    if w == 0 || h == 0 || (w as usize).saturating_mul(h as usize) > max_pixels {
        return Err(e("bad image size".into()));
    }
    let ct = dec.colortype().map_err(|x| e(x.to_string()))?;
    // Samples normalised to 8 bits.
    let samples: Vec<u8> = match dec.read_image().map_err(|x| e(x.to_string()))? {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.iter().map(|s| (s >> 8) as u8).collect(),
        DecodingResult::U32(v) => v.iter().map(|s| (s >> 24) as u8).collect(),
        DecodingResult::F32(v) => v.iter().map(|s| (s.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect(),
        _ => return Err(e("unsupported sample format".into())),
    };
    let ch = match ct {
        C::Gray(_) => 1,
        C::GrayA(_) => 2,
        C::RGB(_) | C::YCbCr(_) => 3,
        C::RGBA(_) | C::CMYK(_) => 4,
        C::CMYKA(_) => 5,
        _ => return Err(e(format!("unsupported colour type {ct:?}"))),
    };
    let n = w as usize * h as usize;
    if samples.len() < n * ch {
        return Err(e("short image data".into()));
    }
    let mut pixels = Vec::with_capacity(n * 4);
    for p in samples.chunks_exact(ch).take(n) {
        let px = match ct {
            C::Gray(_) => [p[0], p[0], p[0], 255],
            C::GrayA(_) => [p[0], p[0], p[0], p[1]],
            C::RGBA(_) => [p[0], p[1], p[2], p[3]],
            C::CMYK(_) | C::CMYKA(_) => {
                let k = 255 - p[3] as u32;
                let c = |v: u8| ((255 - v as u32) * k / 255) as u8;
                [c(p[0]), c(p[1]), c(p[2]), if ch > 4 { p[4] } else { 255 }]
            }
            _ => [p[0], p[1], p[2], 255],
        };
        pixels.extend_from_slice(&px);
    }
    Ok(Rgba8Image { width: w, height: h, pixels })
}
