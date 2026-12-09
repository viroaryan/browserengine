//! JPEG XL, decoded by `jxl-oxide` (pure Rust) and rendered to 8-bit sRGB.

use super::{CodecError, Rgba8Image};

/// Bare codestream (`FF 0A`) or the ISOBMFF container signature.
pub fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0x0A]) || bytes.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A])
}

pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let e = |m: &str| CodecError(format!("jxl: {m}"));
    let img = jxl_oxide::JxlImage::builder().read(bytes).map_err(|x| e(&x.to_string()))?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 || (w as usize).saturating_mul(h as usize) > max_pixels {
        return Err(e("bad image size"));
    }
    let fmt = img.pixel_format();
    let render = img.render_frame(0).map_err(|x| e(&x.to_string()))?;
    let mut stream = render.stream();
    let (sw, sh, ch) = (stream.width() as usize, stream.height() as usize, stream.channels() as usize);
    if ch == 0 || sw.saturating_mul(sh) > max_pixels {
        return Err(e("bad stream"));
    }
    let mut buf = vec![0u8; sw * sh * ch];
    stream.write_to_buffer(&mut buf);
    let mut pixels = Vec::with_capacity(sw * sh * 4);
    use jxl_oxide::PixelFormat as F;
    for p in buf.chunks_exact(ch) {
        let px = match fmt {
            F::Gray => [p[0], p[0], p[0], 255],
            F::Graya => [p[0], p[0], p[0], p[1]],
            F::Rgb => [p[0], p[1], p[2], 255],
            F::Rgba => [p[0], p[1], p[2], p[3]],
            F::Cmyk | F::Cmyka => {
                let k = 255 - p[3] as u32;
                let c = |v: u8| ((255 - v as u32) * k / 255) as u8;
                [c(p[0]), c(p[1]), c(p[2]), if ch > 4 { p[4] } else { 255 }]
            }
        };
        pixels.extend_from_slice(&px);
    }
    Ok(Rgba8Image { width: sw as u32, height: sh as u32, pixels })
}
