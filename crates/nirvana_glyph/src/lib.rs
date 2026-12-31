//! Glyph outlines and coverage bitmaps for the font crate.
//!
//! The outline geometry (`math`), the rasterizer (`raster`), the float helpers
//! (`platform`) and the `kern` table reader (`table`) come from fontdue 0.9.5 (MIT, see
//! LICENSE-MIT), rewritten without `unsafe`. What differs is [`Font`]: it builds a glyph's
//! outline the first time the glyph is drawn or measured instead of every outline at
//! parse time, which makes parsing a face cheap.

mod font;
mod math;
mod platform;
mod raster;
mod table;

pub use font::{Font, FontData, FontSettings, LineMetrics, Metrics, OutlineBounds};
