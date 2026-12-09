//! Colour glyphs: COLR v0/v1 layered vector glyphs (Segoe UI Emoji, Noto COLRv1 emoji,
//! colour icon fonts) painted with tiny-skia, and CBDT / sbix embedded PNG bitmaps
//! (Noto Color Emoji on Android, Apple Color Emoji) scaled to the font size.

use crate::rasterizer::GlyphBitmap;
use std::sync::Arc;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pixmap, Point, RadialGradient,
    Shader, SpreadMode, Transform,
};
use ttf_parser::colr::{self, CompositeMode, Painter};
use ttf_parser::{Face, GlyphId, RgbaColor};

/// True when the face carries colour glyph tables.
pub fn has_color_tables(face: &Face) -> bool {
    let t = face.tables();
    t.colr.is_some() || t.sbix.is_some() || t.cbdt.is_some() || t.svg.is_some()
}

/// Renders `gid` as a colour glyph at `px` pixels per em, or `None` when the glyph has
/// no colour data (the caller falls back to the outline).
pub fn rasterize_color(face: &Face, gid: GlyphId, px: f32, upem: f32) -> Option<GlyphBitmap> {
    let scale = px / upem.max(1.0);
    let advance = face.glyph_hor_advance(gid).map_or(px, |a| a as f32 * scale);
    if face.is_color_glyph(gid) {
        return paint_colr(face, gid, px, scale, advance);
    }
    raster_image(face, gid, px, advance)
}

/// Embedded PNG (CBDT/sbix), scaled from its strike size to `px`.
fn raster_image(face: &Face, gid: GlyphId, px: f32, advance: f32) -> Option<GlyphBitmap> {
    let img = face.glyph_raster_image(gid, px.round().clamp(1.0, 65535.0) as u16)?;
    if img.format != ttf_parser::RasterImageFormat::PNG {
        return None;
    }
    let src = Pixmap::decode_png(img.data).ok()?;
    let k = px / img.pixels_per_em.max(1) as f32;
    let w = ((src.width() as f32 * k).round() as u32).max(1);
    let h = ((src.height() as f32 * k).round() as u32).max(1);
    let mut dst = Pixmap::new(w, h)?;
    let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_scale(k, k), None);
    // The image's x/y are its left bearing and the offset of its bottom from the baseline.
    let xmin = (img.x as f32 * k).round() as i32;
    let ymin = (img.y as f32 * k).round() as i32;
    // An sbix/CBDT advance is often the image width; keep the font's advance.
    Some(finish(dst, xmin, ymin, advance))
}

/// Converts a premultiplied pixmap into a colour `GlyphBitmap` (straight RGBA).
fn finish(pm: Pixmap, xmin: i32, ymin: i32, advance: f32) -> GlyphBitmap {
    let mut rgba = Vec::with_capacity(pm.data().len());
    let mut alpha = Vec::with_capacity(pm.data().len() / 4);
    for p in pm.pixels() {
        let c = p.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
        alpha.push(c.alpha());
    }
    GlyphBitmap {
        width: pm.width() as usize,
        height: pm.height() as usize,
        xmin,
        ymin,
        advance_width: advance,
        alpha_mask: alpha,
        color: Some(Arc::new(rgba)),
    }
}

fn paint_colr(face: &Face, gid: GlyphId, px: f32, scale: f32, advance: f32) -> Option<GlyphBitmap> {
    // Paint into an em box (plus the descender) with a margin; empty edges are cropped.
    let asc = face.ascender() as f32 * scale;
    let desc = face.descender() as f32 * scale;
    let margin = (px * 0.25).ceil();
    let w = (advance.max(px) + 2.0 * margin).ceil() as u32;
    let h = (asc - desc + 2.0 * margin).ceil() as u32;
    let base = Transform::from_row(scale, 0.0, 0.0, -scale, margin, margin + asc);
    let mut p = Paint2 {
        face,
        layers: vec![Pixmap::new(w.max(1), h.max(1))?],
        modes: Vec::new(),
        clips: Vec::new(),
        transforms: vec![base],
        path: None,
        w: w.max(1),
        h: h.max(1),
    };
    face.paint_color_glyph(gid, 0, RgbaColor::new(0, 0, 0, 255), &mut p)?;
    let pm = p.layers.into_iter().next()?;
    // Crop to the painted pixels.
    let (pw, ph) = (pm.width() as usize, pm.height() as usize);
    let data = pm.data();
    let (mut x0, mut y0, mut x1, mut y1) = (pw, ph, 0usize, 0usize);
    for y in 0..ph {
        for x in 0..pw {
            if data[(y * pw + x) * 4 + 3] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut out = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32)?;
    out.draw_pixmap(-(x0 as i32), -(y0 as i32), pm.as_ref(), &tiny_skia::PixmapPaint::default(), Transform::identity(), None);
    // Pixel row `margin + asc` is the baseline.
    let baseline = (margin + asc).round() as i32;
    let xmin = x0 as i32 - margin as i32;
    let ymin = baseline - y1 as i32;
    Some(finish(out, xmin, ymin, advance))
}

struct Paint2<'a, 'f> {
    face: &'f Face<'a>,
    layers: Vec<Pixmap>,
    modes: Vec<CompositeMode>,
    clips: Vec<Mask>,
    transforms: Vec<Transform>,
    /// Outline set by `outline_glyph` (in pixmap space), used by the next clip.
    path: Option<tiny_skia::Path>,
    w: u32,
    h: u32,
}

struct Sink(PathBuilder);

impl ttf_parser::OutlineBuilder for Sink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

fn color(c: RgbaColor) -> Color {
    Color::from_rgba8(c.red, c.green, c.blue, c.alpha)
}

fn stops<'a>(it: impl Iterator<Item = colr::ColorStop>) -> Vec<GradientStop> {
    it.map(|s| GradientStop::new(s.stop_offset, color(s.color))).collect()
}

fn spread(e: colr::GradientExtend) -> SpreadMode {
    match e {
        colr::GradientExtend::Pad => SpreadMode::Pad,
        colr::GradientExtend::Repeat => SpreadMode::Repeat,
        colr::GradientExtend::Reflect => SpreadMode::Reflect,
    }
}

fn blend(m: CompositeMode) -> BlendMode {
    use CompositeMode as C;
    match m {
        C::Clear => BlendMode::Clear,
        C::Source => BlendMode::Source,
        C::Destination => BlendMode::Destination,
        C::SourceOver => BlendMode::SourceOver,
        C::DestinationOver => BlendMode::DestinationOver,
        C::SourceIn => BlendMode::SourceIn,
        C::DestinationIn => BlendMode::DestinationIn,
        C::SourceOut => BlendMode::SourceOut,
        C::DestinationOut => BlendMode::DestinationOut,
        C::SourceAtop => BlendMode::SourceAtop,
        C::DestinationAtop => BlendMode::DestinationAtop,
        C::Xor => BlendMode::Xor,
        C::Plus => BlendMode::Plus,
        C::Screen => BlendMode::Screen,
        C::Overlay => BlendMode::Overlay,
        C::Darken => BlendMode::Darken,
        C::Lighten => BlendMode::Lighten,
        C::ColorDodge => BlendMode::ColorDodge,
        C::ColorBurn => BlendMode::ColorBurn,
        C::HardLight => BlendMode::HardLight,
        C::SoftLight => BlendMode::SoftLight,
        C::Difference => BlendMode::Difference,
        C::Exclusion => BlendMode::Exclusion,
        C::Multiply => BlendMode::Multiply,
        C::Hue => BlendMode::Hue,
        C::Saturation => BlendMode::Saturation,
        C::Color => BlendMode::Color,
        C::Luminosity => BlendMode::Luminosity,
    }
}

impl<'a, 'f> Paint2<'a, 'f> {
    fn ts(&self) -> Transform {
        *self.transforms.last().unwrap_or(&Transform::identity())
    }

    fn mask(&self) -> Option<&Mask> {
        self.clips.last()
    }

    fn fill_shader(&mut self, shader: Shader) {
        let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, self.w as f32, self.h as f32);
        let Some(rect) = rect else { return };
        let paint = Paint { shader, anti_alias: true, ..Default::default() };
        let mask = self.clips.last().cloned();
        if let Some(top) = self.layers.last_mut() {
            top.fill_rect(rect, &paint, Transform::identity(), mask.as_ref());
        }
    }
}

impl<'a, 'f> Painter<'a> for Paint2<'a, 'f> {
    fn outline_glyph(&mut self, glyph_id: GlyphId) {
        let mut sink = Sink(PathBuilder::new());
        self.path = self
            .face
            .outline_glyph(glyph_id, &mut sink)
            .and_then(|_| sink.0.finish())
            .and_then(|p| p.transform(self.ts()));
    }

    fn paint(&mut self, paint: colr::Paint<'a>) {
        let ts = self.ts();
        let shader = match paint {
            colr::Paint::Solid(c) => Shader::SolidColor(color(c)),
            colr::Paint::LinearGradient(g) => {
                let st = stops(g.stops(0, &[]));
                LinearGradient::new(Point::from_xy(g.x0, g.y0), Point::from_xy(g.x1, g.y1), st, spread(g.extend), ts)
                    .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
            }
            colr::Paint::RadialGradient(g) => {
                let st = stops(g.stops(0, &[]));
                RadialGradient::new(Point::from_xy(g.x0, g.y0), g.r0, Point::from_xy(g.x1, g.y1), g.r1, st, spread(g.extend), ts)
                    .unwrap_or(Shader::SolidColor(Color::TRANSPARENT))
            }
            colr::Paint::SweepGradient(g) => {
                // tiny-skia has no sweep gradient: use the mid stop colour.
                let st: Vec<colr::ColorStop> = g.stops(0, &[]).collect();
                let c = st.get(st.len() / 2).map(|s| color(s.color)).unwrap_or(Color::BLACK);
                Shader::SolidColor(c)
            }
        };
        self.fill_shader(shader);
    }

    fn push_clip(&mut self) {
        let mut m = Mask::new(self.w, self.h).unwrap_or_else(|| Mask::new(1, 1).expect("1x1 mask"));
        if let Some(path) = &self.path {
            m.fill_path(path, FillRule::Winding, true, Transform::identity());
        }
        if let Some(prev) = self.mask() {
            // Intersect with the enclosing clip.
            let data: Vec<u8> = m.data().iter().zip(prev.data()).map(|(a, b)| ((*a as u16 * *b as u16) / 255) as u8).collect();
            m.data_mut().copy_from_slice(&data);
        }
        self.clips.push(m);
    }

    fn push_clip_box(&mut self, b: colr::ClipBox) {
        let mut pb = PathBuilder::new();
        if let Some(r) = tiny_skia::Rect::from_ltrb(b.x_min, b.y_min, b.x_max, b.y_max) {
            pb.push_rect(r);
        }
        self.path = pb.finish().and_then(|p| p.transform(self.ts()));
        self.push_clip();
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        if let Some(pm) = Pixmap::new(self.w, self.h) {
            self.layers.push(pm);
            self.modes.push(mode);
        }
    }

    fn pop_layer(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        let top = self.layers.pop().expect("layer");
        let mode = self.modes.pop().unwrap_or(CompositeMode::SourceOver);
        if let Some(under) = self.layers.last_mut() {
            let paint = tiny_skia::PixmapPaint { blend_mode: blend(mode), ..Default::default() };
            under.draw_pixmap(0, 0, top.as_ref(), &paint, Transform::identity(), None);
        }
    }

    fn push_transform(&mut self, t: ttf_parser::Transform) {
        let m = Transform::from_row(t.a, t.b, t.c, t.d, t.e, t.f);
        let next = self.ts().pre_concat(m);
        self.transforms.push(next);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }
}
