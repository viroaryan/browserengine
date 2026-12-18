//! UAX #29 text segmentation (Unicode 17.0) for `Intl.Segmenter`: extended grapheme
//! clusters, words and sentences, by the default rules of the standard.
//!
//! Each granularity finds its boundaries with the rules applied in order at every position
//! between two code points. Word and sentence rules first skip the characters that rule WB4 /
//! SB5 attach to what precedes them, so the remaining rules look at the "real" neighbours.
//!
//! `Intl.Segmenter` words follow ICU, as browsers do: its variant of the word rules
//! (`icu_word_classes`) gives each word a rule status (number, letter, kana/ideograph or none),
//! and the dictionary engines of `dictbreak` split text in scripts written without spaces
//! (Thai, Lao, Khmer, Myanmar, Chinese, Japanese). `segment_uax29` keeps the plain rules.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::dictbreak as dict;
use super::segment_data as data;

// ---------------------------------------------------------------------------------------
// Property lookup

fn lookup(table: &[(u32, u32, u8)], c: u32) -> u8 {
    let i = table.partition_point(|&(a, _, _)| a <= c);
    match i.checked_sub(1).map(|i| table[i]) {
        Some((_, b, v)) if c <= b => v,
        _ => 0,
    }
}

fn ext_pict(c: u32) -> bool {
    let t = data::EXT_PICT;
    let i = t.partition_point(|&(a, _)| a <= c);
    i > 0 && c <= t[i - 1].1
}

/// Grapheme_Cluster_Break values (indices of `GCB_NAMES`).
mod gcb {
    pub const CR: u8 = 1;
    pub const LF: u8 = 2;
    pub const CONTROL: u8 = 3;
    pub const EXTEND: u8 = 4;
    pub const ZWJ: u8 = 5;
    pub const RI: u8 = 6;
    pub const PREPEND: u8 = 7;
    pub const SPACING_MARK: u8 = 8;
    pub const L: u8 = 9;
    pub const V: u8 = 10;
    pub const T: u8 = 11;
    pub const LV: u8 = 12;
    pub const LVT: u8 = 13;
}

/// Word_Break values (indices of `WB_NAMES`).
mod wb {
    pub const CR: u8 = 1;
    pub const LF: u8 = 2;
    pub const NEWLINE: u8 = 3;
    pub const EXTEND: u8 = 4;
    pub const ZWJ: u8 = 5;
    pub const RI: u8 = 6;
    pub const FORMAT: u8 = 7;
    pub const KATAKANA: u8 = 8;
    pub const HEBREW: u8 = 9;
    pub const ALETTER: u8 = 10;
    pub const SINGLE_QUOTE: u8 = 11;
    pub const DOUBLE_QUOTE: u8 = 12;
    pub const MID_NUM_LET: u8 = 13;
    pub const MID_LETTER: u8 = 14;
    pub const MID_NUM: u8 = 15;
    pub const NUMERIC: u8 = 16;
    pub const EXTEND_NUM_LET: u8 = 17;
    pub const WSEG_SPACE: u8 = 18;
    /// ICU's `$HangulSyllable` (not a Unicode value).
    pub const HANGUL: u8 = 19;
    pub const OTHER: u8 = 0;
}

/// Sentence_Break values (indices of `SB_NAMES`).
mod sb {
    pub const CR: u8 = 1;
    pub const LF: u8 = 2;
    pub const EXTEND: u8 = 3;
    pub const SEP: u8 = 4;
    pub const FORMAT: u8 = 5;
    pub const SP: u8 = 6;
    pub const LOWER: u8 = 7;
    pub const UPPER: u8 = 8;
    pub const OLETTER: u8 = 9;
    pub const NUMERIC: u8 = 10;
    pub const ATERM: u8 = 11;
    pub const SCONTINUE: u8 = 12;
    pub const STERM: u8 = 13;
    pub const CLOSE: u8 = 14;
}

/// Indic_Conjunct_Break values.
const INCB_CONSONANT: u8 = 1;
const INCB_EXTEND: u8 = 2;
const INCB_LINKER: u8 = 3;

// ---------------------------------------------------------------------------------------
// Grapheme clusters (UAX #29 §3.1.1)

/// The boundaries of extended grapheme clusters, as indices into `cps` (0 and `cps.len()`
/// included).
// One branch per UAX #29 rule, in the rule order, even where two rules give the same answer.
#[allow(clippy::if_same_then_else)]
pub fn grapheme_boundaries(cps: &[u32]) -> Vec<usize> {
    let props: Vec<u8> = cps.iter().map(|&c| lookup(data::GCB, c)).collect();
    let mut out = vec![0];
    if cps.is_empty() {
        return out;
    }
    // State for GB9c (Indic conjuncts), GB11 (emoji ZWJ sequences) and GB12/13 (flags).
    let mut incb_consonant = false; // seen Consonant [Extend Linker]*
    let mut incb_linker = false; // ... with a Linker after the consonant
    let mut emoji = false; // ExtPict Extend* so far
    let mut emoji_zwj = false; // ExtPict Extend* ZWJ just before
    let mut ri_count = 0usize;
    let update = |i: usize, incb_c: &mut bool, incb_l: &mut bool, em: &mut bool, ez: &mut bool, ri: &mut usize| {
        let c = cps[i];
        let p = props[i];
        let incb = lookup(data::INCB, c);
        match incb {
            INCB_CONSONANT => {
                *incb_c = true;
                *incb_l = false;
            }
            INCB_LINKER if *incb_c => *incb_l = true,
            INCB_EXTEND if *incb_c => {}
            _ => {
                *incb_c = false;
                *incb_l = false;
            }
        }
        *ez = *em && p == gcb::ZWJ;
        if ext_pict(c) {
            *em = true;
        } else if p != gcb::EXTEND {
            *em = false;
        }
        *ri = if p == gcb::RI { *ri + 1 } else { 0 };
    };
    update(0, &mut incb_consonant, &mut incb_linker, &mut emoji, &mut emoji_zwj, &mut ri_count);
    for i in 1..cps.len() {
        let (a, b) = (props[i - 1], props[i]);
        let brk = if a == gcb::CR && b == gcb::LF {
            false // GB3
        } else if matches!(a, gcb::CR | gcb::LF | gcb::CONTROL) || matches!(b, gcb::CR | gcb::LF | gcb::CONTROL) {
            true // GB4, GB5
        } else if a == gcb::L && matches!(b, gcb::L | gcb::V | gcb::LV | gcb::LVT)
            || matches!(a, gcb::LV | gcb::V) && matches!(b, gcb::V | gcb::T)
            || matches!(a, gcb::LVT | gcb::T) && b == gcb::T
        {
            false // GB6–GB8
        } else if matches!(b, gcb::EXTEND | gcb::ZWJ | gcb::SPACING_MARK) || a == gcb::PREPEND {
            false // GB9, GB9a, GB9b
        } else if incb_linker && lookup(data::INCB, cps[i]) == INCB_CONSONANT {
            false // GB9c
        } else if emoji_zwj && ext_pict(cps[i]) {
            false // GB11
        } else {
            !(a == gcb::RI && b == gcb::RI && ri_count % 2 == 1) // GB12, GB13, GB999
        };
        if brk {
            out.push(i);
        }
        update(i, &mut incb_consonant, &mut incb_linker, &mut emoji, &mut emoji_zwj, &mut ri_count);
    }
    out.push(cps.len());
    out
}

// ---------------------------------------------------------------------------------------
// Words (UAX #29 §4.1.1)

fn ah_letter(p: u8) -> bool {
    p == wb::ALETTER || p == wb::HEBREW
}

fn mid_num_let_q(p: u8) -> bool {
    p == wb::MID_NUM_LET || p == wb::SINGLE_QUOTE
}

fn wb_ignorable(p: u8) -> bool {
    matches!(p, wb::EXTEND | wb::FORMAT | wb::ZWJ)
}

/// The boundaries of words by the default UAX #29 rules, as indices into `cps` (0 and
/// `cps.len()` included).
pub fn word_boundaries(cps: &[u32]) -> Vec<usize> {
    let raw: Vec<u8> = cps.iter().map(|&c| lookup(data::WB, c)).collect();
    word_rules(cps, &raw, None)
}

/// ICU's word classes (its `word.txt` rules, which `Intl.Segmenter` uses): Hangul syllables
/// are not letters, Han, kana and Hangul join only their own kind, and the letters of
/// scripts written without spaces (Line_Break=Complex_Context) count as letters.
pub fn icu_word_classes(cps: &[u32]) -> Vec<u8> {
    cps.iter()
        .map(|&c| {
            let p = lookup(data::WB, c);
            if dict::is_hangul_syllable(c) {
                return wb::HANGUL;
            }
            if dict::is_kana_kanji(c) {
                return match p {
                    wb::ALETTER => wb::OTHER,
                    wb::EXTEND if dict::script_of(c) == dict::script::HAN => wb::OTHER,
                    _ => p,
                };
            }
            if dict::is_complex_context(c) && p != wb::EXTEND && lookup(data::GCB, c) != gcb::CONTROL {
                return wb::ALETTER;
            }
            p
        })
        .collect()
}

/// The word rules over the classes `raw`. With `icu`, the flags of ICU's two extra rules:
/// two kana or kanji in a row, or two Hangul syllables in a row, stay together.
fn word_rules(cps: &[u32], raw: &[u8], icu: Option<&[bool]>) -> Vec<usize> {
    let n = cps.len();
    let mut out = vec![0];
    if n == 0 {
        return out;
    }
    // WB4: Extend, Format and ZWJ attach to what precedes them, except at the start and after
    // a line break. `pos[i]` is the index of `i` among the remaining ("real") characters.
    let mut real: Vec<usize> = Vec::with_capacity(n);
    let mut pos = vec![usize::MAX; n];
    for i in 0..n {
        if wb_ignorable(raw[i]) && i > 0 && !matches!(raw[i - 1], wb::CR | wb::LF | wb::NEWLINE) {
            continue;
        }
        pos[i] = real.len();
        real.push(i);
    }
    let p = |k: usize| raw[real[k]];
    for i in 1..n {
        let (ra, rb) = (raw[i - 1], raw[i]);
        let brk = 'rule: {
            if ra == wb::CR && rb == wb::LF {
                break 'rule false; // WB3
            }
            if matches!(ra, wb::NEWLINE | wb::CR | wb::LF) || matches!(rb, wb::NEWLINE | wb::CR | wb::LF) {
                break 'rule true; // WB3a, WB3b
            }
            if ra == wb::ZWJ && ext_pict(cps[i]) {
                break 'rule false; // WB3c
            }
            if ra == wb::WSEG_SPACE && rb == wb::WSEG_SPACE {
                break 'rule false; // WB3d
            }
            if let Some(kk) = icu
                && (kk[i - 1] && kk[i] || ra == wb::HANGUL && rb == wb::HANGUL)
            {
                break 'rule false; // ICU: $KanaKanji $KanaKanji, $HangulSyllable $HangulSyllable
            }
            let k = pos[i];
            if k == usize::MAX {
                break 'rule false; // WB4
            }
            let (a, b) = (p(k - 1), p(k));
            let before_a = k.checked_sub(2).map(p);
            let after_b = (k + 1 < real.len()).then(|| p(k + 1));
            if ah_letter(a) && ah_letter(b) {
                break 'rule false; // WB5
            }
            if ah_letter(a) && (b == wb::MID_LETTER || mid_num_let_q(b)) && after_b.is_some_and(ah_letter) {
                break 'rule false; // WB6
            }
            if (a == wb::MID_LETTER || mid_num_let_q(a)) && ah_letter(b) && before_a.is_some_and(ah_letter) {
                break 'rule false; // WB7
            }
            if a == wb::HEBREW && b == wb::SINGLE_QUOTE {
                break 'rule false; // WB7a
            }
            if a == wb::HEBREW && b == wb::DOUBLE_QUOTE && after_b == Some(wb::HEBREW) {
                break 'rule false; // WB7b
            }
            if a == wb::DOUBLE_QUOTE && b == wb::HEBREW && before_a == Some(wb::HEBREW) {
                break 'rule false; // WB7c
            }
            if a == wb::NUMERIC && b == wb::NUMERIC || ah_letter(a) && b == wb::NUMERIC || a == wb::NUMERIC && ah_letter(b) {
                break 'rule false; // WB8, WB9, WB10
            }
            if (a == wb::MID_NUM || mid_num_let_q(a)) && b == wb::NUMERIC && before_a == Some(wb::NUMERIC) {
                break 'rule false; // WB11
            }
            if a == wb::NUMERIC && (b == wb::MID_NUM || mid_num_let_q(b)) && after_b == Some(wb::NUMERIC) {
                break 'rule false; // WB12
            }
            if a == wb::KATAKANA && b == wb::KATAKANA {
                break 'rule false; // WB13
            }
            if (ah_letter(a) || matches!(a, wb::NUMERIC | wb::KATAKANA | wb::EXTEND_NUM_LET)) && b == wb::EXTEND_NUM_LET {
                break 'rule false; // WB13a
            }
            if a == wb::EXTEND_NUM_LET && (ah_letter(b) || matches!(b, wb::NUMERIC | wb::KATAKANA)) {
                break 'rule false; // WB13b
            }
            if a == wb::RI && b == wb::RI {
                // WB15, WB16: regional indicators pair up from the start of their run.
                let run = (0..k).rev().take_while(|&j| p(j) == wb::RI).count();
                break 'rule run % 2 == 0;
            }
            true // WB999
        };
        if brk {
            out.push(i);
        }
    }
    out.push(n);
    out
}

/// ICU's rule status of the word segment `cps[a..b]` with ICU classes `cls`: 0 when it is
/// no word (spaces, punctuation, symbols), 100 a number, 200 a letter word, 400 kana or
/// ideographs. `Intl.Segmenter` calls a segment word-like from 100 on.
pub fn icu_word_status(cps: &[u32], cls: &[u8], a: usize, b: usize) -> u32 {
    let ignorable = |k: usize| wb_ignorable(cls[k]);
    // The last character that is not attached to what precedes it.
    let Some(last) = (a..b).rev().find(|&k| !ignorable(k) || k == a) else {
        return 0;
    };
    if ignorable(last) {
        return 0;
    }
    let trailing = last + 1 < b;
    let prev_real = (a..last).rev().find(|&k| !ignorable(k));
    let c = cps[last];
    let p = cls[last];
    if p == wb::HANGUL {
        // `$HangulSyllable {200}` takes no trailing Extend or Format characters.
        return if trailing { 0 } else { 200 };
    }
    if p == wb::KATAKANA || dict::script_of(c) == dict::script::HIRAGANA || dict::is_ideographic(c) {
        return 400;
    }
    match p {
        wb::NUMERIC => return 100,
        wb::ALETTER | wb::HEBREW => return 200,
        wb::SINGLE_QUOTE if prev_real.is_some_and(|k| cls[k] == wb::HEBREW) => return 200,
        wb::EXTEND_NUM_LET => {
            return match prev_real.map(|k| cls[k]) {
                Some(wb::ALETTER | wb::HEBREW | wb::EXTEND_NUM_LET) => 200,
                Some(wb::NUMERIC) => 100,
                Some(wb::KATAKANA) => 400,
                _ => 0,
            };
        }
        _ => {}
    }
    // `$KanaKanji $KanaKanji {400}` for kanji that are not Ideographic (radicals).
    if !trailing && last > a && dict::is_kana_kanji(c) && dict::is_kana_kanji(cps[last - 1]) {
        return 400;
    }
    0
}

/// ICU's word boundaries with each segment's rule status (see [`icu_word_status`]):
/// the rule-based words, with those holding Thai, Lao, Khmer, Myanmar, Chinese or Japanese
/// text split further by the dictionary engines. Parts of one rule-based word share its
/// status.
pub fn icu_word_segments(cps: &[u32]) -> (Vec<usize>, Vec<u32>) {
    let cls = icu_word_classes(cps);
    let kk: Vec<bool> = cps.iter().map(|&c| dict::is_kana_kanji(c)).collect();
    let rule = word_rules(cps, &cls, Some(&kk));
    let mut bounds = vec![0];
    let mut status = Vec::with_capacity(rule.len());
    let mut pass = dict::Pass::default();
    for w in rule.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a == b {
            continue;
        }
        let st = icu_word_status(cps, &cls, a, b);
        let split = if cps[a..b].iter().any(|&c| dict::is_dictionary_char(c)) { pass.populate(cps, a, b) } else { None };
        match split {
            Some(parts) => {
                for &p in &parts[1..] {
                    bounds.push(p);
                    status.push(st);
                }
            }
            None => {
                bounds.push(b);
                status.push(st);
            }
        }
    }
    (bounds, status)
}

// ---------------------------------------------------------------------------------------
// Sentences (UAX #29 §5.1)

fn sb_ignorable(p: u8) -> bool {
    p == sb::EXTEND || p == sb::FORMAT
}

fn para_sep(p: u8) -> bool {
    matches!(p, sb::SEP | sb::CR | sb::LF)
}

fn sa_term(p: u8) -> bool {
    p == sb::STERM || p == sb::ATERM
}

/// The boundaries of sentences, as indices into `cps` (0 and `cps.len()` included).
pub fn sentence_boundaries(cps: &[u32]) -> Vec<usize> {
    let n = cps.len();
    let mut out = vec![0];
    if n == 0 {
        return out;
    }
    let raw: Vec<u8> = cps.iter().map(|&c| lookup(data::SB, c)).collect();
    // SB5: indices of the characters that remain once Extend and Format attach to what
    // precedes them (not after a paragraph separator or at the start).
    let mut real: Vec<usize> = Vec::with_capacity(n);
    for i in 0..n {
        if sb_ignorable(raw[i]) && i > 0 && !para_sep(raw[i - 1]) {
            continue;
        }
        real.push(i);
    }
    let p = |k: usize| raw[real[k]];
    for k in 1..real.len() {
        let i = real[k];
        let (a, b) = (p(k - 1), p(k));
        // Breaks only fall between real characters, right before `real[k]`.
        let brk = 'rule: {
            if raw[i - 1] == sb::CR && raw[i] == sb::LF {
                break 'rule false; // SB3
            }
            if para_sep(raw[i - 1]) {
                break 'rule true; // SB4
            }
            if a == sb::ATERM && b == sb::NUMERIC {
                break 'rule false; // SB6
            }
            if a == sb::ATERM && b == sb::UPPER && k >= 2 && matches!(p(k - 2), sb::UPPER | sb::LOWER) {
                break 'rule false; // SB7
            }
            // Look back over Sp* Close* to an SATerm.
            let mut j = k;
            let mut saw_sp = false;
            while j > 0 && p(j - 1) == sb::SP {
                j -= 1;
                saw_sp = true;
            }
            let mut saw_close = false;
            while j > 0 && p(j - 1) == sb::CLOSE {
                j -= 1;
                saw_close = true;
            }
            let term = if j > 0 && sa_term(p(j - 1)) { Some(p(j - 1)) } else { None };
            let _ = saw_close;
            if let Some(t) = term {
                if t == sb::ATERM {
                    // SB8: ATerm Close* Sp* × (¬(OLetter | Upper | Lower | ParaSep | SATerm))* Lower
                    let mut m = k;
                    while m < real.len() && !matches!(p(m), sb::OLETTER | sb::UPPER | sb::LOWER) && !para_sep(p(m)) && !sa_term(p(m)) {
                        m += 1;
                    }
                    if m < real.len() && p(m) == sb::LOWER {
                        break 'rule false;
                    }
                }
                if matches!(b, sb::SCONTINUE) || sa_term(b) {
                    break 'rule false; // SB8a
                }
                if !saw_sp && (b == sb::CLOSE || b == sb::SP || para_sep(b)) {
                    break 'rule false; // SB9
                }
                if b == sb::SP || para_sep(b) {
                    break 'rule false; // SB10
                }
                break 'rule true; // SB11
            }
            false // SB998
        };
        if brk {
            out.push(i);
        }
    }
    out.push(n);
    out
}

// ---------------------------------------------------------------------------------------
// Segments for Intl.Segmenter

/// One segment of a string.
pub struct Segment {
    pub segment: String,
    /// Index of the segment's first UTF-16 code unit in the input.
    pub utf16_index: usize,
    /// For word granularity, whether the segment is a word.
    pub is_word_like: Option<bool>,
}

/// Splits `input` into segments of the given granularity (`grapheme`, `word`, `sentence`)
/// the way `Intl.Segmenter` does: words by ICU's rules and dictionaries.
pub fn segment_text(input: &str, granularity: &str) -> Vec<Segment> {
    let cps: Vec<u32> = input.chars().map(|c| c as u32).collect();
    match granularity {
        "word" => {
            let (bounds, status) = icu_word_segments(&cps);
            segments(&cps, &bounds, Some(&status))
        }
        "sentence" => segments(&cps, &sentence_boundaries(&cps), None),
        _ => segments(&cps, &grapheme_boundaries(&cps), None),
    }
}

/// Splits `input` by the default rules of UAX #29 alone (its conformance tests use these).
pub fn segment_uax29(input: &str, granularity: &str) -> Vec<Segment> {
    let cps: Vec<u32> = input.chars().map(|c| c as u32).collect();
    let bounds = match granularity {
        "word" => word_boundaries(&cps),
        "sentence" => sentence_boundaries(&cps),
        _ => grapheme_boundaries(&cps),
    };
    segments(&cps, &bounds, None)
}

fn segments(cps: &[u32], bounds: &[usize], status: Option<&[u32]>) -> Vec<Segment> {
    let mut out = Vec::with_capacity(bounds.len());
    let mut utf16 = 0usize;
    for (i, w) in bounds.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        if a == b {
            continue;
        }
        let piece = &cps[a..b];
        let segment: String = piece.iter().filter_map(|&c| char::from_u32(c)).collect();
        let len16: usize = piece.iter().map(|&c| if c >= 0x10000 { 2 } else { 1 }).sum();
        out.push(Segment { segment, utf16_index: utf16, is_word_like: status.map(|st| st[i] >= 100) });
        utf16 += len16;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str, g: &str) -> Vec<String> {
        segment_text(s, g).into_iter().map(|s| s.segment).collect()
    }

    #[test]
    fn graphemes() {
        assert_eq!(split("e\u{301}x", "grapheme"), ["e\u{301}", "x"]);
        assert_eq!(split("\r\n", "grapheme"), ["\r\n"]);
        assert_eq!(split("🇮🇳🇺🇸", "grapheme"), ["🇮🇳", "🇺🇸"]);
        assert_eq!(split("👨\u{200D}👩\u{200D}👧", "grapheme"), ["👨\u{200D}👩\u{200D}👧"]);
        assert_eq!(split("ซิ่", "grapheme"), ["ซิ่"]);
        assert_eq!(split("क्षि", "grapheme"), ["क्षि"]);
    }

    #[test]
    fn words() {
        assert_eq!(split("Hello, world 1.23!", "word"), ["Hello", ",", " ", "world", " ", "1.23", "!"]);
        assert_eq!(split("can't stop", "word"), ["can't", " ", "stop"]);
        let s = segment_text("a b", "word");
        assert_eq!(s.iter().map(|s| s.is_word_like).collect::<Vec<_>>(), [Some(true), Some(false), Some(true)]);
    }

    #[test]
    fn sentences() {
        assert_eq!(split("Hi there. How are you? Fine.", "sentence"), ["Hi there. ", "How are you? ", "Fine."]);
        assert_eq!(split("Mr. Smith is etc. fine.", "sentence"), ["Mr. ", "Smith is etc. fine."]);
        assert_eq!(split("He paid etc. and left.", "sentence"), ["He paid etc. and left."]);
    }
}
