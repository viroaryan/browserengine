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
            if let Some((asc, desc, gap)) = self.platform_line_metrics(font_size_px) {
                (asc, desc, gap, asc - desc + gap)
            } else if let Some(lm) = self.inner().horizontal_line_metrics(font_size_px) {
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
        let varied = if self.is_instance() { self.varied_face() } else { None };
        let vscale = font_size_px / self.units_per_em().max(1.0);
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
            if let Some(f) = &varied {
                total_width += f.glyph_index(c).and_then(|g| f.glyph_hor_advance(g)).unwrap_or(0) as f32 * vscale;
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
        if let Some((_, d, _)) = self.platform_line_metrics(font_size_px) {
            return d;
        }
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
        if let Some((a, _, _)) = self.platform_line_metrics(font_size_px) {
            return a;
        }
        self.inner()
            .horizontal_line_metrics(font_size_px)
            .map(|lm| lm.ascent)
            .unwrap_or(font_size_px * 0.8)
    }
}

impl Font {
    /// Ascent rounded to whole pixels, as Blink's `SimpleFontData` does before laying out lines.
    pub fn rounded_ascent(&self, font_size_px: f32) -> f32 {
        self.ascent(font_size_px).round()
    }

    /// Descent as a positive distance below the baseline, rounded to whole pixels.
    pub fn rounded_descent(&self, font_size_px: f32) -> f32 {
        (-self.descent(font_size_px)).round()
    }

    /// The used value of `line-height: normal`: rounded ascent + descent + line gap,
    /// matching Blink's `FontMetrics::LineSpacing`.
    pub fn normal_line_height(&self, font_size_px: f32) -> f32 {
        let gap = self
            .platform_line_metrics(font_size_px)
            .map(|(_, _, g)| g)
            .or_else(|| self.inner().horizontal_line_metrics(font_size_px).map(|lm| lm.line_gap))
            .unwrap_or(0.0)
            .round();
        self.rounded_ascent(font_size_px) + self.rounded_descent(font_size_px) + gap
    }

    /// Where the baseline sits below the top of a line box `line_h` tall: half the leading
    /// (floored, and negative when the line is shorter than the glyphs) plus the ascent.
    pub fn baseline_offset(&self, font_size_px: f32, line_h: f32) -> f32 {
        let content = self.rounded_ascent(font_size_px) + self.rounded_descent(font_size_px);
        ((line_h - content) / 2.0).floor() + self.rounded_ascent(font_size_px)
    }
}
