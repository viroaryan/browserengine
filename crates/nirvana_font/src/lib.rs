#![forbid(unsafe_code)]
//! Pure-Rust typography: font loading, family matching, fallback, metrics, and glyph rasterization.

pub mod color;
pub mod font;
pub mod indic_scripts;
pub mod metrics;
pub mod rasterizer;
pub mod registry;
pub mod run;
pub mod shaper;
pub mod ttc;
pub mod webfont;
pub mod woff;

pub use font::{DEFAULT_FONT_BYTES, FaceInfo, Font, ShapedGlyph, read_face_info};
pub use metrics::TextMetrics;
pub use rasterizer::GlyphBitmap;
pub use registry::{
    FontFace, FontRegistry, ResolvedFont, default_resolved, font_generation, normalize_family,
    registry, resolve_font,
};
pub use run::{
    PlacedGlyph, font_for_char, line_break_opportunities, measure_run, measure_run_directed,
    rasterize_run, rasterize_run_directed, space_width,
};
pub use webfont::register_web_font;
