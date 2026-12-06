//! Typography metrics calculation and text measurement.

use crate::font::Font;

/// Dimensions and line alignment metrics for a measured text string.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMetrics {
    /// Total horizontal advance width of the text in CSS pixels.
    pub width: f32,
    /// Distance from highest ascent to lowest descent (ascent - descent).
    pub height: f32,
    /// Distance from baseline to the highest point of glyphs (positive).
    pub ascent: f32,
    /// Distance from baseline to the lowest point of glyphs (negative).
    pub descent: f32,
    /// Standard vertical line advance including line gap.
    pub line_height: f32,
}

impl Font {
    /// Measures the dimensions of a text string at the specified font size in CSS pixels.
    pub fn measure_text(&self, text: &str, font_size_px: f32) -> TextMetrics {
        let (ascent, descent, _line_gap, line_height) =
            if let Some(lm) = self.inner().horizontal_line_metrics(font_size_px) {
                let asc = lm.ascent;
                let desc = lm.descent;
                let gap = lm.line_gap;
                let lh = lm.new_line_size;
                (asc, desc, gap, lh)
            } else {
                let asc = font_size_px * 0.8;
                let desc = -font_size_px * 0.2;
                let gap = font_size_px * 0.2;
                let lh = font_size_px * 1.2;
                (asc, desc, gap, lh)
            };

        let mut total_width: f32 = 0.0;
        for c in text.chars() {
            if matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{FEFF}'
                    | '\u{00AD}'
                    | '\u{E000}'..='\u{F8FF}'
                    | '\u{2318}'
                    | '\u{2325}'
            ) {
                continue;
            }
            let metrics = self.inner().metrics(c, font_size_px);
            total_width += metrics.advance_width;
        }

        let height = (ascent - descent).max(font_size_px);

        TextMetrics {
            width: total_width,
            height,
            ascent,
            descent,
            line_height: line_height.max(height),
        }
    }

    /// Returns the font descent (negative, distance below the baseline) in pixels.
    pub fn descent(&self, font_size_px: f32) -> f32 {
        self.inner()
            .horizontal_line_metrics(font_size_px)
            .map(|lm| lm.descent)
            .unwrap_or(-font_size_px * 0.2)
    }

    /// Returns the recommended vertical line height for this font at the given size.
    pub fn line_height(&self, font_size_px: f32) -> f32 {
        self.measure_text("", font_size_px).line_height
    }

    /// Returns the font ascent in pixels for the specified font size in O(1).
    pub fn ascent(&self, font_size_px: f32) -> f32 {
        self.inner()
            .horizontal_line_metrics(font_size_px)
            .map(|lm| lm.ascent)
            .unwrap_or(font_size_px * 0.8)
    }
}
