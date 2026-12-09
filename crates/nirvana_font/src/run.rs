//! Production text shaping (`rustybuzz` OpenType GSUB/GPOS), Unicode BiDi (UAX #9),
//! UAX #14 line breaking, and per-script font fallback run segmentation.

use crate::registry::{FontFace, ResolvedFont, registry};
use rustybuzz::{Direction as RbDirection, Face as RbFace, UnicodeBuffer};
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
    fallback: &'a [Arc<FontFace>],
    c: char,
) -> &'a Arc<FontFace> {
    if is_emoji_presentation(c) && !primary.font.has_color() {
        if let Some(face) = fallback.iter().find(|f| f.font.has_color() && f.font.has_glyph(c)) {
            return face;
        }
    }
    if primary.font.has_glyph(c) {
        return primary;
    }
    for face in fallback {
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
fn build_visual_bidi_runs(text: &str, base_rtl: bool) -> Vec<(String, bool)> {
    if text.is_empty() {
        return Vec::new();
    }
    let needs_bidi = base_rtl || text.chars().any(|c| (c as u32) >= 0x0590);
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

/// Splits a directional run into maximal contiguous spans sharing the same resolved `FontFace`.
fn segment_by_face<'a>(
    primary: &'a Arc<FontFace>,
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
            fallback.iter().find(|f| f.font.has_color() && f.font.has_glyph(ch))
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
            && (ch == '\u{200C}' || ch == '\u{200D}' || prev_face.font.has_glyph(ch))
        {
            prev_face.clone()
        } else {
            let picked = pick_face(primary, fallback, ch);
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
    text.bytes().all(|b| b >= 0x20 && b < 0x7F)
}

/// Measures the shaped advance width of a run in CSS pixels using `fontdue` + kerning for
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

    // Fast path for plain ASCII LTR: exact fontdue advance + TrueType kerning in nanoseconds
    // (skipped when a subset/icon webfont lacks glyphs so per-character fallback rescues ASCII).
    if !base_rtl && is_plain_ascii(text) && resolved.face.font.covers_plain_ascii(text) {
        let inner = resolved.face.font.inner();
        let mut width = 0.0f32;
        let mut prev: Option<char> = None;
        let mut count = 0usize;
        for ch in text.chars() {
            if let Some(p) = prev
                && let Some(kern) = inner.horizontal_kern(p, ch, font_size)
            {
                width += kern;
            }
            width += inner.metrics(ch, font_size).advance_width;
            prev = Some(ch);
            count += 1;
        }
        if count > 1 && letter_spacing.abs() > 0.0001 {
            width += letter_spacing * (count - 1) as f32;
        }
        return width.max(0.0);
    }

    let mut reg = registry();
    reg.ensure_script_fallbacks(text);
    let fallback = reg.glyph_fallback_chain();
    let visual_runs = build_visual_bidi_runs(text, base_rtl);
    let mut total_width = 0.0f32;
    let mut glyph_count = 0usize;

    for (run_text, is_rtl) in visual_runs {
        let mut segments = segment_by_face(&resolved.face, fallback, &run_text);
        if is_rtl {
            segments.reverse();
        }
        for (face, seg) in segments {
            if !is_rtl && is_plain_ascii(&seg) && !face.font.is_instance() {
                let inner = face.font.inner();
                let mut prev: Option<char> = None;
                for ch in seg.chars() {
                    if let Some(p) = prev
                        && let Some(kern) = inner.horizontal_kern(p, ch, font_size)
                    {
                        total_width += kern;
                    }
                    total_width += inner.metrics(ch, font_size).advance_width;
                    prev = Some(ch);
                    glyph_count += 1;
                }
            } else if let Some(mut rb_face) = RbFace::from_slice(face.font.raw_bytes(), 0) {
                if face.font.is_instance() {
                    let vars: Vec<rustybuzz::Variation> = face
                        .font
                        .coords()
                        .iter()
                        .map(|(t, v)| rustybuzz::Variation { tag: rustybuzz::ttf_parser::Tag::from_bytes(t), value: *v })
                        .collect();
                    rb_face.set_variations(&vars);
                }
                let mut buf = UnicodeBuffer::new();
                buf.push_str(&seg);
                buf.set_direction(if is_rtl {
                    RbDirection::RightToLeft
                } else {
                    RbDirection::LeftToRight
                });
                let output = rustybuzz::shape(&rb_face, &[], buf);
                let scale = font_size / face.font.units_per_em().max(1.0);
                for pos in output.glyph_positions() {
                    total_width += pos.x_advance as f32 * scale;
                    glyph_count += 1;
                }
            } else {
                for ch in seg.chars() {
                    total_width += face.font.inner().metrics(ch, font_size).advance_width;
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
            .metrics(' ', font_size)
            .advance_width
    } else {
        font_for_char(resolved, ' ')
            .font
            .inner()
            .metrics(' ', font_size)
            .advance_width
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

/// Shapes (via `rustybuzz` GSUB/GPOS for complex scripts, kerning-aware `fontdue` fast-path for
/// plain ASCII LTR), reorders (via UAX #9 BiDi), and rasterizes every glyph in visual order.
pub fn rasterize_run_directed(
    resolved: &ResolvedFont,
    text: &str,
    font_size: f32,
    letter_spacing: f32,
    base_rtl: bool,
) -> Vec<PlacedGlyph> {
    if text.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
        return Vec::new();
    }

    if !base_rtl && is_plain_ascii(text) && resolved.face.font.covers_plain_ascii(text) {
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
    let visual_runs = build_visual_bidi_runs(text, base_rtl);
    let mut out = Vec::with_capacity(text.chars().count());
    let mut cursor = 0.0f32;

    for (run_text, is_rtl) in visual_runs {
        let mut segments = segment_by_face(&resolved.face, fallback, &run_text);
        if is_rtl {
            segments.reverse();
        }
        for (face, seg) in segments {
            if !is_rtl && is_plain_ascii(&seg) && !face.font.is_instance() {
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
            } else if let Some(mut rb_face) = RbFace::from_slice(face.font.raw_bytes(), 0) {
                if face.font.is_instance() {
                    let vars: Vec<rustybuzz::Variation> = face
                        .font
                        .coords()
                        .iter()
                        .map(|(t, v)| rustybuzz::Variation { tag: rustybuzz::ttf_parser::Tag::from_bytes(t), value: *v })
                        .collect();
                    rb_face.set_variations(&vars);
                }
                let mut buf = UnicodeBuffer::new();
                buf.push_str(&seg);
                buf.set_direction(if is_rtl {
                    RbDirection::RightToLeft
                } else {
                    RbDirection::LeftToRight
                });
                let output = rustybuzz::shape(&rb_face, &[], buf);
                let scale = font_size / face.font.units_per_em().max(1.0);
                let infos = output.glyph_infos();
                let positions = output.glyph_positions();
                for (info, pos) in infos.iter().zip(positions.iter()) {
                    let glyph_id = info.glyph_id as u16;
                    let advance = pos.x_advance as f32 * scale;
                    let x_off = pos.x_offset as f32 * scale;
                    let y_off = pos.y_offset as f32 * scale;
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
    pick_face(&resolved.face, fallback, c).clone()
}
