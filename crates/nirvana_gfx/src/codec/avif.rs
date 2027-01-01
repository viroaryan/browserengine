//! AVIF (AV1 Image File Format). The HEIF/ISOBMFF container is parsed here: primary
//! item, `iloc` extents (file or `idat`), `grid` collages of tiles, the auxiliary alpha
//! item (`auxl` + `auxC`), premultiplied alpha (`prem`), `colr` nclx colour info, and the
//! `irot` / `imir` transforms. Animated AVIF (`avis`) shows its primary still image, or
//! the first frame of its track when it has none. The AV1 payload is decoded by `rav1d`
//! (the Rust port of dav1d), then converted from YUV to RGBA.

use super::{CodecError, Rgba8Image};
use rav1d::{Decoder, PlanarImageComponent, Rav1dError, Settings};
use std::collections::HashMap;

/// True for an ISOBMFF file whose brands include `avif` or `avis`.
pub fn is_avif(bytes: &[u8]) -> bool {
    has_brand(bytes, &[b"avif", b"avis"])
}

/// True for an HEIF image in HEVC (`heic`, `heix`, `mif1` without an AVIF brand).
pub fn is_heif(bytes: &[u8]) -> bool {
    !is_avif(bytes) && has_brand(bytes, &[b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1"])
}

fn has_brand(bytes: &[u8], brands: &[&[u8; 4]]) -> bool {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let size = (be32(bytes, 0) as usize).clamp(16, bytes.len());
    let major = &bytes[8..12];
    brands.iter().any(|b| major == *b) || bytes[16..size].as_chunks::<4>().0.iter().any(|c| brands.contains(&c))
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn err(msg: &str) -> CodecError {
    CodecError::new(msg)
}

/// A bounds-checked big-endian reader.
struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| err("avif: truncated box"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(be16(self.take(2)?, 0))
    }
    fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(be32(self.take(4)?, 0))
    }
    /// An unsigned integer of `n` bytes (0, 4 or 8 in `iloc`, any width up to 8 here).
    fn uint(&mut self, n: usize) -> Result<u64, CodecError> {
        Ok(self.take(n)?.iter().fold(0u64, |a, &x| (a << 8) | x as u64))
    }
    fn full(&mut self) -> Result<(u8, u32), CodecError> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00FF_FFFF))
    }
    fn rest(&self) -> &'a [u8] {
        &self.b[self.p..]
    }
    fn cstr(&mut self) -> Result<&'a [u8], CodecError> {
        let rest = self.rest();
        let n = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
        let s = self.take(n)?;
        if self.p < self.b.len() {
            self.p += 1;
        }
        Ok(s)
    }
}

/// Child boxes of a container: (type, payload).
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= data.len() {
        let size32 = be32(data, p) as u64;
        let ty = [data[p + 4], data[p + 5], data[p + 6], data[p + 7]];
        let (header, size) = match size32 {
            1 if p + 16 <= data.len() => {
                (16usize, u64::from_be_bytes(data[p + 8..p + 16].try_into().unwrap_or([0; 8])))
            }
            0 => (8, (data.len() - p) as u64),
            s => (8, s),
        };
        let Some(end) = usize::try_from(size).ok().and_then(|s| p.checked_add(s)) else { break };
        if size < header as u64 || end > data.len() {
            break;
        }
        out.push((ty, &data[p + header..end]));
        p = end;
    }
    out
}

fn child<'a>(data: &'a [u8], ty: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).into_iter().find(|(t, _)| t == ty).map(|(_, d)| d)
}

#[derive(Debug, Clone, Default)]
struct Extent {
    offset: u64,
    len: u64,
}

#[derive(Debug, Clone, Default)]
struct Item {
    ty: [u8; 4],
    idat: bool,
    base: u64,
    extents: Vec<Extent>,
    props: Vec<usize>,
}

#[derive(Debug, Clone)]
enum Prop {
    Av1c(Vec<u8>),
    Ispe(u32, u32),
    Irot(u8),
    Imir(u8),
    AuxAlpha,
    Nclx { primaries: u16, transfer: u16, matrix: u16, full: bool },
    Other,
}

struct Heif<'a> {
    file: &'a [u8],
    idat: &'a [u8],
    primary: u32,
    items: HashMap<u32, Item>,
    props: Vec<Prop>,
    /// iref: (type, from) -> [to...]
    refs: Vec<([u8; 4], u32, Vec<u32>)>,
}

fn parse_meta(file: &[u8]) -> Result<Heif<'_>, CodecError> {
    let top = boxes(file);
    let meta = top.iter().find(|(t, _)| t == b"meta").map(|(_, d)| *d).ok_or_else(|| err("avif: no meta box"))?;
    // `meta` is a FullBox.
    let meta = meta.get(4..).ok_or_else(|| err("avif: short meta"))?;
    let mut h = Heif { file, idat: &[], primary: 0, items: HashMap::new(), props: Vec::new(), refs: Vec::new() };
    for (ty, d) in boxes(meta) {
        let mut r = Rd::new(d);
        match &ty {
            b"pitm" => {
                let (v, _) = r.full()?;
                h.primary = if v == 0 { r.u16()? as u32 } else { r.u32()? };
            }
            b"idat" => h.idat = d,
            b"iinf" => {
                let (v, _) = r.full()?;
                let _count = if v == 0 { r.u16()? as u32 } else { r.u32()? };
                for (ety, e) in boxes(r.rest()) {
                    if &ety != b"infe" {
                        continue;
                    }
                    let mut r = Rd::new(e);
                    let (v, _) = r.full()?;
                    if v < 2 {
                        continue;
                    }
                    let id = if v == 2 { r.u16()? as u32 } else { r.u32()? };
                    let _protection = r.u16()?;
                    let t = r.take(4)?;
                    h.items.entry(id).or_default().ty = [t[0], t[1], t[2], t[3]];
                }
            }
            b"iloc" => {
                let (v, _) = r.full()?;
                let a = r.u8()?;
                let b = r.u8()?;
                let (off_size, len_size, base_size) = ((a >> 4) as usize, (a & 15) as usize, (b >> 4) as usize);
                let idx_size = if v == 1 || v == 2 { (b & 15) as usize } else { 0 };
                let count = if v < 2 { r.u16()? as u32 } else { r.u32()? };
                for _ in 0..count {
                    let id = if v < 2 { r.u16()? as u32 } else { r.u32()? };
                    let method = if v == 1 || v == 2 { r.u16()? & 15 } else { 0 };
                    let _dref = r.u16()?;
                    let base = r.uint(base_size)?;
                    let n = r.u16()?;
                    let mut extents = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        if idx_size > 0 {
                            r.uint(idx_size)?;
                        }
                        let offset = r.uint(off_size)?;
                        let len = r.uint(len_size)?;
                        extents.push(Extent { offset, len });
                    }
                    let it = h.items.entry(id).or_default();
                    it.idat = method == 1;
                    it.base = base;
                    it.extents = extents;
                }
            }
            b"iprp" => {
                for (pty, pd) in boxes(d) {
                    match &pty {
                        b"ipco" => {
                            for (t, pd) in boxes(pd) {
                                h.props.push(parse_prop(&t, pd));
                            }
                        }
                        b"ipma" => {
                            let mut r = Rd::new(pd);
                            let (v, flags) = r.full()?;
                            let n = r.u32()?;
                            for _ in 0..n {
                                let id = if v < 1 { r.u16()? as u32 } else { r.u32()? };
                                let k = r.u8()?;
                                for _ in 0..k {
                                    let idx = if flags & 1 != 0 { (r.u16()? & 0x7FFF) as usize } else { (r.u8()? & 0x7F) as usize };
                                    if idx > 0 {
                                        h.items.entry(id).or_default().props.push(idx - 1);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            b"iref" => {
                let (v, _) = r.full()?;
                for (rty, rd) in boxes(r.rest()) {
                    let mut r = Rd::new(rd);
                    let from = if v == 0 { r.u16()? as u32 } else { r.u32()? };
                    let n = r.u16()?;
                    let mut to = Vec::with_capacity(n as usize);
                    for _ in 0..n {
                        to.push(if v == 0 { r.u16()? as u32 } else { r.u32()? });
                    }
                    h.refs.push((rty, from, to));
                }
            }
            _ => {}
        }
    }
    Ok(h)
}

fn parse_prop(ty: &[u8; 4], d: &[u8]) -> Prop {
    let mut r = Rd::new(d);
    match ty {
        b"av1C" => Prop::Av1c(d.get(4..).unwrap_or(&[]).to_vec()),
        b"ispe" => (|| Some(Prop::Ispe(be32(d.get(4..12)?, 0), be32(d.get(8..12)?, 0))))().unwrap_or(Prop::Other),
        b"irot" => Prop::Irot(d.first().map_or(0, |a| a & 3)),
        b"imir" => Prop::Imir(d.first().map_or(0, |a| a & 1)),
        b"auxC" => {
            let _ = r.full();
            match r.cstr() {
                Ok(urn) if urn == b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha" || urn == b"urn:mpeg:hevc:2015:auxid:1" => {
                    Prop::AuxAlpha
                }
                _ => Prop::Other,
            }
        }
        b"colr" if d.len() >= 11 && &d[0..4] == b"nclx" => {
            // colour_primaries, transfer_characteristics, matrix_coefficients, full_range.
            Prop::Nclx { primaries: be16(d, 4), transfer: be16(d, 6), matrix: be16(d, 8), full: d[10] & 0x80 != 0 }
        }
        _ => Prop::Other,
    }
}

impl<'a> Heif<'a> {
    fn data(&self, id: u32) -> Result<Vec<u8>, CodecError> {
        let it = self.items.get(&id).ok_or_else(|| err("avif: missing item"))?;
        let src = if it.idat { self.idat } else { self.file };
        let mut out = Vec::new();
        for e in &it.extents {
            let start = usize::try_from(it.base + e.offset).map_err(|_| err("avif: bad offset"))?;
            let end = if e.len == 0 {
                src.len()
            } else {
                start.checked_add(usize::try_from(e.len).map_err(|_| err("avif: bad length"))?).ok_or_else(|| err("avif: bad length"))?
            };
            out.extend_from_slice(src.get(start..end).ok_or_else(|| err("avif: extent out of range"))?);
        }
        Ok(out)
    }

    fn props(&self, id: u32) -> impl Iterator<Item = &Prop> {
        self.items.get(&id).into_iter().flat_map(|it| it.props.iter().filter_map(|&i| self.props.get(i)))
    }

    fn refs_from(&self, ty: &[u8; 4], from: u32) -> Vec<u32> {
        self.refs.iter().filter(|(t, f, _)| t == ty && *f == from).flat_map(|(_, _, to)| to.iter().copied()).collect()
    }

    /// The auxiliary alpha item of `id`: an item with an `auxl` reference to it and an
    /// alpha `auxC` property.
    fn alpha_for(&self, id: u32) -> Option<u32> {
        self.refs
            .iter()
            .filter(|(t, _, to)| t == b"auxl" && to.contains(&id))
            .map(|(_, from, _)| *from)
            .find(|&a| self.props(a).any(|p| matches!(p, Prop::AuxAlpha)))
    }

    fn premultiplied(&self, alpha: u32, color: u32) -> bool {
        self.refs.iter().any(|(t, f, to)| t == b"prem" && *f == color && to.contains(&alpha))
    }
}

/// One decoded plane set, converted to 8-bit RGB(A) or a single channel.
struct Plane {
    w: u32,
    h: u32,
    /// RGB triples, or single values for an alpha item.
    px: Vec<u8>,
}

/// Decodes one AV1 image item (with its av1C config OBUs) to RGB, or to a single
/// channel when `alpha` is set (the luma of the auxiliary item).
fn decode_av01(h: &Heif, id: u32, alpha: bool, max_pixels: usize) -> Result<Plane, CodecError> {
    let mut data = Vec::new();
    let mut nclx = None;
    let mut pixels_hint = 0usize;
    for p in h.props(id) {
        match p {
            Prop::Av1c(cfg) => data.extend_from_slice(cfg),
            Prop::Nclx { primaries, transfer, matrix, full } => {
                nclx = Some((*primaries, *transfer, *matrix, *full));
            }
            Prop::Ispe(w, hh) => {
                let px = (*w as usize).saturating_mul(*hh as usize);
                if px > max_pixels {
                    return Err(err("avif: image too large"));
                }
                pixels_hint = px;
            }
            _ => {}
        }
    }
    data.extend_from_slice(&h.data(id)?);
    // Big AV1 stills decode across several cores (tile and row threading inside
    // rav1d); small ones stay single-threaded so the common case pays no pool cost.
    let threads = if pixels_hint > 512 * 512 { 4 } else { 1 };
    let pic = av1_decode(data, threads)?;
    let (w, hh) = (pic.width(), pic.height());
    if w == 0 || hh == 0 || (w as usize).saturating_mul(hh as usize) > max_pixels {
        return Err(err("avif: bad image size"));
    }
    let hbd = pic.bit_depth() > 8;
    let bits = pic.bits_per_component().map_or(8, |b| b.0) as u32;
    let maxv = ((1u32 << bits) - 1) as f32;
    let layout = pic.pixel_layout() as u8; // 0 I400, 1 I420, 2 I422, 3 I444
    let (ssx, ssy) = match layout {
        1 => (1, 1),
        2 => (1, 0),
        _ => (0, 0),
    };
    let (primaries, transfer, matrix, full) = nclx.unwrap_or((
        1,
        2,
        pic.matrix_coefficients() as u16,
        matches!(pic.color_range(), rav1d::pixel::YUVRange::Full),
    ));
    let ys = pic.stride(PlanarImageComponent::Y) as usize;
    let cs = pic.stride(PlanarImageComponent::U) as usize;
    let yp = pic.plane(PlanarImageComponent::Y);
    let sample = |plane: &[u8], stride: usize, x: usize, y: usize| -> f32 {
        if hbd {
            let o = y * stride + x * 2;
            plane.get(o..o + 2).map_or(0.0, |s| u16::from_le_bytes([s[0], s[1]]) as f32)
        } else {
            plane.get(y * stride + x).copied().unwrap_or(0) as f32
        }
    };
    let scale = (1u32 << (bits - 8)) as f32;
    let norm_y = |v: f32| if full { v / maxv } else { (v - 16.0 * scale) / (219.0 * scale) };
    let norm_c = |v: f32| if full { (v - (maxv + 1.0) / 2.0) / maxv } else { (v - 128.0 * scale) / (224.0 * scale) };
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let (w_us, h_us) = (w as usize, hh as usize);
    if alpha {
        let mut px = Vec::with_capacity(w_us * h_us);
        for y in 0..h_us {
            for x in 0..w_us {
                px.push(to8(norm_y(sample(yp, ys, x, y))));
            }
        }
        return Ok(Plane { w, h: hh, px });
    }
    let (kr, kb) = match matrix {
        1 => (0.2126, 0.0722),
        4 => (0.30, 0.11),
        7 => (0.212, 0.087),
        9 | 10 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    };
    let kg = 1.0 - kr - kb;
    let (up, vp) = (pic.plane(PlanarImageComponent::U), pic.plane(PlanarImageComponent::V));
    // Chroma is upsampled bilinearly with centred sample positions (as libavif does).
    let (cw, chh) = ((w_us + ssx) >> ssx, (h_us + ssy) >> ssy);
    // The usual web AVIF (8-bit, SDR, a YCbCr matrix) goes through an integer path with
    // the same centred bilinear chroma upsampling; results match the float path below
    // within one level per channel.
    if !hbd && layout != 0 && transfer != 16 && transfer != 18 && !matches!(matrix, 0 | 8) {
        let coeffs = Yuv8Coeffs::new(kr, kb, full);
        let planes = Yuv8Planes { y: yp, ys, u: up, v: vp, cs, cw, ch: chh };
        if let Some(px) = yuv8_to_rgb(&planes, w_us, h_us, ssx, ssy, &coeffs) {
            return Ok(Plane { w, h: hh, px });
        }
    }
    // 8-bit SDR 4:4:4 stored as RGB (identity matrix: the planes are G, B, R): each
    // output channel depends on one sample, so two 256-entry tables made with the float
    // formulas below give exactly the float path's result.
    if !hbd && layout == 3 && matrix == 0 && transfer != 16 && transfer != 18 {
        let lut_y: [u8; 256] = std::array::from_fn(|v| to8(norm_y(v as f32)));
        let lut_c: [u8; 256] = std::array::from_fn(|v| to8(norm_c(v as f32) + 0.5));
        if let Some(px) = identity8_to_rgb(yp, ys, up, vp, cs, w_us, h_us, &lut_y, &lut_c) {
            return Ok(Plane { w, h: hh, px });
        }
    }
    let chroma = |plane: &[u8], x: usize, y: usize| -> f32 {
        if ssx == 0 && ssy == 0 {
            return sample(plane, cs, x, y);
        }
        let fx = if ssx == 1 { (x as f32 - 0.5) * 0.5 } else { x as f32 };
        let fy = if ssy == 1 { (y as f32 - 0.5) * 0.5 } else { y as f32 };
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let cl = |v: f32, n: usize| (v.max(0.0) as usize).min(n - 1);
        let (xa, xb) = (cl(x0, cw), cl(x0 + 1.0, cw));
        let (ya, yb) = (cl(y0, chh), cl(y0 + 1.0, chh));
        let top = sample(plane, cs, xa, ya) * (1.0 - tx) + sample(plane, cs, xb, ya) * tx;
        let bot = sample(plane, cs, xa, yb) * (1.0 - tx) + sample(plane, cs, xb, yb) * tx;
        top * (1.0 - ty) + bot * ty
    };
    let mut px = Vec::with_capacity(w_us * h_us * 3);
    // HDR stills (PQ / HLG transfer, usually BT.2020 primaries) are tone-mapped to the
    // SDR canvas the engine paints on: EOTF to linear, a Reinhard curve on relative
    // luminance (1000-nit reference, hue preserved), BT.2020->BT.709, sRGB encode.
    #[derive(Clone, Copy, PartialEq)]
    enum Hdr {
        None,
        Pq,
        Hlg,
    }
    let hdr = match transfer {
        16 => Hdr::Pq,
        18 => Hdr::Hlg,
        _ => Hdr::None,
    };
    let bt2020 = primaries == 9 || matrix == 9 || matrix == 10;
    const PQ_M1: f32 = 2610.0 / 16384.0;
    const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
    const PQ_C1: f32 = 3424.0 / 4096.0;
    const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
    const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;
    // ST 2084 EOTF: signal in [0,1] -> linear in [0,1] at 10,000 nits, then /1000 to the
    // 1000-nit mastering range the Reinhard knee below expects.
    let pq_to_linear = |v: f32| -> f32 {
        let x = v.max(0.0).powf(1.0 / PQ_M2);
        ((x - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * x)).powf(1.0 / PQ_M1) * 10.0
    };
    // ARIB STD-B67 inverse OETF, then an OOTF-ish gamma; also ~1000-nit normalised.
    let hlg_to_linear = |v: f32| -> f32 {
        let a = 0.17883277;
        let e = v.max(0.0);
        let s = if e <= 0.5 { e * e / (3.0 * a) } else { (e.exp() - (1.0 - a / 2.0).ln() * a - 1.0 + a) / a };
        (s.clamp(0.0, 1.0) * 3.0).powf(1.05)
    };
    // Extended Reinhard with the white point at 10 (1000 nits over a 100-nit target).
    let tone = |l: f32| -> f32 {
        let l = l.max(0.0);
        l * (1.0 + l / 100.0) / (1.0 + l)
    };
    let srgb_encode = |v: f32| -> f32 {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.0031308 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
    };
    let finish_rgb = |r: f32, g: f32, b: f32, hdr: Hdr| -> [u8; 3] {
        if hdr == Hdr::None {
            return [to8(r), to8(g), to8(b)];
        }
        let eotf = if hdr == Hdr::Pq { pq_to_linear } else { hlg_to_linear };
        let (mut lr, mut lg, mut lb) = (eotf(r), eotf(g), eotf(b));
        if bt2020 {
            // BT.2020 linear -> BT.709 linear.
            let (r2, g2, b2) = (
                1.6605 * lr - 0.5876 * lg - 0.0728 * lb,
                -0.1245 * lr + 1.1329 * lg - 0.0083 * lb,
                -0.0182 * lr - 0.1006 * lg + 1.1187 * lb,
            );
            (lr, lg, lb) = (r2.max(0.0), g2.max(0.0), b2.max(0.0));
        }
        let luma = 0.2627 * lr + 0.6780 * lg + 0.0593 * lb;
        if luma > 0.0 {
            let k = tone(luma) / luma;
            (lr, lg, lb) = (lr * k, lg * k, lb * k);
        }
        [(srgb_encode(lr) * 255.0 + 0.5) as u8, (srgb_encode(lg) * 255.0 + 0.5) as u8, (srgb_encode(lb) * 255.0 + 0.5) as u8]
    };
    for y in 0..h_us {
        for x in 0..w_us {
            let yy = norm_y(sample(yp, ys, x, y));
            if layout == 0 {
                let g = to8(yy);
                px.extend_from_slice(&[g, g, g]);
                continue;
            }
            let u = norm_c(chroma(up, x, y));
            let v = norm_c(chroma(vp, x, y));
            let (r, g, b) = match matrix {
                // Identity: the planes are G, B, R.
                0 => (v + 0.5, yy, u + 0.5),
                // YCgCo
                8 => {
                    let t = yy - u;
                    (t + v, yy + u, t - v)
                }
                _ => {
                    let r = yy + 2.0 * (1.0 - kr) * v;
                    let b = yy + 2.0 * (1.0 - kb) * u;
                    (r, (yy - kr * r - kb * b) / kg, b)
                }
            };
            let rgb = finish_rgb(r, g, b, hdr);
            px.extend_from_slice(&rgb);
        }
    }
    Ok(Plane { w, h: hh, px })
}

/// RGB from 8-bit 4:4:4 G/B/R planes through per-plane tables; None if a plane is short
/// (the checked float path then handles it).
#[allow(clippy::too_many_arguments)]
fn identity8_to_rgb(g: &[u8], gs: usize, b: &[u8], r: &[u8], cs: usize, w: usize, h: usize, lut_y: &[u8; 256], lut_c: &[u8; 256]) -> Option<Vec<u8>> {
    let mut px = vec![0u8; w * h * 3];
    for (y, row) in px.chunks_exact_mut(w * 3).enumerate() {
        let gr = g.get(y * gs..y * gs + w)?;
        let br = b.get(y * cs..y * cs + w)?;
        let rr = r.get(y * cs..y * cs + w)?;
        for (((o, &gv), &bv), &rv) in row.as_chunks_mut::<3>().0.iter_mut().zip(gr).zip(br).zip(rr) {
            *o = [lut_c[usize::from(rv)], lut_y[usize::from(gv)], lut_c[usize::from(bv)]];
        }
    }
    Some(px)
}

/// 8-bit planes of one decoded picture (chroma `cw` x `ch` with stride `cs`).
struct Yuv8Planes<'a> {
    y: &'a [u8],
    ys: usize,
    u: &'a [u8],
    v: &'a [u8],
    cs: usize,
    cw: usize,
    ch: usize,
}

/// YCbCr to RGB as 16.16 fixed point, scaled so a luma sample and a chroma sum with
/// weight 16 (the bilinear taps) give 8-bit output after `>> 16`, rounding included.
struct Yuv8Coeffs {
    ky: i32,
    oy: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Yuv8Coeffs {
    fn new(kr: f32, kb: f32, full: bool) -> Self {
        let (kr, kb) = (f64::from(kr), f64::from(kb));
        let kg = 1.0 - kr - kb;
        // Luma and chroma to the 0..255 scale: full range as is, limited range from 16..235
        // and 16..240 (chroma centred on 128).
        let (sy, oy, sc) = if full { (1.0, 0.0, 1.0) } else { (255.0 / 219.0, -16.0 * 255.0 / 219.0, 255.0 / 224.0) };
        let one = 65536.0;
        // Chroma arrives as a sum with weight 16, centred on 128 * 16.
        let c = sc / 16.0 * one;
        let fx = |v: f64| v.round() as i32;
        Self {
            ky: fx(sy * one),
            oy: fx((oy + 0.5) * one),
            rv: fx(2.0 * (1.0 - kr) * c),
            gu: fx(2.0 * kb * (1.0 - kb) / kg * c),
            gv: fx(2.0 * kr * (1.0 - kr) / kg * c),
            bu: fx(2.0 * (1.0 - kb) * c),
        }
    }
}

/// One output position's chroma taps: two source indices and the weight (in sixteenths)
/// of the second, for centred bilinear upsampling like the float path's.
fn chroma_taps(n_out: usize, n_in: usize, sub: usize) -> Vec<(usize, usize, i32)> {
    (0..n_out)
        .map(|i| {
            if sub == 0 {
                return (i.min(n_in - 1), i.min(n_in - 1), 0);
            }
            // Sample position (i - 0.5) / 2 in chroma units, in quarters: 2i - 1.
            let q = 2 * i as isize - 1;
            let i0 = q.div_euclid(4);
            let frac = q.rem_euclid(4) as i32; // quarters past i0
            let clamp = |v: isize| v.clamp(0, n_in as isize - 1) as usize;
            (clamp(i0), clamp(i0 + 1), frac * 4)
        })
        .collect()
}

/// 8-bit YCbCr (4:2:0, 4:2:2 or 4:4:4) to packed RGB. `None` when a plane is shorter
/// than its stride and size say, so the caller's checked path handles it.
fn yuv8_to_rgb(p: &Yuv8Planes, w: usize, h: usize, ssx: usize, ssy: usize, k: &Yuv8Coeffs) -> Option<Vec<u8>> {
    if p.cw == 0 || p.ch == 0 {
        return None;
    }
    let y_need = (h - 1).checked_mul(p.ys)?.checked_add(w)?;
    let c_need = (p.ch - 1).checked_mul(p.cs)?.checked_add(p.cw)?;
    if p.y.len() < y_need || p.u.len() < c_need || p.v.len() < c_need {
        return None;
    }
    let xt = chroma_taps(w, p.cw, ssx);
    let yt = chroma_taps(h, p.ch, ssy);
    let mut out = vec![0u8; w * h * 3];
    let mut row_u = vec![0i32; p.cw];
    let mut row_v = vec![0i32; p.cw];
    let clamp8 = |v: i32| (v >> 16).clamp(0, 255) as u8;
    for (y, (out_row, &(ya, yb, wy))) in out.chunks_exact_mut(w * 3).zip(yt.iter()).enumerate() {
        // Vertical pass into one row (weight 16 on each entry), then the horizontal taps.
        let (ua, ub) = (&p.u[ya * p.cs..ya * p.cs + p.cw], &p.u[yb * p.cs..yb * p.cs + p.cw]);
        let (va, vb) = (&p.v[ya * p.cs..ya * p.cs + p.cw], &p.v[yb * p.cs..yb * p.cs + p.cw]);
        for i in 0..p.cw {
            row_u[i] = i32::from(ua[i]) * (16 - wy) + i32::from(ub[i]) * wy;
            row_v[i] = i32::from(va[i]) * (16 - wy) + i32::from(vb[i]) * wy;
        }
        let luma = &p.y[y * p.ys..y * p.ys + w];
        for ((px, &yv), &(xa, xb, wx)) in out_row.as_chunks_mut::<3>().0.iter_mut().zip(luma.iter()).zip(xt.iter()) {
            // Both passes weigh by sixteenths: the sum carries 256, back to 16 here.
            let u = ((row_u[xa] * (16 - wx) + row_u[xb] * wx + 8) >> 4) - 128 * 16;
            let v = ((row_v[xa] * (16 - wx) + row_v[xb] * wx + 8) >> 4) - 128 * 16;
            let yy = i32::from(yv) * k.ky + k.oy;
            px[0] = clamp8(yy + v * k.rv);
            px[1] = clamp8(yy - u * k.gu - v * k.gv);
            px[2] = clamp8(yy + u * k.bu);
        }
    }
    Some(out)
}

fn av1_decode(data: Vec<u8>, threads: u32) -> Result<rav1d::Picture, CodecError> {
    let mut s = Settings::new();
    s.set_n_threads(threads);
    s.set_max_frame_delay(1);
    let mut dec = Decoder::with_settings(&s).map_err(|e| err(&format!("av1: {e}")))?;
    let mut pending = match dec.send_data(data.into_boxed_slice(), None, None, None) {
        Ok(()) => false,
        Err(Rav1dError::TryAgain) => true,
        Err(e) => return Err(err(&format!("av1: {e}"))),
    };
    for _ in 0..64 {
        match dec.get_picture() {
            Ok(p) => return Ok(p),
            Err(Rav1dError::TryAgain) => {
                if pending {
                    pending = match dec.send_pending_data() {
                        Ok(()) => false,
                        Err(Rav1dError::TryAgain) => true,
                        Err(e) => return Err(err(&format!("av1: {e}"))),
                    };
                } else {
                    break;
                }
            }
            Err(e) => return Err(err(&format!("av1: {e}"))),
        }
    }
    Err(err("av1: no picture"))
}

/// Decodes an item that is either an AV1 image or a `grid` of AV1 tiles.
fn decode_item(h: &Heif, id: u32, alpha: bool, max_pixels: usize) -> Result<Plane, CodecError> {
    let ty = h.items.get(&id).map(|i| i.ty).ok_or_else(|| err("avif: missing item"))?;
    match &ty {
        b"av01" => decode_av01(h, id, alpha, max_pixels),
        b"grid" => {
            let d = h.data(id)?;
            let mut r = Rd::new(&d);
            let _version = r.u8()?;
            let flags = r.u8()?;
            let rows = r.u8()? as u32 + 1;
            let cols = r.u8()? as u32 + 1;
            let (ow, oh) = if flags & 1 != 0 { (r.u32()?, r.u32()?) } else { (r.u16()? as u32, r.u16()? as u32) };
            if ow == 0 || oh == 0 || (ow as usize).saturating_mul(oh as usize) > max_pixels {
                return Err(err("avif: bad grid size"));
            }
            let tiles = h.refs_from(b"dimg", id);
            if tiles.len() < (rows * cols) as usize {
                return Err(err("avif: grid is missing tiles"));
            }
            let ch = if alpha { 1 } else { 3 };
            let mut out = vec![0u8; ow as usize * oh as usize * ch];
            for (i, &tid) in tiles.iter().take((rows * cols) as usize).enumerate() {
                let t = decode_av01(h, tid, alpha, max_pixels)?;
                let (tx, ty) = ((i as u32 % cols) * t.w, (i as u32 / cols) * t.h);
                for y in 0..t.h {
                    let oy = ty + y;
                    if oy >= oh {
                        break;
                    }
                    let n = t.w.min(ow.saturating_sub(tx)) as usize * ch;
                    if n == 0 {
                        continue;
                    }
                    let so = (y * t.w) as usize * ch;
                    let doff = (oy as usize * ow as usize + tx as usize) * ch;
                    out[doff..doff + n].copy_from_slice(&t.px[so..so + n]);
                }
            }
            Ok(Plane { w: ow, h: oh, px: out })
        }
        _ => Err(err("avif: unsupported item type")),
    }
}

/// Decodes an AVIF still image (or the primary image of an animated one).
pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let h = match parse_meta(bytes) {
        Ok(h) if h.items.contains_key(&h.primary) => h,
        _ => return decode_first_track_frame(bytes, max_pixels),
    };
    let color = decode_item(&h, h.primary, false, max_pixels)?;
    let (w, hh) = (color.w, color.h);
    let mut img = Rgba8Image { width: w, height: hh, pixels: Vec::with_capacity(w as usize * hh as usize * 4) };
    for c in color.px.as_chunks::<3>().0 {
        img.pixels.extend_from_slice(&[c[0], c[1], c[2], 255]);
    }
    if let Some(aid) = h.alpha_for(h.primary)
        && let Ok(a) = decode_item(&h, aid, true, max_pixels)
        && a.w == w
        && a.h == hh
    {
        let prem = h.premultiplied(aid, h.primary);
        for (p, &al) in img.pixels.as_chunks_mut::<4>().0.iter_mut().zip(a.px.iter()) {
            p[3] = al;
            if prem && al > 0 && al < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + al as u32 / 2) / al as u32).min(255) as u8;
                }
            }
        }
    }
    for p in h.props(h.primary).cloned().collect::<Vec<_>>() {
        match p {
            Prop::Irot(r) => {
                for _ in 0..r {
                    img = rotate_ccw(&img);
                }
            }
            Prop::Imir(axis) => mirror(&mut img, axis),
            _ => {}
        }
    }
    Ok(img)
}

/// `avis` without a primary item: decode the first sample of the first video track.
fn decode_first_track_frame(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    let top = boxes(bytes);
    let moov = top.iter().find(|(t, _)| t == b"moov").map(|(_, d)| *d).ok_or_else(|| err("avif: no image"))?;
    for (t, trak) in boxes(moov) {
        if &t != b"trak" {
            continue;
        }
        let Some(stbl) = child(trak, b"mdia").and_then(|m| child(m, b"minf")).and_then(|m| child(m, b"stbl")) else {
            continue;
        };
        let Some(stsd) = child(stbl, b"stsd") else { continue };
        let entries = boxes(stsd.get(8..).unwrap_or(&[]));
        let Some((_, av01)) = entries.iter().find(|(t, _)| t == b"av01") else { continue };
        // VisualSampleEntry is 78 bytes before its child boxes.
        let cfg = child(av01.get(78..).unwrap_or(&[]), b"av1C").and_then(|c| c.get(4..)).unwrap_or(&[]).to_vec();
        let first_size = child(stbl, b"stsz").and_then(|s| {
            let fixed = be32(s.get(4..8)?, 0);
            if fixed != 0 { Some(fixed) } else { s.get(12..16).map(|b| be32(b, 0)) }
        });
        let first_off = child(stbl, b"stco")
            .and_then(|s| s.get(8..12).map(|b| be32(b, 0) as u64))
            .or_else(|| child(stbl, b"co64").and_then(|s| s.get(8..16).map(|b| u64::from_be_bytes(b.try_into().unwrap_or([0; 8])))));
        let (Some(size), Some(off)) = (first_size, first_off) else { continue };
        let start = off as usize;
        let sample = bytes.get(start..start.saturating_add(size as usize)).ok_or_else(|| err("avif: sample out of range"))?;
        let mut data = cfg;
        data.extend_from_slice(sample);
        let mut item = Item { ty: *b"av01", ..Default::default() };
        item.extents.push(Extent { offset: 0, len: data.len() as u64 });
        let mut h2 = Heif { file: &data, idat: &[], primary: 1, items: HashMap::new(), props: Vec::new(), refs: Vec::new() };
        h2.items.insert(1, item);
        let color = decode_av01(&h2, 1, false, max_pixels)?;
        let mut img = Rgba8Image { width: color.w, height: color.h, pixels: Vec::with_capacity(color.px.len() / 3 * 4) };
        for c in color.px.as_chunks::<3>().0 {
            img.pixels.extend_from_slice(&[c[0], c[1], c[2], 255]);
        }
        return Ok(img);
    }
    Err(err("avif: no image item or AV1 track"))
}

fn rotate_ccw(img: &Rgba8Image) -> Rgba8Image {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            // (x, y) -> (y, w-1-x) in an h-wide image.
            let (nx, ny) = (y, w - 1 - x);
            let s = (y * w + x) * 4;
            let d = (ny * h + nx) * 4;
            out[d..d + 4].copy_from_slice(&img.pixels[s..s + 4]);
        }
    }
    Rgba8Image { width: h as u32, height: w as u32, pixels: out }
}

fn mirror(img: &mut Rgba8Image, axis: u8) {
    let (w, h) = (img.width as usize, img.height as usize);
    if axis == 0 {
        // Vertical axis: left and right swap.
        for row in img.pixels.chunks_exact_mut(w * 4) {
            for x in 0..w / 2 {
                for c in 0..4 {
                    row.swap(x * 4 + c, (w - 1 - x) * 4 + c);
                }
            }
        }
    } else {
        for y in 0..h / 2 {
            let (a, b) = img.pixels.split_at_mut((h - 1 - y) * w * 4);
            a[y * w * 4..(y + 1) * w * 4].swap_with_slice(&mut b[..w * 4]);
        }
    }
}

#[cfg(test)]
mod yuv8_tests {
    use super::*;

    /// The float path's tap and weight for output `i`, as `decode_av01` computes them.
    fn float_tap(i: usize, n_in: usize, sub: usize) -> (usize, usize, f32) {
        if sub == 0 {
            return (i.min(n_in - 1), i.min(n_in - 1), 0.0);
        }
        let f = (i as f32 - 0.5) * 0.5;
        let x0 = f.floor();
        let cl = |v: f32| (v.max(0.0) as usize).min(n_in - 1);
        (cl(x0), cl(x0 + 1.0), f - x0)
    }

    #[test]
    fn chroma_taps_match_the_float_path() {
        for n_out in 1..40 {
            for sub in [0, 1] {
                let n_in = (n_out + sub) >> sub;
                for (i, &(a, b, w)) in chroma_taps(n_out, n_in, sub).iter().enumerate() {
                    let (fa, fb, fw) = float_tap(i, n_in, sub);
                    assert_eq!((a, b), (fa, fb), "n_out {n_out} sub {sub} i {i}");
                    assert_eq!(w as f32 / 16.0, fw, "n_out {n_out} sub {sub} i {i}");
                }
            }
        }
    }

    /// Every 8-bit (Y, Cb, Cr) in 4:4:4 against the float formula, for the usual matrices
    /// and both ranges: at most one level apart.
    #[test]
    fn integer_conversion_is_within_one_level_of_float() {
        for (kr, kb) in [(0.2126f32, 0.0722f32), (0.299, 0.114), (0.2627, 0.0593)] {
            for full in [false, true] {
                let k = Yuv8Coeffs::new(kr, kb, full);
                let kg = 1.0 - kr - kb;
                let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                for y in (0..=255u8).step_by(3) {
                    for u in (0..=255u8).step_by(5) {
                        for v in (0..=255u8).step_by(5) {
                            let planes = Yuv8Planes { y: &[y], ys: 1, u: &[u], v: &[v], cs: 1, cw: 1, ch: 1 };
                            let got = yuv8_to_rgb(&planes, 1, 1, 0, 0, &k).unwrap();
                            let (yf, uf, vf) = (f32::from(y), f32::from(u), f32::from(v));
                            let yy = if full { yf / 255.0 } else { (yf - 16.0) / 219.0 };
                            let (uu, vv) = if full {
                                ((uf - 128.0) / 255.0, (vf - 128.0) / 255.0)
                            } else {
                                ((uf - 128.0) / 224.0, (vf - 128.0) / 224.0)
                            };
                            let r = yy + 2.0 * (1.0 - kr) * vv;
                            let b = yy + 2.0 * (1.0 - kb) * uu;
                            let g = (yy - kr * r - kb * b) / kg;
                            let want = [to8(r), to8(g), to8(b)];
                            for c in 0..3 {
                                assert!(got[c].abs_diff(want[c]) <= 1, "{y} {u} {v} full {full}: {got:?} vs {want:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn short_planes_fall_back_to_the_checked_path() {
        let k = Yuv8Coeffs::new(0.299, 0.114, false);
        let planes = Yuv8Planes { y: &[0; 3], ys: 2, u: &[0; 1], v: &[0; 1], cs: 1, cw: 1, ch: 1 };
        assert!(yuv8_to_rgb(&planes, 2, 2, 1, 1, &k).is_none());
    }
}
