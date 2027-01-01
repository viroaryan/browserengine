//! Glyph rasterization and glyph bitmap extraction.

use crate::font::Font;
use std::sync::Arc;

/// Rasterized 8-bit alpha coverage mask and placement metrics for a glyph.
#[derive(Debug, Clone)]
pub struct GlyphBitmap {
    pub width: usize,
    pub height: usize,
    pub xmin: i32,
    pub ymin: i32,
    pub advance_width: f32,
    pub alpha_mask: Vec<u8>,
    /// Straight RGBA pixels of a colour glyph (emoji); `None` for ordinary glyphs, which
    /// take the text colour through `alpha_mask`.
    pub color: Option<Arc<Vec<u8>>>,
}

impl Font {
    /// Rasterizes a single character glyph into an 8-bit alpha mask at the given font size.
    pub fn rasterize_glyph(&self, c: char, font_size_px: f32) -> GlyphBitmap {
        (*self.rasterize_glyph_cached(c, font_size_px)).clone()
    }

    /// Returns a cached `Arc<GlyphBitmap>` for `(c, font_size_px)` quantized to 0.5px steps.
    pub fn rasterize_glyph_cached(&self, c: char, font_size_px: f32) -> Arc<GlyphBitmap> {
        let q_size = (font_size_px.clamp(4.0, 256.0) * 2.0).round() as u16;
        let key = (c, q_size);
        if let Ok(cache) = self.glyph_cache.lock()
            && let Some(hit) = cache.get(&key)
        {
            return Arc::clone(hit);
        }
        let snapped_px = q_size as f32 * 0.5;
        if self.is_instance() || self.has_color() {
            let gid = self.varied_face().and_then(|f| f.glyph_index(c)).map_or(0, |g| g.0);
            return self.rasterize_glyph_index_cached(gid, font_size_px);
        }
        let (metrics, alpha_mask) = self.inner().rasterize(c, snapped_px);
        let bmp = Arc::new(GlyphBitmap {
            width: metrics.width,
            height: metrics.height,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance_width: metrics.advance_width,
            alpha_mask,
            color: None,
        });
        if let Ok(mut cache) = self.glyph_cache.lock() {
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(key, Arc::clone(&bmp));
        }
        bmp
    }

    /// Returns a cached `Arc<GlyphBitmap>` for an OpenType shaped `glyph_id`
    /// at `font_size_px` quantized to 0.5px steps.
    pub fn rasterize_glyph_index_cached(
        &self,
        glyph_id: u16,
        font_size_px: f32,
    ) -> Arc<GlyphBitmap> {
        let q_size = (font_size_px.clamp(4.0, 512.0) * 2.0).round() as u16;
        let key = (glyph_id, q_size);
        if let Ok(cache) = self.indexed_glyph_cache.lock()
            && let Some(hit) = cache.get(&key)
        {
            return Arc::clone(hit);
        }
        let snapped_px = q_size as f32 * 0.5;
        let color = if self.has_color() {
            self.varied_face()
                .and_then(|f| crate::color::rasterize_color(&f, ttf_parser::GlyphId(glyph_id), snapped_px, self.units_per_em()))
        } else {
            None
        };
        let bmp = Arc::new(if let Some(c) = color {
            c
        } else if self.is_instance() {
            self.rasterize_varied(glyph_id, snapped_px)
        } else {
            let (metrics, alpha_mask) = self.inner().rasterize_indexed(glyph_id, snapped_px);
            GlyphBitmap {
                width: metrics.width,
                height: metrics.height,
                xmin: metrics.xmin,
                ymin: metrics.ymin,
                advance_width: metrics.advance_width,
                alpha_mask,
                color: None,
            }
        });
        if let Ok(mut cache) = self.indexed_glyph_cache.lock() {
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(key, Arc::clone(&bmp));
        }
        bmp
    }
}

/// Collects a glyph outline into a tiny-skia path, scaled to px with y pointing down and
/// moved by `(dx, dy)` px (the pen position of a glyph in a run).
struct PathSink {
    pb: tiny_skia::PathBuilder,
    scale: f32,
    dx: f32,
    dy: f32,
}

impl ttf_parser::OutlineBuilder for PathSink {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.dx + x * self.scale, self.dy - y * self.scale);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.dx + x * self.scale, self.dy - y * self.scale);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (s, dx, dy) = (self.scale, self.dx, self.dy);
        self.pb.quad_to(dx + x1 * s, dy - y1 * s, dx + x * s, dy - y * s);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (s, dx, dy) = (self.scale, self.dx, self.dy);
        self.pb.cubic_to(dx + x1 * s, dy - y1 * s, dx + x2 * s, dy - y2 * s, dx + x * s, dy - y * s);
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

impl Font {
    /// The outline of `text` shaped by this face at `px`, as one path with its baseline
    /// at y = 0 and its pen starting at x = 0, plus the run's advance width. Used for SVG
    /// `<text>`, which is filled and stroked like any other shape. `None` for the path
    /// when no glyph has an outline (spaces only, or a face without outlines).
    pub fn text_outline(&self, text: &str, px: f32) -> (Option<tiny_skia::Path>, f32) {
        let scale = px / self.units_per_em().max(1.0);
        let Some(face) = self.varied_face() else { return (None, 0.0) };
        let glyphs = self.shaped_glyphs(text, false);
        let mut sink = PathSink { pb: tiny_skia::PathBuilder::new(), scale, dx: 0.0, dy: 0.0 };
        let mut pen = 0.0f32;
        match glyphs {
            Some(glyphs) => {
                for g in glyphs.iter() {
                    sink.dx = pen + g.x_offset as f32 * scale;
                    sink.dy = -(g.y_offset as f32) * scale;
                    face.outline_glyph(ttf_parser::GlyphId(g.glyph_id), &mut sink);
                    pen += g.x_advance as f32 * scale;
                }
            }
            None => {
                for ch in text.chars() {
                    let Some(gid) = face.glyph_index(ch) else { continue };
                    sink.dx = pen;
                    face.outline_glyph(gid, &mut sink);
                    pen += face.glyph_hor_advance(gid).map_or(0.0, |a| a as f32 * scale);
                }
            }
        }
        (sink.pb.finish(), pen)
    }
}

impl Font {
    /// Outlines `glyph_id` at this instance's variation coordinates and fills it with
    /// anti-aliasing. Placement follows the glyph rasterizer's convention (`ymin` = bitmap bottom,
    /// positive up from the baseline).
    fn rasterize_varied(&self, glyph_id: u16, px: f32) -> GlyphBitmap {
        let empty = |adv: f32| GlyphBitmap { width: 0, height: 0, xmin: 0, ymin: 0, advance_width: adv, alpha_mask: Vec::new(), color: None };
        let Some(face) = self.varied_face() else { return empty(0.0) };
        let scale = px / self.units_per_em().max(1.0);
        let gid = ttf_parser::GlyphId(glyph_id);
        let advance = face.glyph_hor_advance(gid).map_or(0.0, |a| a as f32 * scale);
        let mut sink = PathSink { pb: tiny_skia::PathBuilder::new(), scale, dx: 0.0, dy: 0.0 };
        if face.outline_glyph(gid, &mut sink).is_none() {
            return empty(advance);
        }
        let Some(path) = sink.pb.finish() else { return empty(advance) };
        let b = path.bounds();
        let (x0, y0) = (b.left().floor() as i32, b.top().floor() as i32);
        let (x1, y1) = (b.right().ceil() as i32, b.bottom().ceil() as i32);
        let (w, h) = ((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
        let Some(mut pm) = tiny_skia::Pixmap::new(w, h) else { return empty(advance) };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color_rgba8(0, 0, 0, 255);
        paint.anti_alias = true;
        pm.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::from_translate(-x0 as f32, -y0 as f32),
            None,
        );
        GlyphBitmap {
            width: w as usize,
            height: h as usize,
            xmin: x0,
            ymin: -y1,
            advance_width: advance,
            alpha_mask: pm.data().as_chunks::<4>().0.iter().map(|p| p[3]).collect(),
            color: None,
        }
    }
}
