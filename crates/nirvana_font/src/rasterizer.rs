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
        let (metrics, alpha_mask) = self.inner().rasterize(c, snapped_px);
        let bmp = Arc::new(GlyphBitmap {
            width: metrics.width,
            height: metrics.height,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance_width: metrics.advance_width,
            alpha_mask,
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
        let (metrics, alpha_mask) = self.inner().rasterize_indexed(glyph_id, snapped_px);
        let bmp = Arc::new(GlyphBitmap {
            width: metrics.width,
            height: metrics.height,
            xmin: metrics.xmin,
            ymin: metrics.ymin,
            advance_width: metrics.advance_width,
            alpha_mask,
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
