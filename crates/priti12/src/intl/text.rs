//! ECMA-402 `Intl.PluralRules`, `Intl.Collator`, `Intl.RelativeTimeFormat`,
//! `Intl.ListFormat`, `Intl.DisplayNames`, and `Intl.Segmenter`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use std::cmp::Ordering;

use super::cldr::{LocaleData, PluralCategory, resolve_locale};
use super::number::FormatPart;

// ---------------------------------------------------------------------------
// 1. Intl.PluralRules (CLDR Cardinal & Ordinal rules across all 18 locales)

pub fn select_plural(lang: &str, ordinal: bool, n: f64) -> PluralCategory {
    if !n.is_finite() {
        return PluralCategory::Other;
    }
    let abs = n.abs();
    let is_int = abs.fract() == 0.0;
    let i = abs.trunc() as u64;

    if ordinal {
        return match lang {
            "en" => {
                let m10 = i % 10;
                let m100 = i % 100;
                if m10 == 1 && m100 != 11 {
                    PluralCategory::One
                } else if m10 == 2 && m100 != 12 {
                    PluralCategory::Two
                } else if m10 == 3 && m100 != 13 {
                    PluralCategory::Few
                } else {
                    PluralCategory::Other
                }
            }
            "hi" | "gu" | "mr" => match i {
                1 => PluralCategory::One,
                2 | 3 => PluralCategory::Two,
                4 => PluralCategory::Few,
                6 => PluralCategory::Many,
                _ => PluralCategory::Other,
            },
            "bn" => match i {
                1 | 5 | 7 | 8 | 9 | 10 => PluralCategory::One,
                2 | 3 => PluralCategory::Two,
                4 => PluralCategory::Few,
                6 => PluralCategory::Many,
                _ => PluralCategory::Other,
            },
            "fr" => {
                if i == 1 { PluralCategory::One } else { PluralCategory::Other }
            }
            _ => PluralCategory::Other,
        };
    }

    // Cardinal rules (exact CLDR formulas)
    match lang {
        // Hindi, Bengali, Gujarati, Kannada, Marathi, Punjabi, French: 0 and 1 -> `one`
        "hi" | "bn" | "gu" | "kn" | "mr" | "pa" | "fr" => {
            if abs >= 0.0 && abs <= 1.0 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        // Arabic: full 6-form CLDR cardinal rule!
        "ar" => {
            if abs == 0.0 {
                PluralCategory::Zero
            } else if abs == 1.0 {
                PluralCategory::One
            } else if abs == 2.0 {
                PluralCategory::Two
            } else if is_int && (3..=10).contains(&(i % 100)) {
                PluralCategory::Few
            } else if is_int && (11..=99).contains(&(i % 100)) {
                PluralCategory::Many
            } else {
                PluralCategory::Other
            }
        }
        // Russian / Slavic: 1 -> one, 2..4 -> few, 5..20 -> many
        "ru" => {
            if !is_int {
                PluralCategory::Other
            } else {
                let m10 = i % 10;
                let m100 = i % 100;
                if m10 == 1 && m100 != 11 {
                    PluralCategory::One
                } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                    PluralCategory::Few
                } else {
                    PluralCategory::Many
                }
            }
        }
        // East Asian: no grammatical plural
        "ja" | "zh" | "ko" => PluralCategory::Other,
        // English, German, Spanish, Tamil, Telugu, Malayalam: exact 1 -> `one`
        _ => {
            if is_int && i == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
    }
}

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
// 3. Intl.RelativeTimeFormat

pub fn format_relative_time(loc: &LocaleData, val: f64, unit_raw: &str, numeric_auto: bool) -> String {
    let unit = unit_raw.strip_suffix('s').unwrap_or(unit_raw);
    let past = val < 0.0 || (val == 0.0 && val.is_sign_negative());
    let abs = val.abs();
    let is_one = abs == 1.0;

    if numeric_auto && abs <= 1.0 {
        if let Some(auto_str) = auto_relative_word(loc.language, unit, val as i32) {
            return auto_str.to_string();
        }
    }

    let num_str = if abs.fract() == 0.0 {
        format!("{}", abs as i64)
    } else {
        format!("{abs}")
    };

    match loc.language {
        "hi" => {
            let u = match unit {
                "year" => "वर्ष",
                "quarter" => "तिमाही",
                "month" => "माह",
                "week" => "सप्ताह",
                "day" => "दिन",
                "hour" => "घंटे",
                "minute" => "मिनट",
                "second" => "सेकंड",
                _ => unit,
            };
            if past { format!("{num_str} {u} पहले") } else { format!("{num_str} {u} में") }
        }
        "bn" => {
            let u = match unit {
                "year" => "বছর",
                "month" => "মাস",
                "week" => "সপ্তাহ",
                "day" => "দিন",
                "hour" => "ঘণ্টা",
                "minute" => "মিনিট",
                "second" => "সেকেন্ড",
                _ => unit,
            };
            if past { format!("{num_str} {u} আগে") } else { format!("{num_str} {u} পরে") }
        }
        "fr" => {
            let u = match (unit, is_one) {
                ("year", true) => "an", ("year", false) => "ans",
                ("month", _) => "mois",
                ("week", true) => "semaine", ("week", false) => "semaines",
                ("day", true) => "jour", ("day", false) => "jours",
                ("hour", true) => "heure", ("hour", false) => "heures",
                ("minute", true) => "minute", ("minute", false) => "minutes",
                ("second", true) => "seconde", ("second", false) => "secondes",
                _ => unit,
            };
            if past { format!("il y a {num_str} {u}") } else { format!("dans {num_str} {u}") }
        }
        "de" => {
            let u = match (unit, is_one) {
                ("year", true) => "Jahr", ("year", false) => "Jahren",
                ("month", true) => "Monat", ("month", false) => "Monaten",
                ("week", true) => "Woche", ("week", false) => "Wochen",
                ("day", true) => "Tag", ("day", false) => "Tagen",
                ("hour", true) => "Stunde", ("hour", false) => "Stunden",
                ("minute", true) => "Minute", ("minute", false) => "Minuten",
                ("second", true) => "Sekunde", ("second", false) => "Sekunden",
                _ => unit,
            };
            if past { format!("vor {num_str} {u}") } else { format!("in {num_str} {u}") }
        }
        "es" => {
            let u = match (unit, is_one) {
                ("year", true) => "año", ("year", false) => "años",
                ("month", true) => "mes", ("month", false) => "meses",
                ("week", true) => "semana", ("week", false) => "semanas",
                ("day", true) => "día", ("day", false) => "días",
                ("hour", true) => "hora", ("hour", false) => "horas",
                ("minute", true) => "minuto", ("minute", false) => "minutos",
                ("second", true) => "segundo", ("second", false) => "segundos",
                _ => unit,
            };
            if past { format!("hace {num_str} {u}") } else { format!("dentro de {num_str} {u}") }
        }
        "ja" => {
            let u = match unit {
                "year" => "年", "month" => "か月", "week" => "週間", "day" => "日",
                "hour" => "時間", "minute" => "分", "second" => "秒", _ => unit,
            };
            if past { format!("{num_str}{u}前") } else { format!("{num_str}{u}後") }
        }
        "zh" => {
            let u = match unit {
                "year" => "年", "month" => "个月", "week" => "周", "day" => "天",
                "hour" => "小时", "minute" => "分钟", "second" => "秒", _ => unit,
            };
            if past { format!("{num_str}{u}前") } else { format!("{num_str}{u}后") }
        }
        _ => {
            let label = if is_one { unit.to_string() } else { format!("{unit}s") };
            if past { format!("{num_str} {label} ago") } else { format!("in {num_str} {label}") }
        }
    }
}

fn auto_relative_word(lang: &str, unit: &str, v: i32) -> Option<&'static str> {
    match (lang, unit, v) {
        ("en", "day", 0) => Some("today"),
        ("en", "day", 1) => Some("tomorrow"),
        ("en", "day", -1) => Some("yesterday"),
        ("en", "second", 0) => Some("now"),
        ("hi", "day", 0) => Some("आज"),
        ("hi", "day", 1) => Some("आने वाला कल"),
        ("hi", "day", -1) => Some("बीता हुआ कल"),
        ("hi", "second", 0) => Some("अभी"),
        ("bn", "day", 0) => Some("আজ"),
        ("bn", "day", 1) => Some("আগামীকাল"),
        ("bn", "day", -1) => Some("গতকাল"),
        ("fr", "day", 0) => Some("aujourd’hui"),
        ("fr", "day", 1) => Some("demain"),
        ("fr", "day", -1) => Some("hier"),
        ("de", "day", 0) => Some("heute"),
        ("de", "day", 1) => Some("morgen"),
        ("de", "day", -1) => Some("gestern"),
        ("es", "day", 0) => Some("hoy"),
        ("es", "day", 1) => Some("mañana"),
        ("es", "day", -1) => Some("ayer"),
        ("ja", "day", 0) => Some("今日"),
        ("ja", "day", 1) => Some("明日"),
        ("ja", "day", -1) => Some("昨日"),
        ("zh", "day", 0) => Some("今天"),
        ("zh", "day", 1) => Some("明天"),
        ("zh", "day", -1) => Some("昨天"),
        _ => None,
    }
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
