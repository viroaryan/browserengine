//! Dictionary-based word breaking for scripts written without spaces between words: Thai,
//! Lao, Khmer, Myanmar (Burmese), Chinese and Japanese. This is what ICU's break iterator adds
//! on top of the UAX #29 rules, so `Intl.Segmenter` splits "ภาษาไทย" or "日本語の文章" into
//! words the way browsers do.
//!
//! The algorithms follow ICU's dictionary break engines (`dictbe.cpp`) step by step:
//!
//! - Thai, Lao, Khmer and Burmese use maximal matching with three words of look-ahead, then
//!   resynchronise on unknown text at a plausible word start, never stopping before a
//!   combining mark (Thai also keeps the PAIYANNOI and MAIYAMOK suffixes with their word).
//! - Chinese and Japanese pick the split with the lowest total word cost over the NFKC
//!   normalised text (dynamic programming), with an extra cost model for katakana runs.
//! - Scripts with no dictionary (Hangul, Tai Tham, …) keep their rule-based words.
//!
//! [`populate`] mirrors ICU's `DictionaryCache::populateDictionary`: it subdivides one
//! rule-based word segment and returns the inner boundaries, if the engines found any.
//!
//! Word lists are ICU's (Unicode license), generated into `dict/*.dict` by
//! `tools/gen_intl_dict_data.mjs`; see that tool for the front-coded format.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::dict_data as data;
use std::sync::OnceLock;

// ---------------------------------------------------------------------------------------
// Character classes

/// Script ids of `dict_data::SCRIPT_NAMES`, from 1.
pub(crate) mod script {
    pub const HAN: u8 = 1;
    pub const HIRAGANA: u8 = 2;
    pub const KATAKANA: u8 = 3;
    pub const THAI: u8 = 5;
    pub const LAO: u8 = 6;
    pub const MYANMAR: u8 = 7;
    pub const KHMER: u8 = 8;
}

/// The class byte of `c` (script id in the low four bits, plus `SA`, `MARK` and `IDEO`).
pub(crate) fn class(c: u32) -> u8 {
    let t = data::CLASSES;
    let i = t.partition_point(|&(a, _, _)| a <= c);
    match i.checked_sub(1).map(|i| t[i]) {
        Some((_, b, v)) if c <= b => v,
        _ => 0,
    }
}

pub(crate) fn script_of(c: u32) -> u8 {
    class(c) & 0x0F
}

/// ICU's `$KanaKanji`: Han or Hiragana script, or Word_Break=Katakana (which takes in the
/// prolonged sound mark and the voiced sound marks of the Common script).
pub(crate) fn is_kana_kanji(c: u32) -> bool {
    let k = class(c);
    k & data::WB_KATAKANA != 0 || matches!(k & 0x0F, script::HAN | script::HIRAGANA)
}

/// A precomposed Hangul syllable (ICU's `$HangulSyllable`).
pub(crate) fn is_hangul_syllable(c: u32) -> bool {
    (0xAC00..=0xD7A3).contains(&c)
}

/// Line_Break=Complex_Context.
pub(crate) fn is_complex_context(c: u32) -> bool {
    class(c) & data::SA != 0
}

pub(crate) fn is_ideographic(c: u32) -> bool {
    class(c) & data::IDEO != 0
}

/// ICU's `$dictionary`: characters whose rule-based words the break engines subdivide.
pub(crate) fn is_dictionary_char(c: u32) -> bool {
    class(c) & data::SA != 0 || is_kana_kanji(c) || is_hangul_syllable(c)
}

// ---------------------------------------------------------------------------------------
// Word lists

/// A sorted word list, decoded on first use from its front-coded form (see
/// `tools/gen_intl_dict_data.mjs`) into one byte buffer with word offsets, so lookups are
/// plain binary searches.
pub(crate) struct Dict {
    bytes: Vec<u8>,
    /// Start of each word in `bytes`, plus the end.
    offs: Vec<u32>,
    values: Vec<u8>,
    /// For each first character (its key bytes packed big-endian), the range of words that
    /// start with it: the first step of every lookup.
    first: Vec<(u32, u32, u32)>,
}

/// The key bytes of a word's first character, packed big-endian (byte order is kept).
fn first_char_key(word: &[u8], utf8: bool) -> u32 {
    let n = if utf8 {
        match word[0] {
            0xF0.. => 4,
            0xE0.. => 3,
            0xC0.. => 2,
            _ => 1,
        }
    } else {
        1
    };
    word[..n.min(word.len())].iter().fold(0u32, |a, &b| a << 8 | u32::from(b))
}

/// Words per front-coded block.
const BLOCK: usize = 16;

impl Dict {
    fn parse(data: &'static [u8], utf8: bool) -> Dict {
        let u32_at = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as usize;
        let words = u32_at(0);
        let blocks = u32_at(4);
        let has_values = data[8] & 1 != 0;
        let area = 9 + 4 * blocks;
        let mut d = Dict { bytes: Vec::new(), offs: Vec::with_capacity(words + 1), values: Vec::new(), first: Vec::new() };
        let mut word: Vec<u8> = Vec::with_capacity(64);
        for b in 0..blocks {
            let mut at = area + u32_at(9 + 4 * b);
            for i in 0..BLOCK.min(words - b * BLOCK) {
                if i == 0 {
                    let len = data[at] as usize;
                    word.clear();
                    word.extend_from_slice(&data[at + 1..at + 1 + len]);
                    at += 1 + len;
                } else {
                    let (shared, suffix) = (data[at] as usize, data[at + 1] as usize);
                    word.truncate(shared);
                    word.extend_from_slice(&data[at + 2..at + 2 + suffix]);
                    at += 2 + suffix;
                }
                if has_values {
                    d.values.push(data[at]);
                    at += 1;
                }
                d.offs.push(d.bytes.len() as u32);
                d.bytes.extend_from_slice(&word);
            }
        }
        d.offs.push(d.bytes.len() as u32);
        for i in 0..d.words() {
            let k = first_char_key(d.word(i), utf8);
            match d.first.last_mut() {
                Some(last) if last.0 == k => last.2 = i as u32 + 1,
                _ => d.first.push((k, i as u32, i as u32 + 1)),
            }
        }
        d
    }

    /// The words that start with the one character whose packed key is `k`.
    fn first_range(&self, k: u32) -> (usize, usize) {
        match self.first.binary_search_by_key(&k, |e| e.0) {
            Ok(i) => (self.first[i].1 as usize, self.first[i].2 as usize),
            Err(_) => (0, 0),
        }
    }

    fn words(&self) -> usize {
        self.offs.len() - 1
    }

    fn word(&self, i: usize) -> &[u8] {
        &self.bytes[self.offs[i] as usize..self.offs[i + 1] as usize]
    }

    fn value(&self, i: usize) -> u8 {
        self.values.get(i).copied().unwrap_or(0)
    }

    /// Narrows `range` (words that all start with `key` minus its last character) to the
    /// words that start with `key`.
    fn narrow(&self, range: (usize, usize), key: &[u8]) -> (usize, usize) {
        let (mut lo, mut hi) = range;
        // First word >= key.
        let (mut a, mut b) = (lo, hi);
        while a < b {
            let mid = (a + b) / 2;
            if self.word(mid) < key {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        lo = a;
        // Words from `lo` on start with `key` up to some point.
        let (mut a, mut b) = (lo, hi);
        while a < b {
            let mid = (a + b) / 2;
            if self.word(mid).starts_with(key) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        hi = a;
        (lo, hi)
    }

    /// Looks `key` up: its value if it is a word, and whether some longer word starts with
    /// it. The two answers are what a trie step tells ICU's matcher.
    #[cfg(test)]
    fn probe(&self, key: &[u8]) -> (Option<u8>, bool) {
        let (lo, hi) = self.narrow((0, self.words()), key);
        let is_word = lo < hi && self.word(lo) == key;
        (is_word.then(|| self.value(lo)), hi - lo > usize::from(is_word))
    }
}

/// How code points become the bytes a word list is keyed by.
#[derive(Clone, Copy)]
enum Keying {
    /// ICU's byte transform: code point minus the offset (U+200D → 0xFF, U+200C → 0xFE, and
    /// anything out of range reads as 0xFF, as ICU's `BytesTrie` does with -1).
    Offset(u32),
    /// UTF-8, matching only BMP characters (ICU's UTF-16 trie never matches a supplementary
    /// code point).
    Utf8,
}

/// A word list with its keying: ICU's `DictionaryMatcher`.
pub(crate) struct Matcher {
    dict: Dict,
    keying: Keying,
}

/// Longest key [`Matcher::matches`] builds (a word is at most 255 bytes).
const MAX_KEY: usize = 260;

/// Words found at one position by [`Matcher::matches`].
#[derive(Clone, Default)]
struct Found {
    /// Lengths in code points, ascending.
    lens: Vec<usize>,
    values: Vec<u32>,
    /// Code points the trie walk consumed (ICU's `prefix`).
    prefix: usize,
}

impl Matcher {
    /// ICU's `DictionaryMatcher::matches`: the dictionary words that start at `text[start]`,
    /// at most `limit`, looking at most `max_len` code points ahead.
    fn matches(&self, text: &[u32], start: usize, max_len: usize, limit: usize, found: &mut Found) {
        // No word is longer than 255 bytes, so a longer key matches nothing.
        let mut buf = [0u8; MAX_KEY];
        let mut klen = 0usize;
        found.lens.clear();
        found.values.clear();
        let mut range = (0, self.dict.words());
        let mut k = 0;
        while start + k < text.len() {
            let c = text[start + k];
            k += 1;
            let matchable = klen + 4 <= MAX_KEY
                && match self.keying {
                    Keying::Offset(off) => {
                        buf[klen] = match c {
                            0x200D => 0xFF,
                            0x200C => 0xFE,
                            _ => match c.checked_sub(off) {
                                Some(d) if d <= 0xFD => d as u8,
                                _ => 0xFF,
                            },
                        };
                        klen += 1;
                        true
                    }
                    Keying::Utf8 => match char::from_u32(c) {
                        Some(ch) if c <= 0xFFFF => {
                            klen += ch.encode_utf8(&mut buf[klen..]).len();
                            true
                        }
                        _ => false,
                    },
                };
            if !matchable {
                break; // NO_MATCH
            }
            let key = &buf[..klen];
            range = if k == 1 {
                self.dict.first_range(key.iter().fold(0u32, |a, &b| a << 8 | u32::from(b)))
            } else {
                self.dict.narrow(range, key)
            };
            let (lo, hi) = range;
            let is_word = lo < hi && self.dict.word(lo) == key;
            let longer = hi - lo > usize::from(is_word);
            if is_word {
                if found.lens.len() < limit {
                    found.lens.push(k);
                    found.values.push(u32::from(self.dict.value(lo)));
                }
                if !longer {
                    break; // FINAL_VALUE
                }
            } else if !longer {
                break; // NO_MATCH
            }
            if k >= max_len {
                break;
            }
        }
        found.prefix = k;
    }
}

fn matcher(cell: &'static OnceLock<Matcher>, data: &'static [u8], keying: Keying) -> &'static Matcher {
    cell.get_or_init(|| Matcher { dict: Dict::parse(data, matches!(keying, Keying::Utf8)), keying })
}

static THAI_DICT: &[u8] = include_bytes!("dict/thai.dict");
static LAO_DICT: &[u8] = include_bytes!("dict/lao.dict");
static KHMER_DICT: &[u8] = include_bytes!("dict/khmer.dict");
static BURMESE_DICT: &[u8] = include_bytes!("dict/burmese.dict");
static CJ_DICT: &[u8] = include_bytes!("dict/cj.dict");

fn thai() -> &'static Matcher {
    static M: OnceLock<Matcher> = OnceLock::new();
    matcher(&M, THAI_DICT, Keying::Offset(0x0E00))
}
fn lao() -> &'static Matcher {
    static M: OnceLock<Matcher> = OnceLock::new();
    matcher(&M, LAO_DICT, Keying::Offset(0x0E80))
}
fn khmer() -> &'static Matcher {
    static M: OnceLock<Matcher> = OnceLock::new();
    matcher(&M, KHMER_DICT, Keying::Offset(0x1780))
}
fn burmese() -> &'static Matcher {
    static M: OnceLock<Matcher> = OnceLock::new();
    matcher(&M, BURMESE_DICT, Keying::Offset(0x1000))
}
fn cj() -> &'static Matcher {
    static M: OnceLock<Matcher> = OnceLock::new();
    matcher(&M, CJ_DICT, Keying::Utf8)
}

// ---------------------------------------------------------------------------------------
// Thai, Lao, Khmer and Burmese: maximal matching

const LOOKAHEAD: usize = 3;
const ROOT_COMBINE_THRESHOLD: usize = 3;
const PREFIX_COMBINE_THRESHOLD: usize = 3;
const MIN_WORD_SPAN: usize = 4;
const PAIYANNOI: u32 = 0x0E2F;
const MAIYAMOK: u32 = 0x0E46;
/// What ICU's `utext_current32` returns past the end of the text.
const SENTINEL: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sea {
    Thai,
    Lao,
    Khmer,
    Burmese,
}

impl Sea {
    fn script(self) -> u8 {
        match self {
            Sea::Thai => script::THAI,
            Sea::Lao => script::LAO,
            Sea::Khmer => script::KHMER,
            Sea::Burmese => script::MYANMAR,
        }
    }

    fn matcher(self) -> &'static Matcher {
        match self {
            Sea::Thai => thai(),
            Sea::Lao => lao(),
            Sea::Khmer => khmer(),
            Sea::Burmese => burmese(),
        }
    }

    /// The engine's characters: the script's Complex_Context characters.
    fn handles(self, c: u32) -> bool {
        let k = class(c);
        k & data::SA != 0 && k & 0x0F == self.script()
    }

    fn is_mark(self, c: u32) -> bool {
        c == 0x20 || (self.handles(c) && class(c) & data::MARK != 0)
    }

    /// Characters that can end a word.
    fn end_word(self, c: u32) -> bool {
        self.handles(c)
            && match self {
                Sea::Thai => c != 0x0E31 && !(0x0E40..=0x0E44).contains(&c),
                Sea::Lao => !(0x0EC0..=0x0EC4).contains(&c),
                Sea::Khmer => c != 0x17D2,
                Sea::Burmese => true,
            }
    }

    /// Characters that can begin a word.
    fn begin_word(self, c: u32) -> bool {
        match self {
            Sea::Thai => (0x0E01..=0x0E2E).contains(&c) || (0x0E40..=0x0E44).contains(&c),
            Sea::Lao => (0x0E81..=0x0EAE).contains(&c) || (0x0EDC..=0x0EDD).contains(&c) || (0x0EC0..=0x0EC4).contains(&c),
            Sea::Khmer => (0x1780..=0x17B3).contains(&c),
            Sea::Burmese => (0x1000..=0x102A).contains(&c),
        }
    }
}

/// ICU's `PossibleWord`: the dictionary words at one position, longest first, with one of
/// them marked as the preferred choice.
#[derive(Clone)]
struct PossibleWord {
    count: usize,
    offset: usize,
    mark: usize,
    current: usize,
    found: Found,
}

impl PossibleWord {
    fn new() -> PossibleWord {
        PossibleWord { count: 0, offset: usize::MAX, mark: 0, current: 0, found: Found::default() }
    }

    fn prefix(&self) -> usize {
        self.found.prefix
    }

    /// Finds the words at `*pos` (cached per position), moves `*pos` after the longest and
    /// returns how many there are.
    fn candidates(&mut self, m: &Matcher, text: &[u32], pos: &mut usize, range_end: usize) -> usize {
        let start = *pos;
        if start != self.offset {
            self.offset = start;
            m.matches(text, start, range_end - start, 20, &mut self.found);
            self.count = self.found.lens.len();
        }
        if self.count > 0 {
            *pos = start + self.found.lens[self.count - 1];
        }
        // `current` and `mark` are only read when there are candidates.
        self.current = self.count.saturating_sub(1);
        self.mark = self.current;
        self.count
    }

    fn accept_marked(&self, pos: &mut usize) -> usize {
        *pos = self.offset + self.found.lens[self.mark];
        self.found.lens[self.mark]
    }

    fn back_up(&mut self, pos: &mut usize) -> bool {
        if self.current > 0 {
            self.current -= 1;
            *pos = self.offset + self.found.lens[self.current];
            return true;
        }
        false
    }

    fn mark_current(&mut self) {
        self.mark = self.current;
    }
}

/// ICU's `{Thai,Lao,Khmer,Burmese}BreakEngine::divideUpDictionaryRange`.
fn divide_sea(e: Sea, text: &[u32], range_start: usize, range_end: usize, found: &mut Vec<usize>) {
    let too_short = match e {
        // Thai moves four code points on; the others compare lengths.
        Sea::Thai => range_start + MIN_WORD_SPAN >= range_end,
        _ => range_end - range_start < MIN_WORD_SPAN,
    };
    if too_short {
        return;
    }
    let m = e.matcher();
    let at = |i: usize| text.get(i).copied().unwrap_or(SENTINEL);
    let mut words = vec![PossibleWord::new(); LOOKAHEAD];
    let mut wf: usize = 0; // words found
    let mut pos = range_start;
    let mut pushed = false;
    while pos < range_end {
        let current = pos;
        let mut cp_len = 0usize;
        let mut cu_len = 0usize;
        let w = wf % LOOKAHEAD;
        let candidates = words[w].candidates(m, text, &mut pos, range_end);
        if candidates == 1 {
            cu_len = words[w].accept_marked(&mut pos);
            cp_len = cu_len;
            wf += 1;
        } else if candidates > 1 {
            'best: {
                if pos >= range_end {
                    break 'best;
                }
                loop {
                    if words[(wf + 1) % LOOKAHEAD].candidates(m, text, &mut pos, range_end) > 0 {
                        // Followed by another dictionary word: a good candidate.
                        words[w].mark_current();
                        if pos >= range_end {
                            break 'best;
                        }
                        // See whether any of the second words is followed by a third.
                        loop {
                            if words[(wf + 2) % LOOKAHEAD].candidates(m, text, &mut pos, range_end) > 0 {
                                words[w].mark_current();
                                break 'best;
                            }
                            if !words[(wf + 1) % LOOKAHEAD].back_up(&mut pos) {
                                break;
                            }
                        }
                    }
                    if !words[w].back_up(&mut pos) {
                        break;
                    }
                }
            }
            cu_len = words[w].accept_marked(&mut pos);
            cp_len = cu_len;
            wf += 1;
        }

        // A non-word after a short word (or at the start) joins it, up to a plausible
        // word start that begins a dictionary word.
        if pos < range_end && cp_len < ROOT_COMBINE_THRESHOLD {
            let w = wf % LOOKAHEAD;
            if words[w].candidates(m, text, &mut pos, range_end) == 0
                && (cu_len == 0 || words[w].prefix() < PREFIX_COMBINE_THRESHOLD)
            {
                let mut remaining = range_end as isize - (current + cu_len) as isize;
                let mut chars = 0usize;
                loop {
                    let pc = at(pos);
                    pos += 1;
                    chars += 1;
                    remaining -= 1;
                    if remaining <= 0 {
                        break;
                    }
                    let uc = at(pos);
                    if e.end_word(pc) && e.begin_word(uc) {
                        let n = words[(wf + 1) % LOOKAHEAD].candidates(m, text, &mut pos, range_end);
                        pos = current + cu_len + chars;
                        if n > 0 {
                            break;
                        }
                    }
                }
                if cu_len == 0 {
                    wf += 1;
                }
                cu_len += chars;
            } else {
                pos = current + cu_len;
            }
        }

        // Never stop before a combining mark.
        while pos < range_end && e.is_mark(at(pos)) {
            pos += 1;
            cu_len += 1;
        }

        // Thai: keep a following PAIYANNOI or MAIYAMOK with the word when no dictionary word
        // follows.
        if e == Sea::Thai && pos < range_end && cu_len > 0 {
            let w = wf % LOOKAHEAD;
            let none_follows = words[w].candidates(m, text, &mut pos, range_end) == 0;
            let mut uc = at(pos);
            if none_follows && (uc == PAIYANNOI || uc == MAIYAMOK) {
                if uc == PAIYANNOI {
                    let before = at(pos - 1);
                    if before != PAIYANNOI && before != MAIYAMOK {
                        pos += 1;
                        cu_len += 1;
                        uc = at(pos);
                    }
                }
                if uc == MAIYAMOK && at(pos - 1) != MAIYAMOK {
                    pos += 1;
                    cu_len += 1;
                }
            } else {
                pos = current + cu_len;
            }
        }

        if cu_len > 0 {
            found.push(current + cu_len);
            pushed = true;
        }
    }
    // No break at the end of the range.
    if pushed && found.last().is_some_and(|&b| b >= range_end) {
        found.pop();
    }
}

// ---------------------------------------------------------------------------------------
// Chinese and Japanese: lowest-cost segmentation

const MAX_WORD_SIZE: usize = 20;
const MAX_SNLP: u32 = 255;
const MAX_KATAKANA_LENGTH: usize = 8;
const MAX_KATAKANA_GROUP_LENGTH: usize = 20;

fn katakana_cost(len: usize) -> u32 {
    const COST: [u32; MAX_KATAKANA_LENGTH + 1] = [8192, 984, 408, 240, 204, 252, 300, 372, 480];
    if len > MAX_KATAKANA_LENGTH { 8192 } else { COST[len] }
}

fn is_katakana(c: u32) -> bool {
    (0x30A1..=0x30FE).contains(&c) && c != 0x30FB || (0xFF66..=0xFF9F).contains(&c)
}

/// The CJK engine's characters (by script, unlike `$KanaKanji`).
fn cjk_handles(c: u32) -> bool {
    matches!(script_of(c), script::HAN | script::HIRAGANA | script::KATAKANA) || matches!(c, 0x30FC | 0xFF70 | 0xFF9E | 0xFF9F)
}

/// ICU's `CjkBreakEngine::divideUpDictionaryRange` (Chinese and Japanese, word mode).
fn divide_cjk(text: &[u32], range_start: usize, range_end: usize, found: &mut Vec<usize>) {
    if range_start >= range_end {
        return;
    }
    let raw = &text[range_start..range_end];
    // The text to segment and, for each of its code points (and its end), the position in
    // `text` it came from.
    let (s, map): (Vec<u32>, Vec<usize>) = if crate::normalize::is_nfkc_cps(raw) {
        (raw.to_vec(), (range_start..=range_end).collect())
    } else {
        let mut s = Vec::with_capacity(raw.len());
        let mut map = Vec::with_capacity(raw.len() + 1);
        let mut i = 0;
        while i < raw.len() {
            let frag_start = i;
            i += 1;
            while i < raw.len() && !crate::normalize::nfkc_boundary_before(raw[i]) {
                i += 1;
            }
            let before = s.len();
            crate::normalize::nfkc_cps_into(&raw[frag_start..i], &mut s);
            map.extend(std::iter::repeat_n(range_start + frag_start, s.len() - before));
        }
        map.push(range_end);
        (s, map)
    };
    let n = s.len();
    if n == 0 {
        return;
    }
    let m = cj();
    let mut best = vec![u32::MAX; n + 1];
    best[0] = 0;
    let mut prev = vec![usize::MAX; n + 1];
    let mut is_prev_katakana = false;
    let mut f = Found::default();
    for i in 0..n {
        if best[i] == u32::MAX {
            continue;
        }
        m.matches(&s, i, MAX_WORD_SIZE, n, &mut f);
        if (f.lens.is_empty() || f.lens[0] != 1) && !is_hangul_syllable(s[i]) {
            f.lens.push(1);
            f.values.push(MAX_SNLP);
        }
        for (&len, &value) in f.lens.iter().zip(&f.values) {
            let snlp = best[i] + value;
            if snlp < best[i + len] {
                best[i + len] = snlp;
                prev[i + len] = i;
            }
        }
        // Katakana runs (up to 20) are worth a word of their own.
        let kata = is_katakana(s[i]);
        if !is_prev_katakana && kata {
            let mut run = 1;
            while i + run < n && run < MAX_KATAKANA_GROUP_LENGTH && is_katakana(s[i + run]) {
                run += 1;
            }
            if run < MAX_KATAKANA_GROUP_LENGTH {
                let snlp = best[i] + katakana_cost(run);
                if snlp < best[i + run] {
                    best[i + run] = snlp;
                    prev[i + run] = i;
                }
            }
        }
        is_prev_katakana = kata;
    }
    // Boundaries from the end back to the start.
    let mut t: Vec<usize> = Vec::new();
    if best[n] == u32::MAX {
        t.push(n);
    } else {
        let mut i = n;
        while i > 0 && i != usize::MAX {
            t.push(i);
            i = prev[i];
        }
    }
    if found.last().is_none_or(|&b| b < range_start) {
        t.push(0);
    }
    let mut prev_pos: Option<usize> = None;
    for &cp in t.iter().rev() {
        let p = map[cp];
        // Normalization can map two boundaries to one position: keep the first.
        if prev_pos.is_none_or(|q| p > q) && p != range_start {
            found.push(p);
        }
        prev_pos = Some(p);
    }
    if found.last() == Some(&range_end) {
        found.pop();
    }
}

// ---------------------------------------------------------------------------------------
// Engines and the dictionary pass

#[derive(Clone, Copy, PartialEq, Eq)]
enum Engine {
    Sea(Sea),
    Cjk,
}

impl Engine {
    fn handles(self, c: u32) -> bool {
        match self {
            Engine::Sea(e) => e.handles(c),
            Engine::Cjk => cjk_handles(c),
        }
    }
}

/// The engine ICU's factory makes for a character, by its script; `None` for scripts with no
/// dictionary (Hangul among them: ICU ships no Korean word list).
fn load_engine(c: u32) -> Option<Engine> {
    Some(match script_of(c) {
        script::THAI => Engine::Sea(Sea::Thai),
        script::LAO => Engine::Sea(Sea::Lao),
        script::KHMER => Engine::Sea(Sea::Khmer),
        script::MYANMAR => Engine::Sea(Sea::Burmese),
        script::HAN | script::HIRAGANA | script::KATAKANA => Engine::Cjk,
        _ => return None,
    })
}

impl Engine {
    fn bit(self) -> u8 {
        match self {
            Engine::Sea(Sea::Thai) => 1,
            Engine::Sea(Sea::Lao) => 2,
            Engine::Sea(Sea::Khmer) => 4,
            Engine::Sea(Sea::Burmese) => 8,
            Engine::Cjk => 16,
        }
    }
}

const ALL_ENGINES: [Engine; 5] = [Engine::Sea(Sea::Thai), Engine::Sea(Sea::Lao), Engine::Sea(Sea::Khmer), Engine::Sea(Sea::Burmese), Engine::Cjk];

/// The engines made so far in this process. ICU's engine factory is process-wide and asks
/// the engines it already made before making one by script, so once the Chinese/Japanese
/// engine exists it also takes the prolonged sound mark (U+30FC, script Common) that would
/// otherwise stay whole. Browsers behave the same way.
static MADE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The break engines of one text, as ICU's break iterator keeps them: engines in the order
/// they were taken (the newest is asked first), and the scripts the "unhandled" engine has
/// taken on (a character's whole script at a time).
#[derive(Default)]
pub(crate) struct Pass {
    engines: Vec<Engine>,
    unhandled: Vec<u8>,
}

impl Pass {
    /// ICU's `getLanguageBreakEngine`: `None` stands for the unhandled engine.
    fn engine_for(&mut self, c: u32) -> Option<Engine> {
        use std::sync::atomic::Ordering;
        // The iterator's own engines, the unhandled one last.
        if let Some(&e) = self.engines.iter().rev().find(|e| e.handles(c)) {
            return Some(e);
        }
        let sc = script_of(c);
        if self.unhandled.contains(&sc) {
            return None;
        }
        // The factory: engines it already made, then a new one by script.
        let made = MADE.load(Ordering::Relaxed);
        let e = ALL_ENGINES.into_iter().find(|e| made & e.bit() != 0 && e.handles(c)).or_else(|| load_engine(c));
        if let Some(e) = e {
            MADE.fetch_or(e.bit(), Ordering::Relaxed);
            self.engines.push(e);
            return Some(e);
        }
        self.unhandled.push(sc);
        None
    }

    /// ICU's `DictionaryCache::populateDictionary` for the rule-based word segment
    /// `text[start..end]`: its boundaries (including `start` and `end`) when the break
    /// engines split it, `None` when they leave it whole.
    pub(crate) fn populate(&mut self, text: &[u32], start: usize, end: usize) -> Option<Vec<usize>> {
        let units: usize = text[start..end].iter().map(|&c| if c > 0xFFFF { 2 } else { 1 }).sum();
        if units <= 1 {
            return None;
        }
        let mut breaks: Vec<usize> = Vec::new();
        let mut pos = start;
        loop {
            while pos < end && !is_dictionary_char(text[pos]) {
                pos += 1;
            }
            if pos >= end {
                break;
            }
            let c = text[pos];
            let mut run_end = pos;
            match self.engine_for(c) {
                Some(e) => {
                    while run_end < end && e.handles(text[run_end]) {
                        run_end += 1;
                    }
                    match e {
                        Engine::Sea(sea) => divide_sea(sea, text, pos, run_end, &mut breaks),
                        Engine::Cjk => divide_cjk(text, pos, run_end, &mut breaks),
                    }
                }
                None => {
                    while run_end < end && self.unhandled.contains(&script_of(text[run_end])) {
                        run_end += 1;
                    }
                }
            }
            pos = run_end.max(pos + 1);
        }
        if breaks.is_empty() {
            return None;
        }
        if start < breaks[0] {
            breaks.insert(0, start);
        }
        if breaks.last().is_some_and(|&b| end > b) {
            breaks.push(end);
        }
        Some(breaks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Vec<String> {
        let cps: Vec<u32> = s.chars().map(|c| c as u32).collect();
        let b = Pass::default().populate(&cps, 0, cps.len()).unwrap_or_else(|| vec![0, cps.len()]);
        b.windows(2).map(|w| cps[w[0]..w[1]].iter().map(|&c| char::from_u32(c).unwrap()).collect()).collect()
    }

    #[test]
    fn dictionaries_load() {
        for m in [thai(), lao(), khmer(), burmese(), cj()] {
            assert!(m.dict.words() > 20_000);
        }
        assert!(cj().dict.probe("日本".as_bytes()).0.is_some());
        assert!(cj().dict.probe("日".as_bytes()).1);
    }

    #[test]
    fn thai_words() {
        assert_eq!(words("ภาษาไทยง่ายนิดเดียว"), ["ภาษา", "ไทย", "ง่าย", "นิด", "เดียว"]);
    }

    #[test]
    fn japanese_words() {
        assert_eq!(words("日本語の文章"), ["日本語", "の", "文章"]);
    }
}
