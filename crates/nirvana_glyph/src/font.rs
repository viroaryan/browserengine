//! A parsed font whose glyph outlines are built the first time each glyph is asked for.
//!
//! fontdue builds the outline of every glyph a face maps when the face is parsed, which
//! for a system font of a few thousand glyphs is most of a page's start-up time. Here a
//! face keeps its bytes and builds a glyph's outline once, on first use, with the same
//! geometry and rasterizer, so the pixels match while a face costs almost nothing until
//! text is drawn with it.

use crate::math::{Geometry, Line};
use crate::platform::{as_i32, ceil, floor, fract, is_negative};
use crate::raster::Raster;
use crate::table::TableKern;
use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, OnceLock};
use ttf_parser::{Face, FaceParsingError, GlyphId, Tag};

/// The outline's bounds in subpixels; the outline always lies inside its bitmap.
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct OutlineBounds {
    /// Subpixel offset of the left-most edge of the outline.
    pub xmin: f32,
    /// Subpixel offset of the bottom-most edge of the outline.
    pub ymin: f32,
    /// Width of the outline in subpixels.
    pub width: f32,
    /// Height of the outline in subpixels.
    pub height: f32,
}

impl OutlineBounds {
    /// The bounds scaled by `scale`.
    #[inline(always)]
    pub fn scale(&self, scale: f32) -> OutlineBounds {
        OutlineBounds { xmin: self.xmin * scale, ymin: self.ymin * scale, width: self.width * scale, height: self.height * scale }
    }
}

/// Placement of a glyph's bitmap at one size.
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct Metrics {
    /// Whole-pixel offset of the bitmap's left edge (may be negative).
    pub xmin: i32,
    /// Whole-pixel offset of the bitmap's bottom edge (negative below the baseline).
    pub ymin: i32,
    /// Bitmap width in pixels.
    pub width: usize,
    /// Bitmap height in pixels.
    pub height: usize,
    /// Horizontal advance in subpixels.
    pub advance_width: f32,
    /// Vertical advance in subpixels.
    pub advance_height: f32,
    /// The outline's bounds at this size.
    pub bounds: OutlineBounds,
}

/// A face's line spacing at one size.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct LineMetrics {
    /// Highest point above the baseline (positive).
    pub ascent: f32,
    /// Lowest point below the baseline (negative).
    pub descent: f32,
    /// Recommended gap between lines.
    pub line_gap: f32,
    /// `ascent - descent + line_gap`.
    pub new_line_size: f32,
}

impl LineMetrics {
    fn new(ascent: i16, descent: i16, line_gap: i16) -> LineMetrics {
        let (ascent, descent, line_gap) = (ascent as i32, descent as i32, line_gap as i32);
        LineMetrics {
            ascent: ascent as f32,
            descent: descent as f32,
            line_gap: line_gap as f32,
            new_line_size: (ascent - descent + line_gap) as f32,
        }
    }

    fn scale(&self, scale: f32) -> LineMetrics {
        LineMetrics {
            ascent: self.ascent * scale,
            descent: self.descent * scale,
            line_gap: self.line_gap * scale,
            new_line_size: self.new_line_size * scale,
        }
    }
}

/// A glyph's compiled outline and advances, in font units.
#[derive(Clone, Default)]
pub(crate) struct Glyph {
    pub v_lines: Vec<Line>,
    pub m_lines: Vec<Line>,
    pub(crate) advance_width: f32,
    pub(crate) advance_height: f32,
    pub bounds: OutlineBounds,
}

/// How faces are parsed.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct FontSettings {
    /// Face index inside a collection (0 for a plain TTF/OTF).
    pub collection_index: u32,
    /// The size in px the outline geometry is tuned for (fontdue's default, 40).
    pub scale: f32,
}

impl Default for FontSettings {
    fn default() -> Self {
        FontSettings { collection_index: 0, scale: 40.0 }
    }
}

/// The face's bytes, shared with whoever else keeps them (the shaper reads the same copy).
pub type FontData = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// A parsed face: metrics and the character map up front, outlines on demand.
pub struct Font {
    data: FontData,
    settings: FontSettings,
    units_per_em: f32,
    glyphs: Vec<OnceLock<Glyph>>,
    /// Glyph of each ASCII character (0 = none), looked up at parse time.
    ascii: [u16; 128],
    /// Every mapped character, built the first time a non-ASCII one is looked up.
    char_to_glyph: OnceLock<HashMap<char, NonZeroU16>>,
    horizontal_line_metrics: Option<LineMetrics>,
    vertical_line_metrics: Option<LineMetrics>,
    horizontal_kern: Option<HashMap<u32, i16>>,
}

fn convert_error(e: FaceParsingError) -> &'static str {
    use FaceParsingError::*;
    match e {
        MalformedFont => "An attempt to read out of bounds detected.",
        UnknownMagic => "Face data must start with 0x00010000, 0x74727565, 0x4F54544F or 0x74746366.",
        FaceIndexOutOfBounds => "The face index is larger than the number of faces in the font.",
        NoHeadTable => "The head table is missing or malformed.",
        NoHheaTable => "The hhea table is missing or malformed.",
        NoMaxpTable => "The maxp table is missing or malformed.",
    }
}

/// The glyph of `c` as fontdue maps it: across all cmap subtables, the last one that has it.
fn cmap_lookup(face: &Face, c: char) -> u16 {
    let mut found = 0u16;
    if let Some(cmap) = face.tables().cmap {
        for sub in cmap.subtables {
            if let Some(g) = sub.glyph_index(c as u32)
                && g.0 != 0
            {
                found = g.0;
            }
        }
    }
    found
}

impl Font {
    /// Parses the face's tables. No glyph outline is built yet.
    pub fn from_bytes(data: FontData, settings: FontSettings) -> Result<Font, &'static str> {
        // The face borrows `data`; read everything needed before `data` moves into the font.
        let (horizontal_kern, glyph_count, ascii, horizontal_line_metrics, vertical_line_metrics, units_per_em) = {
            let face = Face::parse((*data).as_ref(), settings.collection_index).map_err(convert_error)?;
            let horizontal_kern = face
                .raw_face()
                .table(Tag::from_bytes(b"kern"))
                .and_then(TableKern::new)
                .map(|t| t.horizontal_mappings);
            let glyph_count = face.number_of_glyphs();
            let mut ascii = [0u16; 128];
            for (b, slot) in ascii.iter_mut().enumerate() {
                *slot = cmap_lookup(&face, b as u8 as char);
            }
            let horizontal_line_metrics = Some(LineMetrics::new(face.ascender(), face.descender(), face.line_gap()));
            let vertical_line_metrics = face
                .vertical_ascender()
                .map(|a| LineMetrics::new(a, face.vertical_descender().unwrap_or(0), face.vertical_line_gap().unwrap_or(0)));
            let units_per_em = face.units_per_em() as f32;
            (horizontal_kern, glyph_count, ascii, horizontal_line_metrics, vertical_line_metrics, units_per_em)
        };
        Ok(Font {
            data,
            settings,
            units_per_em,
            glyphs: (0..glyph_count).map(|_| OnceLock::new()).collect(),
            ascii,
            char_to_glyph: OnceLock::new(),
            horizontal_line_metrics,
            vertical_line_metrics,
            horizontal_kern,
        })
    }

    fn face(&self) -> Option<Face<'_>> {
        Face::parse((*self.data).as_ref(), self.settings.collection_index).ok()
    }

    /// The glyph at `index`, its outline built on first use. Out-of-range indices are an
    /// empty glyph.
    fn glyph(&self, index: u16) -> &Glyph {
        static EMPTY: OnceLock<Glyph> = OnceLock::new();
        let Some(slot) = self.glyphs.get(index as usize) else {
            return EMPTY.get_or_init(Glyph::default);
        };
        slot.get_or_init(|| {
            let mut glyph = Glyph::default();
            let Some(face) = self.face() else { return glyph };
            let id = GlyphId(index);
            if let Some(w) = face.glyph_hor_advance(id) {
                glyph.advance_width = w as f32;
            }
            if let Some(h) = face.glyph_ver_advance(id) {
                glyph.advance_height = h as f32;
            }
            let mut geometry = Geometry::new(self.settings.scale, self.units_per_em);
            face.outline_glyph(id, &mut geometry);
            geometry.finalize(&mut glyph);
            glyph
        })
    }

    /// Units per em of the face.
    #[inline(always)]
    pub fn units_per_em(&self) -> f32 {
        self.units_per_em
    }

    /// Scale from font units to px at `px` pixels per em.
    #[inline(always)]
    pub fn scale_factor(&self, px: f32) -> f32 {
        px / self.units_per_em
    }

    /// Horizontal line metrics at `px`.
    pub fn horizontal_line_metrics(&self, px: f32) -> Option<LineMetrics> {
        Some(self.horizontal_line_metrics?.scale(self.scale_factor(px)))
    }

    /// Vertical line metrics at `px`, for faces that have them.
    pub fn vertical_line_metrics(&self, px: f32) -> Option<LineMetrics> {
        Some(self.vertical_line_metrics?.scale(self.scale_factor(px)))
    }

    /// The glyph index of `c`, 0 when the face does not map it.
    pub fn lookup_glyph_index(&self, c: char) -> u16 {
        if c.is_ascii() {
            return self.ascii[c as usize];
        }
        self.char_to_glyph
            .get_or_init(|| {
                let mut map = HashMap::new();
                if let Some(face) = self.face()
                    && let Some(cmap) = face.tables().cmap
                {
                    for sub in cmap.subtables {
                        sub.codepoints(|cp| {
                            if let Some(g) = sub.glyph_index(cp)
                                && let Some(g) = NonZeroU16::new(g.0)
                                && let Some(ch) = char::from_u32(cp)
                            {
                                map.insert(ch, g);
                            }
                        });
                    }
                }
                map
            })
            .get(&c)
            .map_or(0, |g| g.get())
    }

    /// Whether the face maps `c`.
    pub fn has_glyph(&self, c: char) -> bool {
        self.lookup_glyph_index(c) != 0
    }

    /// Number of glyphs in the face.
    pub fn glyph_count(&self) -> u16 {
        self.glyphs.len() as u16
    }

    /// Kerning between two characters at `px`, from the `kern` table.
    pub fn horizontal_kern(&self, left: char, right: char, px: f32) -> Option<f32> {
        self.horizontal_kern_indexed(self.lookup_glyph_index(left), self.lookup_glyph_index(right), px)
    }

    /// Kerning between two glyphs at `px`, from the `kern` table.
    pub fn horizontal_kern_indexed(&self, left: u16, right: u16, px: f32) -> Option<f32> {
        let map = self.horizontal_kern.as_ref()?;
        let value = map.get(&(u32::from(left) << 16 | u32::from(right)))?;
        Some(*value as f32 * self.scale_factor(px))
    }

    /// Horizontal advance of `c` at `px`, read from the metrics table without building
    /// its outline.
    pub fn advance_width(&self, c: char, px: f32) -> f32 {
        let index = self.lookup_glyph_index(c);
        if let Some(g) = self.glyphs.get(index as usize).and_then(OnceLock::get) {
            return g.advance_width * self.scale_factor(px);
        }
        let units = self.face().and_then(|f| f.glyph_hor_advance(GlyphId(index))).unwrap_or(0);
        units as f32 * self.scale_factor(px)
    }

    /// Placement of the glyph of `c` at `px`.
    pub fn metrics(&self, c: char, px: f32) -> Metrics {
        self.metrics_indexed(self.lookup_glyph_index(c), px)
    }

    /// Placement of glyph `index` at `px`.
    pub fn metrics_indexed(&self, index: u16, px: f32) -> Metrics {
        let (metrics, _, _) = Self::metrics_raw(self.scale_factor(px), self.glyph(index));
        metrics
    }

    fn metrics_raw(scale: f32, glyph: &Glyph) -> (Metrics, f32, f32) {
        let bounds = glyph.bounds.scale(scale);
        let mut offset_x = fract(bounds.xmin);
        let mut offset_y = fract(1.0 - fract(bounds.height) - fract(bounds.ymin));
        if is_negative(offset_x) {
            offset_x += 1.0;
        }
        if is_negative(offset_y) {
            offset_y += 1.0;
        }
        let metrics = Metrics {
            xmin: as_i32(floor(bounds.xmin)),
            ymin: as_i32(floor(bounds.ymin)),
            width: as_i32(ceil(bounds.width + offset_x)) as usize,
            height: as_i32(ceil(bounds.height + offset_y)) as usize,
            advance_width: scale * glyph.advance_width,
            advance_height: scale * glyph.advance_height,
            bounds,
        };
        (metrics, offset_x, offset_y)
    }

    /// Placement and 8-bit coverage (rows from the top) of the glyph of `c` at `px`.
    pub fn rasterize(&self, c: char, px: f32) -> (Metrics, Vec<u8>) {
        self.rasterize_indexed(self.lookup_glyph_index(c), px)
    }

    /// Placement and 8-bit coverage (rows from the top) of glyph `index` at `px`.
    pub fn rasterize_indexed(&self, index: u16, px: f32) -> (Metrics, Vec<u8>) {
        if px <= 0.0 {
            return (Metrics::default(), Vec::new());
        }
        let glyph = self.glyph(index);
        let scale = self.scale_factor(px);
        let (metrics, offset_x, offset_y) = Self::metrics_raw(scale, glyph);
        let mut canvas = Raster::new(metrics.width, metrics.height);
        canvas.draw(glyph, scale, scale, offset_x, offset_y);
        (metrics, canvas.get_bitmap())
    }

    /// How many outlines have been built so far (for tests and diagnostics).
    pub fn built_glyphs(&self) -> usize {
        self.glyphs.iter().filter(|g| g.get().is_some()).count()
    }
}
