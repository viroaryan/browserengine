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

/// Decodes and parses web font bytes so that registering them later (on the thread that
/// commits the page) finds the parse done (see `Font`'s shared parse cache). Meant for
/// the threads that download fonts, so faces parse in parallel and off the commit.
pub fn warm_web_font(bytes: &[u8]) {
    if let Some(sfnt) = decode_web_font_bytes(bytes) {
        let _ = Font::from_bytes(&sfnt);
    }
}

/// Outcome of checking web font bytes before registering them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebFontCheck {
    /// The bytes decode to a usable face.
    Valid,
    /// The bytes are not a font this engine can decode (bad header, corrupt tables).
    Invalid,
}

/// Whether `bytes` (TTF/OTF/TTC/WOFF/WOFF2) decode to a usable face, without registering.
pub fn check_web_font(bytes: &[u8]) -> WebFontCheck {
    match decode_web_font_bytes(bytes) {
        Some(sfnt) if Font::from_bytes(&sfnt).is_ok() => WebFontCheck::Valid,
        _ => WebFontCheck::Invalid,
    }
}

/// Registers the installed face that `local(name)` names under `family`, so text set in
/// `family` draws with it. Returns `false` when no installed face has that name.
pub fn register_local_alias(local_name: &str, family: &str, weight: u16, italic: bool) -> bool {
    let clean_family = family.trim();
    if clean_family.is_empty() {
        return false;
    }
    let Some(source) = crate::registry::registry().local_face(local_name, weight, italic) else {
        return false;
    };
    let (bytes, index) = source.font.sfnt_data();
    let Ok(font) = Font::from_bytes_index(bytes, index) else {
        return false;
    };
    let face = Arc::new(FontFace {
        family: clean_family.to_string(),
        weight: weight.clamp(100, 900),
        italic,
        font,
        path: source.path.clone(),
    });
    crate::registry::register_dynamic_face(&normalize_family(clean_family), face);
    true
}

/// A decoded web font ready for the registry: its registry key and face.
fn prepare_web_face(family: &str, weight: u16, italic: bool, bytes: &[u8]) -> Option<(String, Arc<FontFace>)> {
    let clean_family = family.trim().trim_matches(['"', '\'']);
    if clean_family.is_empty() || bytes.len() < 16 {
        return None;
    }
    let sfnt = decode_web_font_bytes(bytes)?;
    let font = Font::from_bytes(&sfnt).ok()?;
    let weight = font.variable_default_weight().unwrap_or(weight);
    let face = Arc::new(FontFace {
        family: clean_family.to_string(),
        weight: weight.clamp(100, 900),
        italic,
        font,
        path: None,
    });
    Some((normalize_family(clean_family), face))
}

/// Registers a script-created `FontFace` (CSS Font Loading): like [`register_web_font`],
/// but a face added later replaces one with the same family, weight and style.
pub fn register_script_font(family: &str, weight: u16, italic: bool, bytes: &[u8]) -> bool {
    let Some((key, face)) = prepare_web_face(family, weight, italic, bytes) else {
        return false;
    };
    crate::registry::replace_dynamic_face(&key, face);
    true
}

/// Takes a face registered by [`register_script_font`] back out of the registry: a
/// `FontFace` that left the document's font set, or changed its family or style.
pub fn unregister_script_font(family: &str, weight: u16, italic: bool, bytes: &[u8]) -> bool {
    let Some((key, face)) = prepare_web_face(family, weight, italic, bytes) else {
        return false;
    };
    let (sfnt, _) = face.font.sfnt_data();
    crate::registry::remove_dynamic_face(&key, face.weight, face.italic, sfnt)
}

#[cfg(test)]
mod check_tests {
    use super::*;

    #[test]
    fn script_fonts_replace_and_unregister() {
        let bytes = crate::DEFAULT_FONT_BYTES;
        assert!(register_script_font("Nirvana Script Test", 400, true, bytes));
        assert!(register_script_font("Nirvana Script Test", 400, true, bytes));
        assert!(unregister_script_font("Nirvana Script Test", 400, true, bytes));
        assert!(!unregister_script_font("Nirvana Script Test", 400, true, bytes));
        assert!(!register_script_font("", 400, false, bytes));
    }

    #[test]
    fn rejects_garbage_and_accepts_the_default_face() {
        assert_eq!(check_web_font(&[0u8; 8]), WebFontCheck::Invalid);
        assert_eq!(check_web_font(b"wOF2 this is not a woff2 payload at all"), WebFontCheck::Invalid);
        assert_eq!(check_web_font(crate::DEFAULT_FONT_BYTES), WebFontCheck::Valid);
    }

    #[test]
    fn local_alias_needs_an_installed_face() {
        assert!(!register_local_alias("nonexistentfont-9a1a9f78", "Alias", 400, false));
        assert!(!register_local_alias("Arial", "  ", 400, false));
    }
}
