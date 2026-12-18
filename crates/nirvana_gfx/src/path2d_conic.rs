//! Extended 2D Vector Graphics & GPU Backdrop-Blur Filter Engine (`#![forbid(unsafe_code)]`):
//! - `Path2D` (SVG path `d` parser, cubic/quadratic Beziers, `roundRect`, affine transforms,
//!   flattening, and nonzero/even-odd point-in-path hit testing)
//! - `ConicGradient` (CSS `conic-gradient` & Canvas `createConicGradient` evaluator)
//! - Separable 2-pass Gaussian blur + Vulkan GLSL 4.50 backdrop-blur fragment shader source.
#![forbid(unsafe_code)]

use std::f32::consts::{PI, TAU};

/// 2D affine transform `[a, b, c, d, e, f]` (`x' = a*x + c*y + e`, `y' = b*x + d*y + f`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2D {
    pub m: [f32; 6],
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2D {
    pub const IDENTITY: Self = Self { m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] };

    pub fn translate(tx: f32, ty: f32) -> Self {
        Self { m: [1.0, 0.0, 0.0, 1.0, tx, ty] }
    }

    pub fn scale(sx: f32, sy: f32) -> Self {
        Self { m: [sx, 0.0, 0.0, sy, 0.0, 0.0] }
    }

    pub fn rotate(rad: f32) -> Self {
        let (s, c) = rad.sin_cos();
        Self { m: [c, s, -s, c, 0.0, 0.0] }
    }

    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.m[0] * x + self.m[2] * y + self.m[4],
            self.m[1] * x + self.m[3] * y + self.m[5],
        )
    }
}

/// Fill rule for point-in-path hit testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// Canvas 2D / SVG `Path2D` object.
#[derive(Debug, Clone, Default)]
pub struct Path2D {
    pub cmds: Vec<PathCmd>,
    cur: (f32, f32),
    subpath_start: (f32, f32),
}

impl Path2D {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses an SVG path data string (`M/m/L/l/H/h/V/v/C/c/Q/q/Z/z`).
    pub fn from_svg_d(d: &str) -> Self {
        let mut p = Self::new();
        let toks = tokenize_svg_d(d);
        let mut i = 0;
        let mut cmd = b' ';
        while i < toks.len() {
            if toks[i].len() == 1 && toks[i].as_bytes()[0].is_ascii_alphabetic() {
                cmd = toks[i].as_bytes()[0];
                i += 1;
                if cmd == b'Z' || cmd == b'z' {
                    p.close_path();
                    continue;
                }
            }
            let next_f = |idx: &mut usize| -> Option<f32> {
                let v = toks.get(*idx)?.parse::<f32>().ok()?;
                *idx += 1;
                Some(v)
            };
            match cmd {
                b'M' => {
                    let (Some(x), Some(y)) = (next_f(&mut i), next_f(&mut i)) else { break };
                    p.move_to(x, y);
                    cmd = b'L';
                }
                b'm' => {
                    let (Some(dx), Some(dy)) = (next_f(&mut i), next_f(&mut i)) else { break };
                    p.move_to(p.cur.0 + dx, p.cur.1 + dy);
                    cmd = b'l';
                }
                b'L' => {
                    let (Some(x), Some(y)) = (next_f(&mut i), next_f(&mut i)) else { break };
                    p.line_to(x, y);
                }
                b'l' => {
                    let (Some(dx), Some(dy)) = (next_f(&mut i), next_f(&mut i)) else { break };
                    p.line_to(p.cur.0 + dx, p.cur.1 + dy);
                }
                b'H' => {
                    let Some(x) = next_f(&mut i) else { break };
                    p.line_to(x, p.cur.1);
                }
                b'h' => {
                    let Some(dx) = next_f(&mut i) else { break };
                    p.line_to(p.cur.0 + dx, p.cur.1);
                }
                b'V' => {
                    let Some(y) = next_f(&mut i) else { break };
                    p.line_to(p.cur.0, y);
                }
                b'v' => {
                    let Some(dy) = next_f(&mut i) else { break };
                    p.line_to(p.cur.0, p.cur.1 + dy);
                }
                b'Q' => {
                    let (Some(cx), Some(cy), Some(x), Some(y)) =
                        (next_f(&mut i), next_f(&mut i), next_f(&mut i), next_f(&mut i))
                    else { break };
                    p.quadratic_curve_to(cx, cy, x, y);
                }
                b'q' => {
                    let (Some(dcx), Some(dcy), Some(dx), Some(dy)) =
                        (next_f(&mut i), next_f(&mut i), next_f(&mut i), next_f(&mut i))
                    else { break };
                    let (bx, by) = p.cur;
                    p.quadratic_curve_to(bx + dcx, by + dcy, bx + dx, by + dy);
                }
                b'C' => {
                    let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                        next_f(&mut i), next_f(&mut i), next_f(&mut i),
                        next_f(&mut i), next_f(&mut i), next_f(&mut i),
                    ) else { break };
                    p.bezier_curve_to(x1, y1, x2, y2, x, y);
                }
                b'c' => {
                    let (Some(dx1), Some(dy1), Some(dx2), Some(dy2), Some(dx), Some(dy)) = (
                        next_f(&mut i), next_f(&mut i), next_f(&mut i),
                        next_f(&mut i), next_f(&mut i), next_f(&mut i),
                    ) else { break };
                    let (bx, by) = p.cur;
                    p.bezier_curve_to(bx + dx1, by + dy1, bx + dx2, by + dy2, bx + dx, by + dy);
                }
                _ => {
                    i += 1;
                }
            }
        }
        p
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::MoveTo(x, y));
        self.cur = (x, y);
        self.subpath_start = (x, y);
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::LineTo(x, y));
        self.cur = (x, y);
    }

    pub fn quadratic_curve_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::QuadTo(cx, cy, x, y));
        self.cur = (x, y);
    }

    pub fn bezier_curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::CubicTo(x1, y1, x2, y2, x, y));
        self.cur = (x, y);
    }

    pub fn close_path(&mut self) {
        self.cmds.push(PathCmd::Close);
        self.cur = self.subpath_start;
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.move_to(x, y);
        self.line_to(x + w, y);
        self.line_to(x + w, y + h);
        self.line_to(x, y + h);
        self.close_path();
    }

    /// Canvas 2D `roundRect(x, y, w, h, radius)` using cubic circular-arc kappa (`0.55228475`).
    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let r = radius.max(0.0).min(w.abs() * 0.5).min(h.abs() * 0.5);
        if r <= 0.0 {
            self.rect(x, y, w, h);
            return;
        }
        let k = r * 0.552_284_8;
        self.move_to(x + r, y);
        self.line_to(x + w - r, y);
        self.bezier_curve_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        self.line_to(x + w, y + h - r);
        self.bezier_curve_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        self.line_to(x + r, y + h);
        self.bezier_curve_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        self.line_to(x, y + r);
        self.bezier_curve_to(x, y + r - k, x + r - k, y, x + r, y);
        self.close_path();
    }

    /// Appends another `Path2D` transformed by `xf` (`Path2D.prototype.addPath`).
    pub fn add_path(&mut self, other: &Path2D, xf: Affine2D) {
        for cmd in &other.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) => {
                    let (tx, ty) = xf.apply(x, y);
                    self.move_to(tx, ty);
                }
                PathCmd::LineTo(x, y) => {
                    let (tx, ty) = xf.apply(x, y);
                    self.line_to(tx, ty);
                }
                PathCmd::QuadTo(cx, cy, x, y) => {
                    let (tcx, tcy) = xf.apply(cx, cy);
                    let (tx, ty) = xf.apply(x, y);
                    self.quadratic_curve_to(tcx, tcy, tx, ty);
                }
                PathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                    let (tx1, ty1) = xf.apply(x1, y1);
                    let (tx2, ty2) = xf.apply(x2, y2);
                    let (tx, ty) = xf.apply(x, y);
                    self.bezier_curve_to(tx1, ty1, tx2, ty2, tx, ty);
                }
                PathCmd::Close => self.close_path(),
            }
        }
    }

    /// Flattens all curves into polylines (one `Vec<(f32, f32)>` per subpath).
    pub fn flatten(&self, curve_steps: usize) -> Vec<Vec<(f32, f32)>> {
        let steps = curve_steps.max(4);
        let mut polys: Vec<Vec<(f32, f32)>> = Vec::new();
        let mut cur_poly: Vec<(f32, f32)> = Vec::new();
        let mut cur = (0.0f32, 0.0f32);

        for cmd in &self.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) => {
                    if !cur_poly.is_empty() {
                        polys.push(std::mem::take(&mut cur_poly));
                    }
                    cur_poly.push((x, y));
                    cur = (x, y);
                }
                PathCmd::LineTo(x, y) => {
                    cur_poly.push((x, y));
                    cur = (x, y);
                }
                PathCmd::QuadTo(cx, cy, x, y) => {
                    let (x0, y0) = cur;
                    for s in 1..=steps {
                        let t = s as f32 / steps as f32;
                        let mt = 1.0 - t;
                        cur_poly.push((
                            mt * mt * x0 + 2.0 * mt * t * cx + t * t * x,
                            mt * mt * y0 + 2.0 * mt * t * cy + t * t * y,
                        ));
                    }
                    cur = (x, y);
                }
                PathCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                    let (x0, y0) = cur;
                    for s in 1..=steps {
                        let t = s as f32 / steps as f32;
                        let mt = 1.0 - t;
                        cur_poly.push((
                            mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x,
                            mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y,
                        ));
                    }
                    cur = (x, y);
                }
                PathCmd::Close => {
                    if let Some(&first) = cur_poly.first() {
                        cur_poly.push(first);
                        cur = first;
                    }
                }
            }
        }
        if !cur_poly.is_empty() {
            polys.push(cur_poly);
        }
        polys
    }

    /// Tests whether `(px, py)` lies inside this path under `NonZero` or `EvenOdd` winding rule.
    pub fn contains_point(&self, px: f32, py: f32, rule: FillRule) -> bool {
        let polys = self.flatten(16);
        let mut winding = 0i32;
        for poly in &polys {
            for edge in poly.windows(2) {
                let (x0, y0) = edge[0];
                let (x1, y1) = edge[1];
                if y0 <= py {
                    if y1 > py && ((x1 - x0) * (py - y0) - (px - x0) * (y1 - y0)) > 0.0 {
                        winding += 1;
                    }
                } else if y1 <= py && ((x1 - x0) * (py - y0) - (px - x0) * (y1 - y0)) < 0.0 {
                    winding -= 1;
                }
            }
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => (winding & 1) != 0,
        }
    }
}

fn tokenize_svg_d(d: &str) -> Vec<String> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() || c == b',' {
            i += 1;
        } else if c.is_ascii_alphabetic() {
            out.push((c as char).to_string());
            i += 1;
        } else if c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.' {
            let s = i;
            i += 1;
            let mut seen_dot = c == b'.';
            while i < b.len() {
                if b[i].is_ascii_digit() {
                    i += 1;
                } else if b[i] == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else if (b[i] == b'e' || b[i] == b'E') && i + 1 < b.len() {
                    i += 1;
                    if b[i] == b'+' || b[i] == b'-' {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            out.push(d[s..i].to_string());
        } else {
            i += 1;
        }
    }
    out
}

// ---- Conic Gradient (CSS Images 4 + Canvas `createConicGradient`) ----

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub offset: f32, // [0.0, 1.0]
    pub rgba: [u8; 4],
}

#[derive(Debug, Clone)]
pub struct ConicGradient {
    pub cx: f32,
    pub cy: f32,
    /// Starting angle in radians (`0` = 12 o'clock for CSS conic-gradient, or raw Canvas angle).
    pub start_angle_rad: f32,
    pub repeating: bool,
    pub stops: Vec<GradientStop>,
}

impl ConicGradient {
    /// Evaluates RGBA8 color at pixel `(x, y)` clockwise from `start_angle_rad`.
    pub fn sample(&self, x: f32, y: f32) -> [u8; 4] {
        if self.stops.is_empty() {
            return [0, 0, 0, 0];
        }
        if self.stops.len() == 1 {
            return self.stops[0].rgba;
        }
        // CSS conic angle: 0 at 12 o'clock (-Y), increasing clockwise.
        let raw_angle = (y - self.cy).atan2(x - self.cx) + PI * 0.5 - self.start_angle_rad;
        let mut t = raw_angle.rem_euclid(TAU) / TAU;
        if self.repeating {
            let span = (self.stops.last().unwrap().offset - self.stops[0].offset).max(1e-5);
            t = self.stops[0].offset + (t - self.stops[0].offset).rem_euclid(span);
        }
        if t <= self.stops[0].offset {
            return self.stops[0].rgba;
        }
        for w in self.stops.windows(2) {
            if t <= w[1].offset {
                let d = (w[1].offset - w[0].offset).max(1e-6);
                let f = ((t - w[0].offset) / d).clamp(0.0, 1.0);
                let mut out = [0u8; 4];
                for (c, slot) in out.iter_mut().enumerate() {
                    *slot = (w[0].rgba[c] as f32 * (1.0 - f) + w[1].rgba[c] as f32 * f + 0.5) as u8;
                }
                return out;
            }
        }
        self.stops.last().unwrap().rgba
    }
}

// ---- Separable Gaussian Blur + Vulkan GLSL 4.50 Backdrop-Blur Shader ----

/// Computes normalized 1D Gaussian kernel weights for standard deviation `sigma` (`radius = ceil(3*sigma)`).
pub fn gaussian_kernel_1d(sigma: f32) -> Vec<f32> {
    if sigma <= 0.1 {
        return vec![1.0];
    }
    let radius = (sigma * 3.0).ceil().clamp(1.0, 64.0) as i32;
    let two_s2 = 2.0 * sigma * sigma;
    let mut weights = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut sum = 0.0f32;
    for k in -radius..=radius {
        let w = (-((k * k) as f32) / two_s2).exp();
        weights.push(w);
        sum += w;
    }
    for w in &mut weights {
        *w /= sum;
    }
    weights
}

/// Performs fast 2-pass separable Gaussian blur on an RGBA8 image (`width * height * 4`).
pub fn gaussian_blur_rgba8(src: &[u8], width: u32, height: u32, sigma: f32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || src.len() < w * h * 4 || sigma <= 0.1 {
        return src.to_vec();
    }
    let kernel = gaussian_kernel_1d(sigma);
    let rad = (kernel.len() / 2) as i32;
    let mut tmp = vec![0.0f32; w * h * 4];

    // Horizontal pass
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (x as i32 + ki as i32 - rad).clamp(0, w as i32 - 1) as usize;
                let si = (y * w + sx) * 4;
                for c in 0..4 {
                    acc[c] += src[si + c] as f32 * kw;
                }
            }
            let di = (y * w + x) * 4;
            tmp[di..di + 4].copy_from_slice(&acc);
        }
    }

    // Vertical pass
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for (ki, &kw) in kernel.iter().enumerate() {
                let sy = (y as i32 + ki as i32 - rad).clamp(0, h as i32 - 1) as usize;
                let si = (sy * w + x) * 4;
                for c in 0..4 {
                    acc[c] += tmp[si + c] * kw;
                }
            }
            let di = (y * w + x) * 4;
            for c in 0..4 {
                out[di + c] = acc[c].clamp(0.0, 255.0).round() as u8;
            }
        }
    }
    out
}

/// Vulkan GLSL 4.50 separable Gaussian backdrop-blur fragment shader compatible with `nirvana_shader::compile`.
/// Runs horizontally (`dir = vec2(1/w, 0)`) then vertically (`dir = vec2(0, 1/h)`) on the GPU!
pub const VULKAN_BACKDROP_BLUR_FRAG_GLSL450: &str = r#"#version 450
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o_color;

layout(push_constant) uniform BlurParams {
    vec2 step_uv;
    float sigma;
    int radius;
};

layout(set = 0, binding = 0) uniform sampler2D u_src;

void main() {
    float two_s2 = max(2.0 * sigma * sigma, 0.001);
    vec4 acc = vec4(0.0, 0.0, 0.0, 0.0);
    float wsum = 0.0;
    for (int k = -radius; k <= radius; k++) {
        float fk = float(k);
        float w = exp(-(fk * fk) / two_s2);
        vec2 uv = clamp(v_uv + step_uv * fk, vec2(0.0, 0.0), vec2(1.0, 1.0));
        acc += texture(u_src, uv) * w;
        wsum += w;
    }
    o_color = acc / max(wsum, 0.0001);
}
"#;
