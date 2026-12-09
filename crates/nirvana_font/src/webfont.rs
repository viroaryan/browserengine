//! Author `@font-face` web font decoding (TTF/OTF, WOFF 1.0, WOFF 2.0) and registration
//! into [`crate::registry::FontRegistry`].

use crate::font::Font;
use crate::registry::{FontFace, normalize_family};
use std::borrow::Cow;
use std::sync::Arc;

/// Maximum allowed decompressed OpenType payload size (8 MiB) to defend against font bombs.
const MAX_DECOMPRESSED_FONT_BYTES: usize = 8 * 1024 * 1024;

/// Decodes raw TTF/OTF, WOFF 1.0 (`wOFF`), or WOFF 2.0 (`wOF2`) web font bytes into
/// raw OpenType/TrueType bytes suitable for `fontdue`.
pub fn decode_web_font_bytes(bytes: &[u8]) -> Option<Cow<'_, [u8]>> {
    if bytes.len() < 16 {
        return None;
    }
    match &bytes[..4] {
        // Raw TrueType / OpenType / Apple TrueType / Type 1 SFNT / Font Collection
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"typ1" | b"ttcf" => Some(Cow::Borrowed(bytes)),
        // WOFF 2.0 (Brotli-compressed SFNT)
        b"wOF2" => {
            let decoded = crate::woff::decode_woff2(bytes, MAX_DECOMPRESSED_FONT_BYTES).ok()?;
            if decoded.len() < 16 || decoded.len() > MAX_DECOMPRESSED_FONT_BYTES {
                return None;
            }
            Some(Cow::Owned(decoded))
        }
        // WOFF 1.0 (zlib-compressed SFNT)
        b"wOFF" => {
            let decoded = crate::woff::decode_woff1(bytes, MAX_DECOMPRESSED_FONT_BYTES).ok()?;
            if decoded.len() < 16 || decoded.len() > MAX_DECOMPRESSED_FONT_BYTES {
                return None;
            }
            Some(Cow::Owned(decoded))
        }
        _ => None,
    }
}

/// Decodes raw TrueType/OpenType/WOFF/WOFF2 font bytes and registers them into the global font
/// registry under `(family, weight, italic)` so subsequent CSS `resolve_font` calls pick up
/// the web font.
///
/// Returns `true` if the bytes decoded into a valid face and were registered.
pub fn register_web_font(family: &str, weight: u16, italic: bool, bytes: &[u8]) -> bool {
    let clean_family = family.trim().trim_matches(['"', '\'']);
    if clean_family.is_empty() || bytes.len() < 16 {
        return false;
    }
    let Some(sfnt) = decode_web_font_bytes(bytes) else {
        return false;
    };
    let Ok(font) = Font::from_bytes(&sfnt) else {
        return false;
    };
    // A variable font is drawn at its default instance, so it counts as that weight:
    // a `font-weight: 700` request then gets synthetic bold instead of a light face.
    let weight = font.variable_default_weight().unwrap_or(weight);
    let face = Arc::new(FontFace {
        family: clean_family.to_string(),
        weight: weight.clamp(100, 900),
        italic,
        font,
        path: None,
    });
    crate::registry::register_dynamic_face(&normalize_family(clean_family), face);
    true
}
