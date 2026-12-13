//! WebGL 1.0 2D Texture Storage, Format Conversion, Wrap Modes, Bilinear Filtering & Mipmaps.
#![forbid(unsafe_code)]

use crate::gl::{self, GLenum};

/// Stored RGBA8 2D texture with mipmap pyramid and sampling state.
#[derive(Debug, Clone)]
pub struct Texture2D {
    pub width: u32,
    pub height: u32,
    /// Mipmap chain (`mips[0]` is base level `width * height * 4` RGBA8).
    pub mips: Vec<(u32, u32, Vec<u8>)>,
    pub min_filter: GLenum,
    pub mag_filter: GLenum,
    pub wrap_s: GLenum,
    pub wrap_t: GLenum,
}

impl Default for Texture2D {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            mips: Vec::new(),
            min_filter: gl::NEAREST_MIPMAP_LINEAR,
            mag_filter: gl::LINEAR,
            wrap_s: gl::REPEAT,
            wrap_t: gl::REPEAT,
        }
    }
}

impl Texture2D {
    /// Uploads pixel data into level 0 (converting `RGB`/`ALPHA`/`LUMINANCE`/`LUMINANCE_ALPHA` -> RGBA8).
    pub fn upload_rgba8(
        &mut self,
        width: u32,
        height: u32,
        format: GLenum,
        pixels: Option<&[u8]>,
        flip_y: bool,
        premultiply_alpha: bool,
    ) {
        self.width = width;
        self.height = height;
        let count = (width as usize).saturating_mul(height as usize);
        let mut rgba = vec![0u8; count * 4];

        if let Some(src) = pixels {
            let bpp = match format {
                gl::RGBA => 4,
                gl::RGB => 3,
                gl::LUMINANCE_ALPHA => 2,
                gl::ALPHA | gl::LUMINANCE => 1,
                _ => 4,
            };
            for y in 0..height as usize {
                let src_y = if flip_y { (height as usize - 1) - y } else { y };
                for x in 0..width as usize {
                    let si = (src_y * width as usize + x) * bpp;
                    let di = (y * width as usize + x) * 4;
                    let (mut r, mut g, mut b, a) = match format {
                        gl::RGBA if si + 3 < src.len() => (src[si], src[si + 1], src[si + 2], src[si + 3]),
                        gl::RGB if si + 2 < src.len() => (src[si], src[si + 1], src[si + 2], 255),
                        gl::LUMINANCE_ALPHA if si + 1 < src.len() => (src[si], src[si], src[si], src[si + 1]),
                        gl::LUMINANCE if si < src.len() => (src[si], src[si], src[si], 255),
                        gl::ALPHA if si < src.len() => (0, 0, 0, src[si]),
                        _ => (0, 0, 0, 255),
                    };
                    if premultiply_alpha && a < 255 {
                        r = ((r as u16 * a as u16 + 127) / 255) as u8;
                        g = ((g as u16 * a as u16 + 127) / 255) as u8;
                        b = ((b as u16 * a as u16 + 127) / 255) as u8;
                    }
                    rgba[di] = r;
                    rgba[di + 1] = g;
                    rgba[di + 2] = b;
                    rgba[di + 3] = a;
                }
            }
        }
        self.mips.clear();
        self.mips.push((width, height, rgba));
    }

    /// Generates a 2x2 box-filtered mipmap pyramid down to 1x1.
    pub fn generate_mipmap(&mut self) {
        if self.mips.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        self.mips.truncate(1);
        let (mut w, mut h) = (self.width, self.height);
        while w > 1 || h > 1 {
            let nw = (w / 2).max(1);
            let nh = (h / 2).max(1);
            let prev = &self.mips.last().unwrap().2;
            let mut next = vec![0u8; (nw as usize) * (nh as usize) * 4];
            for y in 0..nh {
                for x in 0..nw {
                    let x0 = (x * 2).min(w - 1) as usize;
                    let x1 = (x * 2 + 1).min(w - 1) as usize;
                    let y0 = (y * 2).min(h - 1) as usize;
                    let y1 = (y * 2 + 1).min(h - 1) as usize;
                    let samples = [
                        (y0 * w as usize + x0) * 4,
                        (y0 * w as usize + x1) * 4,
                        (y1 * w as usize + x0) * 4,
                        (y1 * w as usize + x1) * 4,
                    ];
                    let di = (y as usize * nw as usize + x as usize) * 4;
                    for c in 0..4 {
                        let sum: u32 = samples.iter().map(|&idx| prev[idx + c] as u32).sum();
                        next[di + c] = ((sum + 2) / 4) as u8;
                    }
                }
            }
            self.mips.push((nw, nh, next));
            w = nw;
            h = nh;
        }
    }

    /// Samples this texture at normalized `(u, v)` using its configured wrap & filter modes.
    pub fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let Some((w, h, data)) = self.mips.first() else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        if *w == 0 || *h == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let su = wrap_coord(u, self.wrap_s);
        let sv = wrap_coord(v, self.wrap_t);

        let linear = matches!(
            self.mag_filter,
            gl::LINEAR | gl::LINEAR_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_LINEAR
        );
        if !linear {
            let px = ((su * *w as f32).floor() as i32).clamp(0, *w as i32 - 1) as usize;
            let py = ((sv * *h as f32).floor() as i32).clamp(0, *h as i32 - 1) as usize;
            return fetch_texel(data, *w as usize, px, py);
        }

        let fx = su * *w as f32 - 0.5;
        let fy = sv * *h as f32 - 0.5;
        let x0 = fx.floor() as i32;
        let y0 = fy.floor() as i32;
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let ix0 = clamp_or_wrap_idx(x0, *w as i32, self.wrap_s);
        let ix1 = clamp_or_wrap_idx(x0 + 1, *w as i32, self.wrap_s);
        let iy0 = clamp_or_wrap_idx(y0, *h as i32, self.wrap_t);
        let iy1 = clamp_or_wrap_idx(y0 + 1, *h as i32, self.wrap_t);

        let c00 = fetch_texel(data, *w as usize, ix0, iy0);
        let c10 = fetch_texel(data, *w as usize, ix1, iy0);
        let c01 = fetch_texel(data, *w as usize, ix0, iy1);
        let c11 = fetch_texel(data, *w as usize, ix1, iy1);

        let mut out = [0.0f32; 4];
        for i in 0..4 {
            let top = c00[i] * (1.0 - tx) + c10[i] * tx;
            let bot = c01[i] * (1.0 - tx) + c11[i] * tx;
            out[i] = top * (1.0 - ty) + bot * ty;
        }
        out
    }

    /// Direct mutable access to base level RGBA8 buffer (used when attached to a Framebuffer).
    pub fn base_pixels_mut(&mut self) -> Option<(u32, u32, &mut [u8])> {
        let (w, h, buf) = self.mips.first_mut()?;
        Some((*w, *h, buf.as_mut_slice()))
    }
}

fn wrap_coord(t: f32, mode: GLenum) -> f32 {
    match mode {
        gl::CLAMP_TO_EDGE => t.clamp(0.0, 1.0),
        gl::MIRRORED_REPEAT => {
            let f = t.floor() as i32;
            let frac = t - f as f32;
            if f.rem_euclid(2) == 1 { 1.0 - frac } else { frac }
        }
        _ => t - t.floor(), // REPEAT
    }
}

fn clamp_or_wrap_idx(i: i32, dim: i32, mode: GLenum) -> usize {
    if dim <= 1 {
        return 0;
    }
    match mode {
        gl::CLAMP_TO_EDGE => i.clamp(0, dim - 1) as usize,
        _ => i.rem_euclid(dim) as usize,
    }
}

fn fetch_texel(data: &[u8], w: usize, x: usize, y: usize) -> [f32; 4] {
    let idx = (y * w + x) * 4;
    [
        data[idx] as f32 / 255.0,
        data[idx + 1] as f32 / 255.0,
        data[idx + 2] as f32 / 255.0,
        data[idx + 3] as f32 / 255.0,
    ]
}
