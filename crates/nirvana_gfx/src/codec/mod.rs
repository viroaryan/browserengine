//! The engine's own image codecs: PNG (with its own DEFLATE), GIF, JPEG, WebP (lossy
//! VP8, lossless VP8L, alpha, first frame of animations), BMP, ICO/CUR, AVIF (AV1 via
//! rav1d), JPEG XL (jxl-oxide) and TIFF, plus the
//! downscaler used to keep decoded images within the memory budget.

pub mod avif;
pub mod bmp;
pub mod gif;
/// DEFLATE / zlib, shared with the network stack's gzip support.
pub use nirvana_core::inflate;
pub mod jpeg;
pub mod jxl;
pub mod png;
pub mod tiff;
mod vp8;
mod vp8_tables;
mod vp8l;
pub mod webp;

/// A decoded image: tightly packed, non-premultiplied RGBA8 rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba8Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Why an image could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecError(pub String);

impl CodecError {
    pub(crate) fn new(msg: &str) -> Self {
        Self(msg.to_string())
    }
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Image formats the engine decodes itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Gif,
    Jpeg,
    WebP,
    Bmp,
    Ico,
    Avif,
    Jxl,
    Tiff,
}

/// Recognises a format from its leading bytes.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if png::is_png(bytes) {
        Some(Format::Png)
    } else if gif::is_gif(bytes) {
        Some(Format::Gif)
    } else if jpeg::is_jpeg(bytes) {
        Some(Format::Jpeg)
    } else if webp::is_webp(bytes) {
        Some(Format::WebP)
    } else if bmp::is_bmp(bytes) {
        Some(Format::Bmp)
    } else if bmp::is_ico(bytes) {
        Some(Format::Ico)
    } else if avif::is_avif(bytes) {
        Some(Format::Avif)
    } else if jxl::is_jxl(bytes) {
        Some(Format::Jxl)
    } else if tiff::is_tiff(bytes) {
        Some(Format::Tiff)
    } else {
        None
    }
}

/// Decodes PNG, GIF, JPEG, WebP, BMP, ICO, AVIF, JPEG XL or TIFF bytes. Returns `None` for other formats.
pub fn decode(bytes: &[u8], max_pixels: usize) -> Option<Result<Rgba8Image, CodecError>> {
    Some(match sniff(bytes)? {
        Format::Png => png::decode(bytes, max_pixels),
        Format::Gif => gif::decode(bytes, max_pixels),
        Format::Jpeg => jpeg::decode(bytes, max_pixels),
        Format::WebP => webp::decode(bytes, max_pixels),
        Format::Bmp => bmp::decode(bytes, max_pixels),
        Format::Ico => bmp::decode_ico(bytes, max_pixels),
        Format::Avif => avif::decode(bytes, max_pixels),
        Format::Jxl => jxl::decode(bytes, max_pixels),
        Format::Tiff => tiff::decode(bytes, max_pixels),
    })
}

/// Downscales with area averaging in premultiplied alpha, so edges of transparent images
/// keep their colour instead of darkening. Upscaling is not needed by the engine.
pub fn downscale(img: &Rgba8Image, nw: u32, nh: u32) -> Rgba8Image {
    let (sw, sh) = (img.width as usize, img.height as usize);
    let (nw, nh) = (nw.max(1) as usize, nh.max(1) as usize);
    if nw >= sw && nh >= sh {
        return img.clone();
    }
    // Horizontal pass into premultiplied f32 rows, then vertical pass.
    let weights = |src: usize, dst: usize| -> Vec<(usize, Vec<f32>)> {
        let scale = src as f32 / dst as f32;
        (0..dst)
            .map(|d| {
                let start = d as f32 * scale;
                let end = start + scale;
                let first = start.floor() as usize;
                let last = (end.ceil() as usize).min(src);
                let w: Vec<f32> = (first..last)
                    .map(|s| ((s + 1) as f32).min(end) - (s as f32).max(start))
                    .collect();
                let total: f32 = w.iter().sum();
                (first, w.into_iter().map(|x| x / total).collect())
            })
            .collect()
    };
    let wx = weights(sw, nw);
    let wy = weights(sh, nh);
    let mut tmp = vec![0f32; nw * sh * 4];
    for y in 0..sh {
        let row = &img.pixels[y * sw * 4..(y + 1) * sw * 4];
        for (x, (first, ws)) in wx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (i, &w) in ws.iter().enumerate() {
                let p = &row[(first + i) * 4..(first + i) * 4 + 4];
                let a = f32::from(p[3]) / 255.0;
                acc[0] += f32::from(p[0]) * a * w;
                acc[1] += f32::from(p[1]) * a * w;
                acc[2] += f32::from(p[2]) * a * w;
                acc[3] += f32::from(p[3]) * w;
            }
            tmp[(y * nw + x) * 4..(y * nw + x) * 4 + 4].copy_from_slice(&acc);
        }
    }
    let mut out = vec![0u8; nw * nh * 4];
    for (y, (first, ws)) in wy.iter().enumerate() {
        for x in 0..nw {
            let mut acc = [0f32; 4];
            for (i, &w) in ws.iter().enumerate() {
                let p = &tmp[((first + i) * nw + x) * 4..((first + i) * nw + x) * 4 + 4];
                for c in 0..4 {
                    acc[c] += p[c] * w;
                }
            }
            let a = acc[3];
            let o = (y * nw + x) * 4;
            if a > 0.0 {
                let inv = 255.0 / a;
                for c in 0..3 {
                    out[o + c] = (acc[c] * inv).round().clamp(0.0, 255.0) as u8;
                }
            }
            out[o + 3] = a.round().clamp(0.0, 255.0) as u8;
        }
    }
    Rgba8Image { width: nw as u32, height: nh as u32, pixels: out }
}
