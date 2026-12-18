//! Language-sensitive case mapping for `String.prototype.toLocaleUpperCase` and
//! `toLocaleLowerCase` (ECMA-402 §19.1.2, §19.1.3, TransformCase).
//!
//! Unicode's SpecialCasing.txt has conditional mappings for three languages: Turkish and
//! Azerbaijani (dotted and dotless i) and Lithuanian (keeping the dot on i under accents).
//! Every other language uses the default full case mapping, which Rust's `str` already
//! implements (Final_Sigma included). The language rules here rewrite only the characters
//! they cover, into characters that are already in the target case, and then hand the whole
//! string to the default mapping, so contexts such as Final_Sigma still see the full text.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use crate::normalize::ccc;

/// The languages with their own case rules, as `TransformCase`'s available locales.
pub const LANGUAGES: [&str; 3] = ["az", "lt", "tr"];

/// Soft_Dotted (PropList.txt, Unicode 17): letters whose dot goes away under an accent.
const SOFT_DOTTED: [(u32, u32); 34] = [
    (0x69, 0x6A),
    (0x12F, 0x12F),
    (0x249, 0x249),
    (0x268, 0x268),
    (0x29D, 0x29D),
    (0x2B2, 0x2B2),
    (0x3F3, 0x3F3),
    (0x456, 0x456),
    (0x458, 0x458),
    (0x1D62, 0x1D62),
    (0x1D96, 0x1D96),
    (0x1DA4, 0x1DA4),
    (0x1DA8, 0x1DA8),
    (0x1E2D, 0x1E2D),
    (0x1ECB, 0x1ECB),
    (0x2071, 0x2071),
    (0x2148, 0x2149),
    (0x2C7C, 0x2C7C),
    (0x1D422, 0x1D423),
    (0x1D456, 0x1D457),
    (0x1D48A, 0x1D48B),
    (0x1D4BE, 0x1D4BF),
    (0x1D4F2, 0x1D4F3),
    (0x1D526, 0x1D527),
    (0x1D55A, 0x1D55B),
    (0x1D58E, 0x1D58F),
    (0x1D5C2, 0x1D5C3),
    (0x1D5F6, 0x1D5F7),
    (0x1D62A, 0x1D62B),
    (0x1D65E, 0x1D65F),
    (0x1D692, 0x1D693),
    (0x1DF1A, 0x1DF1A),
    (0x1E04C, 0x1E04D),
    (0x1E068, 0x1E068),
];

const DOT_ABOVE: char = '\u{0307}';

fn soft_dotted(c: char) -> bool {
    let c = c as u32;
    SOFT_DOTTED.binary_search_by(|&(lo, hi)| {
        if hi < c {
            std::cmp::Ordering::Less
        } else if lo > c {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

/// The rank `ccc` gives canonical combining class 230 (Above).
fn above() -> u8 {
    ccc(0x0301)
}

/// Whether a mark of class 0 or 230 ends the context window (SpecialCasing's conditions look
/// past other marks only).
fn blocks(c: char) -> bool {
    let k = ccc(c as u32);
    k == 0 || k == above()
}

/// More_Above: a mark of class 230 follows, with no class 0 or 230 character between.
fn more_above(cs: &[char], i: usize) -> bool {
    for &c in &cs[i + 1..] {
        let k = ccc(c as u32);
        if k == above() {
            return true;
        }
        if k == 0 {
            return false;
        }
    }
    false
}

/// Before_Dot: U+0307 follows, with no class 0 or 230 character between.
fn before_dot(cs: &[char], i: usize) -> bool {
    for &c in &cs[i + 1..] {
        if c == DOT_ABOVE {
            return true;
        }
        if blocks(c) {
            return false;
        }
    }
    false
}

/// The index of the character this one follows in the sense of After_I and
/// After_Soft_Dotted: the nearest earlier class 0 or 230 character.
fn previous_blocker(cs: &[char], i: usize) -> Option<char> {
    cs[..i].iter().rev().copied().find(|&c| blocks(c))
}

/// Lowercases `s` by the rules of `lang` (`"tr"`, `"az"`, `"lt"` or anything else for the
/// default mapping).
pub fn to_lower(s: &str, lang: &str) -> String {
    match lang {
        "tr" | "az" => s.to_lowercase_with(turkic_lower),
        "lt" => s.to_lowercase_with(lithuanian_lower),
        _ => s.to_lowercase(),
    }
}

/// Uppercases `s` by the rules of `lang`.
pub fn to_upper(s: &str, lang: &str) -> String {
    match lang {
        "tr" | "az" => {
            if !s.contains('i') {
                return s.to_uppercase();
            }
            s.replace('i', "\u{0130}").to_uppercase()
        }
        "lt" => {
            if !s.contains(DOT_ABOVE) {
                return s.to_uppercase();
            }
            let cs: Vec<char> = s.chars().collect();
            let mut out = String::with_capacity(s.len());
            for (i, &c) in cs.iter().enumerate() {
                // After_Soft_Dotted: the dot was only there to keep the i's own dot.
                if c == DOT_ABOVE && previous_blocker(&cs, i).is_some_and(soft_dotted) {
                    continue;
                }
                out.push(c);
            }
            out.to_uppercase()
        }
        _ => s.to_uppercase(),
    }
}

/// A per-character rewrite before the default lowercase mapping: `Some(text)` replaces the
/// character at `i`, `None` keeps it.
type Rewrite = fn(&[char], usize) -> Option<&'static str>;

trait LowerWith {
    fn to_lowercase_with(&self, rewrite: Rewrite) -> String;
}

impl LowerWith for str {
    fn to_lowercase_with(&self, rewrite: Rewrite) -> String {
        let cs: Vec<char> = self.chars().collect();
        let mut pre = String::with_capacity(self.len() + 4);
        let mut changed = false;
        for i in 0..cs.len() {
            match rewrite(&cs, i) {
                Some(r) => {
                    pre.push_str(r);
                    changed = true;
                }
                None => pre.push(cs[i]),
            }
        }
        if changed { pre.to_lowercase() } else { self.to_lowercase() }
    }
}

fn turkic_lower(cs: &[char], i: usize) -> Option<&'static str> {
    match cs[i] {
        '\u{0130}' => Some("i"),
        // After_I: the dot joins the capital I into a plain i.
        DOT_ABOVE if previous_blocker(cs, i) == Some('I') => Some(""),
        'I' if before_dot(cs, i) => Some("i"),
        'I' => Some("\u{0131}"),
        _ => None,
    }
}

fn lithuanian_lower(cs: &[char], i: usize) -> Option<&'static str> {
    match cs[i] {
        'I' if more_above(cs, i) => Some("i\u{0307}"),
        'J' if more_above(cs, i) => Some("j\u{0307}"),
        '\u{012E}' if more_above(cs, i) => Some("\u{012F}\u{0307}"),
        '\u{00CC}' => Some("i\u{0307}\u{0300}"),
        '\u{00CD}' => Some("i\u{0307}\u{0301}"),
        '\u{0128}' => Some("i\u{0307}\u{0303}"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turkish() {
        assert_eq!(to_upper("istanbul", "tr"), "İSTANBUL");
        assert_eq!(to_lower("DİYARBAKIR", "tr"), "diyarbakır");
        assert_eq!(to_lower("I\u{0307}", "tr"), "i");
        assert_eq!(to_lower("I\u{0316}\u{0307}", "az"), "i\u{0316}");
        assert_eq!(to_lower("I\u{0301}\u{0307}", "tr"), "ı\u{0301}\u{0307}");
        assert_eq!(to_lower("ΟΔΟΣ I", "tr"), "οδος ı");
        assert_eq!(to_upper("istanbul", "en"), "ISTANBUL");
    }

    #[test]
    fn lithuanian() {
        assert_eq!(to_lower("I\u{0300}", "lt"), "i\u{0307}\u{0300}");
        assert_eq!(to_lower("\u{00CC}", "lt"), "i\u{0307}\u{0300}");
        assert_eq!(to_lower("I", "lt"), "i");
        assert_eq!(to_lower("J\u{0316}\u{0301}", "lt"), "j\u{0307}\u{0316}\u{0301}");
        assert_eq!(to_upper("i\u{0307}", "lt"), "I");
        assert_eq!(to_upper("i\u{0316}\u{0307}", "lt"), "I\u{0316}");
        assert_eq!(to_upper("a\u{0307}", "lt"), "A\u{0307}");
    }

    #[test]
    fn default_mapping_keeps_final_sigma() {
        assert_eq!(to_lower("ΟΔΟΣ", "lt"), "οδος");
        assert_eq!(to_lower("ΟΔΟΣ", "und"), "οδος");
    }
}
