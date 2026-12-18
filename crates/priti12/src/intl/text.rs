//! ECMA-402 `Intl.Collator`, `Intl.ListFormat`, `Intl.DisplayNames` and `Intl.Segmenter`.
//! (`Intl.PluralRules` lives in `plural`, `Intl.RelativeTimeFormat` in `relative`.)
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use std::cmp::Ordering;

use super::cldr::{LocaleData, resolve_locale};
use super::number::FormatPart;

// ---------------------------------------------------------------------------
// 2. Intl.Collator (Unicode-aware base/accent/case/variant + natural numeric sort)

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sensitivity {
    Base,
    Accent,
    Case,
    Variant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseFirst {
    False,
    Upper,
    Lower,
}

#[derive(Clone, Copy, Debug)]
pub struct CollatorOptions {
    pub sensitivity: Sensitivity,
    pub ignore_punctuation: bool,
    pub numeric: bool,
    pub case_first: CaseFirst,
}

impl Default for CollatorOptions {
    fn default() -> Self {
        Self {
            sensitivity: Sensitivity::Variant,
            ignore_punctuation: false,
            numeric: false,
            case_first: CaseFirst::False,
        }
    }
}

fn strip_combining_marks(s: &str) -> String {
    let nfd = crate::normalize::normalize(s, crate::normalize::Form::Nfd);
    nfd.chars().filter(|&c| !is_combining_diacritic(c)).collect()
}

fn is_combining_diacritic(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0xFE20..=0xFE2F)
}

fn strip_punct(s: &str) -> String {
    s.chars().filter(|c| !c.is_ascii_punctuation() && !c.is_whitespace()).collect()
}

/// Natural numeric-aware string comparison (`"item2" < "item10"`).
fn compare_numeric(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        na.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut nb = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        nb.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                ai.next();
                bi.next();
                let ord = ca.cmp(&cb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn collate_compare(opts: &CollatorOptions, a: &str, b: &str) -> i32 {
    let sa_owned = if opts.ignore_punctuation { strip_punct(a) } else { a.to_string() };
    let sb_owned = if opts.ignore_punctuation { strip_punct(b) } else { b.to_string() };

    let base_a = strip_combining_marks(&sa_owned).to_lowercase();
    let base_b = strip_combining_marks(&sb_owned).to_lowercase();

    let primary = if opts.numeric {
        compare_numeric(&base_a, &base_b)
    } else {
        base_a.cmp(&base_b)
    };
    if primary != Ordering::Equal {
        return primary as i32;
    }

    // Accent pass (secondary)
    if matches!(opts.sensitivity, Sensitivity::Accent | Sensitivity::Variant) {
        let la = sa_owned.to_lowercase();
        let lb = sb_owned.to_lowercase();
        let sec = la.cmp(&lb);
        if sec != Ordering::Equal {
            return sec as i32;
        }
    }

    // Case pass (tertiary)
    if matches!(opts.sensitivity, Sensitivity::Case | Sensitivity::Variant) {
        let ca = if opts.sensitivity == Sensitivity::Case {
            strip_combining_marks(&sa_owned)
        } else {
            sa_owned
        };
        let cb = if opts.sensitivity == Sensitivity::Case {
            strip_combining_marks(&sb_owned)
        } else {
            sb_owned
        };
        for (xa, xb) in ca.chars().zip(cb.chars()) {
            if xa != xb {
                let a_upper = xa.is_uppercase();
                let b_upper = xb.is_uppercase();
                if a_upper != b_upper {
                    return match opts.case_first {
                        CaseFirst::Upper => if a_upper { -1 } else { 1 },
                        CaseFirst::Lower | CaseFirst::False => if a_upper { 1 } else { -1 },
                    };
                }
                return xa.cmp(&xb) as i32;
            }
        }
        return ca.len().cmp(&cb.len()) as i32;
    }

    0
}

// ---------------------------------------------------------------------------
// 4. Intl.ListFormat

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListType {
    Conjunction,
    Disjunction,
    Unit,
}

pub fn format_list_parts(loc: &LocaleData, kind: ListType, items: &[String]) -> Vec<FormatPart> {
    let mut out = Vec::new();
    match items.len() {
        0 => {}
        1 => out.push(FormatPart { kind: "element", value: items[0].clone() }),
        2 => {
            let sep = match kind {
                ListType::Conjunction => loc.list_two_and,
                ListType::Disjunction => loc.list_two_or,
                ListType::Unit => loc.list_sep,
            };
            out.push(FormatPart { kind: "element", value: items[0].clone() });
            out.push(FormatPart { kind: "literal", value: sep.into() });
            out.push(FormatPart { kind: "element", value: items[1].clone() });
        }
        n => {
            let last_sep = match kind {
                ListType::Conjunction => loc.list_and,
                ListType::Disjunction => loc.list_or,
                ListType::Unit => loc.list_sep,
            };
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    let sep = if i == n - 1 { last_sep } else { loc.list_sep };
                    out.push(FormatPart { kind: "literal", value: sep.into() });
                }
                out.push(FormatPart { kind: "element", value: item.clone() });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 5. Intl.DisplayNames (Regions, Languages, Scripts, Currencies)

pub fn display_name(locale_tag: &str, kind: &str, code: &str) -> Option<String> {
    let loc = resolve_locale(locale_tag);
    let hi = loc.language == "hi";
    match kind {
        "region" => {
            let name = match code.to_ascii_uppercase().as_str() {
                "IN" => if hi { "भारत" } else { "India" },
                "US" => if hi { "संयुक्त राज्य" } else { "United States" },
                "GB" => if hi { "यूनाइटेड किंगडम" } else { "United Kingdom" },
                "FR" => if hi { "फ़्रांस" } else { "France" },
                "DE" => if hi { "जर्मनी" } else { "Germany" },
                "ES" => if hi { "स्पेन" } else { "Spain" },
                "JP" => if hi { "जापान" } else { "Japan" },
                "CN" => if hi { "चीन" } else { "China" },
                "RU" => if hi { "रूस" } else { "Russia" },
                "SA" => if hi { "सऊदी अरब" } else { "Saudi Arabia" },
                "AE" => if hi { "संयुक्त अरब अमीरात" } else { "United Arab Emirates" },
                "BR" => if hi { "ब्राज़ील" } else { "Brazil" },
                "CA" => if hi { "कनाडा" } else { "Canada" },
                "AU" => if hi { "ऑस्ट्रेलिया" } else { "Australia" },
                "SG" => if hi { "सिंगापुर" } else { "Singapore" },
                "BD" => if hi { "बांग्लादेश" } else { "Bangladesh" },
                "NP" => if hi { "नेपाल" } else { "Nepal" },
                "LK" => if hi { "श्रीलंका" } else { "Sri Lanka" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "language" => {
            let base = code.split(['-', '_']).next().unwrap_or(code).to_ascii_lowercase();
            let name = match base.as_str() {
                "hi" => if hi { "हिन्दी" } else { "Hindi" },
                "en" => if hi { "अंग्रेज़ी" } else { "English" },
                "bn" => if hi { "बंगाली" } else { "Bangla" },
                "ta" => if hi { "तमिल" } else { "Tamil" },
                "te" => if hi { "तेलुगू" } else { "Telugu" },
                "mr" => if hi { "मराठी" } else { "Marathi" },
                "gu" => if hi { "गुजराती" } else { "Gujarati" },
                "kn" => if hi { "कन्नड़" } else { "Kannada" },
                "ml" => if hi { "मलयालम" } else { "Malayalam" },
                "pa" => if hi { "पंजाबी" } else { "Punjabi" },
                "fr" => if hi { "फ़्रेंच" } else { "French" },
                "de" => if hi { "जर्मन" } else { "German" },
                "es" => if hi { "स्पेनी" } else { "Spanish" },
                "ja" => if hi { "जापानी" } else { "Japanese" },
                "zh" => if hi { "चीनी" } else { "Chinese" },
                "ar" => if hi { "अरबी" } else { "Arabic" },
                "ru" => if hi { "रूसी" } else { "Russian" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "currency" => {
            let name = match code.to_ascii_uppercase().as_str() {
                "INR" => if hi { "भारतीय रुपया" } else { "Indian Rupee" },
                "USD" => if hi { "यूएस डॉलर" } else { "US Dollar" },
                "EUR" => if hi { "यूरो" } else { "Euro" },
                "GBP" => if hi { "ब्रिटिश पाउंड" } else { "British Pound" },
                "JPY" => if hi { "जापानी येन" } else { "Japanese Yen" },
                "CNY" => if hi { "चीनी युआन" } else { "Chinese Yuan" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "script" => {
            let name = match code {
                "Deva" => if hi { "देवनागरी" } else { "Devanagari" },
                "Latn" => if hi { "लैटिन" } else { "Latin" },
                "Beng" => if hi { "बंगाली" } else { "Bangla" },
                "Taml" => if hi { "तमिल" } else { "Tamil" },
                "Telu" => if hi { "तेलुगू" } else { "Telugu" },
                "Gujr" => if hi { "गुजराती" } else { "Gujarati" },
                "Arab" => if hi { "अरबी" } else { "Arabic" },
                "Cyrl" => if hi { "सिरिलिक" } else { "Cyrillic" },
                _ => return None,
            };
            Some(name.to_string())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// 6. Intl.Segmenter (UAX #29 Grapheme, Word & Sentence Segmentation)

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub segment: String,
    /// UTF-16 code unit index (per ECMAScript `Intl.Segmenter` spec!).
    pub utf16_index: usize,
    pub is_word_like: Option<bool>,
}

fn is_extend_or_virama(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x0300..=0x036F      // Combining Diacritical Marks
        | 0x0900..=0x0903    // Devanagari signs
        | 0x093A..=0x094F    // Devanagari vowel signs + virama (0x094D)
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0981..=0x0983    // Bengali combining signs
        | 0x09BC..=0x09CD    // Bengali nukta + vowel signs + virama
        | 0x0A01..=0x0A03    // Gurmukhi signs
        | 0x0A3C..=0x0A4D    // Gurmukhi vowel signs + virama
        | 0x0A81..=0x0A83    // Gujarati signs
        | 0x0ABC..=0x0ACD    // Gujarati vowel signs + virama
        | 0x0B82..=0x0B83    // Tamil signs
        | 0x0BBE..=0x0BCD    // Tamil vowel signs + virama
        | 0x0C00..=0x0C04    // Telugu signs
        | 0x0C3E..=0x0C4D    // Telugu vowel signs + virama
        | 0x200C..=0x200D    // ZWNJ / ZWJ
        | 0xFE00..=0xFE0F    // Variation selectors
        | 0x1F3FB..=0x1F3FF  // Emoji skin tone modifiers
    )
}

fn is_indic_virama(c: char) -> bool {
    matches!(c as u32, 0x094D | 0x09CD | 0x0A4D | 0x0ACD | 0x0BCD | 0x0C4D | 0x0CCD | 0x0D4D)
}

fn is_regional_indicator(c: char) -> bool {
    (0x1F1E6..=0x1F1FF).contains(&(c as u32))
}

/// Segments `input` by `"grapheme"`, `"word"`, or `"sentence"` with exact UTF-16 indices.
pub fn segment_text(input: &str, granularity: &str) -> Vec<Segment> {
    match granularity {
        "word" => segment_words(input),
        "sentence" => segment_sentences(input),
        _ => segment_graphemes(input),
    }
}

fn segment_graphemes(input: &str) -> Vec<Segment> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut utf16_pos = 0usize;

    while i < chars.len() {
        let start_u16 = utf16_pos;
        let mut cluster = String::new();
        let first = chars[i];
        cluster.push(first);
        utf16_pos += first.len_utf16();
        i += 1;

        // CRLF stays one grapheme cluster (GB3).
        if first == '\r' && i < chars.len() && chars[i] == '\n' {
            cluster.push('\n');
            utf16_pos += 1;
            i += 1;
        } else if is_regional_indicator(first) && i < chars.len() && is_regional_indicator(chars[i]) {
            // Pair of Regional Indicator symbols (country flags like 🇮🇳).
            cluster.push(chars[i]);
            utf16_pos += chars[i].len_utf16();
            i += 1;
        } else {
            // Attach combining marks, Indic matras/virama conjuncts, variation selectors, and ZWJ sequences.
            while i < chars.len() {
                let prev = cluster.chars().last().unwrap_or(first);
                let cur = chars[i];
                if is_extend_or_virama(cur) || prev == '\u{200D}' || is_indic_virama(prev) {
                    cluster.push(cur);
                    utf16_pos += cur.len_utf16();
                    i += 1;
                } else {
                    break;
                }
            }
        }
        out.push(Segment { segment: cluster, utf16_index: start_u16, is_word_like: None });
    }
    out
}

fn segment_words(input: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut utf16_pos = 0usize;
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        let start_u16 = utf16_pos;
        let mut seg = String::new();
        let word_like = ch.is_alphanumeric();
        if word_like {
            while let Some(&c) = chars.peek() {
                if c.is_alphanumeric() || is_extend_or_virama(c) || c == '_' {
                    seg.push(c);
                    utf16_pos += c.len_utf16();
                    chars.next();
                } else {
                    break;
                }
            }
        } else if ch.is_whitespace() {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    seg.push(c);
                    utf16_pos += c.len_utf16();
                    chars.next();
                } else {
                    break;
                }
            }
        } else {
            seg.push(ch);
            utf16_pos += ch.len_utf16();
            chars.next();
        }
        out.push(Segment { segment: seg, utf16_index: start_u16, is_word_like: Some(word_like) });
    }
    out
}

fn segment_sentences(input: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut start_u16 = 0usize;
    let mut utf16_pos = 0usize;
    let mut cur = String::new();
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        cur.push(c);
        utf16_pos += c.len_utf16();
        // Sentence terminators: `.`, `!`, `?`, Devanagari Danda `।`, CJK `。`, `！`, `？`
        if matches!(c, '.' | '!' | '?' | '।' | '。' | '！' | '？') {
            while let Some(&next) = chars.peek() {
                if next.is_whitespace() || matches!(next, '"' | '\'' | ')' | ']' | '”' | '’') {
                    cur.push(next);
                    utf16_pos += next.len_utf16();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push(Segment {
                segment: std::mem::take(&mut cur),
                utf16_index: start_u16,
                is_word_like: None,
            });
            start_u16 = utf16_pos;
        }
    }
    if !cur.is_empty() {
        out.push(Segment { segment: cur, utf16_index: start_u16, is_word_like: None });
    }
    out
}
