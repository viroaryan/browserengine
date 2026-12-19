//! Visual effect values: CSS Transforms 1/2 (`transform`, `transform-origin`,
//! `perspective`), Filter Effects 1 (`filter`) and CSS Masking 1 basic shapes
//! (`clip-path`). Values are kept as parsed lists; lengths that depend on the element's
//! box (percentages) are resolved at paint time, when the box size is known.

use crate::values::Length;
use nirvana_core::color::Rgba;

/// Row-major 4x4 matrix acting on column vectors `(x, y, z, 1)`.
pub type Mat4 = [f32; 16];

pub const IDENTITY: Mat4 = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// `a * b` (apply `b` first, then `a`).
pub fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut r = [0.0f32; 16];
    for i in 0..4 {
        for j in 0..4 {
            r[i * 4 + j] = (0..4).map(|k| a[i * 4 + k] * b[k * 4 + j]).sum();
        }
    }
    r
}

pub fn translate3d(x: f32, y: f32, z: f32) -> Mat4 {
    let mut m = IDENTITY;
    m[3] = x;
    m[7] = y;
    m[11] = z;
    m
}

/// One function of a `transform` list.
#[derive(Debug, Clone, PartialEq)]
pub enum TransformOp {
    Translate(Length, Length, f32),
    Scale(f32, f32, f32),
    /// Rotation of `angle` radians about the axis `(x, y, z)`.
    Rotate(f32, f32, f32, f32),
    /// `skew(ax, ay)` in radians.
    Skew(f32, f32),
    Matrix(Mat4),
    Perspective(f32),
}

fn rotation(x: f32, y: f32, z: f32, a: f32) -> Mat4 {
    let len = (x * x + y * y + z * z).sqrt();
    if len < 1e-6 {
        return IDENTITY;
    }
    let (x, y, z) = (x / len, y / len, z / len);
    let (s, c) = a.sin_cos();
    let t = 1.0 - c;
    [
        t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.0,
        t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.0,
        t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

impl TransformOp {
    /// The op as a matrix; percentages in translations resolve against the border box.
    pub fn matrix(&self, box_w: f32, box_h: f32) -> Mat4 {
        match self {
            TransformOp::Translate(x, y, z) => translate3d(resolve(x, box_w), resolve(y, box_h), *z),
            TransformOp::Scale(x, y, z) => {
                let mut m = IDENTITY;
                m[0] = *x;
                m[5] = *y;
                m[10] = *z;
                m
            }
            TransformOp::Rotate(x, y, z, a) => rotation(*x, *y, *z, *a),
            TransformOp::Skew(ax, ay) => {
                let mut m = IDENTITY;
                m[1] = ax.tan();
                m[4] = ay.tan();
                m
            }
            TransformOp::Matrix(m) => *m,
            TransformOp::Perspective(d) => {
                let mut m = IDENTITY;
                if *d > 0.0 {
                    m[14] = -1.0 / d.max(1.0);
                }
                m
            }
        }
    }

    /// True for ops that only move the box (the cheap translate path handles those).
    pub fn is_translate(&self) -> bool {
        matches!(self, TransformOp::Translate(..))
    }
}

/// Composes a transform list (applied left to right as written, CSS order).
pub fn compose(ops: &[TransformOp], box_w: f32, box_h: f32) -> Mat4 {
    ops.iter().fold(IDENTITY, |acc, op| mat_mul(&acc, &op.matrix(box_w, box_h)))
}

/// Flattens a 4x4 transform of the z=0 plane into a 3x3 projective matrix
/// (row-major, acting on `(x, y, 1)`).
pub fn flatten(m: &Mat4) -> [f32; 9] {
    [m[0], m[1], m[3], m[4], m[5], m[7], m[12], m[13], m[15]]
}

pub fn resolve(len: &Length, basis: f32) -> f32 {
    match len {
        Length::Px(p) => *p,
        Length::Percent(p) => p / 100.0 * basis,
        Length::Calc(c) => c.resolve(basis),
        Length::Auto => 0.0,
    }
}

/// One function of a `filter` list.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterOp {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    Sepia(f32),
    Saturate(f32),
    /// Radians.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    DropShadow { x: f32, y: f32, blur: f32, color: Rgba },
    /// `url(#id)`: an SVG `<filter>` element, by id, until paint resolves it.
    Url(std::sync::Arc<str>),
    /// A resolved SVG `<filter>` (Filter Effects 1 §6), run by the painter.
    Svg(std::sync::Arc<SvgFilter>),
}

/// A length in an SVG filter: user units (or a fraction of the bounding box in
/// `objectBoundingBox` units), or a percentage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgLen {
    Num(f32),
    Pct(f32),
}

/// An SVG `<filter>` element's region and primitives (Filter Effects 1 §6–§9).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgFilter {
    /// `filterUnits="objectBoundingBox"` (the default): the region is a fraction of the
    /// element's border box.
    pub bbox_units: bool,
    /// `primitiveUnits="objectBoundingBox"`: primitive lengths are fractions of it too.
    pub primitive_bbox_units: bool,
    /// `x`, `y`, `width`, `height` of the filter region.
    pub region: [SvgLen; 4],
    pub primitives: Vec<SvgPrimitive>,
    /// How far, in CSS px, the filter can paint outside the element's border box.
    pub outset: f32,
}

/// One filter primitive (`fe*` element).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgPrimitive {
    pub kind: SvgPrimitiveKind,
    /// `in` and `in2` (or the `feMergeNode` inputs of `feMerge`).
    pub inputs: Vec<SvgInput>,
    pub result: Option<String>,
    /// The primitive subregion (`x`, `y`, `width`, `height`); `None` = the default.
    pub subregion: [Option<SvgLen>; 4],
    /// `color-interpolation-filters: linearRGB` (the initial value).
    pub linear_rgb: bool,
}

/// Where a primitive takes an input from.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgInput {
    /// The previous primitive's result (or the source graphic for the first).
    Previous,
    SourceGraphic,
    SourceAlpha,
    /// The `result` of an earlier primitive.
    Named(String),
    /// An input not available here (`BackgroundImage`, `FillPaint`): transparent black.
    Empty,
}

/// A transfer function of `feComponentTransfer`.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgTransfer {
    Identity,
    Table(Vec<f32>),
    Discrete(Vec<f32>),
    Linear { slope: f32, intercept: f32 },
    Gamma { amplitude: f32, exponent: f32, offset: f32 },
}

/// What a filter primitive does.
#[derive(Debug, Clone, PartialEq)]
pub enum SvgPrimitiveKind {
    /// `feFlood`: `flood-color` with `flood-opacity` folded into its alpha.
    Flood(Rgba),
    Offset { dx: f32, dy: f32 },
    GaussianBlur { sx: f32, sy: f32 },
    /// `feColorMatrix` as a 5x4 row-major matrix.
    ColorMatrix([f32; 20]),
    ComponentTransfer(Box<[SvgTransfer; 4]>),
    /// `feComposite`: `over`, `in`, `out`, `atop`, `xor`, `lighter` or `arithmetic`
    /// with `k1..k4`.
    Composite { op: String, k: [f32; 4] },
    /// `feBlend` mode name (`normal`, `multiply`, ...).
    Blend(String),
    Merge,
    Morphology { dilate: bool, rx: f32, ry: f32 },
    DropShadow { dx: f32, dy: f32, sx: f32, sy: f32, color: Rgba },
    /// A primitive this painter does not draw (`feTurbulence`, lighting, ...): its
    /// first input passes through unchanged.
    Passthrough,
}

/// A `clip-path` basic shape; coordinates resolve against the border box.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipShape {
    Circle { r: Length, cx: Length, cy: Length },
    Ellipse { rx: Length, ry: Length, cx: Length, cy: Length },
    Inset { top: Length, right: Length, bottom: Length, left: Length, radius: Length },
    Polygon(Vec<(Length, Length)>),
}

impl ClipShape {
    /// The shape as a closed polygon in box-relative CSS px.
    pub fn polygon(&self, w: f32, h: f32) -> Vec<(f32, f32)> {
        let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| -> Vec<(f32, f32)> {
            (0..72)
                .map(|i| {
                    let a = i as f32 / 72.0 * std::f32::consts::TAU;
                    (cx + rx * a.cos(), cy + ry * a.sin())
                })
                .collect()
        };
        match self {
            ClipShape::Circle { r, cx, cy } => {
                // A percentage radius resolves against sqrt(w²+h²)/√2.
                let basis = (w * w + h * h).sqrt() / std::f32::consts::SQRT_2;
                let rr = match r {
                    Length::Auto => w.min(h) * 0.5,
                    l => resolve(l, basis),
                };
                ellipse(resolve(cx, w), resolve(cy, h), rr, rr)
            }
            ClipShape::Ellipse { rx, ry, cx, cy } => {
                let rx = match rx {
                    Length::Auto => w * 0.5,
                    l => resolve(l, w),
                };
                let ry = match ry {
                    Length::Auto => h * 0.5,
                    l => resolve(l, h),
                };
                ellipse(resolve(cx, w), resolve(cy, h), rx, ry)
            }
            ClipShape::Inset { top, right, bottom, left, radius } => {
                let (x0, y0) = (resolve(left, w), resolve(top, h));
                let (x1, y1) = (w - resolve(right, w), h - resolve(bottom, h));
                let r = resolve(radius, w.min(h)).min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
                if r < 0.5 {
                    return vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
                }
                let mut pts = Vec::with_capacity(40);
                for (cx, cy, start) in [(x1 - r, y0 + r, -90.0f32), (x1 - r, y1 - r, 0.0), (x0 + r, y1 - r, 90.0), (x0 + r, y0 + r, 180.0)] {
                    for k in 0..=9 {
                        let a = (start + k as f32 * 10.0).to_radians();
                        pts.push((cx + r * a.cos(), cy + r * a.sin()));
                    }
                }
                pts
            }
            ClipShape::Polygon(p) => p.iter().map(|(x, y)| (resolve(x, w), resolve(y, h))).collect(),
        }
    }
}

// ---------------------------------------------------------------- parsing

/// Splits `name(args) name(args) ...` into (name, args) pairs; nested parens stay in args.
fn functions(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i] != b'(' && !(b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'(' {
            // A bare word (e.g. a keyword or a colour outside a function): skip it.
            while i < b.len() && !(b[i] as char).is_whitespace() {
                i += 1;
            }
            continue;
        }
        let name = s[start..i].trim().to_ascii_lowercase();
        let mut depth = 0;
        let arg_start = i + 1;
        while i < b.len() {
            match b[i] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        out.push((name, s[arg_start..i.min(s.len())].to_string()));
        i += 1;
    }
    out
}

/// Splits arguments on commas, or on whitespace when there are no commas.
fn args(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    let has_comma = s.contains(',');
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            c if c.is_whitespace() && depth == 0 && !has_comma => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    parts.into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

/// Angle in radians: deg, rad, grad, turn, or a bare number of degrees.
pub fn parse_angle(s: &str) -> Option<f32> {
    let t = s.trim();
    let num = |v: &str| v.trim().parse::<f32>().ok();
    if let Some(v) = t.strip_suffix("deg") {
        num(v).map(f32::to_radians)
    } else if let Some(v) = t.strip_suffix("grad") {
        num(v).map(|g| g * std::f32::consts::PI / 200.0)
    } else if let Some(v) = t.strip_suffix("rad") {
        num(v)
    } else if let Some(v) = t.strip_suffix("turn") {
        num(v).map(|r| r * std::f32::consts::TAU)
    } else {
        // The engine's CSS tokenizer normalises every angle to degrees and drops the unit.
        num(t).map(f32::to_radians)
    }
}

/// A number or percentage (`50%` -> 0.5).
fn number_or_pct(s: &str) -> Option<f32> {
    let t = s.trim();
    if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f32>().ok().map(|v| v / 100.0)
    } else {
        t.parse::<f32>().ok()
    }
}

/// Parses a `transform` value. `len` turns a length token into px (font-relative units
/// included); percentages are kept for paint time.
pub fn parse_transform(value: &str, len: &dyn Fn(&str) -> Option<f32>) -> Vec<TransformOp> {
    let length = |s: &str| -> Option<Length> {
        let t = s.trim();
        if let Some(p) = t.strip_suffix('%') {
            return p.trim().parse::<f32>().ok().map(Length::Percent);
        }
        if t == "0" {
            return Some(Length::Px(0.0));
        }
        len(t).map(Length::Px)
    };
    let mut ops = Vec::new();
    for (name, a) in functions(value) {
        let a = args(&a);
        let n = |i: usize| a.get(i).and_then(|s| s.parse::<f32>().ok());
        let op = match name.as_str() {
            "translate" => Some(TransformOp::Translate(
                a.first().and_then(|s| length(s)).unwrap_or(Length::Px(0.0)),
                a.get(1).and_then(|s| length(s)).unwrap_or(Length::Px(0.0)),
                0.0,
            )),
            "translatex" => a.first().and_then(|s| length(s)).map(|x| TransformOp::Translate(x, Length::Px(0.0), 0.0)),
            "translatey" => a.first().and_then(|s| length(s)).map(|y| TransformOp::Translate(Length::Px(0.0), y, 0.0)),
            "translatez" => a.first().and_then(|s| len(s)).map(|z| TransformOp::Translate(Length::Px(0.0), Length::Px(0.0), z)),
            "translate3d" => Some(TransformOp::Translate(
                a.first().and_then(|s| length(s)).unwrap_or(Length::Px(0.0)),
                a.get(1).and_then(|s| length(s)).unwrap_or(Length::Px(0.0)),
                a.get(2).and_then(|s| len(s)).unwrap_or(0.0),
            )),
            "scale" => a.first().and_then(|s| number_or_pct(s)).map(|x| {
                let y = a.get(1).and_then(|s| number_or_pct(s)).unwrap_or(x);
                TransformOp::Scale(x, y, 1.0)
            }),
            "scalex" => a.first().and_then(|s| number_or_pct(s)).map(|x| TransformOp::Scale(x, 1.0, 1.0)),
            "scaley" => a.first().and_then(|s| number_or_pct(s)).map(|y| TransformOp::Scale(1.0, y, 1.0)),
            "scalez" => a.first().and_then(|s| number_or_pct(s)).map(|z| TransformOp::Scale(1.0, 1.0, z)),
            "scale3d" => match (n(0), n(1), n(2)) {
                (Some(x), Some(y), Some(z)) => Some(TransformOp::Scale(x, y, z)),
                _ => None,
            },
            "rotate" | "rotatez" => a.first().and_then(|s| parse_angle(s)).map(|r| TransformOp::Rotate(0.0, 0.0, 1.0, r)),
            "rotatex" => a.first().and_then(|s| parse_angle(s)).map(|r| TransformOp::Rotate(1.0, 0.0, 0.0, r)),
            "rotatey" => a.first().and_then(|s| parse_angle(s)).map(|r| TransformOp::Rotate(0.0, 1.0, 0.0, r)),
            "rotate3d" => match (n(0), n(1), n(2), a.get(3).and_then(|s| parse_angle(s))) {
                (Some(x), Some(y), Some(z), Some(r)) => Some(TransformOp::Rotate(x, y, z, r)),
                _ => None,
            },
            "skew" => a.first().and_then(|s| parse_angle(s)).map(|x| {
                TransformOp::Skew(x, a.get(1).and_then(|s| parse_angle(s)).unwrap_or(0.0))
            }),
            "skewx" => a.first().and_then(|s| parse_angle(s)).map(|x| TransformOp::Skew(x, 0.0)),
            "skewy" => a.first().and_then(|s| parse_angle(s)).map(|y| TransformOp::Skew(0.0, y)),
            "matrix" => {
                let v: Vec<f32> = a.iter().filter_map(|s| s.parse().ok()).collect();
                (v.len() == 6).then(|| {
                    let mut m = IDENTITY;
                    m[0] = v[0];
                    m[4] = v[1];
                    m[1] = v[2];
                    m[5] = v[3];
                    m[3] = v[4];
                    m[7] = v[5];
                    TransformOp::Matrix(m)
                })
            }
            "matrix3d" => {
                let v: Vec<f32> = a.iter().filter_map(|s| s.parse().ok()).collect();
                (v.len() == 16).then(|| {
                    // CSS lists matrix3d in column-major order.
                    let mut m = [0.0f32; 16];
                    for col in 0..4 {
                        for row in 0..4 {
                            m[row * 4 + col] = v[col * 4 + row];
                        }
                    }
                    TransformOp::Matrix(m)
                })
            }
            "perspective" => a.first().and_then(|s| len(s)).map(TransformOp::Perspective),
            _ => None,
        };
        // An invalid function makes the whole declaration invalid.
        match op {
            Some(op) => ops.push(op),
            None => return Vec::new(),
        }
    }
    ops
}

/// Parses the `translate` property (`none` | x [y [z]]): `Some(vec![])` for `none`,
/// `None` when invalid.
pub fn parse_translate_prop(value: &str, len: &dyn Fn(&str) -> Option<f32>) -> Option<Vec<TransformOp>> {
    let v = value.trim();
    if v.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let toks = top_level_tokens(v);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let length = |t: &str| -> Option<Length> {
        if let Some(p) = t.strip_suffix('%') {
            return p.trim().parse::<f32>().ok().map(Length::Percent);
        }
        if t == "0" {
            return Some(Length::Px(0.0));
        }
        len(t).map(Length::Px)
    };
    let x = length(&toks[0])?;
    let y = match toks.get(1) {
        Some(t) => length(t)?,
        None => Length::Px(0.0),
    };
    let z = match toks.get(2) {
        Some(t) => len(t)?,
        None => 0.0,
    };
    Some(vec![TransformOp::Translate(x, y, z)])
}

/// Parses the `rotate` property: `none`, an angle, an axis keyword (`x`/`y`/`z`) with an
/// angle in either order, or `x y z angle`.
pub fn parse_rotate_prop(value: &str) -> Option<Vec<TransformOp>> {
    let v = value.trim().to_ascii_lowercase();
    if v == "none" {
        return Some(Vec::new());
    }
    let toks = top_level_tokens(&v);
    let axis = |t: &str| match t {
        "x" => Some((1.0, 0.0, 0.0)),
        "y" => Some((0.0, 1.0, 0.0)),
        "z" => Some((0.0, 0.0, 1.0)),
        _ => None,
    };
    let op = match toks.as_slice() {
        [a] => TransformOp::Rotate(0.0, 0.0, 1.0, parse_angle(a)?),
        [a, b] => match (axis(a), axis(b)) {
            (Some((x, y, z)), None) => TransformOp::Rotate(x, y, z, parse_angle(b)?),
            (None, Some((x, y, z))) => TransformOp::Rotate(x, y, z, parse_angle(a)?),
            _ => return None,
        },
        [x, y, z, a] => TransformOp::Rotate(x.parse().ok()?, y.parse().ok()?, z.parse().ok()?, parse_angle(a)?),
        _ => return None,
    };
    Some(vec![op])
}

/// Parses the `scale` property (`none` | x [y [z]], numbers or percentages).
pub fn parse_scale_prop(value: &str) -> Option<Vec<TransformOp>> {
    let v = value.trim();
    if v.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let toks = top_level_tokens(v);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let x = number_or_pct(&toks[0])?;
    let y = match toks.get(1) {
        Some(t) => number_or_pct(t)?,
        None => x,
    };
    let z = match toks.get(2) {
        Some(t) => number_or_pct(t)?,
        None => 1.0,
    };
    Some(vec![TransformOp::Scale(x, y, z)])
}

/// Splits on whitespace outside parentheses (so `calc(1px + 2px)` stays whole).
fn top_level_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            c if (c.is_whitespace() || c == ',') && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parses `transform-origin` / `perspective-origin` (keywords, lengths, percentages).
pub fn parse_origin(value: &str, len: &dyn Fn(&str) -> Option<f32>) -> (Length, Length) {
    let mut x = Length::Percent(50.0);
    let mut y = Length::Percent(50.0);
    let toks: Vec<&str> = value.split_whitespace().collect();
    let tok = |t: &str| -> Option<Length> {
        match t {
            "left" | "top" => Some(Length::Percent(0.0)),
            "center" => Some(Length::Percent(50.0)),
            "right" | "bottom" => Some(Length::Percent(100.0)),
            _ => t
                .strip_suffix('%')
                .and_then(|p| p.parse::<f32>().ok())
                .map(Length::Percent)
                .or_else(|| len(t).map(Length::Px)),
        }
    };
    // `top left` order is allowed for keywords.
    let (a, b) = match (toks.first(), toks.get(1)) {
        (Some(&f), Some(&s)) if matches!(f, "top" | "bottom") || matches!(s, "left" | "right") => (Some(s), Some(f)),
        (f, s) => (f.copied(), s.copied()),
    };
    if let Some(v) = a.and_then(tok) {
        if matches!(a, Some("top" | "bottom")) {
            y = v;
        } else {
            x = v;
        }
    }
    if let Some(v) = b.and_then(tok) {
        y = v;
    }
    (x, y)
}

/// Parses a `filter` value. `color` parses a CSS colour string.
pub fn parse_filter(value: &str, len: &dyn Fn(&str) -> Option<f32>, color: &dyn Fn(&str) -> Option<Rgba>) -> Vec<FilterOp> {
    let mut ops = Vec::new();
    for (name, a) in functions(value) {
        if name == "url" {
            let id = a.trim().trim_matches(|c| c == '"' || c == '\'');
            if let Some(frag) = id.rsplit_once('#').map(|(_, f)| f).or_else(|| id.strip_prefix('#')) {
                ops.push(FilterOp::Url(std::sync::Arc::from(frag)));
            }
            continue;
        }
        let a = a.to_ascii_lowercase();
        let amount = |d: f32| -> f32 { number_or_pct(&a).unwrap_or(d) };
        let op = match name.as_str() {
            "blur" => Some(FilterOp::Blur(if a.trim().is_empty() { 0.0 } else { len(a.trim()).unwrap_or(0.0) })),
            "brightness" => Some(FilterOp::Brightness(amount(1.0).max(0.0))),
            "contrast" => Some(FilterOp::Contrast(amount(1.0).max(0.0))),
            "grayscale" => Some(FilterOp::Grayscale(amount(1.0).clamp(0.0, 1.0))),
            "sepia" => Some(FilterOp::Sepia(amount(1.0).clamp(0.0, 1.0))),
            "saturate" => Some(FilterOp::Saturate(amount(1.0).max(0.0))),
            "invert" => Some(FilterOp::Invert(amount(1.0).clamp(0.0, 1.0))),
            "opacity" => Some(FilterOp::Opacity(amount(1.0).clamp(0.0, 1.0))),
            "hue-rotate" => Some(FilterOp::HueRotate(parse_angle(&a).unwrap_or(0.0))),
            "drop-shadow" => {
                // Lengths and a colour in any order.
                let mut lens = Vec::new();
                let mut col = None;
                for part in args(&a.replace(',', " ")) {
                    if let Some(v) = len(&part).or_else(|| (part == "0").then_some(0.0)) {
                        lens.push(v);
                    } else if let Some(c) = color(&part) {
                        col = Some(c);
                    }
                }
                (lens.len() >= 2).then(|| FilterOp::DropShadow {
                    x: lens[0],
                    y: lens[1],
                    blur: lens.get(2).copied().unwrap_or(0.0).max(0.0),
                    color: col.unwrap_or(Rgba { r: 0, g: 0, b: 0, a: 255 }),
                })
            }
            _ => None,
        };
        if let Some(op) = op {
            ops.push(op);
        }
    }
    ops
}

/// Parses a `clip-path` basic shape (`circle()`, `ellipse()`, `inset()`, `polygon()`).
pub fn parse_clip_path(value: &str, len: &dyn Fn(&str) -> Option<f32>) -> Option<ClipShape> {
    let length = |t: &str| -> Option<Length> {
        let t = t.trim();
        if let Some(p) = t.strip_suffix('%') {
            return p.parse::<f32>().ok().map(Length::Percent);
        }
        if t == "0" {
            return Some(Length::Px(0.0));
        }
        len(t).map(Length::Px)
    };
    let pos = |t: &str| -> (Length, Length) { parse_origin(t, len) };
    let (name, a) = functions(value).into_iter().next()?;
    let (shape_part, at_part) = match a.find(" at ") {
        Some(i) => (a[..i].trim().to_string(), Some(a[i + 4..].trim().to_string())),
        None if a.trim_start().starts_with("at ") => (String::new(), Some(a.trim_start()[3..].to_string())),
        None => (a.trim().to_string(), None),
    };
    let (cx, cy) = at_part.as_deref().map(pos).unwrap_or((Length::Percent(50.0), Length::Percent(50.0)));
    match name.as_str() {
        "circle" => {
            let r = match shape_part.trim() {
                "" | "closest-side" | "farthest-side" => Length::Auto,
                t => length(t)?,
            };
            Some(ClipShape::Circle { r, cx, cy })
        }
        "ellipse" => {
            let parts: Vec<&str> = shape_part.split_whitespace().collect();
            let rx = parts.first().and_then(|t| length(t)).unwrap_or(Length::Auto);
            let ry = parts.get(1).and_then(|t| length(t)).unwrap_or(Length::Auto);
            Some(ClipShape::Ellipse { rx, ry, cx, cy })
        }
        "inset" => {
            let (edges, radius) = match a.find("round") {
                Some(i) => (a[..i].to_string(), a[i + 5..].split_whitespace().next().and_then(length)),
                None => (a.clone(), None),
            };
            let v: Vec<Length> = edges.split_whitespace().filter_map(length).collect();
            let get = |i: usize| v.get(i).cloned();
            let top = get(0)?;
            let right = get(1).unwrap_or(top);
            let bottom = get(2).unwrap_or(top);
            let left = get(3).unwrap_or(right);
            Some(ClipShape::Inset { top, right, bottom, left, radius: radius.unwrap_or(Length::Px(0.0)) })
        }
        "polygon" => {
            let body = a.trim_start_matches("nonzero,").trim_start_matches("evenodd,");
            let pts: Vec<(Length, Length)> = body
                .split(',')
                .filter_map(|p| {
                    let mut it = p.split_whitespace();
                    Some((length(it.next()?)?, length(it.next()?)?))
                })
                .collect();
            (pts.len() >= 3).then_some(ClipShape::Polygon(pts))
        }
        _ => None,
    }
}
