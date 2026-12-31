//! Rasterises the command stream recorded by the JS `CanvasRenderingContext2D`
//! (`nirvana_js/src/dom/canvas_prelude.js`) into a bitmap with tiny-skia.
//!
//! One command per line; fields are space separated and strings are percent-encoded.
//! Geometry arrives in device pixels (the JS side applies the current transform), except
//! text and images, which carry their own matrix.

use crate::image::{DecodedImage, ImageMap};
use crate::svg::{parse_css_color, pixmap_to_decoded_image};
use nirvana_core::color::Rgba;
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, GradientStop, IntSize, LineCap, LineJoin,
    LinearGradient, Mask, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapPaint, Point, PremultipliedColorU8,
    RadialGradient, Rect, Shader, SpreadMode, Stroke, StrokeDash, Transform,
};

/// Largest canvas bitmap the engine allocates (16 MP); bigger canvases are scaled down.
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

/// Renders `ops` onto a transparent `width`×`height` bitmap.
pub fn rasterize_canvas2d(width: u32, height: u32, ops: &str, images: &ImageMap) -> Option<DecodedImage> {
    rasterize_pixmap(width, height, ops, images).map(|(p, _)| pixmap_to_decoded_image(&p))
}

/// The canvas bitmap as straight-alpha RGBA, `width * height * 4` bytes, for
/// `getImageData`. None for an empty canvas or one too large to hold at full size.
pub fn canvas2d_pixels(width: u32, height: u32, ops: &str, images: &ImageMap) -> Option<Vec<u8>> {
    let (pixmap, scale) = rasterize_pixmap(width, height, ops, images)?;
    if scale != 1.0 {
        return None;
    }
    Some(pixmap_to_decoded_image(&pixmap).rgba_pixels)
}

/// The canvas bitmap as a PNG file, for `toDataURL` and `toBlob`.
pub fn canvas2d_png(width: u32, height: u32, ops: &str, images: &ImageMap) -> Option<Vec<u8>> {
    rasterize_pixmap(width, height, ops, images)?.0.encode_png().ok()
}

fn rasterize_pixmap(width: u32, height: u32, ops: &str, images: &ImageMap) -> Option<(Pixmap, f32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let area = width as u64 * height as u64;
    let scale = if area > MAX_PIXELS {
        (MAX_PIXELS as f64 / area as f64).sqrt() as f32
    } else {
        1.0
    };
    let pw = ((width as f32 * scale).round() as u32).max(1);
    let ph = ((height as f32 * scale).round() as u32).max(1);
    let mut pixmap = Pixmap::new(pw, ph)?;
    let base = Transform::from_scale(scale, scale);
    let mut clips: Vec<Option<Mask>> = Vec::new();
    let mut clip: Option<Mask> = None;
    let mut shadow: Option<CanvasShadow> = None;
    let mut filter: Option<Vec<crate::filters::FilterOp>> = None;

    for line in ops.lines() {
        let mut f = line.split(' ');
        match f.next() {
            Some("V") => clips.push(clip.clone()),
            Some("W") => {
                if let Some(c) = clips.pop() {
                    clip = c;
                }
            }
            Some("P") => {
                let rule = fill_rule(f.next());
                let Some(path) = f.next().and_then(parse_path) else {
                    continue;
                };
                match clip.as_mut() {
                    Some(m) => m.intersect_path(&path, rule, true, base),
                    None => {
                        let Some(mut m) = Mask::new(pw, ph) else { continue };
                        m.fill_path(&path, rule, true, base);
                        clip = Some(m);
                    }
                }
            }
            Some("X") => {
                let Some(path) = f.next().and_then(parse_path) else { continue };
                let mut paint = Paint::default();
                paint.set_color(Color::BLACK);
                paint.blend_mode = BlendMode::Clear;
                pixmap.fill_path(&path, &paint, FillRule::Winding, base, clip.as_ref());
            }
            Some("H") => {
                shadow = CanvasShadow::parse(&mut f, scale);
            }
            Some("G") => {
                // `ctx.filter`: a CSS filter list, or none (also for one that doesn't parse).
                let css = f.next().map(decode).unwrap_or_default();
                let css = css.trim();
                filter = if css.is_empty() || css.eq_ignore_ascii_case("none") {
                    None
                } else {
                    crate::filters::parse_filter_chain(css).ok().filter(|ops| !ops.is_empty())
                };
            }
            Some("F" | "S" | "T" | "I") => {
                if shadow.is_none() && filter.is_none() {
                    draw_op(&mut pixmap, line, images, base, scale, clip.as_ref(), false);
                    continue;
                }
                // The shape is drawn alone, filtered, and its shadow (its alpha blurred,
                // tinted and offset) goes down first (HTML canvas §4.12.5.1.18).
                let Some(mut layer) = Pixmap::new(pw, ph) else { continue };
                draw_op(&mut layer, line, images, base, scale, None, true);
                if let Some(ops) = &filter {
                    let mut buf = crate::filters::RgbaBuffer::from_vec(pw, ph, pixmap_to_decoded_image(&layer).rgba_pixels);
                    crate::filters::apply_filter_chain(&mut buf, ops);
                    match straight_to_pixmap(pw, ph, &buf.pixels) {
                        Some(p) => layer = p,
                        None => continue,
                    }
                }
                let blend = blend_mode(line.split(' ').nth(2));
                if let Some(sh) = &shadow {
                    sh.cast(&mut pixmap, &layer, blend, clip.as_ref());
                }
                if filter.is_some() {
                    let paint = PixmapPaint { blend_mode: blend, ..PixmapPaint::default() };
                    pixmap.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), clip.as_ref());
                } else {
                    draw_op(&mut pixmap, line, images, base, scale, clip.as_ref(), false);
                }
            }
            // putImageData: `D x y w h <base64 straight RGBA>` replaces those pixels as they
            // are, untouched by the transform, clip, globalAlpha and compositing.
            Some("D") if scale == 1.0 => {
                let x = f.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
                let y = f.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
                let w = f.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                let h = f.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                let Some(data) = f.next().and_then(decode_base64) else { continue };
                put_pixels(&mut pixmap, x, y, w, h, &data);
            }
            _ => {}
        }
    }
    Some((pixmap, scale))
}

/// Draws one `F` (fill), `S` (stroke), `T` (text) or `I` (image) op line onto `pixmap`.
/// `source_over` draws with plain source-over whatever the op's compositing (for the
/// layer a shadow is cast from).
#[allow(clippy::too_many_arguments)]
fn draw_op(pixmap: &mut Pixmap, line: &str, images: &ImageMap, base: Transform, scale: f32, clip: Option<&Mask>, source_over: bool) {
    let mut f = line.split(' ');
    match f.next() {
        Some("F") => {
            let alpha = num(f.next());
            let blend = if source_over { f.next(); BlendMode::SourceOver } else { blend_mode(f.next()) };
            let token = f.next().unwrap_or("");
            if let Some(conic) = ConicSpec::parse(token, alpha) {
                let rule = fill_rule(f.next());
                let Some(path) = f.next().and_then(parse_path) else { return };
                conic.fill(pixmap, &path, rule, base, blend, clip);
                return;
            }
            let pattern = PatternFill::parse(token, images);
            let paint = match &pattern {
                Some(p) => p.paint(alpha, blend),
                None => paint_for(token, alpha, blend),
            };
            let Some(paint) = paint else { return };
            let rule = fill_rule(f.next());
            let Some(path) = f.next().and_then(parse_path) else { return };
            let band = pattern.as_ref().and_then(|p| p.band_mask(pixmap, base, clip));
            pixmap.fill_path(&path, &paint, rule, base, band.as_ref().or(clip));
        }
        Some("S") => {
            let alpha = num(f.next());
            let blend = if source_over { f.next(); BlendMode::SourceOver } else { blend_mode(f.next()) };
            let token = f.next().unwrap_or("");
            let conic = ConicSpec::parse(token, alpha);
            let pattern = if conic.is_some() { None } else { PatternFill::parse(token, images) };
            let paint = match (&conic, &pattern) {
                (Some(_), _) => None,
                (None, Some(p)) => p.paint(alpha, blend),
                (None, None) => paint_for(token, alpha, blend),
            };
            if conic.is_none() && paint.is_none() {
                return;
            }
            let mut stroke = Stroke {
                width: num(f.next()).max(0.0),
                ..Stroke::default()
            };
            stroke.line_cap = match f.next() {
                Some("round") => LineCap::Round,
                Some("square") => LineCap::Square,
                _ => LineCap::Butt,
            };
            stroke.line_join = match f.next() {
                Some("round") => LineJoin::Round,
                Some("bevel") => LineJoin::Bevel,
                _ => LineJoin::Miter,
            };
            stroke.miter_limit = num(f.next()).max(1.0);
            let dash = f.next().unwrap_or("-");
            let dash_offset = num(f.next());
            if dash != "-" {
                let arr: Vec<f32> = dash.split(',').filter_map(|v| v.parse().ok()).collect();
                stroke.dash = StrokeDash::new(arr, dash_offset);
            }
            if stroke.width <= 0.0 {
                return;
            }
            let Some(path) = f.next().and_then(parse_path) else { return };
            match (&conic, &paint) {
                (Some(c), _) => {
                    // Outline the stroke in device space, then fill it with the gradient.
                    let res = scale.max(0.01);
                    let dashed = match &stroke.dash {
                        Some(d) => path.clone().dash(d, res),
                        None => Some(path.clone()),
                    };
                    let Some(outline) = dashed.and_then(|p| p.stroke(&stroke, res)) else { return };
                    c.fill(pixmap, &outline, FillRule::Winding, base, blend, clip);
                }
                (None, Some(p)) => {
                    let band = pattern.as_ref().and_then(|pt| pt.band_mask(pixmap, base, clip));
                    pixmap.stroke_path(&path, p, &stroke, base, band.as_ref().or(clip))
                }
                (None, None) => {}
            }
        }
        Some("T") => {
            let alpha = num(f.next());
            let blend = if source_over { f.next(); BlendMode::SourceOver } else { blend_mode(f.next()) };
            let token = f.next().unwrap_or("");
            let Some(m) = f.next().and_then(matrix) else { return };
            let family = f.next().map(decode).unwrap_or_default();
            let weight = num(f.next()).clamp(100.0, 900.0) as u16;
            let italic = f.next() == Some("1");
            let size = num(f.next());
            let text = f.next().map(decode).unwrap_or_default();
            let spacing = num(f.next());
            let stroke_width = num(f.next()).max(0.0);
            let word_spacing = num(f.next());
            let fill = TextFill { token, images, base, spacing, word_spacing, stroke_width };
            draw_text(pixmap, base.pre_concat(m), &fill, alpha, blend, &family, weight, italic, size, &text, clip);
        }
        Some("I") => {
            let alpha = num(f.next());
            let blend = if source_over { f.next(); BlendMode::SourceOver } else { blend_mode(f.next()) };
            let Some(m) = f.next().and_then(matrix) else { return };
            let key = f.next().map(decode).unwrap_or_default();
            let rect: Vec<f32> = f
                .next()
                .unwrap_or("")
                .split(',')
                .map(|v| v.parse().unwrap_or(0.0))
                .collect();
            // imageSmoothingEnabled = false scales with nearest-neighbour pixels.
            let quality = if f.next() == Some("0") { FilterQuality::Nearest } else { FilterQuality::Bilinear };
            let Some(img) = images.get(key.trim()) else { return };
            draw_image(pixmap, base.pre_concat(m), img, &rect, alpha, blend, clip, quality);
        }
        _ => {}
    }
}

/// The context's shadow (`H <blur> <colour> <offset x> <offset y>`): the offsets are in
/// canvas pixels and not transformed; the blur is a Gaussian of half `shadowBlur`.
struct CanvasShadow {
    sigma: f32,
    color: [u8; 4],
    dx: f32,
    dy: f32,
}

impl CanvasShadow {
    fn parse(f: &mut std::str::Split<'_, char>, scale: f32) -> Option<Self> {
        let blur = num(f.next()).max(0.0);
        let css = f.next().map(decode).unwrap_or_default();
        let dx = num(f.next());
        let dy = num(f.next());
        let c = parse_css_color(css.trim())?;
        if c.a == 0 || (blur == 0.0 && dx == 0.0 && dy == 0.0) {
            return None;
        }
        Some(Self { sigma: blur / 2.0 * scale, color: [c.r, c.g, c.b, c.a], dx: dx * scale, dy: dy * scale })
    }

    /// Draws the shadow of `layer` (the shape alone) onto `pixmap`.
    fn cast(&self, pixmap: &mut Pixmap, layer: &Pixmap, blend: BlendMode, clip: Option<&Mask>) {
        let (w, h) = (layer.width(), layer.height());
        let mut buf = crate::filters::RgbaBuffer::new(w, h);
        let (ox, oy) = (self.dx.round() as i64, self.dy.round() as i64);
        let ca = self.color[3] as u32;
        let src = layer.data();
        for y in 0..h as i64 {
            let sy = y - oy;
            if sy < 0 || sy >= h as i64 {
                continue;
            }
            for x in 0..w as i64 {
                let sx = x - ox;
                if sx < 0 || sx >= w as i64 {
                    continue;
                }
                let a = src[((sy * w as i64 + sx) * 4 + 3) as usize] as u32;
                if a == 0 {
                    continue;
                }
                let i = ((y * w as i64 + x) * 4) as usize;
                buf.pixels[i..i + 4].copy_from_slice(&[self.color[0], self.color[1], self.color[2], ((a * ca + 127) / 255) as u8]);
            }
        }
        if self.sigma > 0.05 {
            crate::filters::apply_gaussian_blur(&mut buf, self.sigma, self.sigma);
        }
        let Some(img) = straight_to_pixmap(w, h, &buf.pixels) else { return };
        let paint = PixmapPaint { blend_mode: blend, ..PixmapPaint::default() };
        pixmap.draw_pixmap(0, 0, img.as_ref(), &paint, Transform::identity(), clip);
    }
}

fn put_pixels(pixmap: &mut Pixmap, x: i64, y: i64, w: u32, h: u32, data: &[u8]) {
    if data.len() < w as usize * h as usize * 4 {
        return;
    }
    let (pw, ph) = (pixmap.width() as i64, pixmap.height() as i64);
    let dst = pixmap.pixels_mut();
    for row in 0..h as i64 {
        let dy = y + row;
        if dy < 0 || dy >= ph {
            continue;
        }
        for col in 0..w as i64 {
            let dx = x + col;
            if dx < 0 || dx >= pw {
                continue;
            }
            let i = ((row * w as i64 + col) * 4) as usize;
            let a = data[i + 3];
            let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
            if let Some(px) = PremultipliedColorU8::from_rgba(pm(data[i]), pm(data[i + 1]), pm(data[i + 2]), a) {
                dst[(dy * pw + dx) as usize] = px;
            }
        }
    }
}

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|&c| c != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for (k, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * k);
        }
        let n = chunk.len().saturating_sub(1);
        for k in 0..n {
            out.push((acc >> (16 - 8 * k)) as u8);
        }
    }
    Some(out)
}

fn num(s: Option<&str>) -> f32 {
    s.and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(0.0)
}

fn fill_rule(s: Option<&str>) -> FillRule {
    if s == Some("evenodd") {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

fn matrix(s: &str) -> Option<Transform> {
    let v: Vec<f32> = s.split(',').filter_map(|x| x.parse().ok()).collect();
    if v.len() != 6 || v.iter().any(|x| !x.is_finite()) {
        return None;
    }
    Some(Transform::from_row(v[0], v[1], v[2], v[3], v[4], v[5]))
}

/// Minimal percent-decoder for `encodeURIComponent` output.
fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn blend_mode(s: Option<&str>) -> BlendMode {
    match s.map(decode).as_deref() {
        Some("destination-over") => BlendMode::DestinationOver,
        Some("source-in") => BlendMode::SourceIn,
        Some("source-out") => BlendMode::SourceOut,
        Some("source-atop") => BlendMode::SourceAtop,
        Some("destination-in") => BlendMode::DestinationIn,
        Some("destination-out") => BlendMode::DestinationOut,
        Some("destination-atop") => BlendMode::DestinationAtop,
        Some("lighter") => BlendMode::Plus,
        Some("copy") => BlendMode::Source,
        Some("xor") => BlendMode::Xor,
        Some("multiply") => BlendMode::Multiply,
        Some("screen") => BlendMode::Screen,
        Some("overlay") => BlendMode::Overlay,
        Some("darken") => BlendMode::Darken,
        Some("lighten") => BlendMode::Lighten,
        Some("color-dodge") => BlendMode::ColorDodge,
        Some("color-burn") => BlendMode::ColorBurn,
        Some("hard-light") => BlendMode::HardLight,
        Some("soft-light") => BlendMode::SoftLight,
        Some("difference") => BlendMode::Difference,
        Some("exclusion") => BlendMode::Exclusion,
        Some("hue") => BlendMode::Hue,
        Some("saturation") => BlendMode::Saturation,
        Some("color") => BlendMode::Color,
        Some("luminosity") => BlendMode::Luminosity,
        _ => BlendMode::SourceOver,
    }
}

fn parse_path(s: &str) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let mut started = false;
    for seg in s.split(';') {
        let mut parts = seg.split(',');
        let cmd = parts.next()?;
        let v: Vec<f32> = parts.filter_map(|x| x.parse().ok()).collect();
        match (cmd, v.len()) {
            ("M", 2) => {
                pb.move_to(v[0], v[1]);
                started = true;
            }
            ("L", 2) => {
                if !started {
                    pb.move_to(v[0], v[1]);
                    started = true;
                } else {
                    pb.line_to(v[0], v[1]);
                }
            }
            ("Q", 4) if started => pb.quad_to(v[0], v[1], v[2], v[3]),
            ("C", 6) if started => pb.cubic_to(v[0], v[1], v[2], v[3], v[4], v[5]),
            ("Z", _) if started => pb.close(),
            _ => {}
        }
    }
    pb.finish()
}

fn color_of(css: &str, alpha: f32) -> Option<Color> {
    let c = parse_css_color(css.trim())?;
    let a = (c.a as f32 / 255.0) * alpha.clamp(0.0, 1.0);
    Some(Color::from_rgba8(c.r, c.g, c.b, (a * 255.0).round() as u8))
}

/// A canvas conic gradient (`createConicGradient(startAngle, x, y)`), style token
/// `k:<startAngle>,<x>,<y>:<matrix>;<offset>|<colour>;...`. tiny-skia has no conic shader,
/// so the gradient is evaluated per pixel into a layer that is drawn through the shape mask.
struct ConicSpec {
    start: f32,
    cx: f32,
    cy: f32,
    /// Device -> gradient (user) space.
    inv: Transform,
    /// Sorted (offset, straight RGBA in 0..1).
    stops: Vec<(f32, [f32; 4])>,
}

impl ConicSpec {
    fn parse(token: &str, alpha: f32) -> Option<ConicSpec> {
        if !token.starts_with("k%3A") && !token.starts_with("k:") {
            return None;
        }
        let style = decode(token);
        let mut parts = style.split(';');
        let mut head = parts.next()?.splitn(3, ':');
        if head.next()? != "k" {
            return None;
        }
        let c: Vec<f32> = head.next()?.split(',').filter_map(|x| x.parse().ok()).collect();
        if c.len() != 3 {
            return None;
        }
        let inv = matrix(head.next()?)?.invert()?;
        let mut stops: Vec<(f32, [f32; 4])> = Vec::new();
        for stop in parts {
            let Some((off, css)) = stop.split_once('|') else { continue };
            if let (Ok(o), Some(col)) = (off.parse::<f32>(), color_of(css, alpha)) {
                stops.push((o.clamp(0.0, 1.0), [col.red(), col.green(), col.blue(), col.alpha()]));
            }
        }
        if stops.is_empty() {
            return None;
        }
        // Stable sort keeps the insertion order of equal offsets (hard colour stops).
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        Some(ConicSpec { start: c[0], cx: c[1], cy: c[2], inv, stops })
    }

    /// Gradient position (0..1) of a user-space point: turns clockwise from `start`,
    /// measured from the positive x axis (canvas y points down).
    fn t_at(&self, x: f32, y: f32) -> f32 {
        let turns = ((y - self.cy).atan2(x - self.cx) - self.start) / std::f32::consts::TAU;
        turns - turns.floor()
    }

    fn color_at(&self, t: f32) -> [f32; 4] {
        let s = &self.stops;
        if t <= s[0].0 {
            return s[0].1;
        }
        for w in s.windows(2) {
            let (o0, c0) = w[0];
            let (o1, c1) = w[1];
            if t <= o1 {
                if o1 <= o0 {
                    return c1;
                }
                let k = (t - o0) / (o1 - o0);
                return [0, 1, 2, 3].map(|i| c0[i] + (c1[i] - c0[i]) * k);
            }
        }
        s[s.len() - 1].1
    }

    fn fill(&self, pixmap: &mut Pixmap, path: &Path, rule: FillRule, base: Transform, blend: BlendMode, clip: Option<&Mask>) {
        let (pw, ph) = (pixmap.width(), pixmap.height());
        let Some(mut mask) = Mask::new(pw, ph) else { return };
        mask.fill_path(path, rule, true, base);
        // Only the shape's bounding box needs colour.
        let b = path.bounds();
        let to_px = |v: f32, max: u32| (v.max(0.0) as u32).min(max);
        let (sx, sy) = (base.sx, base.sy);
        let x0 = to_px((b.left() * sx).floor(), pw);
        let y0 = to_px((b.top() * sy).floor(), ph);
        let x1 = to_px((b.right() * sx).ceil() + 1.0, pw);
        let y1 = to_px((b.bottom() * sy).ceil() + 1.0, ph);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let Some(mut layer) = Pixmap::new(pw, ph) else { return };
        let data = layer.pixels_mut();
        for py in y0..y1 {
            for px in x0..x1 {
                // Pixel centre in canvas device space (undo the bitmap down-scale), then user space.
                let mut p = Point::from_xy((px as f32 + 0.5) / sx, (py as f32 + 0.5) / sy);
                self.inv.map_points(std::slice::from_mut(&mut p));
                let c = self.color_at(self.t_at(p.x, p.y));
                let a = c[3].clamp(0.0, 1.0);
                let q = |v: f32| (v.clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8;
                let a8 = (a * 255.0 + 0.5) as u8;
                if let Some(px_c) = PremultipliedColorU8::from_rgba(q(c[0]).min(a8), q(c[1]).min(a8), q(c[2]).min(a8), a8) {
                    data[(py * pw + px) as usize] = px_c;
                }
            }
        }
        if let Some(c) = clip {
            let mut m = mask.clone();
            let md = m.data_mut();
            for (d, s) in md.iter_mut().zip(c.data()) {
                *d = ((*d as u16 * *s as u16 + 127) / 255) as u8;
            }
            mask = m;
        }
        let paint = PixmapPaint { blend_mode: blend, ..PixmapPaint::default() };
        pixmap.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), Some(&mask));
    }
}

/// A `createPattern()` style: `p:<repetition>:<matrix>:<image key>`, where the matrix
/// maps pattern space (the image's pixels) to canvas user space, the current transform
/// times the pattern's `setTransform()`.
struct PatternFill {
    tile: Pixmap,
    /// `repeat`, `repeat-x`, `repeat-y` or `no-repeat`.
    repeat_x: bool,
    repeat_y: bool,
    m: Transform,
}

impl PatternFill {
    fn parse(token: &str, images: &ImageMap) -> Option<Self> {
        let style = decode(token);
        let rest = style.strip_prefix("p:")?;
        let mut parts = rest.splitn(3, ':');
        let rep = parts.next()?;
        let m = matrix(parts.next()?)?;
        let img = images.get(parts.next()?.trim())?;
        let tile = straight_to_pixmap(img.width, img.height, &img.rgba_pixels)?;
        let (repeat_x, repeat_y) = match rep {
            "repeat-x" => (true, false),
            "repeat-y" => (false, true),
            "no-repeat" => (false, false),
            _ => (true, true),
        };
        Some(Self { tile, repeat_x, repeat_y, m })
    }

    fn paint(&self, alpha: f32, blend: BlendMode) -> Option<Paint<'_>> {
        let mut paint = Paint { anti_alias: true, blend_mode: blend, ..Paint::default() };
        paint.shader = Pattern::new(self.tile.as_ref(), SpreadMode::Repeat, FilterQuality::Bilinear, alpha.clamp(0.0, 1.0), self.m);
        Some(paint)
    }

    /// For a pattern that does not repeat both ways, a mask of the band (or the single
    /// tile) it covers, combined with `clip`; None when it repeats both ways.
    fn band_mask(&self, target: &Pixmap, base: Transform, clip: Option<&Mask>) -> Option<Mask> {
        if self.repeat_x && self.repeat_y {
            return None;
        }
        const FAR: f32 = 1.0e6;
        let (w, h) = (self.tile.width() as f32, self.tile.height() as f32);
        let (x, rw) = if self.repeat_x { (-FAR, 2.0 * FAR) } else { (0.0, w) };
        let (y, rh) = if self.repeat_y { (-FAR, 2.0 * FAR) } else { (0.0, h) };
        let mut mask = Mask::new(target.width(), target.height())?;
        let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, rw, rh)?);
        mask.fill_path(&rect, FillRule::Winding, true, base.pre_concat(self.m));
        if let Some(c) = clip {
            for (d, s) in mask.data_mut().iter_mut().zip(c.data()) {
                *d = ((*d as u16 * *s as u16 + 127) / 255) as u8;
            }
        }
        Some(mask)
    }
}

/// Builds the shader for a style token: `c:<css colour>`, or a gradient
/// `l|r:<coords>:<matrix>;<offset>|<colour>;...`.
fn paint_for(token: &str, alpha: f32, blend: BlendMode) -> Option<Paint<'static>> {
    let style = decode(token);
    let mut paint = Paint {
        anti_alias: true,
        blend_mode: blend,
        ..Paint::default()
    };
    if let Some(css) = style.strip_prefix("c:") {
        paint.set_color(color_of(css, alpha)?);
        return Some(paint);
    }
    let mut parts = style.split(';');
    let head = parts.next()?;
    let mut head_parts = head.splitn(3, ':');
    let kind = head_parts.next()?;
    let coords: Vec<f32> = head_parts.next()?.split(',').filter_map(|x| x.parse().ok()).collect();
    let m = matrix(head_parts.next()?)?;
    let mut colors: Vec<(f32, Color)> = Vec::new();
    for stop in parts {
        let Some((off, css)) = stop.split_once('|') else { continue };
        if let (Ok(o), Some(c)) = (off.parse::<f32>(), color_of(css, alpha)) {
            colors.push((o.clamp(0.0, 1.0), c));
        }
    }
    let (_, last) = *colors.last()?;
    if colors.len() == 1 {
        paint.set_color(last);
        return Some(paint);
    }
    let stops: Vec<GradientStop> = colors.iter().map(|(o, c)| GradientStop::new(*o, *c)).collect();
    paint.shader = match (kind, coords.len()) {
        ("l", 4) => LinearGradient::new(
            Point::from_xy(coords[0], coords[1]),
            Point::from_xy(coords[2], coords[3]),
            stops,
            SpreadMode::Pad,
            m,
        ),
        ("r", 6) => RadialGradient::new(
            Point::from_xy(coords[0], coords[1]),
            coords[2].max(0.0),
            Point::from_xy(coords[3], coords[4]),
            coords[5].max(0.0),
            stops,
            SpreadMode::Pad,
            m,
        ),
        _ => None,
    }
    // Degenerate gradients (zero length) paint their last colour.
    .unwrap_or(Shader::SolidColor(last));
    Some(paint)
}

/// What a text op paints its glyphs with: the style token and what a gradient or
/// pattern fill needs.
struct TextFill<'a> {
    token: &'a str,
    images: &'a ImageMap,
    base: Transform,
    /// `letterSpacing` in px, added after each character.
    spacing: f32,
    /// `wordSpacing` in px, added after each space.
    word_spacing: f32,
    /// `strokeText`'s line width; 0 for `fillText`.
    stroke_width: f32,
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    pixmap: &mut Pixmap,
    m: Transform,
    fill: &TextFill<'_>,
    alpha: f32,
    blend: BlendMode,
    family: &str,
    weight: u16,
    italic: bool,
    size: f32,
    text: &str,
    clip: Option<&Mask>,
) {
    if text.is_empty() || !(size > 0.5 && size < 2000.0) {
        return;
    }
    // A solid colour paints the glyphs directly; a gradient or pattern fills through the
    // glyphs' coverage.
    let style = decode(fill.token);
    let solid = style.strip_prefix("c:").map(|css| parse_css_color(css.trim()));
    let color = match solid {
        Some(c) => c,
        None => Some(Rgba::new(255, 255, 255, 255)),
    };
    let Some(color) = color else { return };
    let families: Vec<String> = family
        .split(',')
        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|f| !f.is_empty())
        .collect();
    let font = nirvana_font::resolve_font(&families, weight, italic);
    // `wordSpacing` widens each space: the text is drawn a word at a time, each piece
    // shifted by the extra space before it.
    let mut pieces: Vec<(&str, f32)> = Vec::new();
    let mut x = 0.0f32;
    if fill.word_spacing.abs() < 0.001 {
        pieces.push((text, 0.0));
    } else {
        for piece in text.split_inclusive([' ', '\u{a0}']) {
            pieces.push((piece, x));
            x += nirvana_font::measure_run(&font, piece, size, fill.spacing) + fill.spacing;
            if piece.ends_with([' ', '\u{a0}']) {
                x += fill.word_spacing;
            }
        }
    }
    let width = if pieces.len() > 1 {
        x - fill.spacing
    } else {
        nirvana_font::measure_run(&font, text, size, fill.spacing)
    }
    .max(0.0);
    // strokeText outlines the glyphs: the ring between their coverage grown and shrunk
    // by half the line width (drawn with room for it on every side).
    let pad = if fill.stroke_width > 0.0 { (fill.stroke_width / 2.0).ceil().min(64.0) } else { 0.0 };
    let tw = (width.ceil() as u32 + 4 + 2 * pad as u32).min(8192);
    let th = ((size * 1.6).ceil() as u32 + 2 + 2 * pad as u32).min(4096);
    let mut layer = crate::canvas::Canvas::new(tw, th);
    let opaque = Rgba::new(color.r, color.g, color.b, color.a);
    for (piece, dx) in &pieces {
        layer.draw_text(&font, piece, pad + dx.max(0.0), pad, size, opaque, fill.spacing, false, false);
    }
    let m = m.pre_translate(-pad, -pad);
    if fill.stroke_width > 0.0 {
        use crate::filters::{FeMorphology, MorphologyOp, RgbaBuffer};
        let half = fill.stroke_width / 2.0;
        let mut grown = RgbaBuffer::from_vec(tw, th, layer.pixels.clone());
        FeMorphology { op: MorphologyOp::Dilate, radius_x: half.ceil() as u32, radius_y: half.ceil() as u32 }.apply(&mut grown);
        let mut shrunk = RgbaBuffer::from_vec(tw, th, layer.pixels.clone());
        FeMorphology { op: MorphologyOp::Erode, radius_x: half.floor() as u32, radius_y: half.floor() as u32 }.apply(&mut shrunk);
        for (i, px) in layer.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[3] = grown.pixels[i * 4 + 3].saturating_sub(shrunk.pixels[i * 4 + 3]);
            if px[3] > 0 {
                px[..3].copy_from_slice(&[opaque.r, opaque.g, opaque.b]);
            }
        }
    }
    let Some(src) = straight_to_pixmap(tw, th, &layer.pixels) else { return };
    if solid.is_some() {
        let paint = PixmapPaint {
            opacity: alpha.clamp(0.0, 1.0),
            blend_mode: blend,
            quality: FilterQuality::Bilinear,
        };
        pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, m, clip);
        return;
    }
    let Some(mut cover) = Pixmap::new(pixmap.width(), pixmap.height()) else { return };
    let coverage = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
    cover.draw_pixmap(0, 0, src.as_ref(), &coverage, m, None);
    let mut mask = Mask::from_pixmap(cover.as_ref(), tiny_skia::MaskType::Alpha);
    if let Some(c) = clip {
        for (d, s) in mask.data_mut().iter_mut().zip(c.data()) {
            *d = ((*d as u16 * *s as u16 + 127) / 255) as u8;
        }
    }
    let pattern = PatternFill::parse(fill.token, fill.images);
    let paint = match &pattern {
        Some(p) => p.paint(alpha, blend),
        None => paint_for(fill.token, alpha, blend),
    };
    let Some(paint) = paint else { return };
    if let Some(band) = pattern.as_ref().and_then(|p| p.band_mask(pixmap, fill.base, Some(&mask))) {
        mask = band;
    }
    let (sx, sy) = (fill.base.sx.max(1e-6), fill.base.sy.max(1e-6));
    let Some(area) = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32 / sx, pixmap.height() as f32 / sy) else { return };
    pixmap.fill_rect(area, &paint, fill.base, Some(&mask));
}

#[allow(clippy::too_many_arguments)]
fn draw_image(
    pixmap: &mut Pixmap,
    m: Transform,
    img: &DecodedImage,
    rect: &[f32],
    alpha: f32,
    blend: BlendMode,
    clip: Option<&Mask>,
    quality: FilterQuality,
) {
    let (iw, ih) = (img.width as f32, img.height as f32);
    if iw < 1.0 || ih < 1.0 || rect.len() != 6 {
        return;
    }
    let (mut sx, mut sy, mut sw, mut sh) = (rect[0], rect[1], rect[2], rect[3]);
    if sw < 0.0 || sh < 0.0 {
        sx = 0.0;
        sy = 0.0;
        sw = iw;
        sh = ih;
    }
    let dw = if rect[4] < 0.0 { sw } else { rect[4] };
    let dh = if rect[5] < 0.0 { sh } else { rect[5] };
    // Crop the source rectangle (clamped to the image).
    let x0 = sx.max(0.0).floor() as u32;
    let y0 = sy.max(0.0).floor() as u32;
    let x1 = (sx + sw).min(iw).ceil().max(0.0) as u32;
    let y1 = (sy + sh).min(ih).ceil().max(0.0) as u32;
    if x1 <= x0 || y1 <= y0 || sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let (cw, ch) = (x1 - x0, y1 - y0);
    let mut buf = Vec::with_capacity((cw * ch * 4) as usize);
    let stride = img.width as usize * 4;
    for y in y0..y1 {
        let start = y as usize * stride + x0 as usize * 4;
        buf.extend_from_slice(&img.rgba_pixels[start..start + cw as usize * 4]);
    }
    let Some(src) = straight_to_pixmap(cw, ch, &buf) else { return };
    let t = m
        .pre_scale(dw / sw, dh / sh)
        .pre_translate(x0 as f32 - sx, y0 as f32 - sy);
    let paint = PixmapPaint {
        opacity: alpha.clamp(0.0, 1.0),
        blend_mode: blend,
        quality,
    };
    pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, t, clip);
}

/// Straight-alpha RGBA bytes to a premultiplied tiny-skia pixmap.
fn straight_to_pixmap(w: u32, h: u32, rgba: &[u8]) -> Option<Pixmap> {
    let mut data = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3] as u32;
        let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
        data.extend_from_slice(&[pm(px[0]), pm(px[1]), pm(px[2]), px[3]]);
    }
    Pixmap::from_vec(data, IntSize::from_wh(w, h)?)
}
