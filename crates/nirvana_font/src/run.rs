//! Production text shaping (`rustybuzz` OpenType GSUB/GPOS), Unicode BiDi (UAX #9),
//! UAX #14 line breaking, and per-script font fallback run segmentation.

use crate::registry::{FontFace, FontRegistry, ResolvedFont, registry};

use std::sync::Arc;
use unicode_bidi::{BidiInfo, Level};

/// A shaped glyph positioned relative to the run origin, ready for the rasterizer.
#[derive(Debug, Clone)]
pub struct PlacedGlyph {
    /// Face that actually contains the glyph (may come from the fallback chain).
    pub face: Arc<FontFace>,
    /// Horizontal offset from the run origin in CSS pixels (includes GPOS `x_offset`).
    pub x: f32,
    /// Vertical offset above the baseline in CSS pixels (from GPOS `y_offset`).
    pub y: f32,
    /// Shaped glyph advance width in CSS pixels.
    pub advance: f32,
    /// Rasterized 8-bit coverage mask (shared from the per-face glyph cache).
    pub bitmap: Arc<crate::rasterizer::GlyphBitmap>,
}

fn pick_face<'a>(
    primary: &'a Arc<FontFace>,
    siblings: &'a [Arc<FontFace>],
    fallback: &'a [Arc<FontFace>],
    c: char,
) -> &'a Arc<FontFace> {
    if is_emoji_presentation(c)
        && !primary.font.has_color()
        && let Some(face) = siblings.iter().chain(fallback).find(|f| f.font.has_color() && f.font.has_glyph(c))
    {
        return face;
    }
    if primary.font.has_glyph(c) {
        return primary;
    }
    // The family's other unicode-range subsets come before the system fallback.
    for face in siblings.iter().chain(fallback) {
        if face.font.has_glyph(c) {
            return face;
        }
    }
    primary
}

/// Characters drawn as colour emoji by default (Emoji_Presentation blocks).
pub fn is_emoji_presentation(c: char) -> bool {
    matches!(c as u32, 0x1F000..=0x1FAFF | 0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55)
}

/// Joiners and modifiers that belong to the preceding emoji (VS16, ZWJ, tags, skin tones).
fn is_emoji_continuation(c: char) -> bool {
    matches!(c as u32, 0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F | 0x1F3FB..=0x1F3FF)
}

/// Characters that occupy no visible advance (zero-width spaces/marks, soft hyphen).
/// Note: ZWJ (`U+200D`) and ZWNJ (`U+200C`) are intentionally preserved for OpenType
/// shaping of Indic (Devanagari/Tamil/Bengali) conjuncts and Arabic joiners!
pub fn is_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{FEFF}' | '\u{00AD}' | '\u{2318}' | '\u{2325}'
    )
}

#[inline]
fn is_private_use(c: char) -> bool {
    matches!(
        c as u32,
        0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD
    )
}

#[inline]
fn is_combining_or_joiner(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x064B..=0x065F
            | 0x200C..=0x200D
    )
}

/// Returns UAX #14 line-breaking opportunities `(byte_offset, is_mandatory)` for `text`.
pub fn line_break_opportunities(text: &str) -> Vec<(usize, bool)> {
    unicode_linebreak::linebreaks(text)
        .map(|(offset, _)| {
            let mandatory = offset > 0
                && text[..offset]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}');
            (offset, mandatory)
        })
        .collect()
}

/// Segments text into visual BiDi runs `(text_slice_owned, is_rtl)`.
/// Characters whose bidi class is R, AL or AN, or an explicit embedding, override,
/// isolate or mark (the Arabic letter mark U+061C is inside the first range): the ones
/// that can start a right-to-left run.
fn may_be_rtl(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2066..=0x2069
    )
}

fn build_visual_bidi_runs(text: &str, base_rtl: bool) -> Vec<(String, bool)> {
    if text.is_empty() {
        return Vec::new();
    }
    // Only right-to-left letters, Arabic digits and explicit direction controls can make a
    // left-to-right paragraph anything but one left-to-right run; Devanagari, CJK and the
    // rest skip the bidi algorithm.
    let needs_bidi = base_rtl || text.chars().any(may_be_rtl);
    if !needs_bidi {
        return vec![(text.to_string(), false)];
    }

    let base_level = if base_rtl {
        Some(Level::rtl())
    } else {
        Some(Level::ltr())
    };
    let bidi = BidiInfo::new(text, base_level);
    let mut out = Vec::new();
    for para in &bidi.paragraphs {
        let line = para.range.clone();
        let (levels, runs) = bidi.visual_runs(para, line);
        for run in runs {
            let is_rtl = levels[run.start].is_rtl();
            if let Some(slice) = text.get(run)
                && !slice.is_empty()
            {
                out.push((slice.to_string(), is_rtl));
            }
        }
    }
    if out.is_empty() {
        out.push((text.to_string(), base_rtl));
    }
    out
}

/// In bold or italic text, draws the spans that fell back to another font with that
/// font's bold or italic face, when its family has one that draws them.
fn restyle_fallbacks(reg: &FontRegistry, resolved: &ResolvedFont, spans: &mut [(Arc<FontFace>, String)]) {
    let weight = resolved.effective_weight();
    let italic = resolved.face.italic || resolved.synthetic_italic;
    if weight < 600 && !italic {
        return;
    }
    for (face, text) in spans.iter_mut() {
        if Arc::ptr_eq(face, &resolved.face) || face.font.has_color() {
            continue;
        }
        let styled = reg.styled_fallback(face, weight, italic);
        if !Arc::ptr_eq(&styled, face)
            && text
                .chars()
                .all(|c| c == ' ' || c == '\u{200C}' || c == '\u{200D}' || styled.font.has_glyph(c))
        {
            *face = styled;
        }
    }
}

/// Splits a directional run into maximal contiguous spans sharing the same resolved `FontFace`.
fn segment_by_face<'a>(
    primary: &'a Arc<FontFace>,
    siblings: &'a [Arc<FontFace>],
    fallback: &'a [Arc<FontFace>],
    text: &str,
) -> Vec<(Arc<FontFace>, String)> {
    let mut spans: Vec<(Arc<FontFace>, String)> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if is_zero_width(c) {
            continue;
        }
        let ch = if c == '\u{00A0}' { ' ' } else { c };
        // A text-style symbol followed by VS16 (❤️, ☀️) asks for the emoji font.
        let emoji_face = if chars.peek() == Some(&'\u{FE0F}') && !primary.font.has_color() {
            siblings.iter().chain(fallback).find(|f| f.font.has_color() && f.font.has_glyph(ch))
        } else {
            None
        };
        // Keep combining marks / ZWJ / ZWNJ / spaces attached to the preceding script face when
        // supported so RTL Arabic/Hebrew runs and Indic clusters stay in one contiguous shaping run.
        let face = if let Some(f) = emoji_face {
            f.clone()
        } else if is_emoji_continuation(ch)
            && let Some((prev_face, _)) = spans.last()
            && prev_face.font.has_color()
        {
            prev_face.clone()
        } else if (is_combining_or_joiner(ch) || ch == ' ')
            && let Some((prev_face, _)) = spans.last()
            // Not a space after an emoji: an emoji font's space is as wide as an emoji
            // (Noto Color Emoji: 1.25em), which spread "😀 😍" three times wider than Chrome.
            && !(ch == ' ' && prev_face.font.has_color() && primary.font.has_glyph(' '))
            && (ch == '\u{200C}' || ch == '\u{200D}' || prev_face.font.has_glyph(ch))
        {
            prev_face.clone()
        } else {
            let picked = pick_face(primary, siblings, fallback, ch);
            if is_private_use(ch) && !picked.font.has_glyph(ch) {
                continue;
            }
            picked.clone()
        };

        if let Some((last_face, last_buf)) = spans.last_mut()
            && Arc::ptr_eq(last_face, &face)
        {
            last_buf.push(ch);
        } else {
            let mut s = String::with_capacity(16);
            s.push(ch);
            spans.push((face, s));
        }
    }
    spans
}

/// Measures the shaped advance width of a run in CSS pixels (LTR default).
pub fn measure_run(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
) -> f32 {
    measure_run_directed(resolved, text, font_size, letter_spacing, false)
}

/// Fast check for plain printable ASCII (no BiDi, no complex Indic/Arabic GSUB shaping).
#[inline]
fn is_plain_ascii(text: &str) -> bool {
    text.bytes().all(|b| (0x20..0x7F).contains(&b))
}

/// Measures the shaped advance width of a run in CSS pixels using table advances + kerning for
/// plain ASCII LTR and full `rustybuzz` OpenType GSUB/GPOS + UAX #9 BiDi for complex scripts.
pub fn measure_run_directed(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    base_rtl: bool,
) -> f32 {
    if text.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
        return 0.0;
    }

    // Fast path for plain ASCII LTR: exact table advance + TrueType kerning in nanoseconds
    // (skipped when a subset/icon webfont lacks glyphs so per-character fallback rescues ASCII).
    if !base_rtl
        && is_plain_ascii(text)
        && resolved.face.font.covers_plain_ascii(text)
        && !resolved.face.font.ligates_ascii(text)
    {
        let mut width = resolved.face.font.ascii_run_width(text, font_size);
        let count = text.len();
        if count > 1 && letter_spacing.abs() > 0.0001 {
            width += letter_spacing * (count - 1) as f32;
        }
        return width.max(0.0);
    }

    let mut reg = registry();
    reg.ensure_script_fallbacks(text);
    let fallback = reg.glyph_fallback_chain();
    let siblings = reg.extra_faces(resolved, text);
    let visual_runs = build_visual_bidi_runs(text, base_rtl);
    let mut total_width = 0.0f32;
    let mut glyph_count = 0usize;

    for (run_text, is_rtl) in visual_runs {
        let mut segments = segment_by_face(&resolved.face, &siblings, fallback, &run_text);
        restyle_fallbacks(&reg, resolved, &mut segments);
        if is_rtl {
            segments.reverse();
        }
        for (face, seg) in segments {
            if !is_rtl && is_plain_ascii(&seg) && !face.font.is_instance() && !face.font.ligates_ascii(&seg) {
                total_width += face.font.ascii_run_width(&seg, font_size);
                glyph_count += seg.len();
            } else if let Some(glyphs) = face.font.shaped_glyphs(&seg, is_rtl) {
                let scale = font_size / face.font.units_per_em().max(1.0);
                for g in glyphs.iter() {
                    total_width += g.x_advance as f32 * scale;
                    glyph_count += 1;
                }
            } else {
                for ch in seg.chars() {
                    total_width += face.font.inner().advance_width(ch, font_size);
                    glyph_count += 1;
                }
            }
        }
    }
    if glyph_count > 1 && letter_spacing.abs() > 0.0001 {
        total_width += letter_spacing * (glyph_count - 1) as f32;
    }
    total_width.max(0.0)
}

/// Width of a single spacing unit at the given size.
pub fn space_width(resolved: &ResolvedFont, font_size: f32) -> f32 {
    if resolved.face.font.has_glyph(' ') {
        resolved
            .face
            .font
            .inner()
            .advance_width(' ', font_size)
    } else {
        font_for_char(resolved, ' ')
            .font
            .inner()
            .advance_width(' ', font_size)
    }
}

/// Shapes and rasterizes every glyph of a run in visual order (LTR default).
pub fn rasterize_run(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
) -> Vec<PlacedGlyph> {
    rasterize_run_directed(resolved, text, font_size, letter_spacing, false)
}

/// Shapes (via `rustybuzz` GSUB/GPOS for complex scripts, kerning-aware table-advance fast path for
/// plain ASCII LTR), reorders (via UAX #9 BiDi), and rasterizes every glyph in visual order.
pub fn rasterize_run_directed(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    base_rtl: bool,
) -> Vec<PlacedGlyph> {
    let mut glyphs = place_run(resolved, text, font_size, letter_spacing, base_rtl);
    if resolved.hidden {
        // Block period of the font asked for: same positions, no ink.
        for g in &mut glyphs {
            g.bitmap = Arc::new(crate::rasterizer::GlyphBitmap {
                width: 0,
                height: 0,
                xmin: 0,
                ymin: 0,
                advance_width: g.bitmap.advance_width,
                alpha_mask: Vec::new(),
                color: None,
            });
        }
    }
    glyphs
}

fn place_run(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    base_rtl: bool,
) -> Vec<PlacedGlyph> {
    if text.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
        return Vec::new();
    }

    if !base_rtl
        && is_plain_ascii(text)
        && resolved.face.font.covers_plain_ascii(text)
        && !resolved.face.font.ligates_ascii(text)
    {
        let face = &resolved.face;
        let inner = face.font.inner();
        let mut out = Vec::with_capacity(text.len());
        let mut cursor = 0.0f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev
                && let Some(kern) = inner.horizontal_kern(p, ch, font_size)
            {
                cursor += kern;
            }
            let bitmap = face.font.rasterize_glyph_cached(ch, font_size);
            let advance = bitmap.advance_width;
            out.push(PlacedGlyph {
                face: face.clone(),
                x: cursor,
                y: 0.0,
                advance,
                bitmap,
            });
            cursor += advance + letter_spacing;
            prev = Some(ch);
        }
        return out;
    }

    let mut reg = registry();
    reg.ensure_script_fallbacks(text);
    let fallback = reg.glyph_fallback_chain();
    let siblings = reg.extra_faces(resolved, text);
    let visual_runs = build_visual_bidi_runs(text, base_rtl);
    let mut out = Vec::with_capacity(text.chars().count());
    let mut cursor = 0.0f32;

    for (run_text, is_rtl) in visual_runs {
        let mut segments = segment_by_face(&resolved.face, &siblings, fallback, &run_text);
        restyle_fallbacks(&reg, resolved, &mut segments);
        if is_rtl {
            segments.reverse();
        }
        for (face, seg) in segments {
            if !is_rtl && is_plain_ascii(&seg) && !face.font.is_instance() && !face.font.ligates_ascii(&seg) {
                let inner = face.font.inner();
                let mut prev: Option<char> = None;
                for ch in seg.chars() {
                    if let Some(p) = prev
                        && let Some(kern) = inner.horizontal_kern(p, ch, font_size)
                    {
                        cursor += kern;
                    }
                    let bitmap = face.font.rasterize_glyph_cached(ch, font_size);
                    let advance = bitmap.advance_width;
                    out.push(PlacedGlyph {
                        face: face.clone(),
                        x: cursor,
                        y: 0.0,
                        advance,
                        bitmap,
                    });
                    cursor += advance + letter_spacing;
                    prev = Some(ch);
                }
            } else if let Some(glyphs) = face.font.shaped_glyphs(&seg, is_rtl) {
                let scale = font_size / face.font.units_per_em().max(1.0);
                for g in glyphs.iter() {
                    let glyph_id = g.glyph_id;
                    let advance = g.x_advance as f32 * scale;
                    let x_off = g.x_offset as f32 * scale;
                    let y_off = g.y_offset as f32 * scale;
                    let bitmap = face.font.rasterize_glyph_index_cached(glyph_id, font_size);
                    out.push(PlacedGlyph {
                        face: face.clone(),
                        x: cursor + x_off,
                        y: y_off,
                        advance,
                        bitmap,
                    });
                    cursor += advance + letter_spacing;
                }
            } else {
                for ch in seg.chars() {
                    let bitmap = face.font.rasterize_glyph_cached(ch, font_size);
                    let advance = bitmap.advance_width;
                    out.push(PlacedGlyph {
                        face: face.clone(),
                        x: cursor,
                        y: 0.0,
                        advance,
                        bitmap,
                    });
                    cursor += advance + letter_spacing;
                }
            }
        }
    }
    out
}

/// Returns the font used for the given character, honouring the fallback chain.
pub fn font_for_char(resolved: &ResolvedFont, c: char) -> Arc<FontFace> {
    let mut guard = registry();
    let mut buf = [0u8; 4];
    guard.ensure_script_fallbacks(c.encode_utf8(&mut buf));
    let fallback = guard.glyph_fallback_chain();
    let siblings = guard.extra_faces(resolved, c.encode_utf8(&mut buf));
    pick_face(&resolved.face, &siblings, fallback, c).clone()
}

/// The font-relative lengths of CSS Values 4 §6.1.1 at `font_size`, in px, for the face
/// `resolved` picks first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontUnits {
    /// `ch`: the advance of "0".
    pub ch: f32,
    /// `ex`: the x-height.
    pub ex: f32,
    /// `cap`: the height of capital letters.
    pub cap: f32,
    /// `ic`: the advance of the CJK water ideograph "水".
    pub ic: f32,
}

/// Measures [`FontUnits`]. Where the face lacks a value, the spec's fallbacks apply:
/// 0.5em for `ch` and `ex`, the ascent for `cap`, 1em for `ic`.
pub fn font_units(resolved: &ResolvedFont, font_size: f32) -> FontUnits {
    let font = &resolved.face.font;
    let ch = if font.has_glyph('0') { measure_run(resolved, "0", font_size, 0.0) } else { font_size * 0.5 };
    let ic = if font.has_glyph('水') { measure_run(resolved, "水", font_size, 0.0) } else { font_size };
    let (bytes, index) = font.sfnt_data();
    let face = ttf_parser::Face::parse(bytes, index).ok();
    let upem = face.as_ref().map_or(1000.0, |f| f.units_per_em() as f32).max(1.0);
    let scale = font_size / upem;
    let ex = face.as_ref().and_then(|f| f.x_height()).filter(|h| *h > 0).map_or(font_size * 0.5, |h| h as f32 * scale);
    let cap = face
        .as_ref()
        .and_then(|f| f.capital_height().filter(|h| *h > 0).or(Some(f.ascender())))
        .map_or(font_size * 0.7, |h| h as f32 * scale);
    FontUnits { ch, ex, cap, ic }
}

/// A run of text as glyph outlines, for text drawn as shapes (SVG `<text>`): the path in
/// CSS px with the pen starting at (0, 0) on the baseline and y growing downwards.
#[derive(Debug, Clone)]
pub struct TextPath {
    /// The glyph outlines; `None` when the run draws nothing (spaces, missing glyphs).
    pub path: Option<tiny_skia::Path>,
    /// How far the pen moves across the run.
    pub advance: f32,
    /// The face's ascent above the baseline.
    pub ascent: f32,
    /// The face's descent below the baseline (positive).
    pub descent: f32,
}

/// Builds glyph outlines for one line of `text` (OpenType-shaped with `rustybuzz`), each
/// glyph from the face that has it.
pub fn text_path(resolved: &ResolvedFont, text: &str, font_size: f32, letter_spacing: f32) -> TextPath {
    let mut out = TextPath { path: None, advance: 0.0, ascent: font_size * 0.8, descent: font_size * 0.2 };
    if text.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
        return out;
    }
    let mut pb = tiny_skia::PathBuilder::new();
    let mut pen = 0.0f32;
    let mut first = true;
    let spans = {
        let mut reg = registry();
        reg.ensure_script_fallbacks(text);
        let fallback = reg.glyph_fallback_chain();
        let siblings = reg.extra_faces(resolved, text);
        let mut spans = segment_by_face(&resolved.face, &siblings, fallback, text);
        restyle_fallbacks(&reg, resolved, &mut spans);
        spans
    };
    for (face, span) in &spans {
        let font = &face.font;
        // The face at its variation coordinates, so a variable font draws the weight asked for.
        let Some(tf) = font.varied_face() else { continue };
        let scale = font_size / f32::from(tf.units_per_em()).max(1.0);
        if first {
            out.ascent = f32::from(tf.ascender()) * scale;
            out.descent = -f32::from(tf.descender()) * scale;
            first = false;
        }
        let Some(glyphs) = font.shaped_glyphs(span, false) else { continue };
        for g in glyphs.iter() {
            let ox = pen + g.x_offset as f32 * scale;
            let oy = -(g.y_offset as f32) * scale;
            let mut sink = OutlineSink { pb: &mut pb, scale, ox, oy };
            let _ = tf.outline_glyph(ttf_parser::GlyphId(g.glyph_id), &mut sink);
            pen += g.x_advance as f32 * scale + letter_spacing;
        }
    }
    out.advance = pen;
    out.path = pb.finish();
    out
}

/// Receives a glyph's outline in font units and writes it to a path in CSS px.
struct OutlineSink<'a> {
    pb: &'a mut tiny_skia::PathBuilder,
    scale: f32,
    ox: f32,
    oy: f32,
}

impl OutlineSink<'_> {
    fn pt(&self, x: f32, y: f32) -> (f32, f32) {
        (self.ox + x * self.scale, self.oy - y * self.scale)
    }
}

impl ttf_parser::OutlineBuilder for OutlineSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.pt(x, y);
        self.pb.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (x, y) = self.pt(x, y);
        self.pb.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x1, y1) = self.pt(x1, y1);
        let (x, y) = self.pt(x, y);
        self.pb.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x1, y1) = self.pt(x1, y1);
        let (x2, y2) = self.pt(x2, y2);
        let (x, y) = self.pt(x, y);
        self.pb.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.pb.close();
    }
}

#[cfg(test)]
mod bidi_shortcut_tests {
    use super::{build_visual_bidi_runs, may_be_rtl};
    use unicode_bidi::{BidiClass, bidi_class};

    #[test]
    fn every_character_outside_the_shortcut_is_left_to_right_safe() {
        // No character the shortcut lets through may be R, AL, AN or an explicit control.
        for cp in 0..=0x10FFFu32 {
            let Some(c) = char::from_u32(cp) else { continue };
            if may_be_rtl(c) {
                continue;
            }
            let class = bidi_class(c);
            assert!(
                !matches!(
                    class,
                    BidiClass::R | BidiClass::AL | BidiClass::AN | BidiClass::RLE | BidiClass::RLO | BidiClass::RLI
                        | BidiClass::LRE | BidiClass::LRO | BidiClass::LRI | BidiClass::FSI | BidiClass::PDF | BidiClass::PDI
                ),
                "U+{cp:04X} is {class:?}"
            );
        }
    }

    #[test]
    fn devanagari_and_cjk_stay_one_left_to_right_run() {
        for text in ["नमस्ते दुनिया 123", "漢字かな交じり文", "naïve — “quoted”"] {
            assert_eq!(build_visual_bidi_runs(text, false), vec![(text.to_string(), false)]);
        }
        let mixed = build_visual_bidi_runs("abc مرحبا def", false);
        assert!(mixed.len() >= 3 && mixed.iter().any(|(_, rtl)| *rtl));
    }
}
