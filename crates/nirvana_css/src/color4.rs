//! W3C CSS Color Module Level 4 & 5: OKLab, OKLCH, CIE Lab/LCH, HWB, Display-P3,
//! perceptual `color-mix(in <space>, ...)`, hue interpolation & CSS Color 4 gamut mapping.
#![forbid(unsafe_code)]

/// RGBA color in sRGB `[0.0, 1.0]` floating point (supports wide gamut intermediate values).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbaF32 {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaF32 {
    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: a as f32 / 255.0,
        }
    }

    pub fn to_u8(self) -> [u8; 4] {
        [
            (self.r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (self.g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (self.b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
            (self.a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        ]
    }
}

/// CSS Color 4 interpolation color spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    SrgbLinear,
    Oklab,
    Oklch,
    Lab,
    Lch,
    Hsl,
    Hwb,
    DisplayP3,
}

/// CSS Color 4 polar hue interpolation method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HueInterpolation {
    #[default]
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

// ---- Transfer Functions ----

#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    let sign = c.signum();
    let abs = c.abs();
    if abs <= 0.04045 {
        c / 12.92
    } else {
        sign * ((abs + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let sign = c.signum();
    let abs = c.abs();
    if abs <= 0.0031308 {
        c * 12.92
    } else {
        sign * (1.055 * abs.powf(1.0 / 2.4) - 0.055)
    }
}

// ---- OKLab / OKLCH (Björn Ottosson exact matrices, CSS Color 4 §10.2) ----

pub fn srgb_to_oklab(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let lr = srgb_to_linear(r);
    let lg = srgb_to_linear(g);
    let lb = srgb_to_linear(b);

    let l = (0.41222146 * lr + 0.53633255 * lg + 0.051445995 * lb).cbrt();
    let m = (0.2119035 * lr + 0.6806995 * lg + 0.10739696 * lb).cbrt();
    let s = (0.08830246 * lr + 0.28171885 * lg + 0.6299787 * lb).cbrt();

    let ok_l = 0.21045426 * l + 0.7936178 * m - 0.004072047 * s;
    let ok_a = 1.9779985 * l - 2.4285922 * m + 0.4505937 * s;
    let ok_b = 0.025904037 * l + 0.78277177 * m - 0.80867577 * s;
    (ok_l, ok_a, ok_b)
}

pub fn oklab_to_linear_srgb(ok_l: f32, ok_a: f32, ok_b: f32) -> (f32, f32, f32) {
    let l_ = ok_l + 0.39633778 * ok_a + 0.21580376 * ok_b;
    let m_ = ok_l - 0.105561346 * ok_a - 0.06385417 * ok_b;
    let s_ = ok_l - 0.08948418 * ok_a - 1.2914855 * ok_b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    let r = 4.0767417 * l - 3.3077116 * m + 0.23096994 * s;
    let g = -1.268438 * l + 2.6097574 * m - 0.34131938 * s;
    let b = -0.0041960863 * l - 0.7034186 * m + 1.7076147 * s;
    (r, g, b)
}

/// Converts OKLab `(L, a, b)` to in-gamut sRGB using CSS Color 4 OKLCH binary-search chroma reduction.
pub fn oklab_to_srgb_gamut_mapped(ok_l: f32, ok_a: f32, ok_b: f32, alpha: f32) -> RgbaF32 {
    if ok_l >= 1.0 {
        return RgbaF32 { r: 1.0, g: 1.0, b: 1.0, a: alpha };
    }
    if ok_l <= 0.0 {
        return RgbaF32 { r: 0.0, g: 0.0, b: 0.0, a: alpha };
    }
    let in_gamut = |a: f32, b: f32| -> Option<(f32, f32, f32)> {
        let (lr, lg, lb) = oklab_to_linear_srgb(ok_l, a, b);
        let (r, g, b) = (linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb));
        if (-0.0005..=1.0005).contains(&r)
            && (-0.0005..=1.0005).contains(&g)
            && (-0.0005..=1.0005).contains(&b)
        {
            Some((r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)))
        } else {
            None
        }
    };
    if let Some((r, g, b)) = in_gamut(ok_a, ok_b) {
        return RgbaF32 { r, g, b, a: alpha };
    }
    // Binary search chroma scale factor in [0, 1] preserving exact perceptual lightness & hue!
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    let mut best = (linear_to_srgb(oklab_to_linear_srgb(ok_l, 0.0, 0.0).0).clamp(0.0, 1.0),
                    linear_to_srgb(oklab_to_linear_srgb(ok_l, 0.0, 0.0).1).clamp(0.0, 1.0),
                    linear_to_srgb(oklab_to_linear_srgb(ok_l, 0.0, 0.0).2).clamp(0.0, 1.0));
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        if let Some(rgb) = in_gamut(ok_a * mid, ok_b * mid) {
            best = rgb;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    RgbaF32 { r: best.0, g: best.1, b: best.2, a: alpha }
}

pub fn oklch_to_srgb(l: f32, c: f32, h_deg: f32, alpha: f32) -> RgbaF32 {
    let rad = h_deg.to_radians();
    oklab_to_srgb_gamut_mapped(l, c * rad.cos(), c * rad.sin(), alpha)
}

pub fn srgb_to_oklch(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (l, a, bk) = srgb_to_oklab(r, g, b);
    let c = (a * a + bk * bk).sqrt();
    let h = bk.atan2(a).to_degrees().rem_euclid(360.0);
    (l, c, h)
}

/// Converts CIE Lab (D50) to sRGB via XYZ-D50 -> Bradford -> XYZ-D65 -> Linear sRGB.
pub fn lab_to_srgb(l: f32, a: f32, b: f32, alpha: f32) -> RgbaF32 {
    let fy = (l + 16.0) / 116.0;
    let fx = a / 500.0 + fy;
    let fz = fy - b / 200.0;
    let eps = 216.0 / 24389.0;
    let kappa = 24389.0 / 27.0;

    let xr = if fx * fx * fx > eps { fx * fx * fx } else { (116.0 * fx - 16.0) / kappa };
    let yr = if l > kappa * eps { ((l + 16.0) / 116.0).powi(3) } else { l / kappa };
    let zr = if fz * fz * fz > eps { fz * fz * fz } else { (116.0 * fz - 16.0) / kappa };

    // D50 white point
    let x50 = xr * 0.96422;
    let y50 = yr;
    let z50 = zr * 0.82521;

    // D50 -> D65 Bradford chromatic adaptation
    let x65 = 0.9555766 * x50 - 0.0230393 * y50 + 0.0631636 * z50;
    let y65 = -0.0282895 * x50 + 1.0099416 * y50 + 0.0210077 * z50;
    let z65 = 0.0122982 * x50 - 0.0204830 * y50 + 1.3299098 * z50;

    let lr = 3.2404542 * x65 - 1.5371385 * y65 - 0.4985314 * z65;
    let lg = -0.969266 * x65 + 1.8760108 * y65 + 0.0415560 * z65;
    let lb = 0.0556434 * x65 - 0.2040259 * y65 + 1.0572252 * z65;
    RgbaF32 {
        r: linear_to_srgb(lr).clamp(0.0, 1.0),
        g: linear_to_srgb(lg).clamp(0.0, 1.0),
        b: linear_to_srgb(lb).clamp(0.0, 1.0),
        a: alpha,
    }
}

/// Converts Display-P3 `[0, 1]` to sRGB via linear Display-P3 -> linear sRGB matrix + gamut clamp.
pub fn display_p3_to_srgb(r: f32, g: f32, b: f32, alpha: f32) -> RgbaF32 {
    let pr = srgb_to_linear(r);
    let pg = srgb_to_linear(g);
    let pb = srgb_to_linear(b);

    let sr = 1.2249401 * pr - 0.2249402 * pg;
    let sg = -0.0420569 * pr + 1.0420571 * pg;
    let sb = -0.0196376 * pr - 0.0786361 * pg + 1.0982736 * pb;
    RgbaF32 {
        r: linear_to_srgb(sr).clamp(0.0, 1.0),
        g: linear_to_srgb(sg).clamp(0.0, 1.0),
        b: linear_to_srgb(sb).clamp(0.0, 1.0),
        a: alpha,
    }
}

/// Converts HWB (`h` in degrees, `w` & `b` in `[0, 1]`) to sRGB per CSS Color 4 §8.
pub fn hwb_to_srgb(h_deg: f32, w: f32, b: f32, alpha: f32) -> RgbaF32 {
    let sum = w + b;
    if sum >= 1.0 {
        let gray = w / sum;
        return RgbaF32 { r: gray, g: gray, b: gray, a: alpha };
    }
    let (r, g, bl) = hsl_to_srgb_raw(h_deg, 1.0, 0.5);
    let factor = 1.0 - w - b;
    RgbaF32 {
        r: r * factor + w,
        g: g * factor + w,
        b: bl * factor + w,
        a: alpha,
    }
}

fn hsl_to_srgb_raw(h_deg: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h_deg.rem_euclid(360.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c * 0.5;
    let (r1, g1, b1) = match h as i32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r1 + m, g1 + m, b1 + m)
}

/// Interpolates two angles in degrees using CSS Color 4 §12.4 hue interpolation modes.
pub fn interpolate_hue(h1: f32, h2: f32, t: f32, mode: HueInterpolation) -> f32 {
    let mut a = h1.rem_euclid(360.0);
    let mut b = h2.rem_euclid(360.0);
    match mode {
        HueInterpolation::Shorter => {
            let diff = b - a;
            if diff > 180.0 {
                a += 360.0;
            } else if diff < -180.0 {
                b += 360.0;
            }
        }
        HueInterpolation::Longer => {
            let diff = b - a;
            if diff > 0.0 && diff < 180.0 {
                a += 360.0;
            } else if diff > -180.0 && diff <= 0.0 {
                b += 360.0;
            }
        }
        HueInterpolation::Increasing => {
            if b < a {
                b += 360.0;
            }
        }
        HueInterpolation::Decreasing => {
            if a < b {
                a += 360.0;
            }
        }
    }
    (a + (b - a) * t).rem_euclid(360.0)
}

/// Evaluates CSS Color 5 `color-mix(in <space> [<hue-method>], <c1> <p1>, <c2> <p2>)`
/// with full premultiplied alpha interpolation & percentage normalization (§2.2).
pub fn color_mix(
    space: ColorSpace,
    hue_mode: HueInterpolation,
    c1: RgbaF32,
    p1: Option<f32>,
    c2: RgbaF32,
    p2: Option<f32>,
) -> RgbaF32 {
    let (mut w1, mut w2) = match (p1, p2) {
        (None, None) => (0.5, 0.5),
        (Some(a), None) => (a, 1.0 - a),
        (None, Some(b)) => (1.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = w1 + w2;
    if sum <= 0.0 {
        return RgbaF32 { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    }
    let alpha_mult = if sum < 1.0 { sum } else { 1.0 };
    w1 /= sum;
    w2 /= sum;

    let a_out = (c1.a * w1 + c2.a * w2) * alpha_mult;
    let premul = |x1: f32, x2: f32| {
        let denom = c1.a * w1 + c2.a * w2;
        if denom <= 1e-6 {
            0.0
        } else {
            (x1 * c1.a * w1 + x2 * c2.a * w2) / denom
        }
    };

    match space {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => RgbaF32 {
            r: premul(c1.r, c2.r),
            g: premul(c1.g, c2.g),
            b: premul(c1.b, c2.b),
            a: a_out,
        },
        ColorSpace::SrgbLinear => RgbaF32 {
            r: linear_to_srgb(premul(srgb_to_linear(c1.r), srgb_to_linear(c2.r))).clamp(0.0, 1.0),
            g: linear_to_srgb(premul(srgb_to_linear(c1.g), srgb_to_linear(c2.g))).clamp(0.0, 1.0),
            b: linear_to_srgb(premul(srgb_to_linear(c1.b), srgb_to_linear(c2.b))).clamp(0.0, 1.0),
            a: a_out,
        },
        ColorSpace::Oklab | ColorSpace::Lab => {
            let (l1, a1, b1) = srgb_to_oklab(c1.r, c1.g, c1.b);
            let (l2, a2, b2) = srgb_to_oklab(c2.r, c2.g, c2.b);
            oklab_to_srgb_gamut_mapped(premul(l1, l2), premul(a1, a2), premul(b1, b2), a_out)
        }
        ColorSpace::Oklch | ColorSpace::Lch | ColorSpace::Hsl | ColorSpace::Hwb => {
            let (l1, ch1, h1) = srgb_to_oklch(c1.r, c1.g, c1.b);
            let (l2, ch2, h2) = srgb_to_oklch(c2.r, c2.g, c2.b);
            let l = premul(l1, l2);
            let ch = premul(ch1, ch2);
            let h = interpolate_hue(h1, h2, w2, hue_mode);
            oklch_to_srgb(l, ch, h, a_out)
        }
    }
}

/// Parses CSS Color 4 functional notations: `oklch(...)`, `oklab(...)`, `lab(...)`, `lch(...)`,
/// `hwb(...)`, and `color(display-p3 ...)` into sRGB `RgbaF32`.
pub fn parse_css_color4(input: &str) -> Option<RgbaF32> {
    let s = input.trim();
    let open = s.find('(')?;
    if !s.ends_with(')') {
        return None;
    }
    let fn_name = s[..open].trim().to_ascii_lowercase();
    let inner = s[open + 1..s.len() - 1].trim();
    let (main_part, alpha_part) = match inner.split_once('/') {
        Some((m, a)) => (m.trim(), Some(a.trim())),
        None => (inner, None),
    };
    let alpha = match alpha_part {
        Some(a) => parse_num_or_pct(a, 1.0)?,
        None => 1.0,
    }
    .clamp(0.0, 1.0);

    let toks: Vec<&str> = main_part
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .collect();

    match fn_name.as_str() {
        "oklab" if toks.len() >= 3 => {
            let l = parse_num_or_pct(toks[0], 1.0)?;
            let a = parse_num_or_pct(toks[1], 0.4)?;
            let b = parse_num_or_pct(toks[2], 0.4)?;
            Some(oklab_to_srgb_gamut_mapped(l, a, b, alpha))
        }
        "oklch" if toks.len() >= 3 => {
            let l = parse_num_or_pct(toks[0], 1.0)?;
            let c = parse_num_or_pct(toks[1], 0.4)?;
            let h = parse_angle_deg(toks[2])?;
            Some(oklch_to_srgb(l, c, h, alpha))
        }
        "lab" if toks.len() >= 3 => {
            let l = parse_num_or_pct(toks[0], 100.0)?;
            let a = parse_num_or_pct(toks[1], 125.0)?;
            let b = parse_num_or_pct(toks[2], 125.0)?;
            Some(lab_to_srgb(l, a, b, alpha))
        }
        "lch" if toks.len() >= 3 => {
            let l = parse_num_or_pct(toks[0], 100.0)?;
            let c = parse_num_or_pct(toks[1], 150.0)?;
            let h = parse_angle_deg(toks[2])?;
            let rad = h.to_radians();
            Some(lab_to_srgb(l, c * rad.cos(), c * rad.sin(), alpha))
        }
        "hwb" if toks.len() >= 3 => {
            let h = parse_angle_deg(toks[0])?;
            let w = parse_num_or_pct(toks[1], 1.0)?;
            let b = parse_num_or_pct(toks[2], 1.0)?;
            Some(hwb_to_srgb(h, w, b, alpha))
        }
        "color" if toks.len() >= 4 => {
            let space = toks[0].to_ascii_lowercase();
            let c0 = parse_num_or_pct(toks[1], 1.0)?;
            let c1 = parse_num_or_pct(toks[2], 1.0)?;
            let c2 = parse_num_or_pct(toks[3], 1.0)?;
            match space.as_str() {
                "display-p3" => Some(display_p3_to_srgb(c0, c1, c2, alpha)),
                "srgb" => Some(RgbaF32 { r: c0.clamp(0.0, 1.0), g: c1.clamp(0.0, 1.0), b: c2.clamp(0.0, 1.0), a: alpha }),
                "srgb-linear" => Some(RgbaF32 {
                    r: linear_to_srgb(c0).clamp(0.0, 1.0),
                    g: linear_to_srgb(c1).clamp(0.0, 1.0),
                    b: linear_to_srgb(c2).clamp(0.0, 1.0),
                    a: alpha,
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_num_or_pct(s: &str, pct_scale: f32) -> Option<f32> {
    if let Some(p) = s.strip_suffix('%') {
        Some(p.parse::<f32>().ok()? * 0.01 * pct_scale)
    } else {
        s.parse::<f32>().ok()
    }
}

fn parse_angle_deg(s: &str) -> Option<f32> {
    let low = s.to_ascii_lowercase();
    if let Some(v) = low.strip_suffix("deg") {
        v.parse::<f32>().ok()
    } else if let Some(v) = low.strip_suffix("rad") {
        Some(v.parse::<f32>().ok()?.to_degrees())
    } else if let Some(v) = low.strip_suffix("turn") {
        Some(v.parse::<f32>().ok()? * 360.0)
    } else if let Some(v) = low.strip_suffix("grad") {
        Some(v.parse::<f32>().ok()? * 0.9)
    } else {
        low.parse::<f32>().ok()
    }
}
