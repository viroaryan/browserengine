//! Android IME Composition (`F-20`) and W3C Pointer Events Level 3 Dispatcher.
//!
//! This module provides two production-grade input subsystems for `nirvana_android`:
//!
//! 1. **Android IME Composition (`F-20`)**:
//!    - Full Unicode UAX #29 Extended Grapheme Cluster segmentation with Indic
//!      Conjunct Break (`InCB`) support for Devanagari/Hindi and other Brahmic
//!      virama conjuncts, ZWJ emoji sequences, regional indicator flags, skin-tone
//!      modifiers, keycap sequences, Hangul Jamo, and CRLF.
//!    - Complete Android `InputConnection` lifecycle (`set_composing_text`,
//!      `commit_text`, `finish_composing_text`, `set_selection`,
//!      `delete_surrounding_text`, `delete_surrounding_text_in_code_points`,
//!      `send_enter_key`, batch edits, undo/redo, cursor anchor reporting, and
//!      Android `EditorInfo` mapping).
//!    - Spec-ordered DOM event emission (`compositionstart` -> `beforeinput` ->
//!      `compositionupdate` -> `input` -> `compositionend`) with cancelable
//!      `beforeinput` interception.
//!
//! 2. **Pointer Events Level 3**:
//!    - Multi-touch, stylus (`pressure`, `tangential_pressure`, `tilt_x`, `tilt_y`,
//!      `altitude_angle`, `azimuth_angle`, `twist`, `width`, `height`, `is_primary`),
//!      and mouse tracking.
//!    - Spec-compliant pointer capture (`set_pointer_capture`,
//!      `release_pointer_capture`, `has_pointer_capture`) with pending-capture
//!      processing and `gotpointercapture` / `lostpointercapture` emission.
//!    - High-frequency move coalescing (`getCoalescedEvents`) and kinematic
//!      extrapolation (`getPredictedEvents`).
//!    - CSS `touch-action` arbitration, W3C compatibility mouse event mapping,
//!      and 300ms-free tap / double-tap / long-press click synthesis.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::f32::consts::{FRAC_PI_2, PI};
use std::fmt;

// ─────────────────────────────────────────────────────────────────────────────
// 1. Unicode Extended Grapheme Cluster & Indic Conjunct Segmentation (UAX #29)
// ─────────────────────────────────────────────────────────────────────────────

/// UAX #29 `Grapheme_Cluster_Break` property classification for a Unicode scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphemeBreakProp {
    Other,
    Cr,
    Lf,
    Control,
    Extend,
    Zwj,
    RegionalIndicator,
    Prepend,
    SpacingMark,
    HangulL,
    HangulV,
    HangulT,
    HangulLv,
    HangulLvt,
}

/// UAX #29 `Indic_Conjunct_Break` (`InCB`) property for Brahmic conjunct clusters.
///
/// Ensures Devanagari/Hindi and sibling Indic conjuncts such as `क्` + `ष` (`क्ष`)
/// or `स` + `्` + `त` + `े` (`स्ते`) remain intact as a single grapheme cluster
/// during cursor movement and backspace/delete operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicConjunctBreak {
    None,
    Linker,
    Consonant,
    Extend,
}

/// Returns the `Indic_Conjunct_Break` property for a Unicode scalar value.
pub fn indic_conjunct_break(ch: char) -> IndicConjunctBreak {
    let cp = ch as u32;
    // Canonical virama / halant linkers across major Indic scripts:
    // Devanagari (094D), Bengali (09CD), Gujarati (0ACD), Oriya (0B4D),
    // Telugu (0C4D), Malayalam (0D4D), Gurmukhi (0A4D), Tamil (0BCD),
    // Kannada (0CCD), Sinhala (0DCA).
    if matches!(
        cp,
        0x094D
            | 0x09CD
            | 0x0A4D
            | 0x0ACD
            | 0x0B4D
            | 0x0BCD
            | 0x0C4D
            | 0x0CCD
            | 0x0D4D
            | 0x0DCA
    ) {
        return IndicConjunctBreak::Linker;
    }

    // Indic consonants (Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil,
    // Telugu, Kannada, Malayalam, Sinhala).
    let is_consonant = matches!(
        cp,
        // Devanagari consonants (क..ह + additional nukta consonants क़..य़)
        0x0915..=0x0939 | 0x0958..=0x095F | 0x0978..=0x097F
        // Bengali
        | 0x0995..=0x09A8 | 0x09AA..=0x09B0 | 0x09B2 | 0x09B6..=0x09B9
        | 0x09DC..=0x09DD | 0x09DF | 0x09F0..=0x09F1
        // Gurmukhi
        | 0x0A15..=0x0A28 | 0x0A2A..=0x0A30 | 0x0A32..=0x0A33 | 0x0A35..=0x0A36
        | 0x0A38..=0x0A39 | 0x0A59..=0x0A5C | 0x0A5E
        // Gujarati
        | 0x0A95..=0x0AA8 | 0x0AAA..=0x0AB0 | 0x0AB2..=0x0AB3 | 0x0AB5..=0x0AB9
        | 0x0AF9
        // Oriya
        | 0x0B15..=0x0B28 | 0x0B2A..=0x0B30 | 0x0B32..=0x0B33 | 0x0B35..=0x0B39
        | 0x0B5C..=0x0B5D | 0x0B5F | 0x0B71
        // Tamil
        | 0x0B95 | 0x0B99..=0x0B9A | 0x0B9C | 0x0B9E..=0x0B9F | 0x0BA3..=0x0BA4
        | 0x0BA8..=0x0BAA | 0x0BAE..=0x0BB9
        // Telugu
        | 0x0C15..=0x0C28 | 0x0C2A..=0x0C39 | 0x0C58..=0x0C5A
        // Kannada
        | 0x0C95..=0x0CA8 | 0x0CAA..=0x0CB3 | 0x0CB5..=0x0CB9 | 0x0CDE
        // Malayalam
        | 0x0D15..=0x0D3A
        // Sinhala
        | 0x0D9A..=0x0DB1 | 0x0DB3..=0x0DBB | 0x0DBD | 0x0DC0..=0x0DC6
    );
    if is_consonant {
        return IndicConjunctBreak::Consonant;
    }

    // ZWJ (200D), ZWNJ (200C), nuktas and combining marks that can appear
    // between a consonant and a virama linker.
    if matches!(
        cp,
        0x200C
            | 0x200D
            | 0x093C
            | 0x09BC
            | 0x0A3C
            | 0x0ABC
            | 0x0B3C
            | 0x0CBC
            | 0x0951..=0x0954
            | 0x0300..=0x036F
    ) {
        return IndicConjunctBreak::Extend;
    }

    IndicConjunctBreak::None
}

/// Returns `true` if `ch` has the Unicode `Extended_Pictographic` property
/// (used in UAX #29 GB11 for ZWJ emoji sequences).
pub fn is_extended_pictographic(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1FAFF
            | 0x1FC00..=0x1FFFD
    )
}

/// Returns `true` if `ch` is an Emoji Fitzpatrick skin-tone modifier (`U+1F3FB..=U+1F3FF`).
#[inline]
pub fn is_emoji_skin_tone_modifier(ch: char) -> bool {
    matches!(ch as u32, 0x1F3FB..=0x1F3FF)
}

/// Returns `true` if `ch` is a Unicode Regional Indicator (`U+1F1E6..=U+1F1FF`).
#[inline]
pub fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

/// Classifies a Unicode scalar into its UAX #29 `Grapheme_Cluster_Break` property.
pub fn grapheme_break_prop(ch: char) -> GraphemeBreakProp {
    let cp = ch as u32;
    match cp {
        0x000D => GraphemeBreakProp::Cr,
        0x000A => GraphemeBreakProp::Lf,
        0x200D => GraphemeBreakProp::Zwj,
        0x1F1E6..=0x1F1FF => GraphemeBreakProp::RegionalIndicator,
        // Controls (excluding CR, LF, ZWJ, ZWNJ)
        0x0000..=0x0009
        | 0x000B..=0x000C
        | 0x000E..=0x001F
        | 0x007F..=0x009F
        | 0x00AD
        | 0x061C
        | 0x180E
        | 0x200B
        | 0x200E..=0x200F
        | 0x2028..=0x202E
        | 0x2060..=0x206F
        | 0xFEFF
        | 0xFFF9..=0xFFFB => GraphemeBreakProp::Control,

        // Prepend characters (Arabic/Syriac/Indic prepended signs)
        0x0600..=0x0605
        | 0x06DD
        | 0x070F
        | 0x0890..=0x0891
        | 0x08E2
        | 0x110BD
        | 0x110CD => GraphemeBreakProp::Prepend,

        // Hangul Jamo & precomposed syllables
        0x1100..=0x115F | 0xA960..=0xA97C => GraphemeBreakProp::HangulL,
        0x1160..=0x11A7 | 0xD7B0..=0xD7C6 => GraphemeBreakProp::HangulV,
        0x11A8..=0x11FF | 0xD7CB..=0xD7FB => GraphemeBreakProp::HangulT,
        0xAC00..=0xD7A3 => {
            if (cp - 0xAC00) % 28 == 0 {
                GraphemeBreakProp::HangulLv
            } else {
                GraphemeBreakProp::HangulLvt
            }
        }

        // Extend: combining marks, variation selectors, skin-tone modifiers,
        // keycap enclosing mark, emoji tag characters, Indic nukta/matra/virama
        0x0300..=0x036F
        | 0x0483..=0x0489
        | 0x0591..=0x05BD
        | 0x05BF
        | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5
        | 0x05C7
        | 0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        // Devanagari non-spacing signs, matras, nukta, virama
        | 0x0900..=0x0902
        | 0x093A
        | 0x093C
        | 0x0941..=0x0948
        | 0x094D
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        // Bengali non-spacing marks & virama
        | 0x0981
        | 0x09BC
        | 0x09BE
        | 0x09C1..=0x09C4
        | 0x09CD
        | 0x09D7
        | 0x09E2..=0x09E3
        // Gurmukhi
        | 0x0A01..=0x0A02
        | 0x0A3C
        | 0x0A41..=0x0A42
        | 0x0A47..=0x0A48
        | 0x0A4B..=0x0A4D
        | 0x0A51
        | 0x0A70..=0x0A71
        | 0x0A75
        // Gujarati
        | 0x0A81..=0x0A82
        | 0x0ABC
        | 0x0AC1..=0x0AC5
        | 0x0AC7..=0x0AC8
        | 0x0ACD
        | 0x0AE2..=0x0AE3
        // Oriya
        | 0x0B01
        | 0x0B3C
        | 0x0B3E..=0x0B3F
        | 0x0B41..=0x0B44
        | 0x0B4D
        | 0x0B55..=0x0B57
        | 0x0B62..=0x0B63
        // Tamil
        | 0x0B82
        | 0x0BBE
        | 0x0BC0
        | 0x0BCD
        | 0x0BD7
        // Telugu
        | 0x0C00
        | 0x0C04
        | 0x0C3C
        | 0x0C3E..=0x0C40
        | 0x0C46..=0x0C48
        | 0x0C4A..=0x0C4D
        | 0x0C55..=0x0C56
        | 0x0C62..=0x0C63
        // Kannada
        | 0x0C81
        | 0x0CBC
        | 0x0CBF
        | 0x0CC2
        | 0x0CC6
        | 0x0CCC..=0x0CCD
        | 0x0CD5..=0x0CD6
        | 0x0CE2..=0x0CE3
        // Malayalam
        | 0x0D00..=0x0D01
        | 0x0D3B..=0x0D3C
        | 0x0D3E
        | 0x0D41..=0x0D44
        | 0x0D4D
        | 0x0D57
        | 0x0D62..=0x0D63
        // Sinhala
        | 0x0DCA
        | 0x0DCF
        | 0x0DD2..=0x0DD4
        | 0x0DD6
        | 0x0DDF
        // Thai / Lao combining marks
        | 0x0E31
        | 0x0E34..=0x0E3A
        | 0x0E47..=0x0E4E
        | 0x0EB1
        | 0x0EB4..=0x0EBC
        | 0x0EC8..=0x0ECE
        // General combining marks, ZWNJ, variation selectors, keycap, skin tones, tag chars
        | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF
        | 0x200C
        | 0x20D0..=0x20FF
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F
        | 0x1F3FB..=0x1F3FF
        | 0xE0020..=0xE007F
        | 0xE0100..=0xE01EF => GraphemeBreakProp::Extend,

        // SpacingMark: Indic dependent vowel signs (matras), visarga, etc.
        0x0903
        | 0x093B
        | 0x093E..=0x0940
        | 0x0949..=0x094C
        | 0x094E..=0x094F
        // Bengali spacing marks
        | 0x0982..=0x0983
        | 0x09BF..=0x09C0
        | 0x09C7..=0x09C8
        | 0x09CB..=0x09CC
        // Gurmukhi spacing marks
        | 0x0A03
        | 0x0A3E..=0x0A40
        // Gujarati spacing marks
        | 0x0A83
        | 0x0ABE..=0x0AC0
        | 0x0AC9
        | 0x0ACB..=0x0ACC
        // Oriya spacing marks
        | 0x0B02..=0x0B03
        | 0x0B40
        | 0x0B47..=0x0B48
        | 0x0B4B..=0x0B4C
        // Tamil spacing marks
        | 0x0BBF
        | 0x0BC1..=0x0BC2
        | 0x0BC6..=0x0BC8
        | 0x0BCA..=0x0BCC
        // Telugu spacing marks
        | 0x0C01..=0x0C03
        | 0x0C41..=0x0C44
        // Kannada spacing marks
        | 0x0C82..=0x0C83
        | 0x0CBE
        | 0x0CC0..=0x0CC1
        | 0x0CC3..=0x0CC4
        | 0x0CC7..=0x0CC8
        | 0x0CCA..=0x0CCB
        // Malayalam spacing marks
        | 0x0D02..=0x0D03
        | 0x0D3F..=0x0D40
        | 0x0D46..=0x0D48
        | 0x0D4A..=0x0D4C
        // Sinhala spacing marks
        | 0x0D82..=0x0D83
        | 0x0DD0..=0x0DD1
        | 0x0DD8..=0x0DDE
        | 0x0DF2..=0x0DF3 => GraphemeBreakProp::SpacingMark,

        _ => GraphemeBreakProp::Other,
    }
}

/// Stateful UAX #29 Extended Grapheme Cluster boundary detector.
#[derive(Debug, Clone)]
struct GraphemeStateMachine {
    prev_prop: Option<GraphemeBreakProp>,
    /// Tracks GB11 state: `Extended_Pictographic Extend* ZWJ`
    emoji_zwj_state: EmojiZwjState,
    /// Tracks GB9c state: `InCB=Consonant [InCB=Extend|InCB=Linker]* InCB=Linker [InCB=Extend|InCB=Linker]*`
    indic_state: IndicConjunctState,
    /// Tracks GB12/GB13 parity of consecutive Regional Indicator scalars.
    ri_odd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmojiZwjState {
    Idle,
    SawPictographic,
    SawZwjAfterPictographic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndicConjunctState {
    Idle,
    SawConsonant,
    SawLinkerAfterConsonant,
}

impl GraphemeStateMachine {
    fn new() -> Self {
        Self {
            prev_prop: None,
            emoji_zwj_state: EmojiZwjState::Idle,
            indic_state: IndicConjunctState::Idle,
            ri_odd: false,
        }
    }

    /// Feeds the next character and returns `true` if a grapheme cluster boundary
    /// occurs *before* `ch`.
    fn feed(&mut self, ch: char) -> bool {
        let prop = grapheme_break_prop(ch);
        let incb = indic_conjunct_break(ch);
        let ext_pic = is_extended_pictographic(ch);

        let is_break = match self.prev_prop {
            None => false, // Start of text (GB1 handled externally)
            Some(prev) => self.should_break(prev, prop, incb, ext_pic),
        };

        // Update state machines after evaluating the boundary.
        if is_break {
            self.ri_odd = prop == GraphemeBreakProp::RegionalIndicator;
            self.emoji_zwj_state = if ext_pic {
                EmojiZwjState::SawPictographic
            } else {
                EmojiZwjState::Idle
            };
            self.indic_state = if incb == IndicConjunctBreak::Consonant {
                IndicConjunctState::SawConsonant
            } else {
                IndicConjunctState::Idle
            };
        } else {
            // Update RI parity
            if prop == GraphemeBreakProp::RegionalIndicator {
                self.ri_odd = !self.ri_odd;
            } else {
                self.ri_odd = false;
            }

            // Update GB11 state
            self.emoji_zwj_state = match self.emoji_zwj_state {
                EmojiZwjState::Idle => {
                    if ext_pic {
                        EmojiZwjState::SawPictographic
                    } else {
                        EmojiZwjState::Idle
                    }
                }
                EmojiZwjState::SawPictographic => match prop {
                    GraphemeBreakProp::Extend => EmojiZwjState::SawPictographic,
                    GraphemeBreakProp::Zwj => EmojiZwjState::SawZwjAfterPictographic,
                    _ if ext_pic => EmojiZwjState::SawPictographic,
                    _ => EmojiZwjState::Idle,
                },
                EmojiZwjState::SawZwjAfterPictographic => {
                    if ext_pic {
                        EmojiZwjState::SawPictographic
                    } else {
                        EmojiZwjState::Idle
                    }
                }
            };

            // Update GB9c Indic conjunct state
            self.indic_state = match self.indic_state {
                IndicConjunctState::Idle => {
                    if incb == IndicConjunctBreak::Consonant {
                        IndicConjunctState::SawConsonant
                    } else {
                        IndicConjunctState::Idle
                    }
                }
                IndicConjunctState::SawConsonant => match incb {
                    IndicConjunctBreak::Extend => IndicConjunctState::SawConsonant,
                    IndicConjunctBreak::Linker => IndicConjunctState::SawLinkerAfterConsonant,
                    IndicConjunctBreak::Consonant => IndicConjunctState::SawConsonant,
                    IndicConjunctBreak::None => IndicConjunctState::Idle,
                },
                IndicConjunctState::SawLinkerAfterConsonant => match incb {
                    IndicConjunctBreak::Extend | IndicConjunctBreak::Linker => {
                        IndicConjunctState::SawLinkerAfterConsonant
                    }
                    IndicConjunctBreak::Consonant => IndicConjunctState::SawConsonant,
                    IndicConjunctBreak::None => IndicConjunctState::Idle,
                },
            };
        }

        self.prev_prop = Some(prop);
        is_break
    }

    fn should_break(
        &self,
        prev: GraphemeBreakProp,
        curr: GraphemeBreakProp,
        curr_incb: IndicConjunctBreak,
        curr_ext_pic: bool,
    ) -> bool {
        use GraphemeBreakProp::*;

        // GB3: CR × LF
        if prev == Cr && curr == Lf {
            return false;
        }
        // GB4: (Control | CR | LF) ÷
        if matches!(prev, Control | Cr | Lf) {
            return true;
        }
        // GB5: ÷ (Control | CR | LF)
        if matches!(curr, Control | Cr | Lf) {
            return true;
        }
        // GB6: L × (L | V | LV | LVT)
        if prev == HangulL && matches!(curr, HangulL | HangulV | HangulLv | HangulLvt) {
            return false;
        }
        // GB7: (LV | V) × (V | T)
        if matches!(prev, HangulLv | HangulV) && matches!(curr, HangulV | HangulT) {
            return false;
        }
        // GB8: (LVT | T) × T
        if matches!(prev, HangulLvt | HangulT) && curr == HangulT {
            return false;
        }
        // GB9: × (Extend | ZWJ)
        if matches!(curr, Extend | Zwj) {
            return false;
        }
        // GB9a: × SpacingMark
        if curr == SpacingMark {
            return false;
        }
        // GB9b: Prepend ×
        if prev == Prepend {
            return false;
        }
        // GB9c: InCB=Consonant [InCB=Extend|InCB=Linker]* InCB=Linker [InCB=Extend|InCB=Linker]* × InCB=Consonant
        if self.indic_state == IndicConjunctState::SawLinkerAfterConsonant
            && curr_incb == IndicConjunctBreak::Consonant
        {
            return false;
        }
        // GB11: Extended_Pictographic Extend* ZWJ × Extended_Pictographic
        if self.emoji_zwj_state == EmojiZwjState::SawZwjAfterPictographic && curr_ext_pic {
            return false;
        }
        // GB12 / GB13: sot (RI RI)* RI × RI
        if prev == RegionalIndicator && curr == RegionalIndicator && self.ri_odd {
            return false;
        }
        // GB999: Any ÷ Any
        true
    }
}

/// A single Extended Grapheme Cluster slice inside a UTF-8 string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphemeCluster<'a> {
    /// UTF-8 byte start offset in the parent string.
    pub start: usize,
    /// UTF-8 byte end offset (exclusive) in the parent string.
    pub end: usize,
    /// Borrowed string slice of this grapheme cluster.
    pub text: &'a str,
}

/// Iterator over Extended Grapheme Clusters in a UTF-8 string.
#[derive(Debug, Clone)]
pub struct GraphemeIter<'a> {
    source: &'a str,
    byte_pos: usize,
}

impl<'a> GraphemeIter<'a> {
    /// Creates a new iterator starting at byte offset 0.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            byte_pos: 0,
        }
    }
}

impl<'a> Iterator for GraphemeIter<'a> {
    type Item = GraphemeCluster<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.byte_pos >= self.source.len() {
            return None;
        }
        let start = self.byte_pos;
        let end = next_grapheme_boundary(self.source, start);
        self.byte_pos = end;
        Some(GraphemeCluster {
            start,
            end,
            text: &self.source[start..end],
        })
    }
}

/// Collects all Extended Grapheme Cluster byte boundaries in `s`, including `0` and `s.len()`.
pub fn grapheme_boundaries(s: &str) -> Vec<usize> {
    if s.is_empty() {
        return vec![0];
    }
    let mut out = Vec::with_capacity(s.len().min(64) + 1);
    out.push(0);
    let mut sm = GraphemeStateMachine::new();
    for (idx, ch) in s.char_indices() {
        if sm.feed(ch) {
            out.push(idx);
        }
    }
    out.push(s.len());
    out
}

/// Returns the UTF-8 byte offset of the next grapheme cluster boundary strictly after `offset`.
/// If `offset >= s.len()`, returns `s.len()`.
pub fn next_grapheme_boundary(s: &str, offset: usize) -> usize {
    if offset >= s.len() {
        return s.len();
    }
    let boundaries = grapheme_boundaries(s);
    match boundaries.binary_search(&offset) {
        Ok(idx) => boundaries.get(idx + 1).copied().unwrap_or(s.len()),
        Err(idx) => boundaries.get(idx).copied().unwrap_or(s.len()),
    }
}

/// Returns the UTF-8 byte offset of the previous grapheme cluster boundary strictly before `offset`.
/// If `offset == 0`, returns `0`.
pub fn prev_grapheme_boundary(s: &str, offset: usize) -> usize {
    let clamped = offset.min(s.len());
    if clamped == 0 {
        return 0;
    }
    let boundaries = grapheme_boundaries(s);
    match boundaries.binary_search(&clamped) {
        Ok(idx) => {
            if idx == 0 {
                0
            } else {
                boundaries[idx - 1]
            }
        }
        Err(idx) => {
            if idx == 0 {
                0
            } else {
                boundaries[idx - 1]
            }
        }
    }
}

/// Snaps an arbitrary byte offset left to the nearest grapheme cluster boundary `<= offset`.
pub fn snap_to_grapheme_boundary_left(s: &str, offset: usize) -> usize {
    let clamped = offset.min(s.len());
    let boundaries = grapheme_boundaries(s);
    match boundaries.binary_search(&clamped) {
        Ok(idx) => boundaries[idx],
        Err(idx) => {
            if idx == 0 {
                0
            } else {
                boundaries[idx - 1]
            }
        }
    }
}

/// Snaps an arbitrary byte offset right to the nearest grapheme cluster boundary `>= offset`.
pub fn snap_to_grapheme_boundary_right(s: &str, offset: usize) -> usize {
    let clamped = offset.min(s.len());
    let boundaries = grapheme_boundaries(s);
    match boundaries.binary_search(&clamped) {
        Ok(idx) => boundaries[idx],
        Err(idx) => boundaries.get(idx).copied().unwrap_or(s.len()),
    }
}

/// Splits `s` into a vector of Extended Grapheme Cluster slices.
pub fn split_graphemes(s: &str) -> Vec<&str> {
    let bounds = grapheme_boundaries(s);
    bounds.windows(2).map(|w| &s[w[0]..w[1]]).collect()
}

/// Counts the number of Extended Grapheme Clusters in `s`.
pub fn grapheme_count(s: &str) -> usize {
    if s.is_empty() {
        return 0;
    }
    grapheme_boundaries(s).len().saturating_sub(1)
}

/// Walks `count` grapheme clusters backward from `offset` without splitting any cluster.
pub fn retreat_graphemes(s: &str, offset: usize, count: usize) -> usize {
    let bounds = grapheme_boundaries(s);
    let clamped = offset.min(s.len());
    let idx = match bounds.binary_search(&clamped) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    bounds[idx.saturating_sub(count)]
}

/// Walks `count` grapheme clusters forward from `offset` without splitting any cluster.
pub fn advance_graphemes(s: &str, offset: usize, count: usize) -> usize {
    let bounds = grapheme_boundaries(s);
    let clamped = offset.min(s.len());
    let idx = match bounds.binary_search(&clamped) {
        Ok(i) => i,
        Err(i) => i.min(bounds.len().saturating_sub(1)),
    };
    let target = (idx + count).min(bounds.len().saturating_sub(1));
    bounds[target]
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. UTF-16 / Code-Point Conversions & Word Boundary Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Returns the number of UTF-16 code units in `s` (matching Android Java `String.length()`).
#[inline]
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Converts a UTF-8 byte offset in `s` into a UTF-16 code unit offset.
pub fn byte_to_utf16_offset(s: &str, byte_offset: usize) -> usize {
    let clamped = snap_char_boundary_left(s, byte_offset.min(s.len()));
    s[..clamped].encode_utf16().count()
}

/// Converts a UTF-16 code unit offset in `s` into a UTF-8 byte offset, snapped to
/// a valid UTF-8 scalar boundary.
pub fn utf16_offset_to_byte(s: &str, utf16_offset: usize) -> usize {
    let mut u16_acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_acc >= utf16_offset {
            return byte_idx;
        }
        u16_acc += ch.len_utf16();
    }
    s.len()
}

/// Converts a Unicode scalar (code point) offset in `s` into a UTF-8 byte offset.
pub fn code_point_offset_to_byte(s: &str, cp_offset: usize) -> usize {
    for (cp_idx, (byte_idx, _)) in s.char_indices().enumerate() {
        if cp_idx == cp_offset {
            return byte_idx;
        }
    }
    s.len()
}

/// Converts a UTF-8 byte offset in `s` into a Unicode scalar (code point) offset.
pub fn byte_to_code_point_offset(s: &str, byte_offset: usize) -> usize {
    let clamped = snap_char_boundary_left(s, byte_offset.min(s.len()));
    s[..clamped].chars().count()
}

/// Snaps a byte offset left to the nearest UTF-8 `char` boundary.
fn snap_char_boundary_left(s: &str, mut offset: usize) -> usize {
    offset = offset.min(s.len());
    while offset > 0 && !s.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Character class for word-level deletion and double-tap word selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    Whitespace,
    Word,
    Punctuation,
}

fn classify_grapheme_for_word(cluster: &str) -> WordCharClass {
    let first = match cluster.chars().next() {
        Some(c) => c,
        None => return WordCharClass::Whitespace,
    };
    if first.is_whitespace() {
        WordCharClass::Whitespace
    } else if first.is_alphanumeric()
        || first == '_'
        || indic_conjunct_break(first) == IndicConjunctBreak::Consonant
        || is_extended_pictographic(first)
        || is_regional_indicator(first)
    {
        WordCharClass::Word
    } else {
        WordCharClass::Punctuation
    }
}

/// Finds the start of the previous word from `offset` (for Ctrl+Backspace / word-delete).
pub fn prev_word_boundary(s: &str, offset: usize) -> usize {
    let clamped = snap_to_grapheme_boundary_left(s, offset);
    if clamped == 0 {
        return 0;
    }
    let bounds = grapheme_boundaries(s);
    let mut idx = bounds.binary_search(&clamped).unwrap_or(0);
    // Skip trailing whitespace
    while idx > 0 {
        let cluster = &s[bounds[idx - 1]..bounds[idx]];
        if classify_grapheme_for_word(cluster) == WordCharClass::Whitespace {
            idx -= 1;
        } else {
            break;
        }
    }
    if idx == 0 {
        return 0;
    }
    let target_class = classify_grapheme_for_word(&s[bounds[idx - 1]..bounds[idx]]);
    while idx > 0 {
        let cluster = &s[bounds[idx - 1]..bounds[idx]];
        if classify_grapheme_for_word(cluster) == target_class {
            idx -= 1;
        } else {
            break;
        }
    }
    bounds[idx]
}

/// Finds the end of the next word from `offset` (for Ctrl+Delete / word-delete).
pub fn next_word_boundary(s: &str, offset: usize) -> usize {
    let clamped = snap_to_grapheme_boundary_right(s, offset);
    if clamped >= s.len() {
        return s.len();
    }
    let bounds = grapheme_boundaries(s);
    let max_idx = bounds.len().saturating_sub(1);
    let mut idx = bounds.binary_search(&clamped).unwrap_or(max_idx);
    while idx < max_idx {
        let cluster = &s[bounds[idx]..bounds[idx + 1]];
        if classify_grapheme_for_word(cluster) == WordCharClass::Whitespace {
            idx += 1;
        } else {
            break;
        }
    }
    if idx >= max_idx {
        return s.len();
    }
    let target_class = classify_grapheme_for_word(&s[bounds[idx]..bounds[idx + 1]]);
    while idx < max_idx {
        let cluster = &s[bounds[idx]..bounds[idx + 1]];
        if classify_grapheme_for_word(cluster) == target_class {
            idx += 1;
        } else {
            break;
        }
    }
    bounds[idx]
}

/// Returns the `(start, end)` byte range of the word surrounding `offset`.
pub fn word_range_at(s: &str, offset: usize) -> (usize, usize) {
    if s.is_empty() {
        return (0, 0);
    }
    let bounds = grapheme_boundaries(s);
    let max_idx = bounds.len().saturating_sub(1);
    let clamped = snap_to_grapheme_boundary_left(s, offset);
    let mut idx = bounds.binary_search(&clamped).unwrap_or(0);
    if idx >= max_idx {
        idx = max_idx.saturating_sub(1);
    }
    let class = classify_grapheme_for_word(&s[bounds[idx]..bounds[idx + 1]]);
    let mut start_idx = idx;
    while start_idx > 0
        && classify_grapheme_for_word(&s[bounds[start_idx - 1]..bounds[start_idx]]) == class
    {
        start_idx -= 1;
    }
    let mut end_idx = idx + 1;
    while end_idx < max_idx
        && classify_grapheme_for_word(&s[bounds[end_idx]..bounds[end_idx + 1]]) == class
    {
        end_idx += 1;
    }
    (bounds[start_idx], bounds[end_idx])
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Android IME Configuration, HTML Input Mapping & EditorInfo
// ─────────────────────────────────────────────────────────────────────────────

/// HTML `<input type="...">` and editable element classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputType {
    #[default]
    Text,
    Search,
    Url,
    Email,
    Password,
    Tel,
    Number,
    Decimal,
    Date,
    Time,
    DateTimeLocal,
    Month,
    Week,
    TextArea,
    ContentEditable,
}

impl InputType {
    /// Parses an HTML `<input type>` attribute value into [`InputType`].
    pub fn from_html_attr(attr: &str) -> Self {
        match attr.trim().to_ascii_lowercase().as_str() {
            "search" => Self::Search,
            "url" => Self::Url,
            "email" => Self::Email,
            "password" => Self::Password,
            "tel" => Self::Tel,
            "number" => Self::Number,
            "decimal" => Self::Decimal,
            "date" => Self::Date,
            "time" => Self::Time,
            "datetime-local" => Self::DateTimeLocal,
            "month" => Self::Month,
            "week" => Self::Week,
            "textarea" => Self::TextArea,
            "contenteditable" => Self::ContentEditable,
            _ => Self::Text,
        }
    }

    /// Returns `true` if this input type supports multi-line text (newlines on Enter).
    #[inline]
    pub const fn is_multiline(self) -> bool {
        matches!(self, Self::TextArea | Self::ContentEditable)
    }

    /// Returns `true` if this input type masks text for privacy.
    #[inline]
    pub const fn is_password(self) -> bool {
        matches!(self, Self::Password)
    }

    /// Returns `true` if the soft keyboard should disable spellcheck/suggestions by default.
    #[inline]
    pub const fn disables_suggestions_by_default(self) -> bool {
        matches!(
            self,
            Self::Password | Self::Url | Self::Email | Self::Tel | Self::Number | Self::Decimal
        )
    }
}

/// HTML `inputmode` global attribute values (WHATWG HTML Living Standard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputMode {
    #[default]
    Default,
    None,
    Text,
    Decimal,
    Numeric,
    Tel,
    Search,
    Email,
    Url,
}

impl InputMode {
    /// Parses an HTML `inputmode` attribute value.
    pub fn from_html_attr(attr: &str) -> Self {
        match attr.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "text" => Self::Text,
            "decimal" => Self::Decimal,
            "numeric" => Self::Numeric,
            "tel" => Self::Tel,
            "search" => Self::Search,
            "email" => Self::Email,
            "url" => Self::Url,
            _ => Self::Default,
        }
    }

    /// Returns `true` if the virtual keyboard should be suppressed (`inputmode="none"`).
    #[inline]
    pub const fn suppresses_virtual_keyboard(self) -> bool {
        matches!(self, Self::None)
    }
}

/// HTML `enterkeyhint` attribute controlling the Android soft keyboard action label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EnterKeyHint {
    #[default]
    Unspecified,
    Enter,
    Done,
    Go,
    Next,
    Previous,
    Search,
    Send,
}

impl EnterKeyHint {
    /// Parses an HTML `enterkeyhint` attribute value.
    pub fn from_html_attr(attr: &str) -> Self {
        match attr.trim().to_ascii_lowercase().as_str() {
            "enter" => Self::Enter,
            "done" => Self::Done,
            "go" => Self::Go,
            "next" => Self::Next,
            "previous" => Self::Previous,
            "search" => Self::Search,
            "send" => Self::Send,
            _ => Self::Unspecified,
        }
    }

    /// Maps this hint to an Android [`ImeAction`].
    pub const fn to_ime_action(self) -> ImeAction {
        match self {
            Self::Unspecified => ImeAction::Unspecified,
            Self::Enter => ImeAction::None,
            Self::Done => ImeAction::Done,
            Self::Go => ImeAction::Go,
            Self::Next => ImeAction::Next,
            Self::Previous => ImeAction::Previous,
            Self::Search => ImeAction::Search,
            Self::Send => ImeAction::Send,
        }
    }
}

/// HTML `autocapitalize` attribute values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Autocapitalize {
    #[default]
    Default,
    None,
    Sentences,
    Words,
    Characters,
}

impl Autocapitalize {
    /// Parses an HTML `autocapitalize` attribute value.
    pub fn from_html_attr(attr: &str) -> Self {
        match attr.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Self::None,
            "on" | "sentences" => Self::Sentences,
            "words" => Self::Words,
            "characters" => Self::Characters,
            _ => Self::Default,
        }
    }
}

/// Android `EditorInfo.IME_ACTION_*` editor action codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImeAction {
    #[default]
    Unspecified,
    None,
    Go,
    Search,
    Send,
    Next,
    Done,
    Previous,
}

impl ImeAction {
    /// Returns the Android `EditorInfo.IME_ACTION_*` integer constant.
    #[inline]
    pub const fn to_android_int(self) -> i32 {
        match self {
            Self::Unspecified => 0x0000_0000,
            Self::None => 0x0000_0001,
            Self::Go => 0x0000_0002,
            Self::Search => 0x0000_0003,
            Self::Send => 0x0000_0004,
            Self::Next => 0x0000_0005,
            Self::Done => 0x0000_0006,
            Self::Previous => 0x0000_0007,
        }
    }

    /// Converts an Android `EditorInfo.IME_ACTION_*` integer into [`ImeAction`].
    pub const fn from_android_int(code: i32) -> Self {
        match code & 0x0000_00FF {
            1 => Self::None,
            2 => Self::Go,
            3 => Self::Search,
            4 => Self::Send,
            5 => Self::Next,
            6 => Self::Done,
            7 => Self::Previous,
            _ => Self::Unspecified,
        }
    }

    /// Returns `true` if triggering this action should submit an enclosing HTML form.
    #[inline]
    pub const fn triggers_form_submit(self) -> bool {
        matches!(self, Self::Go | Self::Search | Self::Send | Self::Done)
    }
}

/// Configuration for the currently focused editable field (`F-20`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeConfig {
    /// Logical element identifier (DOM `NodeId` raw value or 0 if detached).
    pub element_id: u64,
    pub input_type: InputType,
    pub input_mode: InputMode,
    pub enter_key_hint: EnterKeyHint,
    pub autocapitalize: Autocapitalize,
    pub autocorrect: bool,
    pub spellcheck: bool,
    pub read_only: bool,
    pub disabled: bool,
    /// Optional HTML `maxlength` (measured in UTF-16 code units per HTML spec).
    pub max_length: Option<usize>,
    /// Whether the element belongs to a `<form>` that can be submitted on Enter.
    pub in_form: bool,
    /// Whether there is a next focusable form control (affects `IME_ACTION_NEXT`).
    pub has_next_field: bool,
    /// Optional `autocomplete` hint (e.g. `"one-time-code"`, `"email"`, `"username"`).
    pub autocomplete: Option<String>,
    /// Optional `lang` / locale tag for keyboard layout hints (e.g. `"hi-IN"`, `"en-US"`).
    pub locale_hint: Option<String>,
}

impl Default for ImeConfig {
    fn default() -> Self {
        Self {
            element_id: 0,
            input_type: InputType::Text,
            input_mode: InputMode::Default,
            enter_key_hint: EnterKeyHint::Unspecified,
            autocapitalize: Autocapitalize::Default,
            autocorrect: true,
            spellcheck: true,
            read_only: false,
            disabled: false,
            max_length: None,
            in_form: false,
            has_next_field: false,
            autocomplete: None,
            locale_hint: None,
        }
    }
}

impl ImeConfig {
    /// Builds an [`ImeConfig`] from a focused HTML element's attribute map.
    pub fn from_html_attributes(
        element_id: u64,
        tag_name: &str,
        attrs: &[(String, String)],
    ) -> Self {
        let mut cfg = Self {
            element_id,
            ..Self::default()
        };
        let tag = tag_name.to_ascii_lowercase();
        if tag == "textarea" {
            cfg.input_type = InputType::TextArea;
        }
        for (k, v) in attrs {
            match k.to_ascii_lowercase().as_str() {
                "type" if tag == "input" => {
                    cfg.input_type = InputType::from_html_attr(v);
                }
                "contenteditable" if v.is_empty() || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("plaintext-only") => {
                    cfg.input_type = InputType::ContentEditable;
                }
                "inputmode" => cfg.input_mode = InputMode::from_html_attr(v),
                "enterkeyhint" => cfg.enter_key_hint = EnterKeyHint::from_html_attr(v),
                "autocapitalize" => cfg.autocapitalize = Autocapitalize::from_html_attr(v),
                "autocorrect" => cfg.autocorrect = !v.eq_ignore_ascii_case("off"),
                "spellcheck" => cfg.spellcheck = !v.eq_ignore_ascii_case("false"),
                "readonly" => cfg.read_only = true,
                "disabled" => cfg.disabled = true,
                "maxlength" => {
                    if let Ok(n) = v.trim().parse::<usize>() {
                        cfg.max_length = Some(n);
                    }
                }
                "autocomplete" => {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        cfg.autocomplete = Some(trimmed.to_string());
                    }
                }
                "lang" => {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        cfg.locale_hint = Some(trimmed.to_string());
                    }
                }
                _ => {}
            }
        }
        if cfg.input_type.disables_suggestions_by_default() {
            cfg.autocorrect = false;
            cfg.spellcheck = false;
        }
        cfg
    }

    /// Computes the resolved [`ImeAction`] for the soft keyboard's action button.
    pub fn resolved_ime_action(&self) -> ImeAction {
        if self.enter_key_hint != EnterKeyHint::Unspecified {
            return self.enter_key_hint.to_ime_action();
        }
        if self.input_type.is_multiline() {
            return ImeAction::None;
        }
        match self.input_type {
            InputType::Search => ImeAction::Search,
            InputType::Url => ImeAction::Go,
            _ if self.has_next_field && !self.in_form => ImeAction::Next,
            _ if self.in_form => ImeAction::Go,
            _ => ImeAction::Done,
        }
    }

    /// Converts this configuration into Android `EditorInfo` bitmasks for Java/Kotlin.
    pub fn to_editor_info(&self, initial_sel_start_u16: usize, initial_sel_end_u16: usize) -> EditorInfo {
        // Android InputType constants
        const TYPE_CLASS_TEXT: u32 = 0x0000_0001;
        const TYPE_CLASS_NUMBER: u32 = 0x0000_0002;
        const TYPE_CLASS_PHONE: u32 = 0x0000_0003;
        const TYPE_CLASS_DATETIME: u32 = 0x0000_0004;

        const TYPE_TEXT_VARIATION_URI: u32 = 0x0000_0010;
        const TYPE_TEXT_VARIATION_EMAIL_ADDRESS: u32 = 0x0000_0020;
        const TYPE_TEXT_VARIATION_WEB_EDIT_TEXT: u32 = 0x0000_00A0;
        const TYPE_TEXT_VARIATION_WEB_PASSWORD: u32 = 0x0000_00E0;

        const TYPE_TEXT_FLAG_CAP_CHARACTERS: u32 = 0x0000_1000;
        const TYPE_TEXT_FLAG_CAP_WORDS: u32 = 0x0000_2000;
        const TYPE_TEXT_FLAG_CAP_SENTENCES: u32 = 0x0000_4000;
        const TYPE_TEXT_FLAG_AUTO_CORRECT: u32 = 0x0000_8000;
        const TYPE_TEXT_FLAG_MULTI_LINE: u32 = 0x0002_0000;
        const TYPE_TEXT_FLAG_NO_SUGGESTIONS: u32 = 0x0008_0000;

        const TYPE_NUMBER_FLAG_DECIMAL: u32 = 0x0000_2000;
        const TYPE_NUMBER_FLAG_SIGNED: u32 = 0x0000_1000;
        const TYPE_DATETIME_VARIATION_DATE: u32 = 0x0000_0010;
        const TYPE_DATETIME_VARIATION_TIME: u32 = 0x0000_0020;

        const IME_FLAG_NO_FULLSCREEN: u32 = 0x0200_0000;
        const IME_FLAG_NO_EXTRACT_UI: u32 = 0x1000_0000;
        const IME_FLAG_NO_PERSONALIZED_LEARNING: u32 = 0x0100_0000;

        let mut flags: u32 = match self.input_mode {
            InputMode::Numeric => TYPE_CLASS_NUMBER,
            InputMode::Decimal => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL | TYPE_NUMBER_FLAG_SIGNED,
            InputMode::Tel => TYPE_CLASS_PHONE,
            InputMode::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
            InputMode::Url => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI,
            InputMode::Search => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_WEB_EDIT_TEXT,
            InputMode::Text => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_WEB_EDIT_TEXT,
            InputMode::None => 0,
            InputMode::Default => match self.input_type {
                InputType::Number => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_SIGNED,
                InputType::Decimal => TYPE_CLASS_NUMBER | TYPE_NUMBER_FLAG_DECIMAL | TYPE_NUMBER_FLAG_SIGNED,
                InputType::Tel => TYPE_CLASS_PHONE,
                InputType::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS,
                InputType::Url => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI,
                InputType::Password => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_WEB_PASSWORD,
                InputType::Date | InputType::Month | InputType::Week => {
                    TYPE_CLASS_DATETIME | TYPE_DATETIME_VARIATION_DATE
                }
                InputType::Time => TYPE_CLASS_DATETIME | TYPE_DATETIME_VARIATION_TIME,
                InputType::DateTimeLocal => TYPE_CLASS_DATETIME,
                InputType::TextArea | InputType::ContentEditable => {
                    TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_WEB_EDIT_TEXT | TYPE_TEXT_FLAG_MULTI_LINE
                }
                InputType::Text | InputType::Search => {
                    TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_WEB_EDIT_TEXT
                }
            },
        };

        if (flags & 0x0F) == TYPE_CLASS_TEXT {
            match self.autocapitalize {
                Autocapitalize::Characters => flags |= TYPE_TEXT_FLAG_CAP_CHARACTERS,
                Autocapitalize::Words => flags |= TYPE_TEXT_FLAG_CAP_WORDS,
                Autocapitalize::Sentences => flags |= TYPE_TEXT_FLAG_CAP_SENTENCES,
                Autocapitalize::None => {}
                Autocapitalize::Default => {
                    if !self.input_type.disables_suggestions_by_default() {
                        flags |= TYPE_TEXT_FLAG_CAP_SENTENCES;
                    }
                }
            }
            if self.autocorrect && !self.input_type.is_password() {
                flags |= TYPE_TEXT_FLAG_AUTO_CORRECT;
            }
            if !self.spellcheck || self.input_type.disables_suggestions_by_default() {
                flags |= TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            }
        }

        let action = self.resolved_ime_action();
        let mut ime_options = (action.to_android_int() as u32) | IME_FLAG_NO_FULLSCREEN | IME_FLAG_NO_EXTRACT_UI;
        if self.input_type.is_password() {
            ime_options |= IME_FLAG_NO_PERSONALIZED_LEARNING;
        }

        EditorInfo {
            input_type_flags: flags,
            ime_options,
            action,
            initial_sel_start_utf16: initial_sel_start_u16,
            initial_sel_end_utf16: initial_sel_end_u16,
            suppress_soft_keyboard: self.input_mode.suppresses_virtual_keyboard() || self.read_only || self.disabled,
            locale_hint: self.locale_hint.clone(),
        }
    }
}

/// Android `android.view.inputmethod.EditorInfo` descriptor returned to the host View.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorInfo {
    pub input_type_flags: u32,
    pub ime_options: u32,
    pub action: ImeAction,
    pub initial_sel_start_utf16: usize,
    pub initial_sel_end_utf16: usize,
    pub suppress_soft_keyboard: bool,
    pub locale_hint: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. Selection, Composition State, Undo Stack & DOM Input/Composition Events
// ─────────────────────────────────────────────────────────────────────────────

/// Direction of a text selection range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionDirection {
    #[default]
    Forward,
    Backward,
    None,
}

/// UTF-8 byte selection range `[start, end)` inside an editable buffer.
///
/// Invariant: `start <= end`, and both offsets lie on Extended Grapheme Cluster
/// boundaries when managed by [`ImeController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SelectionRange {
    pub start: usize,
    pub end: usize,
    pub direction: SelectionDirection,
}

impl SelectionRange {
    /// Creates a collapsed caret selection at `offset`.
    #[inline]
    pub const fn collapsed(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
            direction: SelectionDirection::None,
        }
    }

    /// Creates a normalized selection range with `start <= end`.
    #[inline]
    pub const fn new(a: usize, b: usize) -> Self {
        if a <= b {
            Self {
                start: a,
                end: b,
                direction: if a == b {
                    SelectionDirection::None
                } else {
                    SelectionDirection::Forward
                },
            }
        } else {
            Self {
                start: b,
                end: a,
                direction: SelectionDirection::Backward,
            }
        }
    }

    /// Returns `true` if the selection is a collapsed caret (`start == end`).
    #[inline]
    pub const fn is_collapsed(self) -> bool {
        self.start == self.end
    }

    /// Returns the selected byte length.
    #[inline]
    pub const fn byte_len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Returns the active (focus) caret endpoint based on selection direction.
    #[inline]
    pub const fn focus(self) -> usize {
        match self.direction {
            SelectionDirection::Backward => self.start,
            SelectionDirection::Forward | SelectionDirection::None => self.end,
        }
    }
}

/// Visual underline style for an active IME composition span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompositionUnderlineStyle {
    #[default]
    Solid,
    Dotted,
    Thick,
    None,
}

/// Highlighting span within an active IME composition (e.g. converted vs raw clause).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionSpan {
    /// UTF-8 byte start relative to the composition start.
    pub rel_start: usize,
    /// UTF-8 byte end relative to the composition start.
    pub rel_end: usize,
    pub style: CompositionUnderlineStyle,
    pub background_rgba: Option<u32>,
}

/// Active IME composition state (`F-20`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CompositionState {
    /// No composition session is active.
    #[default]
    Idle,
    /// An IME composition is active over `[range_start, range_end)` in the buffer.
    Composing {
        range_start: usize,
        range_end: usize,
        text: String,
        spans: Vec<CompositionSpan>,
    },
}

impl CompositionState {
    /// Returns `true` if a composition session is currently active.
    #[inline]
    pub const fn is_composing(&self) -> bool {
        matches!(self, Self::Composing { .. })
    }

    /// Returns the active composing text slice, if any.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Composing { text, .. } => Some(text.as_str()),
        }
    }

    /// Returns the `(range_start, range_end)` byte span in the buffer, if composing.
    pub const fn range(&self) -> Option<(usize, usize)> {
        match self {
            Self::Idle => None,
            Self::Composing {
                range_start,
                range_end,
                ..
            } => Some((*range_start, *range_end)),
        }
    }
}

/// W3C Input Events Level 2 `InputEvent.inputType` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputEventType {
    InsertText,
    InsertReplacementText,
    InsertLineBreak,
    InsertParagraph,
    InsertFromPaste,
    InsertCompositionText,
    InsertFromComposition,
    DeleteContentBackward,
    DeleteContentForward,
    DeleteWordBackward,
    DeleteWordForward,
    DeleteByCut,
    DeleteByComposition,
    HistoryUndo,
    HistoryRedo,
}

impl InputEventType {
    /// Returns the exact W3C DOM `inputType` string.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::InsertText => "insertText",
            Self::InsertReplacementText => "insertReplacementText",
            Self::InsertLineBreak => "insertLineBreak",
            Self::InsertParagraph => "insertParagraph",
            Self::InsertFromPaste => "insertFromPaste",
            Self::InsertCompositionText => "insertCompositionText",
            Self::InsertFromComposition => "insertFromComposition",
            Self::DeleteContentBackward => "deleteContentBackward",
            Self::DeleteContentForward => "deleteContentForward",
            Self::DeleteWordBackward => "deleteWordBackward",
            Self::DeleteWordForward => "deleteWordForward",
            Self::DeleteByCut => "deleteByCut",
            Self::DeleteByComposition => "deleteByComposition",
            Self::HistoryUndo => "historyUndo",
            Self::HistoryRedo => "historyRedo",
        }
    }

    /// Whether `beforeinput` for this `inputType` is cancelable per W3C Input Events Level 2.
    pub const fn is_beforeinput_cancelable(self) -> bool {
        !matches!(self, Self::InsertCompositionText)
    }
}

impl fmt::Display for InputEventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_dom_str())
    }
}

/// Target static range affected by a `beforeinput` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetRange {
    pub start: usize,
    pub end: usize,
}

/// W3C DOM `beforeinput` event (`InputEvent` fired before DOM/buffer mutation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeforeInputEvent {
    pub element_id: u64,
    pub input_type: InputEventType,
    pub data: Option<String>,
    pub is_composing: bool,
    pub cancelable: bool,
    pub default_prevented: bool,
    pub target_range: TargetRange,
    pub sequence_id: u64,
}

/// Decision returned by a `beforeinput` handler / policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeforeInputDecision {
    Allow,
    PreventDefault,
}

/// W3C DOM `CompositionEvent` kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompositionEventType {
    CompositionStart,
    CompositionUpdate,
    CompositionEnd,
}

impl CompositionEventType {
    /// Returns the exact DOM event type name.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::CompositionStart => "compositionstart",
            Self::CompositionUpdate => "compositionupdate",
            Self::CompositionEnd => "compositionend",
        }
    }
}

/// W3C DOM `CompositionEvent` (`compositionstart`, `compositionupdate`, `compositionend`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionEvent {
    pub element_id: u64,
    pub kind: CompositionEventType,
    pub data: String,
    pub sequence_id: u64,
}

/// W3C DOM `input` event fired immediately after the buffer is mutated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub element_id: u64,
    pub input_type: InputEventType,
    pub data: Option<String>,
    pub is_composing: bool,
    pub value_after: String,
    pub selection_after: SelectionRange,
    pub sequence_id: u64,
}

/// DOM `selectionchange` notification emitted when caret or selection changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionChangeEvent {
    pub element_id: u64,
    pub selection: SelectionRange,
    pub selection_utf16: (usize, usize),
    pub sequence_id: u64,
}

/// Notification emitted when the user presses the IME action key (Search, Go, Send, Done, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorActionEvent {
    pub element_id: u64,
    pub action: ImeAction,
    pub submits_form: bool,
    pub sequence_id: u64,
}

/// Ordered DOM event emitted by [`ImeController`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomImeEvent {
    Composition(CompositionEvent),
    BeforeInput(BeforeInputEvent),
    Input(InputEvent),
    SelectionChange(SelectionChangeEvent),
    EditorAction(EditorActionEvent),
}

impl DomImeEvent {
    /// Returns the W3C DOM event name string.
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::Composition(e) => e.kind.as_dom_str(),
            Self::BeforeInput(_) => "beforeinput",
            Self::Input(_) => "input",
            Self::SelectionChange(_) => "selectionchange",
            Self::EditorAction(_) => "imeaction",
        }
    }

    /// Returns the monotonic sequence number of this event.
    pub const fn sequence_id(&self) -> u64 {
        match self {
            Self::Composition(e) => e.sequence_id,
            Self::BeforeInput(e) => e.sequence_id,
            Self::Input(e) => e.sequence_id,
            Self::SelectionChange(e) => e.sequence_id,
            Self::EditorAction(e) => e.sequence_id,
        }
    }
}

/// Snapshot returned to Android `InputConnection.getExtractedText()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedText {
    pub text: String,
    pub start_offset_utf16: usize,
    pub selection_start_utf16: usize,
    pub selection_end_utf16: usize,
    pub is_single_line: bool,
}

/// Cursor geometry reported to Android `InputMethodManager.updateCursorAnchorInfo()`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorAnchorInfo {
    pub selection_start_utf16: usize,
    pub selection_end_utf16: usize,
    pub composing_text_start_utf16: Option<usize>,
    pub composing_text: Option<String>,
    pub insertion_marker_x: f32,
    pub insertion_marker_top: f32,
    pub insertion_marker_baseline: f32,
    pub insertion_marker_bottom: f32,
}

/// One reversible buffer edit stored in the undo/redo stack.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EditSnapshot {
    text_before: String,
    selection_before: SelectionRange,
    text_after: String,
    selection_after: SelectionRange,
}

/// Bounded undo/redo history stack for an editable field.
#[derive(Debug, Clone)]
struct UndoStack {
    undo: VecDeque<EditSnapshot>,
    redo: Vec<EditSnapshot>,
    max_depth: usize,
}

impl UndoStack {
    fn new(max_depth: usize) -> Self {
        Self {
            undo: VecDeque::with_capacity(max_depth.min(64)),
            redo: Vec::new(),
            max_depth: max_depth.max(1),
        }
    }

    fn record(
        &mut self,
        text_before: String,
        selection_before: SelectionRange,
        text_after: String,
        selection_after: SelectionRange,
    ) {
        if text_before == text_after {
            return;
        }
        if self.undo.len() >= self.max_depth {
            self.undo.pop_front();
        }
        self.undo.push_back(EditSnapshot {
            text_before,
            selection_before,
            text_after,
            selection_after,
        });
        self.redo.clear();
    }

    fn pop_undo(&mut self) -> Option<EditSnapshot> {
        let snap = self.undo.pop_back()?;
        self.redo.push(snap.clone());
        Some(snap)
    }

    fn pop_redo(&mut self) -> Option<EditSnapshot> {
        let snap = self.redo.pop()?;
        if self.undo.len() >= self.max_depth {
            self.undo.pop_front();
        }
        self.undo.push_back(snap.clone());
        Some(snap)
    }

    fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

/// Telemetry counters for [`ImeController`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImeStats {
    pub compositions_started: u64,
    pub compositions_committed: u64,
    pub compositions_cancelled: u64,
    pub commits_direct: u64,
    pub deletions: u64,
    pub beforeinput_cancelled: u64,
    pub enter_keys_handled: u64,
    pub editor_actions: u64,
    pub events_emitted: u64,
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. ImeController — Full Android InputConnection Lifecycle (F-20)
// ─────────────────────────────────────────────────────────────────────────────

/// Declarative rule for intercepting and optionally cancelling `beforeinput` events
/// (mirrors JS `element.addEventListener("beforeinput", e => { ... e.preventDefault(); })`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeforeInputRule {
    /// Cancel every cancelable `beforeinput` event.
    CancelAll,
    /// Cancel `beforeinput` events matching a specific [`InputEventType`].
    CancelInputType(InputEventType),
    /// Cancel `beforeinput` events whose `data` contains any character from the blocked set.
    CancelContainingChars(String),
    /// Cancel `beforeinput` insertions that contain non-ASCII digits (e.g. numeric-only validation).
    DigitsOnly,
}

impl BeforeInputRule {
    fn evaluate(&self, ev: &BeforeInputEvent) -> BeforeInputDecision {
        if !ev.cancelable {
            return BeforeInputDecision::Allow;
        }
        match self {
            Self::CancelAll => BeforeInputDecision::PreventDefault,
            Self::CancelInputType(kind) => {
                if ev.input_type == *kind {
                    BeforeInputDecision::PreventDefault
                } else {
                    BeforeInputDecision::Allow
                }
            }
            Self::CancelContainingChars(blocked) => {
                if let Some(ref data) = ev.data {
                    if data.chars().any(|c| blocked.contains(c)) {
                        return BeforeInputDecision::PreventDefault;
                    }
                }
                BeforeInputDecision::Allow
            }
            Self::DigitsOnly => {
                if matches!(
                    ev.input_type,
                    InputEventType::InsertText
                        | InputEventType::InsertFromPaste
                        | InputEventType::InsertFromComposition
                ) {
                    if let Some(ref data) = ev.data {
                        if !data.chars().all(|c| c.is_ascii_digit()) {
                            return BeforeInputDecision::PreventDefault;
                        }
                    }
                }
                BeforeInputDecision::Allow
            }
        }
    }
}

/// Core Android IME & DOM Input Composition Controller (`F-20`).
///
/// Implements the Android `InputConnection` protocol on top of a grapheme-safe
/// UTF-8 text buffer, maintaining UTF-16 Android offsets, active composition
/// ranges, batch edit deferral, undo/redo history, and W3C-ordered DOM events
/// (`compositionstart` -> `beforeinput` -> `compositionupdate` -> `input` ->
/// `compositionend`).
#[derive(Debug)]
pub struct ImeController {
    focused: bool,
    config: ImeConfig,
    buffer: String,
    selection: SelectionRange,
    composition: CompositionState,
    events: Vec<DomImeEvent>,
    next_seq: u64,
    batch_depth: usize,
    pending_selection_change: bool,
    cancel_next_beforeinput: bool,
    beforeinput_rules: Vec<BeforeInputRule>,
    undo_stack: UndoStack,
    stats: ImeStats,
}

impl Default for ImeController {
    fn default() -> Self {
        Self::new()
    }
}

impl ImeController {
    /// Creates a new unfocused [`ImeController`] with an empty buffer.
    pub fn new() -> Self {
        Self {
            focused: false,
            config: ImeConfig::default(),
            buffer: String::new(),
            selection: SelectionRange::collapsed(0),
            composition: CompositionState::Idle,
            events: Vec::new(),
            next_seq: 1,
            batch_depth: 0,
            pending_selection_change: false,
            cancel_next_beforeinput: false,
            beforeinput_rules: Vec::new(),
            undo_stack: UndoStack::new(128),
            stats: ImeStats::default(),
        }
    }

    /// Focuses an editable element with the given [`ImeConfig`] and initial text value.
    /// Places the caret at the end of `initial_value`.
    pub fn focus(&mut self, config: ImeConfig, initial_value: &str) {
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        self.focused = true;
        self.config = config;
        self.buffer = initial_value.to_string();
        let end = self.buffer.len();
        self.selection = SelectionRange::collapsed(end);
        self.composition = CompositionState::Idle;
        self.batch_depth = 0;
        self.pending_selection_change = false;
        self.undo_stack.clear();
    }

    /// Blurs the currently focused element, finalizing any in-flight composition.
    pub fn blur(&mut self) {
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        self.focused = false;
        self.batch_depth = 0;
        self.pending_selection_change = false;
    }

    /// Returns `true` if an editable element is currently focused.
    #[inline]
    pub const fn is_focused(&self) -> bool {
        self.focused
    }

    /// Returns the active [`ImeConfig`].
    #[inline]
    pub fn config(&self) -> &ImeConfig {
        &self.config
    }

    /// Updates the active [`ImeConfig`] without clearing the buffer.
    pub fn set_config(&mut self, config: ImeConfig) {
        self.config = config;
    }

    /// Builds an Android [`EditorInfo`] descriptor for the focused element.
    pub fn editor_info(&self) -> EditorInfo {
        let (s, e) = self.selection_utf16();
        self.config.to_editor_info(s, e)
    }

    /// Returns the full text buffer.
    #[inline]
    pub fn text(&self) -> &str {
        &self.buffer
    }

    /// Returns a display-masked version of the buffer when `InputType::Password` is active.
    pub fn masked_text(&self) -> String {
        if self.config.input_type.is_password() {
            let count = grapheme_count(&self.buffer);
            "\u{2022}".repeat(count)
        } else {
            self.buffer.clone()
        }
    }

    /// Replaces the buffer programmatically (e.g. from JS `input.value = ...`),
    /// cancelling any active composition and clamping the selection.
    pub fn set_value(&mut self, value: &str) {
        self.composition = CompositionState::Idle;
        self.buffer = value.to_string();
        let end = self.buffer.len();
        self.selection = SelectionRange::collapsed(end);
        self.undo_stack.clear();
    }

    /// Returns the current UTF-8 byte selection range.
    #[inline]
    pub const fn selection(&self) -> SelectionRange {
        self.selection
    }

    /// Returns the current `(start, end)` selection offsets in UTF-16 code units.
    pub fn selection_utf16(&self) -> (usize, usize) {
        (
            byte_to_utf16_offset(&self.buffer, self.selection.start),
            byte_to_utf16_offset(&self.buffer, self.selection.end),
        )
    }

    /// Returns the active [`CompositionState`].
    #[inline]
    pub fn composition(&self) -> &CompositionState {
        &self.composition
    }

    /// Returns telemetry counters for this controller.
    #[inline]
    pub const fn stats(&self) -> ImeStats {
        self.stats
    }

    /// Causes the next cancelable `beforeinput` event to be prevented (`defaultPrevented = true`).
    pub fn set_cancel_next_beforeinput(&mut self, cancel: bool) {
        self.cancel_next_beforeinput = cancel;
    }

    /// Adds a persistent [`BeforeInputRule`] evaluated on every `beforeinput` event.
    pub fn add_beforeinput_rule(&mut self, rule: BeforeInputRule) {
        self.beforeinput_rules.push(rule);
    }

    /// Clears all persistent `beforeinput` cancellation rules.
    pub fn clear_beforeinput_rules(&mut self) {
        self.beforeinput_rules.clear();
        self.cancel_next_beforeinput = false;
    }

    /// Drains all emitted [`DomImeEvent`]s in exact chronological order.
    pub fn drain_events(&mut self) -> Vec<DomImeEvent> {
        std::mem::take(&mut self.events)
    }

    /// Peeks at all buffered [`DomImeEvent`]s without draining them.
    pub fn peek_events(&self) -> &[DomImeEvent] {
        &self.events
    }

    /// Clears all buffered events.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    /// Returns `true` if an undo step is available.
    pub fn can_undo(&self) -> bool {
        self.undo_stack.can_undo()
    }

    /// Returns `true` if a redo step is available.
    pub fn can_redo(&self) -> bool {
        self.undo_stack.can_redo()
    }

    /// Begins a nested Android `InputConnection.beginBatchEdit()` transaction.
    pub fn begin_batch_edit(&mut self) {
        self.batch_depth += 1;
    }

    /// Ends a nested Android `InputConnection.endBatchEdit()` transaction.
    /// Emits any deferred `selectionchange` event when the outermost batch exits.
    pub fn end_batch_edit(&mut self) -> bool {
        if self.batch_depth > 0 {
            self.batch_depth -= 1;
        }
        if self.batch_depth == 0 && self.pending_selection_change {
            self.pending_selection_change = false;
            self.emit_selection_change_now();
        }
        self.batch_depth > 0
    }

    /// Android `InputConnection.setComposingText(text, newCursorPosition)`.
    ///
    /// Starts a composition session if idle (emitting `compositionstart`),
    /// emits `beforeinput` (`insertCompositionText`) -> `compositionupdate` -> `input`,
    /// replaces the active composing range (or current selection), and updates the caret.
    pub fn set_composing_text(&mut self, text: &str, new_cursor_position: i32) -> bool {
        self.set_composing_text_with_spans(text, new_cursor_position, Vec::new())
    }

    /// Extended `set_composing_text` carrying Android `Spannable` underline spans.
    pub fn set_composing_text_with_spans(
        &mut self,
        text: &str,
        new_cursor_position: i32,
        spans: Vec<CompositionSpan>,
    ) -> bool {
        if !self.is_editable() {
            return false;
        }

        // Determine replacement range: active composition range or current selection.
        let (replace_start, replace_end, was_composing) = match &self.composition {
            CompositionState::Composing {
                range_start,
                range_end,
                ..
            } => (*range_start, *range_end, true),
            CompositionState::Idle => (self.selection.start, self.selection.end, false),
        };

        let clamped_text = self.clamp_to_max_length(replace_start, replace_end, text);

        // If starting a new composition, emit `compositionstart` first (with any selected text).
        if !was_composing {
            let initial_data = if replace_start < replace_end {
                self.buffer[replace_start..replace_end].to_string()
            } else {
                String::new()
            };
            self.emit_composition(CompositionEventType::CompositionStart, initial_data);
            self.stats.compositions_started += 1;
        }

        // Emit `beforeinput` (`insertCompositionText`, non-cancelable per W3C spec).
        let _ = self.emit_before_input(
            InputEventType::InsertCompositionText,
            Some(clamped_text.clone()),
            true,
            TargetRange {
                start: replace_start,
                end: replace_end,
            },
        );

        // Emit `compositionupdate` before updating the buffer and firing `input`.
        self.emit_composition(
            CompositionEventType::CompositionUpdate,
            clamped_text.clone(),
        );

        // Apply replacement to buffer.
        self.buffer
            .replace_range(replace_start..replace_end, &clamped_text);
        let new_end = replace_start + clamped_text.len();

        // Update composition state.
        if clamped_text.is_empty() {
            self.composition = CompositionState::Idle;
        } else {
            let resolved_spans = if spans.is_empty() {
                vec![CompositionSpan {
                    rel_start: 0,
                    rel_end: clamped_text.len(),
                    style: CompositionUnderlineStyle::Solid,
                    background_rgba: None,
                }]
            } else {
                spans
            };
            self.composition = CompositionState::Composing {
                range_start: replace_start,
                range_end: new_end,
                text: clamped_text.clone(),
                spans: resolved_spans,
            };
        }

        // Compute new cursor position per Android InputConnection contract.
        let new_caret = self.resolve_android_cursor_pos(replace_start, new_end, new_cursor_position);
        self.selection = SelectionRange::collapsed(new_caret);

        // Emit `input` event.
        self.emit_input(
            InputEventType::InsertCompositionText,
            Some(clamped_text.clone()),
            true,
        );

        // If composing text became empty, end the composition session cleanly.
        if clamped_text.is_empty() {
            self.emit_composition(CompositionEventType::CompositionEnd, String::new());
            self.stats.compositions_cancelled += 1;
        }

        self.notify_selection_change();
        true
    }

    /// Android `InputConnection.setComposingRegion(start, end)` using UTF-16 offsets.
    pub fn set_composing_region(&mut self, start_utf16: usize, end_utf16: usize) -> bool {
        if !self.is_editable() {
            return false;
        }
        let (lo_u16, hi_u16) = if start_utf16 <= end_utf16 {
            (start_utf16, end_utf16)
        } else {
            (end_utf16, start_utf16)
        };
        let raw_start = utf16_offset_to_byte(&self.buffer, lo_u16);
        let raw_end = utf16_offset_to_byte(&self.buffer, hi_u16);
        let start = snap_to_grapheme_boundary_left(&self.buffer, raw_start);
        let end = snap_to_grapheme_boundary_right(&self.buffer, raw_end);

        if start == end {
            if self.composition.is_composing() {
                return self.finish_composing_text();
            }
            return true;
        }

        let region_text = self.buffer[start..end].to_string();
        if !self.composition.is_composing() {
            self.emit_composition(CompositionEventType::CompositionStart, region_text.clone());
            self.stats.compositions_started += 1;
        }
        self.composition = CompositionState::Composing {
            range_start: start,
            range_end: end,
            text: region_text.clone(),
            spans: vec![CompositionSpan {
                rel_start: 0,
                rel_end: end - start,
                style: CompositionUnderlineStyle::Solid,
                background_rgba: None,
            }],
        };
        self.emit_composition(CompositionEventType::CompositionUpdate, region_text);
        true
    }

    /// Android `InputConnection.commitText(text, newCursorPosition)`.
    ///
    /// - If a composition is active: replaces the composing range with `text`,
    ///   emits `beforeinput` (`insertFromComposition`) -> `compositionupdate` (if
    ///   changed) -> `input` -> `compositionend`, and records an undo entry.
    /// - If idle: emits cancelable `beforeinput` (`insertText`); if not prevented,
    ///   replaces the current selection, emits `input`, and records an undo entry.
    pub fn commit_text(&mut self, text: &str, new_cursor_position: i32) -> bool {
        if !self.is_editable() {
            return false;
        }

        let text_before = self.buffer.clone();
        let sel_before = self.selection;

        if let CompositionState::Composing {
            range_start,
            range_end,
            text: old_comp,
            ..
        } = self.composition.clone()
        {
            let clamped = self.clamp_to_max_length(range_start, range_end, text);

            let decision = self.emit_before_input(
                InputEventType::InsertFromComposition,
                Some(clamped.clone()),
                true,
                TargetRange {
                    start: range_start,
                    end: range_end,
                },
            );
            if decision == BeforeInputDecision::PreventDefault {
                // Cancel commit: remove composing text and end composition.
                self.buffer.replace_range(range_start..range_end, "");
                self.composition = CompositionState::Idle;
                self.selection = SelectionRange::collapsed(range_start);
                self.emit_composition(CompositionEventType::CompositionEnd, String::new());
                self.stats.compositions_cancelled += 1;
                self.notify_selection_change();
                return false;
            }

            if clamped != old_comp {
                self.emit_composition(CompositionEventType::CompositionUpdate, clamped.clone());
            }

            self.buffer.replace_range(range_start..range_end, &clamped);
            let new_end = range_start + clamped.len();
            self.composition = CompositionState::Idle;

            let new_caret = self.resolve_android_cursor_pos(range_start, new_end, new_cursor_position);
            self.selection = SelectionRange::collapsed(new_caret);

            self.emit_input(
                InputEventType::InsertFromComposition,
                Some(clamped.clone()),
                false,
            );
            self.emit_composition(CompositionEventType::CompositionEnd, clamped);
            self.stats.compositions_committed += 1;

            self.undo_stack.record(
                text_before,
                sel_before,
                self.buffer.clone(),
                self.selection,
            );
            self.notify_selection_change();
            true
        } else {
            let replace_start = self.selection.start;
            let replace_end = self.selection.end;
            let clamped = self.clamp_to_max_length(replace_start, replace_end, text);

            let decision = self.emit_before_input(
                InputEventType::InsertText,
                Some(clamped.clone()),
                false,
                TargetRange {
                    start: replace_start,
                    end: replace_end,
                },
            );
            if decision == BeforeInputDecision::PreventDefault {
                return false;
            }

            self.buffer
                .replace_range(replace_start..replace_end, &clamped);
            let new_end = replace_start + clamped.len();
            let new_caret = self.resolve_android_cursor_pos(replace_start, new_end, new_cursor_position);
            self.selection = SelectionRange::collapsed(new_caret);

            self.emit_input(InputEventType::InsertText, Some(clamped), false);
            self.stats.commits_direct += 1;

            self.undo_stack.record(
                text_before,
                sel_before,
                self.buffer.clone(),
                self.selection,
            );
            self.notify_selection_change();
            true
        }
    }

    /// Android `InputConnection.finishComposingText()`.
    ///
    /// Commits the current composing text in place without altering buffer content,
    /// transitioning from `Composing` to `Idle` and emitting `compositionend`.
    pub fn finish_composing_text(&mut self) -> bool {
        let comp = std::mem::replace(&mut self.composition, CompositionState::Idle);
        match comp {
            CompositionState::Idle => false,
            CompositionState::Composing { text, .. } => {
                self.emit_composition(CompositionEventType::CompositionEnd, text);
                self.stats.compositions_committed += 1;
                true
            }
        }
    }

    /// Cancels any active composition, removing its uncommitted text from the buffer
    /// and emitting `compositionend` with empty data.
    pub fn cancel_composing_text(&mut self) -> bool {
        let comp = std::mem::replace(&mut self.composition, CompositionState::Idle);
        match comp {
            CompositionState::Idle => false,
            CompositionState::Composing {
                range_start,
                range_end,
                ..
            } => {
                self.buffer.replace_range(range_start..range_end, "");
                self.selection = SelectionRange::collapsed(range_start);
                self.emit_input(InputEventType::DeleteByComposition, None, false);
                self.emit_composition(CompositionEventType::CompositionEnd, String::new());
                self.stats.compositions_cancelled += 1;
                self.notify_selection_change();
                true
            }
        }
    }

    /// Sets the selection using UTF-8 byte offsets, snapping both endpoints to
    /// Extended Grapheme Cluster boundaries so the caret never splits a conjunct
    /// or emoji cluster.
    pub fn set_selection(&mut self, start: usize, end: usize) -> bool {
        let s = snap_to_grapheme_boundary_left(&self.buffer, start.min(self.buffer.len()));
        let e = snap_to_grapheme_boundary_right(&self.buffer, end.min(self.buffer.len()));
        let next = if start <= end {
            SelectionRange::new(s, e.max(s))
        } else {
            SelectionRange {
                start: e.min(s),
                end: s.max(e),
                direction: if s == e {
                    SelectionDirection::None
                } else {
                    SelectionDirection::Backward
                },
            }
        };
        if next != self.selection {
            self.selection = next;
            self.notify_selection_change();
        }
        true
    }

    /// Android `InputConnection.setSelection(start, end)` using UTF-16 code unit offsets.
    pub fn set_selection_utf16(&mut self, start_utf16: usize, end_utf16: usize) -> bool {
        let s_byte = utf16_offset_to_byte(&self.buffer, start_utf16);
        let e_byte = utf16_offset_to_byte(&self.buffer, end_utf16);
        self.set_selection(s_byte, e_byte)
    }

    /// Android `InputConnection.deleteSurroundingText(beforeLength, afterLength)`
    /// (lengths measured in UTF-16 code units, expanded outward to Extended Grapheme
    /// Cluster boundaries so Devanagari conjuncts, ZWJ emoji, flags, and skin-tone
    /// modifiers are NEVER split).
    pub fn delete_surrounding_text(&mut self, before_length_utf16: usize, after_length_utf16: usize) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }

        // If a non-collapsed selection exists and caller requested a single backward
        // delete (before > 0, after == 0), delete the selection first like standard editors.
        if !self.selection.is_collapsed() && before_length_utf16 > 0 && after_length_utf16 == 0 {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteContentBackward,
            );
        }

        let sel_start_u16 = byte_to_utf16_offset(&self.buffer, self.selection.start);
        let sel_end_u16 = byte_to_utf16_offset(&self.buffer, self.selection.end);
        let total_u16 = utf16_len(&self.buffer);

        let target_before_u16 = sel_start_u16.saturating_sub(before_length_utf16);
        let target_after_u16 = (sel_end_u16 + after_length_utf16).min(total_u16);

        let raw_before_byte = utf16_offset_to_byte(&self.buffer, target_before_u16);
        let raw_after_byte = utf16_offset_to_byte(&self.buffer, target_after_u16);

        // Snap outward to whole grapheme cluster boundaries so we never leave a
        // dangling virama, matra, ZWJ, or half-flag behind!
        let del_before_start = if before_length_utf16 > 0 {
            let snapped = snap_to_grapheme_boundary_left(&self.buffer, raw_before_byte);
            if snapped == self.selection.start && self.selection.start > 0 {
                prev_grapheme_boundary(&self.buffer, self.selection.start)
            } else {
                snapped
            }
        } else {
            self.selection.start
        };

        let del_after_end = if after_length_utf16 > 0 {
            let snapped = snap_to_grapheme_boundary_right(&self.buffer, raw_after_byte);
            if snapped == self.selection.end && self.selection.end < self.buffer.len() {
                next_grapheme_boundary(&self.buffer, self.selection.end)
            } else {
                snapped
            }
        } else {
            self.selection.end
        };

        if del_before_start == self.selection.start && del_after_end == self.selection.end {
            return false;
        }

        let text_before = self.buffer.clone();
        let sel_before = self.selection;

        let input_type = if del_before_start < self.selection.start {
            InputEventType::DeleteContentBackward
        } else {
            InputEventType::DeleteContentForward
        };

        let decision = self.emit_before_input(
            input_type,
            None,
            false,
            TargetRange {
                start: del_before_start,
                end: del_after_end,
            },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }

        // Delete the after-range first so before-range indices remain valid.
        if del_after_end > self.selection.end {
            self.buffer.replace_range(self.selection.end..del_after_end, "");
        }
        let removed_before = self.selection.start - del_before_start;
        if removed_before > 0 {
            self.buffer
                .replace_range(del_before_start..self.selection.start, "");
        }

        self.selection = SelectionRange::new(
            self.selection.start - removed_before,
            self.selection.end - removed_before,
        );

        self.emit_input(input_type, None, false);
        self.stats.deletions += 1;
        self.undo_stack.record(
            text_before,
            sel_before,
            self.buffer.clone(),
            self.selection,
        );
        self.notify_selection_change();
        true
    }

    /// Android `InputConnection.deleteSurroundingTextInCodePoints(beforeLength, afterLength)`
    /// (API 24+ — counts Unicode code points and expands outward to grapheme cluster
    /// boundaries so conjuncts and ZWJ emoji are never corrupted).
    pub fn delete_surrounding_text_in_code_points(
        &mut self,
        before_code_points: usize,
        after_code_points: usize,
    ) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        if !self.selection.is_collapsed() && before_code_points > 0 && after_code_points == 0 {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteContentBackward,
            );
        }

        let sel_start_cp = byte_to_code_point_offset(&self.buffer, self.selection.start);
        let sel_end_cp = byte_to_code_point_offset(&self.buffer, self.selection.end);
        let total_cp = self.buffer.chars().count();

        let target_before_cp = sel_start_cp.saturating_sub(before_code_points);
        let target_after_cp = (sel_end_cp + after_code_points).min(total_cp);

        let raw_before_byte = code_point_offset_to_byte(&self.buffer, target_before_cp);
        let raw_after_byte = code_point_offset_to_byte(&self.buffer, target_after_cp);

        let del_before_start = if before_code_points > 0 {
            let snapped = snap_to_grapheme_boundary_left(&self.buffer, raw_before_byte);
            if snapped == self.selection.start && self.selection.start > 0 {
                prev_grapheme_boundary(&self.buffer, self.selection.start)
            } else {
                snapped
            }
        } else {
            self.selection.start
        };

        let del_after_end = if after_code_points > 0 {
            let snapped = snap_to_grapheme_boundary_right(&self.buffer, raw_after_byte);
            if snapped == self.selection.end && self.selection.end < self.buffer.len() {
                next_grapheme_boundary(&self.buffer, self.selection.end)
            } else {
                snapped
            }
        } else {
            self.selection.end
        };

        if del_before_start == self.selection.start && del_after_end == self.selection.end {
            return false;
        }

        let text_before = self.buffer.clone();
        let sel_before = self.selection;
        let input_type = if del_before_start < self.selection.start {
            InputEventType::DeleteContentBackward
        } else {
            InputEventType::DeleteContentForward
        };

        let decision = self.emit_before_input(
            input_type,
            None,
            false,
            TargetRange {
                start: del_before_start,
                end: del_after_end,
            },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }

        if del_after_end > self.selection.end {
            self.buffer.replace_range(self.selection.end..del_after_end, "");
        }
        let removed_before = self.selection.start - del_before_start;
        if removed_before > 0 {
            self.buffer
                .replace_range(del_before_start..self.selection.start, "");
        }

        self.selection = SelectionRange::new(
            self.selection.start - removed_before,
            self.selection.end - removed_before,
        );

        self.emit_input(input_type, None, false);
        self.stats.deletions += 1;
        self.undo_stack.record(
            text_before,
            sel_before,
            self.buffer.clone(),
            self.selection,
        );
        self.notify_selection_change();
        true
    }

    /// Deletes exactly one Extended Grapheme Cluster before the caret (or the active selection).
    pub fn delete_backward_grapheme(&mut self) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        if !self.selection.is_collapsed() {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteContentBackward,
            );
        }
        if self.selection.start == 0 {
            return false;
        }
        let prev = prev_grapheme_boundary(&self.buffer, self.selection.start);
        self.delete_byte_range(prev, self.selection.start, InputEventType::DeleteContentBackward)
    }

    /// Deletes exactly one Extended Grapheme Cluster after the caret (or the active selection).
    pub fn delete_forward_grapheme(&mut self) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        if !self.selection.is_collapsed() {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteContentForward,
            );
        }
        if self.selection.end >= self.buffer.len() {
            return false;
        }
        let next = next_grapheme_boundary(&self.buffer, self.selection.end);
        self.delete_byte_range(self.selection.end, next, InputEventType::DeleteContentForward)
    }

    /// Deletes the previous word (Ctrl+Backspace / Alt+Backspace).
    pub fn delete_word_backward(&mut self) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        if !self.selection.is_collapsed() {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteWordBackward,
            );
        }
        let start = prev_word_boundary(&self.buffer, self.selection.start);
        if start == self.selection.start {
            return false;
        }
        self.delete_byte_range(start, self.selection.start, InputEventType::DeleteWordBackward)
    }

    /// Deletes the next word (Ctrl+Delete).
    pub fn delete_word_forward(&mut self) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        if !self.selection.is_collapsed() {
            return self.delete_byte_range(
                self.selection.start,
                self.selection.end,
                InputEventType::DeleteWordForward,
            );
        }
        let end = next_word_boundary(&self.buffer, self.selection.end);
        if end == self.selection.end {
            return false;
        }
        self.delete_byte_range(self.selection.end, end, InputEventType::DeleteWordForward)
    }

    /// Handles the Enter / Return key (`KEYCODE_ENTER` / `KEYCODE_NUMPAD_ENTER`).
    ///
    /// - Finalizes any active composition first.
    /// - For multiline inputs (`<textarea>`, `contenteditable`): inserts `\n` with
    ///   cancelable `beforeinput` (`insertLineBreak`) -> `input`.
    /// - For single-line inputs: resolves and dispatches the [`ImeAction`]
    ///   (e.g. `Search`, `Go`, `Done`, `Next`), returning the triggered action.
    pub fn send_enter_key(&mut self) -> Option<ImeAction> {
        if !self.is_editable() {
            return None;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        self.stats.enter_keys_handled += 1;

        if self.config.input_type.is_multiline() {
            let text_before = self.buffer.clone();
            let sel_before = self.selection;
            let replace_start = self.selection.start;
            let replace_end = self.selection.end;

            let clamped = self.clamp_to_max_length(replace_start, replace_end, "\n");
            let decision = self.emit_before_input(
                InputEventType::InsertLineBreak,
                None,
                false,
                TargetRange {
                    start: replace_start,
                    end: replace_end,
                },
            );
            if decision == BeforeInputDecision::PreventDefault {
                return None;
            }
            self.buffer.replace_range(replace_start..replace_end, &clamped);
            let new_pos = replace_start + clamped.len();
            self.selection = SelectionRange::collapsed(new_pos);
            self.emit_input(InputEventType::InsertLineBreak, None, false);
            self.undo_stack.record(
                text_before,
                sel_before,
                self.buffer.clone(),
                self.selection,
            );
            self.notify_selection_change();
            None
        } else {
            let action = self.config.resolved_ime_action();
            self.perform_editor_action(action);
            Some(action)
        }
    }

    /// Android `InputConnection.performEditorAction(editorAction)`.
    pub fn perform_editor_action(&mut self, action: ImeAction) {
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let seq = self.next_sequence();
        self.events.push(DomImeEvent::EditorAction(EditorActionEvent {
            element_id: self.config.element_id,
            action,
            submits_form: action.triggers_form_submit() && self.config.in_form,
            sequence_id: seq,
        }));
        self.stats.editor_actions += 1;
        self.stats.events_emitted += 1;
    }

    /// Android `InputConnection.commitCompletion(text)`.
    pub fn commit_completion(&mut self, completion_text: &str) -> bool {
        self.commit_text(completion_text, 1)
    }

    /// Android `InputConnection.commitCorrection(CorrectionInfo)` — replaces `old_text`
    /// at `offset_utf16` with `new_text` using `insertReplacementText`.
    pub fn commit_correction(&mut self, offset_utf16: usize, old_text: &str, new_text: &str) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let start = utf16_offset_to_byte(&self.buffer, offset_utf16);
        let end = (start + old_text.len()).min(self.buffer.len());
        if !self.buffer.is_char_boundary(start)
            || !self.buffer.is_char_boundary(end)
            || &self.buffer[start..end] != old_text
        {
            return false;
        }
        let text_before = self.buffer.clone();
        let sel_before = self.selection;
        let clamped = self.clamp_to_max_length(start, end, new_text);
        let decision = self.emit_before_input(
            InputEventType::InsertReplacementText,
            Some(clamped.clone()),
            false,
            TargetRange { start, end },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }
        self.buffer.replace_range(start..end, &clamped);
        let new_end = start + clamped.len();
        self.selection = SelectionRange::collapsed(new_end);
        self.emit_input(InputEventType::InsertReplacementText, Some(clamped), false);
        self.undo_stack.record(
            text_before,
            sel_before,
            self.buffer.clone(),
            self.selection,
        );
        self.notify_selection_change();
        true
    }

    /// Android `InputConnection.getTextBeforeCursor(n, flags)` (in UTF-16 code units).
    pub fn get_text_before_cursor(&self, n_utf16: usize) -> &str {
        if n_utf16 == 0 || self.selection.start == 0 {
            return "";
        }
        let cur_u16 = byte_to_utf16_offset(&self.buffer, self.selection.start);
        let start_u16 = cur_u16.saturating_sub(n_utf16);
        let start_byte = utf16_offset_to_byte(&self.buffer, start_u16);
        &self.buffer[start_byte..self.selection.start]
    }

    /// Android `InputConnection.getTextAfterCursor(n, flags)` (in UTF-16 code units).
    pub fn get_text_after_cursor(&self, n_utf16: usize) -> &str {
        if n_utf16 == 0 || self.selection.end >= self.buffer.len() {
            return "";
        }
        let cur_u16 = byte_to_utf16_offset(&self.buffer, self.selection.end);
        let end_u16 = cur_u16.saturating_add(n_utf16);
        let end_byte = utf16_offset_to_byte(&self.buffer, end_u16);
        &self.buffer[self.selection.end..end_byte]
    }

    /// Android `InputConnection.getSelectedText(flags)`.
    pub fn get_selected_text(&self) -> Option<&str> {
        if self.selection.is_collapsed() {
            None
        } else {
            Some(&self.buffer[self.selection.start..self.selection.end])
        }
    }

    /// Android `InputConnection.getExtractedText()`.
    pub fn get_extracted_text(&self) -> ExtractedText {
        let (sel_start_u16, sel_end_u16) = self.selection_utf16();
        ExtractedText {
            text: self.buffer.clone(),
            start_offset_utf16: 0,
            selection_start_utf16: sel_start_u16,
            selection_end_utf16: sel_end_u16,
            is_single_line: !self.config.input_type.is_multiline(),
        }
    }

    /// Builds a [`CursorAnchorInfo`] snapshot for Android's `InputMethodManager`.
    pub fn request_cursor_updates(
        &self,
        caret_x: f32,
        caret_top: f32,
        caret_baseline: f32,
        caret_bottom: f32,
    ) -> CursorAnchorInfo {
        let (sel_start_u16, sel_end_u16) = self.selection_utf16();
        let (comp_start_u16, comp_text) = match &self.composition {
            CompositionState::Idle => (None, None),
            CompositionState::Composing {
                range_start, text, ..
            } => (
                Some(byte_to_utf16_offset(&self.buffer, *range_start)),
                Some(text.clone()),
            ),
        };
        CursorAnchorInfo {
            selection_start_utf16: sel_start_u16,
            selection_end_utf16: sel_end_u16,
            composing_text_start_utf16: comp_start_u16,
            composing_text: comp_text,
            insertion_marker_x: caret_x,
            insertion_marker_top: caret_top,
            insertion_marker_baseline: caret_baseline,
            insertion_marker_bottom: caret_bottom,
        }
    }

    /// Selects the entire buffer.
    pub fn select_all(&mut self) {
        let end = self.buffer.len();
        self.set_selection(0, end);
    }

    /// Selects the word surrounding `byte_offset` (e.g. on double-tap).
    pub fn select_word_at(&mut self, byte_offset: usize) {
        let (s, e) = word_range_at(&self.buffer, byte_offset);
        self.set_selection(s, e);
    }

    /// Returns the currently selected text without mutating the buffer.
    pub fn copy_selection(&self) -> Option<String> {
        self.get_selected_text().map(str::to_string)
    }

    /// Cuts the currently selected text, emitting `beforeinput`/`input` (`deleteByCut`).
    pub fn cut_selection(&mut self) -> Option<String> {
        if !self.is_editable() || self.selection.is_collapsed() {
            return None;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let selected = self.buffer[self.selection.start..self.selection.end].to_string();
        if self.delete_byte_range(
            self.selection.start,
            self.selection.end,
            InputEventType::DeleteByCut,
        ) {
            Some(selected)
        } else {
            None
        }
    }

    /// Pastes clipboard text into the buffer, emitting `beforeinput`/`input` (`insertFromPaste`).
    pub fn paste_text(&mut self, clipboard_text: &str) -> bool {
        if !self.is_editable() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let sanitized = if self.config.input_type.is_multiline() {
            clipboard_text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            clipboard_text.replace(['\r', '\n'], " ")
        };
        let text_before = self.buffer.clone();
        let sel_before = self.selection;
        let start = self.selection.start;
        let end = self.selection.end;
        let clamped = self.clamp_to_max_length(start, end, &sanitized);

        let decision = self.emit_before_input(
            InputEventType::InsertFromPaste,
            Some(clamped.clone()),
            false,
            TargetRange { start, end },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }
        self.buffer.replace_range(start..end, &clamped);
        let new_caret = start + clamped.len();
        self.selection = SelectionRange::collapsed(new_caret);
        self.emit_input(InputEventType::InsertFromPaste, Some(clamped), false);
        self.undo_stack.record(
            text_before,
            sel_before,
            self.buffer.clone(),
            self.selection,
        );
        self.notify_selection_change();
        true
    }

    /// Undoes the most recent committed edit, emitting `beforeinput`/`input` (`historyUndo`).
    pub fn undo(&mut self) -> bool {
        if !self.is_editable() || !self.undo_stack.can_undo() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let decision = self.emit_before_input(
            InputEventType::HistoryUndo,
            None,
            false,
            TargetRange {
                start: 0,
                end: self.buffer.len(),
            },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }
        if let Some(snap) = self.undo_stack.pop_undo() {
            self.buffer = snap.text_before;
            self.selection = snap.selection_before;
            self.emit_input(InputEventType::HistoryUndo, None, false);
            self.notify_selection_change();
            true
        } else {
            false
        }
    }

    /// Redoes the most recently undone edit, emitting `beforeinput`/`input` (`historyRedo`).
    pub fn redo(&mut self) -> bool {
        if !self.is_editable() || !self.undo_stack.can_redo() {
            return false;
        }
        if self.composition.is_composing() {
            self.finish_composing_text();
        }
        let decision = self.emit_before_input(
            InputEventType::HistoryRedo,
            None,
            false,
            TargetRange {
                start: 0,
                end: self.buffer.len(),
            },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }
        if let Some(snap) = self.undo_stack.pop_redo() {
            self.buffer = snap.text_after;
            self.selection = snap.selection_after;
            self.emit_input(InputEventType::HistoryRedo, None, false);
            self.notify_selection_change();
            true
        } else {
            false
        }
    }

    /// Moves the caret one Extended Grapheme Cluster to the left (optionally extending selection).
    pub fn move_caret_left(&mut self, extend_selection: bool) {
        if extend_selection {
            let focus = self.selection.focus();
            let next_focus = prev_grapheme_boundary(&self.buffer, focus);
            let anchor = match self.selection.direction {
                SelectionDirection::Backward => self.selection.end,
                SelectionDirection::Forward | SelectionDirection::None => self.selection.start,
            };
            self.set_selection(anchor, next_focus);
        } else if !self.selection.is_collapsed() {
            self.set_selection(self.selection.start, self.selection.start);
        } else {
            let pos = prev_grapheme_boundary(&self.buffer, self.selection.start);
            self.set_selection(pos, pos);
        }
    }

    /// Moves the caret one Extended Grapheme Cluster to the right (optionally extending selection).
    pub fn move_caret_right(&mut self, extend_selection: bool) {
        if extend_selection {
            let focus = self.selection.focus();
            let next_focus = next_grapheme_boundary(&self.buffer, focus);
            let anchor = match self.selection.direction {
                SelectionDirection::Backward => self.selection.end,
                SelectionDirection::Forward | SelectionDirection::None => self.selection.start,
            };
            self.set_selection(anchor, next_focus);
        } else if !self.selection.is_collapsed() {
            self.set_selection(self.selection.end, self.selection.end);
        } else {
            let pos = next_grapheme_boundary(&self.buffer, self.selection.end);
            self.set_selection(pos, pos);
        }
    }

    // ── Internal helpers ─────────────────────────────────────────────────────

    #[inline]
    fn is_editable(&self) -> bool {
        !self.config.read_only && !self.config.disabled
    }

    fn next_sequence(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        s
    }

    fn delete_byte_range(&mut self, start: usize, end: usize, input_type: InputEventType) -> bool {
        if start >= end || end > self.buffer.len() {
            return false;
        }
        let text_before = self.buffer.clone();
        let sel_before = self.selection;

        let decision = self.emit_before_input(
            input_type,
            None,
            false,
            TargetRange { start, end },
        );
        if decision == BeforeInputDecision::PreventDefault {
            return false;
        }

        self.buffer.replace_range(start..end, "");
        self.selection = SelectionRange::collapsed(start);
        self.emit_input(input_type, None, false);
        self.stats.deletions += 1;
        self.undo_stack.record(
            text_before,
            sel_before,
            self.buffer.clone(),
            self.selection,
        );
        self.notify_selection_change();
        true
    }

    /// Enforces HTML `maxlength` (in UTF-16 code units) while never splitting a grapheme cluster.
    fn clamp_to_max_length(&self, replace_start: usize, replace_end: usize, insertion: &str) -> String {
        let Some(max_u16) = self.config.max_length else {
            return insertion.to_string();
        };
        let existing_u16 = utf16_len(&self.buffer);
        let replaced_u16 = utf16_len(&self.buffer[replace_start..replace_end]);
        let base_u16 = existing_u16.saturating_sub(replaced_u16);
        let budget_u16 = max_u16.saturating_sub(base_u16);
        if utf16_len(insertion) <= budget_u16 {
            return insertion.to_string();
        }
        let mut out = String::new();
        let mut used = 0usize;
        for cluster in GraphemeIter::new(insertion) {
            let cl_u16 = utf16_len(cluster.text);
            if used + cl_u16 > budget_u16 {
                break;
            }
            out.push_str(cluster.text);
            used += cl_u16;
        }
        out
    }

    /// Resolves Android's `newCursorPosition` relative to the replaced span and snaps
    /// to an Extended Grapheme Cluster boundary.
    fn resolve_android_cursor_pos(
        &self,
        span_start: usize,
        span_end: usize,
        new_cursor_position: i32,
    ) -> usize {
        if new_cursor_position > 0 {
            let extra_u16 = (new_cursor_position - 1) as usize;
            if extra_u16 == 0 {
                return snap_to_grapheme_boundary_right(&self.buffer, span_end);
            }
            let base_u16 = byte_to_utf16_offset(&self.buffer, span_end);
            let target_byte = utf16_offset_to_byte(&self.buffer, base_u16.saturating_add(extra_u16));
            snap_to_grapheme_boundary_right(&self.buffer, target_byte)
        } else {
            let back_u16 = new_cursor_position.unsigned_abs() as usize;
            if back_u16 == 0 {
                return snap_to_grapheme_boundary_left(&self.buffer, span_start);
            }
            let base_u16 = byte_to_utf16_offset(&self.buffer, span_start);
            let target_byte = utf16_offset_to_byte(&self.buffer, base_u16.saturating_sub(back_u16));
            snap_to_grapheme_boundary_left(&self.buffer, target_byte)
        }
    }

    fn emit_composition(&mut self, kind: CompositionEventType, data: String) {
        let seq = self.next_sequence();
        self.events.push(DomImeEvent::Composition(CompositionEvent {
            element_id: self.config.element_id,
            kind,
            data,
            sequence_id: seq,
        }));
        self.stats.events_emitted += 1;
    }

    fn emit_before_input(
        &mut self,
        input_type: InputEventType,
        data: Option<String>,
        is_composing: bool,
        target_range: TargetRange,
    ) -> BeforeInputDecision {
        let cancelable = input_type.is_beforeinput_cancelable();
        let seq = self.next_sequence();
        let mut ev = BeforeInputEvent {
            element_id: self.config.element_id,
            input_type,
            data,
            is_composing,
            cancelable,
            default_prevented: false,
            target_range,
            sequence_id: seq,
        };

        let mut decision = BeforeInputDecision::Allow;
        if cancelable {
            if self.cancel_next_beforeinput {
                self.cancel_next_beforeinput = false;
                decision = BeforeInputDecision::PreventDefault;
            } else {
                for rule in &self.beforeinput_rules {
                    if rule.evaluate(&ev) == BeforeInputDecision::PreventDefault {
                        decision = BeforeInputDecision::PreventDefault;
                        break;
                    }
                }
            }
        }

        if decision == BeforeInputDecision::PreventDefault {
            ev.default_prevented = true;
            self.stats.beforeinput_cancelled += 1;
        }

        self.events.push(DomImeEvent::BeforeInput(ev));
        self.stats.events_emitted += 1;
        decision
    }

    fn emit_input(
        &mut self,
        input_type: InputEventType,
        data: Option<String>,
        is_composing: bool,
    ) {
        let seq = self.next_sequence();
        self.events.push(DomImeEvent::Input(InputEvent {
            element_id: self.config.element_id,
            input_type,
            data,
            is_composing,
            value_after: self.buffer.clone(),
            selection_after: self.selection,
            sequence_id: seq,
        }));
        self.stats.events_emitted += 1;
    }

    fn notify_selection_change(&mut self) {
        if self.batch_depth > 0 {
            self.pending_selection_change = true;
        } else {
            self.emit_selection_change_now();
        }
    }

    fn emit_selection_change_now(&mut self) {
        let seq = self.next_sequence();
        let sel_u16 = self.selection_utf16();
        self.events.push(DomImeEvent::SelectionChange(SelectionChangeEvent {
            element_id: self.config.element_id,
            selection: self.selection,
            selection_utf16: sel_u16,
            sequence_id: seq,
        }));
        self.stats.events_emitted += 1;
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. Pointer Events Level 3 — Core Types, Stylus Geometry & Touch-Action
// ─────────────────────────────────────────────────────────────────────────────

/// Input device category per W3C Pointer Events Level 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PointerType {
    #[default]
    Touch,
    Pen,
    Mouse,
}

impl PointerType {
    /// Returns the W3C DOM `PointerEvent.pointerType` string.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::Touch => "touch",
            Self::Pen => "pen",
            Self::Mouse => "mouse",
        }
    }

    /// Returns `true` if this device type supports hover without contact.
    #[inline]
    pub const fn supports_hover(self) -> bool {
        matches!(self, Self::Mouse | Self::Pen)
    }
}

impl fmt::Display for PointerType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_dom_str())
    }
}

/// W3C `PointerEvent.button` value for button-state-changing events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PointerButton {
    /// No button changed state (e.g. `pointermove` without chord change).
    #[default]
    None,
    /// Primary button / touch contact / pen contact (`0`).
    Primary,
    /// Auxiliary / middle button (`1`).
    Auxiliary,
    /// Secondary / right button / pen barrel button (`2`).
    Secondary,
    /// X1 / Back button (`3`).
    Back,
    /// X2 / Forward button (`4`).
    Forward,
    /// Pen eraser button (`5`).
    Eraser,
}

impl PointerButton {
    /// Returns the W3C DOM `event.button` signed integer (`-1` for none).
    #[inline]
    pub const fn to_dom_i16(self) -> i16 {
        match self {
            Self::None => -1,
            Self::Primary => 0,
            Self::Auxiliary => 1,
            Self::Secondary => 2,
            Self::Back => 3,
            Self::Forward => 4,
            Self::Eraser => 5,
        }
    }

    /// Converts this button into its corresponding [`PointerButtons`] bitmask.
    #[inline]
    pub const fn to_mask(self) -> PointerButtons {
        match self {
            Self::None => PointerButtons::NONE,
            Self::Primary => PointerButtons::PRIMARY,
            Self::Auxiliary => PointerButtons::AUXILIARY,
            Self::Secondary => PointerButtons::SECONDARY,
            Self::Back => PointerButtons::BACK,
            Self::Forward => PointerButtons::FORWARD,
            Self::Eraser => PointerButtons::ERASER,
        }
    }
}

/// W3C `PointerEvent.buttons` bitmask representing all currently depressed buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PointerButtons(pub u16);

impl PointerButtons {
    pub const NONE: Self = Self(0);
    pub const PRIMARY: Self = Self(1 << 0);
    pub const SECONDARY: Self = Self(1 << 1);
    pub const AUXILIARY: Self = Self(1 << 2);
    pub const BACK: Self = Self(1 << 3);
    pub const FORWARD: Self = Self(1 << 4);
    pub const ERASER: Self = Self(1 << 5);

    /// Returns the raw W3C `buttons` bitmask.
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Returns `true` if no buttons are currently depressed.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the union of two button bitmasks.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `self` with the bits in `other` cleared.
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns `true` if the primary contact/button bit is active.
    #[inline]
    pub const fn has_primary(self) -> bool {
        self.contains(Self::PRIMARY)
    }
}

/// Keyboard modifier state attached to pointer and compatibility mouse events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModifierKeys {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// W3C Pointer Events Level 3 event types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerEventType {
    PointerOver,
    PointerEnter,
    PointerDown,
    PointerMove,
    PointerRawUpdate,
    PointerUp,
    PointerCancel,
    PointerOut,
    PointerLeave,
    GotPointerCapture,
    LostPointerCapture,
}

impl PointerEventType {
    /// Returns the exact W3C DOM event name.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::PointerOver => "pointerover",
            Self::PointerEnter => "pointerenter",
            Self::PointerDown => "pointerdown",
            Self::PointerMove => "pointermove",
            Self::PointerRawUpdate => "pointerrawupdate",
            Self::PointerUp => "pointerup",
            Self::PointerCancel => "pointercancel",
            Self::PointerOut => "pointerout",
            Self::PointerLeave => "pointerleave",
            Self::GotPointerCapture => "gotpointercapture",
            Self::LostPointerCapture => "lostpointercapture",
        }
    }

    /// Whether this event bubbles per W3C Pointer Events Level 3 Table 1.
    pub const fn bubbles(self) -> bool {
        !matches!(self, Self::PointerEnter | Self::PointerLeave)
    }

    /// Whether this event is cancelable per W3C Pointer Events Level 3 Table 1.
    pub const fn cancelable(self) -> bool {
        matches!(
            self,
            Self::PointerOver
                | Self::PointerDown
                | Self::PointerMove
                | Self::PointerUp
                | Self::PointerOut
        )
    }
}

impl fmt::Display for PointerEventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_dom_str())
    }
}

/// Stylus tilt / spherical angle geometry helper per W3C Pointer Events Level 3.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StylusGeometry {
    /// Planar tilt along X axis in degrees `[-90, 90]`.
    pub tilt_x: f32,
    /// Planar tilt along Y axis in degrees `[-90, 90]`.
    pub tilt_y: f32,
    /// Spherical altitude angle in radians `[0, pi/2]` (`pi/2` = perpendicular to surface).
    pub altitude_angle: f32,
    /// Spherical azimuth angle in radians `[0, 2*pi)`.
    pub azimuth_angle: f32,
    /// Clockwise barrel rotation in degrees `[0, 359]`.
    pub twist: u16,
    /// Normalized barrel / tangential pressure `[-1.0, 1.0]`.
    pub tangential_pressure: f32,
}

impl Default for StylusGeometry {
    fn default() -> Self {
        Self {
            tilt_x: 0.0,
            tilt_y: 0.0,
            altitude_angle: FRAC_PI_2,
            azimuth_angle: 0.0,
            twist: 0,
            tangential_pressure: 0.0,
        }
    }
}

impl StylusGeometry {
    /// Constructs [`StylusGeometry`] from planar `(tilt_x, tilt_y)` in degrees and
    /// computes the corresponding W3C Level 3 spherical `(altitude_angle, azimuth_angle)`.
    pub fn from_tilt(tilt_x: f32, tilt_y: f32, twist: u16, tangential_pressure: f32) -> Self {
        let tx = tilt_x.clamp(-90.0, 90.0);
        let ty = tilt_y.clamp(-90.0, 90.0);
        let (altitude_angle, azimuth_angle) = tilt_to_spherical(tx, ty);
        Self {
            tilt_x: tx,
            tilt_y: ty,
            altitude_angle,
            azimuth_angle,
            twist: twist % 360,
            tangential_pressure: tangential_pressure.clamp(-1.0, 1.0),
        }
    }

    /// Constructs [`StylusGeometry`] from spherical `(altitude_angle, azimuth_angle)` in
    /// radians and computes the corresponding planar `(tilt_x, tilt_y)` in degrees.
    pub fn from_spherical(
        altitude_angle: f32,
        azimuth_angle: f32,
        twist: u16,
        tangential_pressure: f32,
    ) -> Self {
        let alt = altitude_angle.clamp(0.0, FRAC_PI_2);
        let az = azimuth_angle.rem_euclid(2.0 * PI);
        let (tilt_x, tilt_y) = spherical_to_tilt(alt, az);
        Self {
            tilt_x,
            tilt_y,
            altitude_angle: alt,
            azimuth_angle: az,
            twist: twist % 360,
            tangential_pressure: tangential_pressure.clamp(-1.0, 1.0),
        }
    }
}

/// Converts W3C `(tiltX, tiltY)` in degrees to `(altitudeAngle, azimuthAngle)` in radians.
pub fn tilt_to_spherical(tilt_x_deg: f32, tilt_y_deg: f32) -> (f32, f32) {
    let tx_rad = tilt_x_deg.clamp(-89.999, 89.999).to_radians();
    let ty_rad = tilt_y_deg.clamp(-89.999, 89.999).to_radians();
    let tan_x = tx_rad.tan();
    let tan_y = ty_rad.tan();
    let r = (tan_x * tan_x + tan_y * tan_y).sqrt();
    if r < 1e-6 {
        return (FRAC_PI_2, 0.0);
    }
    let altitude = (1.0_f32 / r).atan();
    let mut azimuth = tan_y.atan2(tan_x);
    if azimuth < 0.0 {
        azimuth += 2.0 * PI;
    }
    (altitude.clamp(0.0, FRAC_PI_2), azimuth)
}

/// Converts W3C `(altitudeAngle, azimuthAngle)` in radians to `(tiltX, tiltY)` in degrees.
pub fn spherical_to_tilt(altitude_rad: f32, azimuth_rad: f32) -> (f32, f32) {
    let alt = altitude_rad.clamp(0.0, FRAC_PI_2);
    if (FRAC_PI_2 - alt).abs() < 1e-6 {
        return (0.0, 0.0);
    }
    let cos_alt = alt.cos();
    let sin_alt = alt.sin().max(1e-6);
    let tan_x = (cos_alt * azimuth_rad.cos()) / sin_alt;
    let tan_y = (cos_alt * azimuth_rad.sin()) / sin_alt;
    (
        tan_x.atan().to_degrees().clamp(-90.0, 90.0),
        tan_y.atan().to_degrees().clamp(-90.0, 90.0),
    )
}

/// A single high-frequency pointer motion sample stored inside `PointerEvent::coalesced_events`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoalescedSample {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub twist: u16,
    pub width: f32,
    pub height: f32,
    pub timestamp_ms: f64,
}

impl CoalescedSample {
    /// Creates a basic coalesced sample with default stylus geometry.
    pub const fn new(x: f32, y: f32, pressure: f32, timestamp_ms: f64) -> Self {
        Self {
            x,
            y,
            pressure,
            tilt_x: 0.0,
            tilt_y: 0.0,
            twist: 0,
            width: 1.0,
            height: 1.0,
            timestamp_ms,
        }
    }
}

/// Extrapolated future pointer position returned by `PointerEvent::predicted_events`
/// (`getPredictedEvents()` in Pointer Events Level 3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PredictedSample {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
    pub timestamp_ms: f64,
    /// Confidence score in `[0.0, 1.0]` decaying with lookahead horizon.
    pub confidence: f32,
}

/// CSS `touch-action` bitflags controlling browser compositor gesture takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TouchAction(pub u16);

impl TouchAction {
    pub const NONE: Self = Self(0);
    pub const PAN_LEFT: Self = Self(1 << 0);
    pub const PAN_RIGHT: Self = Self(1 << 1);
    pub const PAN_UP: Self = Self(1 << 2);
    pub const PAN_DOWN: Self = Self(1 << 3);
    pub const PINCH_ZOOM: Self = Self(1 << 4);
    pub const DOUBLE_TAP_ZOOM: Self = Self(1 << 5);

    pub const PAN_X: Self = Self(Self::PAN_LEFT.0 | Self::PAN_RIGHT.0);
    pub const PAN_Y: Self = Self(Self::PAN_UP.0 | Self::PAN_DOWN.0);
    pub const MANIPULATION: Self = Self(Self::PAN_X.0 | Self::PAN_Y.0 | Self::PINCH_ZOOM.0);
    pub const AUTO: Self =
        Self(Self::PAN_X.0 | Self::PAN_Y.0 | Self::PINCH_ZOOM.0 | Self::DOUBLE_TAP_ZOOM.0);

    /// Returns `true` if all bits in `other` are permitted.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if double-tap zoom is disabled (enabling instant 0ms click synthesis).
    #[inline]
    pub const fn disables_double_tap_zoom(self) -> bool {
        !self.contains(Self::DOUBLE_TAP_ZOOM)
    }

    /// Checks whether a touch drag vector `(dx, dy)` is allowed to be claimed by the
    /// compositor for native panning.
    pub fn allows_pan_delta(self, dx: f32, dy: f32) -> bool {
        let abs_x = dx.abs();
        let abs_y = dy.abs();
        if abs_x >= abs_y {
            if dx < 0.0 {
                self.contains(Self::PAN_LEFT)
            } else if dx > 0.0 {
                self.contains(Self::PAN_RIGHT)
            } else {
                false
            }
        } else if dy < 0.0 {
            self.contains(Self::PAN_UP)
        } else if dy > 0.0 {
            self.contains(Self::PAN_DOWN)
        } else {
            false
        }
    }
}

impl Default for TouchAction {
    fn default() -> Self {
        Self::AUTO
    }
}

/// Outcome of CSS `touch-action` gesture arbitration for a touch pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchActionDecision {
    /// Deliver pointer events directly to web content.
    DeliverToContent,
    /// Compositor claimed the gesture (pan or pinch-zoom); `pointercancel` was emitted.
    CompositorClaimed { pointer_id: u32 },
}

/// Full W3C Pointer Events Level 3 event payload.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerEvent {
    pub event_type: PointerEventType,
    pub pointer_id: u32,
    pub pointer_type: PointerType,
    pub is_primary: bool,
    pub target_id: u64,
    pub related_target_id: Option<u64>,
    pub x: f32,
    pub y: f32,
    pub movement_x: f32,
    pub movement_y: f32,
    pub width: f32,
    pub height: f32,
    pub pressure: f32,
    pub tangential_pressure: f32,
    pub tilt_x: f32,
    pub tilt_y: f32,
    pub altitude_angle: f32,
    pub azimuth_angle: f32,
    pub twist: u16,
    pub button: PointerButton,
    pub buttons: PointerButtons,
    pub modifiers: ModifierKeys,
    pub timestamp_ms: f64,
    pub bubbles: bool,
    pub cancelable: bool,
    pub default_prevented: bool,
    pub coalesced_events: Vec<CoalescedSample>,
    pub predicted_events: Vec<PredictedSample>,
    pub sequence_id: u64,
}

impl PointerEvent {
    /// Returns the coalesced high-frequency samples (`event.getCoalescedEvents()`).
    #[inline]
    pub fn get_coalesced_events(&self) -> &[CoalescedSample] {
        &self.coalesced_events
    }

    /// Returns the predicted future samples (`event.getPredictedEvents()`).
    #[inline]
    pub fn get_predicted_events(&self) -> &[PredictedSample] {
        &self.predicted_events
    }
}

/// Live tracked state of a single active or hovering pointer.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerState {
    pub pointer_id: u32,
    pub pointer_type: PointerType,
    pub is_primary: bool,
    /// `true` while the pointer has active contact/buttons down.
    pub is_active: bool,
    pub x: f32,
    pub y: f32,
    pub down_x: f32,
    pub down_y: f32,
    pub down_timestamp_ms: f64,
    pub last_timestamp_ms: f64,
    pub width: f32,
    pub height: f32,
    pub pressure: f32,
    pub stylus: StylusGeometry,
    pub buttons: PointerButtons,
    pub modifiers: ModifierKeys,
    /// Current element under the pointer (before capture redirection).
    pub hover_target: u64,
    /// Ancestor chain `[root, ..., hover_target]` for boundary enter/leave events.
    pub hover_chain: Vec<u64>,
    /// Active pointer capture target, if captured.
    pub active_capture_target: Option<u64>,
    /// Pending pointer capture target queued by `set_pointer_capture` / `release_pointer_capture`.
    pub pending_capture_target: Option<u64>,
    /// Effective CSS `touch-action` at `pointerdown`.
    pub touch_action: TouchAction,
    /// Whether `pointerdown` was prevented (suppresses compatibility mouse events).
    pub pointerdown_prevented: bool,
    /// Whether the browser compositor has claimed this touch gesture.
    pub claimed_by_compositor: bool,
}

/// Error returned by `set_pointer_capture` / `release_pointer_capture` per W3C spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerCaptureError {
    /// `NotFoundError`: No pointer with the given `pointer_id` exists.
    NotFoundError,
    /// `InvalidStateError`: Pointer is not in an active button/contact state.
    InvalidStateError,
    /// `InvalidTarget`: Target element id is 0 (disconnected/invalid).
    InvalidTarget,
}

impl fmt::Display for PointerCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFoundError => f.write_str("NotFoundError: unknown pointerId"),
            Self::InvalidStateError => f.write_str("InvalidStateError: pointer is not active"),
            Self::InvalidTarget => f.write_str("InvalidTarget: target element is disconnected"),
        }
    }
}

/// W3C Compatibility Mouse Event types synthesized from primary pointers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseEventType {
    MouseOver,
    MouseEnter,
    MouseDown,
    MouseMove,
    MouseUp,
    MouseOut,
    MouseLeave,
    ContextMenu,
}

impl MouseEventType {
    /// Returns the DOM event name string.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::MouseOver => "mouseover",
            Self::MouseEnter => "mouseenter",
            Self::MouseDown => "mousedown",
            Self::MouseMove => "mousemove",
            Self::MouseUp => "mouseup",
            Self::MouseOut => "mouseout",
            Self::MouseLeave => "mouseleave",
            Self::ContextMenu => "contextmenu",
        }
    }
}

/// Compatibility mouse event generated per W3C Pointer Events Level 3 Section 12.
#[derive(Debug, Clone, PartialEq)]
pub struct CompatMouseEvent {
    pub event_type: MouseEventType,
    pub target_id: u64,
    pub x: f32,
    pub y: f32,
    pub button: PointerButton,
    pub buttons: PointerButtons,
    pub modifiers: ModifierKeys,
    pub timestamp_ms: f64,
    pub source_pointer_id: u32,
}

/// Kind of synthesized high-level click / tap gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClickKind {
    /// Single click / 300ms-free mobile tap (`click`).
    Click,
    /// Double click / double tap (`dblclick`).
    DoubleClick,
    /// Auxiliary button click (`auxclick`).
    AuxClick,
    /// Touch long-press context menu trigger (`contextmenu`).
    LongPress,
}

impl ClickKind {
    /// Returns the DOM event name string.
    pub const fn as_dom_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "dblclick",
            Self::AuxClick => "auxclick",
            Self::LongPress => "contextmenu",
        }
    }
}

/// Configuration for the 300ms-free tap / double-tap / long-press click synthesizer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickSynthesisConfig {
    /// Maximum pointer movement radius (CSS px) before a tap is cancelled.
    pub tap_slop_px: f32,
    /// Maximum time between two taps (ms) to synthesize `dblclick`.
    pub double_tap_timeout_ms: f64,
    /// Maximum distance (CSS px) between two taps to synthesize `dblclick`.
    pub double_tap_slop_px: f32,
    /// Hold duration (ms) before firing a touch `LongPress` (`contextmenu`).
    pub long_press_ms: f64,
    /// When `true` (mobile-optimized viewport `width=device-width` or
    /// `touch-action: manipulation`), `click` is emitted with 0ms delay on `pointerup`.
    pub mobile_viewport_fast_click: bool,
    /// Drag threshold (CSS px) before CSS `touch-action` compositor pan takeover activates.
    pub pan_slop_px: f32,
}

impl Default for ClickSynthesisConfig {
    fn default() -> Self {
        Self {
            tap_slop_px: 10.0,
            double_tap_timeout_ms: 300.0,
            double_tap_slop_px: 24.0,
            long_press_ms: 500.0,
            mobile_viewport_fast_click: true,
            pan_slop_px: 8.0,
        }
    }
}

/// Synthesized click / double-click / long-press result (`300ms-free` on mobile).
#[derive(Debug, Clone, PartialEq)]
pub struct ClickSynthesisResult {
    pub kind: ClickKind,
    pub target_id: u64,
    pub x: f32,
    pub y: f32,
    pub detail: u32,
    pub button: PointerButton,
    pub pointer_type: PointerType,
    pub timestamp_ms: f64,
    /// Latency from `pointerup` to click synthesis (`0.0` ms for 300ms-free fast clicks).
    pub synthesis_delay_ms: f64,
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. High-Frequency Coalescing Buffer, Kinematic Predictor & Click Synthesizer
// ─────────────────────────────────────────────────────────────────────────────

/// Input description for raw pointer hardware events fed into [`PointerEventDispatcher`].
#[derive(Debug, Clone, PartialEq)]
pub struct PointerInput {
    pub pointer_id: u32,
    pub pointer_type: PointerType,
    pub target_id: u64,
    /// Optional ancestor chain `[root, ..., target_id]` for `pointerenter`/`pointerleave`.
    /// When empty, `[target_id]` is used automatically.
    pub target_chain: Vec<u64>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Optional hardware pressure `[0.0, 1.0]`. If `None`, W3C defaults apply
    /// (`0.5` when buttons/contact active, `0.0` when hovering).
    pub pressure: Option<f32>,
    pub stylus: StylusGeometry,
    pub button: PointerButton,
    pub buttons: PointerButtons,
    pub modifiers: ModifierKeys,
    pub touch_action: TouchAction,
    pub timestamp_ms: f64,
}

impl PointerInput {
    /// Creates a touch contact input at `(x, y)` targeting `target_id`.
    pub fn touch(pointer_id: u32, target_id: u64, x: f32, y: f32, timestamp_ms: f64) -> Self {
        Self {
            pointer_id,
            pointer_type: PointerType::Touch,
            target_id,
            target_chain: Vec::new(),
            x,
            y,
            width: 24.0,
            height: 24.0,
            pressure: Some(0.5),
            stylus: StylusGeometry::default(),
            button: PointerButton::Primary,
            buttons: PointerButtons::PRIMARY,
            modifiers: ModifierKeys::default(),
            touch_action: TouchAction::MANIPULATION,
            timestamp_ms,
        }
    }

    /// Creates a stylus/pen input at `(x, y)` with full pressure, tilt, and twist.
    pub fn pen(
        pointer_id: u32,
        target_id: u64,
        x: f32,
        y: f32,
        pressure: f32,
        tilt_x: f32,
        tilt_y: f32,
        twist: u16,
        timestamp_ms: f64,
    ) -> Self {
        Self {
            pointer_id,
            pointer_type: PointerType::Pen,
            target_id,
            target_chain: Vec::new(),
            x,
            y,
            width: 1.0,
            height: 1.0,
            pressure: Some(pressure.clamp(0.0, 1.0)),
            stylus: StylusGeometry::from_tilt(tilt_x, tilt_y, twist, 0.0),
            button: PointerButton::Primary,
            buttons: PointerButtons::PRIMARY,
            modifiers: ModifierKeys::default(),
            touch_action: TouchAction::NONE,
            timestamp_ms,
        }
    }

    /// Creates a mouse input at `(x, y)`.
    pub fn mouse(
        target_id: u64,
        x: f32,
        y: f32,
        button: PointerButton,
        buttons: PointerButtons,
        timestamp_ms: f64,
    ) -> Self {
        Self {
            pointer_id: 1,
            pointer_type: PointerType::Mouse,
            target_id,
            target_chain: Vec::new(),
            x,
            y,
            width: 1.0,
            height: 1.0,
            pressure: None,
            stylus: StylusGeometry::default(),
            button,
            buttons,
            modifiers: ModifierKeys::default(),
            touch_action: TouchAction::AUTO,
            timestamp_ms,
        }
    }

    fn normalized_pressure(&self) -> f32 {
        match self.pressure {
            Some(p) => p.clamp(0.0, 1.0),
            None => {
                if self.buttons.is_empty() {
                    0.0
                } else {
                    0.5
                }
            }
        }
    }

    fn resolved_chain(&self) -> Vec<u64> {
        if self.target_chain.is_empty() {
            if self.target_id == 0 {
                Vec::new()
            } else {
                vec![self.target_id]
            }
        } else {
            self.target_chain.clone()
        }
    }

    fn to_sample(&self) -> CoalescedSample {
        CoalescedSample {
            x: self.x,
            y: self.y,
            pressure: self.normalized_pressure(),
            tilt_x: self.stylus.tilt_x,
            tilt_y: self.stylus.tilt_y,
            twist: self.stylus.twist,
            width: self.width.max(1.0),
            height: self.height.max(1.0),
            timestamp_ms: self.timestamp_ms,
        }
    }
}

/// Per-pointer ring buffer of recent motion samples used for 2nd-order kinematic
/// extrapolation (`getPredictedEvents()`).
#[derive(Debug, Clone)]
struct MotionHistory {
    samples: VecDeque<CoalescedSample>,
    max_samples: usize,
}

impl MotionHistory {
    fn new(max_samples: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(max_samples),
            max_samples: max_samples.max(4),
        }
    }

    fn push(&mut self, sample: CoalescedSample) {
        if let Some(last) = self.samples.back() {
            if sample.timestamp_ms <= last.timestamp_ms {
                // Replace if duplicate timestamp to prevent zero-dt division.
                if (sample.timestamp_ms - last.timestamp_ms).abs() < 1e-6 {
                    if let Some(back) = self.samples.back_mut() {
                        *back = sample;
                    }
                }
                return;
            }
        }
        if self.samples.len() >= self.max_samples {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Extrapolates `count` future [`PredictedSample`]s spaced by `step_ms` using
    /// damped 2nd-order kinematics (velocity + damped acceleration) with jitter gating
    /// and overshoot clamping.
    fn predict(&self, count: usize, step_ms: f64) -> Vec<PredictedSample> {
        if count == 0 || step_ms <= 0.0 || self.samples.len() < 2 {
            return Vec::new();
        }
        let n = self.samples.len();
        let last = self.samples[n - 1];
        let prev = self.samples[n - 2];
        let dt1 = (last.timestamp_ms - prev.timestamp_ms) as f32;
        if dt1 <= 0.05 || dt1 > 100.0 {
            return Vec::new();
        }

        // Instantaneous velocity (CSS px / ms)
        let vx1 = (last.x - prev.x) / dt1;
        let vy1 = (last.y - prev.y) / dt1;
        let speed = (vx1 * vx1 + vy1 * vy1).sqrt();

        // Suppress prediction during near-stationary jitter (< 0.02 px/ms = 20 px/s).
        if speed < 0.02 {
            return Vec::new();
        }

        // Estimate damped acceleration if >= 3 samples exist.
        let (ax, ay) = if n >= 3 {
            let prev2 = self.samples[n - 3];
            let dt0 = (prev.timestamp_ms - prev2.timestamp_ms) as f32;
            if dt0 > 0.05 && dt0 <= 100.0 {
                let vx0 = (prev.x - prev2.x) / dt0;
                let vy0 = (prev.y - prev2.y) / dt0;
                let dt_mid = 0.5 * (dt0 + dt1);
                // Damp acceleration by 0.35 to prevent wild overshoot on direction changes.
                let raw_ax = ((vx1 - vx0) / dt_mid) * 0.35;
                let raw_ay = ((vy1 - vy0) / dt_mid) * 0.35;
                (raw_ax.clamp(-0.08, 0.08), raw_ay.clamp(-0.08, 0.08))
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let mut out = Vec::with_capacity(count);
        let max_step_dist = (speed * step_ms as f32 * 2.5).max(16.0);
        for i in 1..=count {
            let t = (step_ms * i as f64) as f32;
            let mut dx = vx1 * t + 0.5 * ax * t * t;
            let mut dy = vy1 * t + 0.5 * ay * t * t;
            let dist = (dx * dx + dy * dy).sqrt();
            let cap = max_step_dist * i as f32;
            if dist > cap && dist > 1e-6 {
                let s = cap / dist;
                dx *= s;
                dy *= s;
            }
            let confidence = (1.0 - 0.25 * i as f32).clamp(0.15, 0.95);
            out.push(PredictedSample {
                x: last.x + dx,
                y: last.y + dy,
                pressure: last.pressure,
                timestamp_ms: last.timestamp_ms + step_ms * i as f64,
                confidence,
            });
        }
        out
    }
}

/// Pending high-frequency move batch for a single pointer awaiting VSync flush.
#[derive(Debug, Clone)]
struct PendingCoalescedMove {
    latest_input: PointerInput,
    samples: Vec<CoalescedSample>,
}

/// Coalesces high-frequency (120Hz/240Hz/480Hz) move inputs between frames per W3C
/// Pointer Events Level 3 `getCoalescedEvents()`.
#[derive(Debug, Default)]
struct CoalescingBuffer {
    pending: BTreeMap<u32, PendingCoalescedMove>,
    total_ingested: u64,
    total_dispatched: u64,
}

impl CoalescingBuffer {
    fn push(&mut self, input: PointerInput) {
        self.total_ingested += 1;
        let sample = input.to_sample();
        self.pending
            .entry(input.pointer_id)
            .and_modify(|entry| {
                entry.samples.push(sample);
                entry.latest_input = input.clone();
            })
            .or_insert_with(|| PendingCoalescedMove {
                latest_input: input,
                samples: vec![sample],
            });
    }

    fn take_pointer(&mut self, pointer_id: u32) -> Option<PendingCoalescedMove> {
        let item = self.pending.remove(&pointer_id);
        if item.is_some() {
            self.total_dispatched += 1;
        }
        item
    }

    fn drain_all(&mut self) -> Vec<PendingCoalescedMove> {
        let items: Vec<PendingCoalescedMove> =
            std::mem::take(&mut self.pending).into_values().collect();
        self.total_dispatched += items.len() as u64;
        items
    }

    fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

/// Active candidate state for tap / double-tap / long-press click synthesis.
#[derive(Debug, Clone)]
struct ActiveTapCandidate {
    pointer_id: u32,
    pointer_type: PointerType,
    button: PointerButton,
    target_id: u64,
    down_x: f32,
    down_y: f32,
    down_timestamp_ms: f64,
    cancelled: bool,
    long_press_fired: bool,
}

/// Record of the previous completed tap/click for `dblclick` synthesis.
#[derive(Debug, Clone, Copy)]
struct LastClickRecord {
    target_id: u64,
    x: f32,
    y: f32,
    timestamp_ms: f64,
    detail: u32,
    button: PointerButton,
}

/// 300ms-free tap, double-tap, auxclick, and long-press click synthesizer.
#[derive(Debug)]
struct ClickSynthesizer {
    config: ClickSynthesisConfig,
    candidate: Option<ActiveTapCandidate>,
    last_click: Option<LastClickRecord>,
    total_clicks: u64,
    total_double_clicks: u64,
    total_long_presses: u64,
}

impl ClickSynthesizer {
    fn new(config: ClickSynthesisConfig) -> Self {
        Self {
            config,
            candidate: None,
            last_click: None,
            total_clicks: 0,
            total_double_clicks: 0,
            total_long_presses: 0,
        }
    }

    fn on_pointer_down(
        &mut self,
        pointer_id: u32,
        pointer_type: PointerType,
        is_primary: bool,
        target_id: u64,
        x: f32,
        y: f32,
        button: PointerButton,
        timestamp_ms: f64,
    ) {
        if !is_primary {
            // Multi-touch cancels any pending single-finger tap candidate.
            if let Some(ref mut cand) = self.candidate {
                cand.cancelled = true;
            }
            return;
        }
        self.candidate = Some(ActiveTapCandidate {
            pointer_id,
            pointer_type,
            button,
            target_id,
            down_x: x,
            down_y: y,
            down_timestamp_ms: timestamp_ms,
            cancelled: false,
            long_press_fired: false,
        });
    }

    fn on_pointer_move(&mut self, pointer_id: u32, x: f32, y: f32) {
        if let Some(ref mut cand) = self.candidate {
            if cand.pointer_id == pointer_id && !cand.cancelled {
                let dx = x - cand.down_x;
                let dy = y - cand.down_y;
                if (dx * dx + dy * dy).sqrt() > self.config.tap_slop_px {
                    cand.cancelled = true;
                }
            }
        }
    }

    fn on_pointer_cancel(&mut self, pointer_id: u32) {
        if let Some(ref cand) = self.candidate {
            if cand.pointer_id == pointer_id {
                self.candidate = None;
            }
        }
    }

    /// Evaluates whether a held touch pointer has crossed `long_press_ms`.
    fn advance_time(&mut self, now_ms: f64) -> Option<ClickSynthesisResult> {
        let cand = self.candidate.as_mut()?;
        if cand.cancelled || cand.long_press_fired || cand.pointer_type != PointerType::Touch {
            return None;
        }
        if now_ms - cand.down_timestamp_ms >= self.config.long_press_ms {
            cand.long_press_fired = true;
            self.total_long_presses += 1;
            return Some(ClickSynthesisResult {
                kind: ClickKind::LongPress,
                target_id: cand.target_id,
                x: cand.down_x,
                y: cand.down_y,
                detail: 1,
                button: PointerButton::Secondary,
                pointer_type: cand.pointer_type,
                timestamp_ms: now_ms,
                synthesis_delay_ms: 0.0,
            });
        }
        None
    }

    /// Synthesizes `click` (and `dblclick` if within interval+slop, or `auxclick`)
    /// immediately on `pointerup` with `0.0ms` delay (300ms-free on mobile viewports
    /// or `touch-action: manipulation` / `none`).
    fn on_pointer_up(
        &mut self,
        pointer_id: u32,
        target_id: u64,
        x: f32,
        y: f32,
        touch_action: TouchAction,
        timestamp_ms: f64,
    ) -> Vec<ClickSynthesisResult> {
        let Some(cand) = self.candidate.take() else {
            return Vec::new();
        };
        if cand.pointer_id != pointer_id || cand.cancelled || cand.long_press_fired {
            return Vec::new();
        }
        let dx = x - cand.down_x;
        let dy = y - cand.down_y;
        if (dx * dx + dy * dy).sqrt() > self.config.tap_slop_px {
            return Vec::new();
        }

        // Auxiliary/secondary mouse buttons produce `auxclick` rather than `click`.
        if cand.button != PointerButton::Primary {
            return vec![ClickSynthesisResult {
                kind: ClickKind::AuxClick,
                target_id,
                x,
                y,
                detail: 1,
                button: cand.button,
                pointer_type: cand.pointer_type,
                timestamp_ms,
                synthesis_delay_ms: 0.0,
            }];
        }

        // Determine click detail (1 for single, 2 for double, etc.).
        let detail = if let Some(prev) = self.last_click {
            let dt = timestamp_ms - prev.timestamp_ms;
            let ddx = x - prev.x;
            let ddy = y - prev.y;
            let dist = (ddx * ddx + ddy * ddy).sqrt();
            if prev.target_id == target_id
                && prev.button == cand.button
                && dt >= 0.0
                && dt <= self.config.double_tap_timeout_ms
                && dist <= self.config.double_tap_slop_px
            {
                prev.detail + 1
            } else {
                1
            }
        } else {
            1
        };

        let is_fast_click = self.config.mobile_viewport_fast_click
            || touch_action.disables_double_tap_zoom()
            || cand.pointer_type != PointerType::Touch;
        let synthesis_delay_ms = if is_fast_click { 0.0 } else { 300.0 };

        let mut results = Vec::with_capacity(2);
        self.total_clicks += 1;
        results.push(ClickSynthesisResult {
            kind: ClickKind::Click,
            target_id,
            x,
            y,
            detail,
            button: cand.button,
            pointer_type: cand.pointer_type,
            timestamp_ms,
            synthesis_delay_ms,
        });

        if detail == 2 {
            self.total_double_clicks += 1;
            results.push(ClickSynthesisResult {
                kind: ClickKind::DoubleClick,
                target_id,
                x,
                y,
                detail: 2,
                button: cand.button,
                pointer_type: cand.pointer_type,
                timestamp_ms,
                synthesis_delay_ms,
            });
            self.last_click = None;
        } else {
            self.last_click = Some(LastClickRecord {
                target_id,
                x,
                y,
                timestamp_ms,
                detail,
                button: cand.button,
            });
        }

        results
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 8. PointerEventDispatcher — W3C Pointer Events Level 3 State Machine
// ─────────────────────────────────────────────────────────────────────────────

/// Output bundle returned by every [`PointerEventDispatcher`] dispatch call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PointerDispatchOutput {
    pub pointer_events: Vec<PointerEvent>,
    pub compat_mouse_events: Vec<CompatMouseEvent>,
    pub click_results: Vec<ClickSynthesisResult>,
    pub touch_action_decision: Option<TouchActionDecision>,
}

impl PointerDispatchOutput {
    fn extend(&mut self, other: Self) {
        self.pointer_events.extend(other.pointer_events);
        self.compat_mouse_events.extend(other.compat_mouse_events);
        self.click_results.extend(other.click_results);
        if other.touch_action_decision.is_some() {
            self.touch_action_decision = other.touch_action_decision;
        }
    }
}

/// Telemetry snapshot for [`PointerEventDispatcher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PointerTelemetrySnapshot {
    pub active_pointers: usize,
    pub captured_pointers: usize,
    pub total_pointer_events: u64,
    pub total_compat_mouse_events: u64,
    pub total_coalesced_samples_in: u64,
    pub total_coalesced_moves_out: u64,
    pub total_clicks_synthesized: u64,
    pub total_double_clicks_synthesized: u64,
    pub total_long_presses_synthesized: u64,
    pub total_capture_grants: u64,
    pub total_capture_releases: u64,
    pub total_compositor_cancels: u64,
}

/// W3C Pointer Events Level 3 Dispatcher.
///
/// Tracks concurrent multi-touch, stylus/pen, and mouse pointers; manages
/// pending and active pointer capture (`gotpointercapture`/`lostpointercapture`);
/// coalesces high-frequency motion samples (`getCoalescedEvents`) and extrapolates
/// kinematic predictions (`getPredictedEvents`); enforces CSS `touch-action`;
/// maps compatibility mouse events; and synthesizes 300ms-free clicks,
/// double-clicks, and long-presses.
#[derive(Debug)]
pub struct PointerEventDispatcher {
    pointers: HashMap<u32, PointerState>,
    motion_history: HashMap<u32, MotionHistory>,
    coalescing: CoalescingBuffer,
    click_synthesizer: ClickSynthesizer,
    prediction_count: usize,
    prediction_step_ms: f64,
    implicit_touch_capture: bool,
    emit_raw_updates: bool,
    next_seq: u64,
    total_pointer_events: u64,
    total_compat_mouse_events: u64,
    total_capture_grants: u64,
    total_capture_releases: u64,
    total_compositor_cancels: u64,
}

impl Default for PointerEventDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerEventDispatcher {
    /// Creates a new [`PointerEventDispatcher`] with mobile-optimized 300ms-free defaults.
    pub fn new() -> Self {
        Self::with_config(ClickSynthesisConfig::default())
    }

    /// Creates a new [`PointerEventDispatcher`] with a custom [`ClickSynthesisConfig`].
    pub fn with_config(click_config: ClickSynthesisConfig) -> Self {
        Self {
            pointers: HashMap::new(),
            motion_history: HashMap::new(),
            coalescing: CoalescingBuffer::default(),
            click_synthesizer: ClickSynthesizer::new(click_config),
            prediction_count: 2,
            prediction_step_ms: 8.333,
            implicit_touch_capture: false,
            emit_raw_updates: false,
            next_seq: 1,
            total_pointer_events: 0,
            total_compat_mouse_events: 0,
            total_capture_grants: 0,
            total_capture_releases: 0,
            total_compositor_cancels: 0,
        }
    }

    /// Configures predicted event extrapolation (`getPredictedEvents()`).
    pub fn set_prediction_config(&mut self, count: usize, step_ms: f64) {
        self.prediction_count = count.min(6);
        self.prediction_step_ms = step_ms.clamp(1.0, 33.333);
    }

    /// Enables or disables implicit pointer capture on touch `pointerdown`.
    pub fn set_implicit_touch_capture(&mut self, enabled: bool) {
        self.implicit_touch_capture = enabled;
    }

    /// Enables or disables `pointerrawupdate` emission when ingesting raw samples.
    pub fn set_emit_raw_updates(&mut self, enabled: bool) {
        self.emit_raw_updates = enabled;
    }

    /// Returns the tracked [`PointerState`] for `pointer_id`, if present.
    pub fn pointer_state(&self, pointer_id: u32) -> Option<&PointerState> {
        self.pointers.get(&pointer_id)
    }

    /// Returns the number of currently active (down) pointers.
    pub fn active_pointer_count(&self) -> usize {
        self.pointers.values().filter(|p| p.is_active).count()
    }

    /// Returns all currently active pointer IDs in ascending order.
    pub fn active_pointer_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .pointers
            .values()
            .filter(|p| p.is_active)
            .map(|p| p.pointer_id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Marks `pointerdown` as `preventDefault()`'d for `pointer_id`, suppressing
    /// compatibility mouse events for the remainder of that gesture per W3C Section 12.
    pub fn prevent_default_on_pointerdown(&mut self, pointer_id: u32) {
        if let Some(state) = self.pointers.get_mut(&pointer_id) {
            state.pointerdown_prevented = true;
        }
    }

    /// W3C `Element.setPointerCapture(pointerId)` — queues capture for `target_id`.
    /// `gotpointercapture` (and `lostpointercapture` if replacing another target)
    /// will be dispatched during pending pointer capture processing on the next event.
    pub fn set_pointer_capture(
        &mut self,
        pointer_id: u32,
        target_id: u64,
    ) -> Result<(), PointerCaptureError> {
        if target_id == 0 {
            return Err(PointerCaptureError::InvalidTarget);
        }
        let state = self
            .pointers
            .get_mut(&pointer_id)
            .ok_or(PointerCaptureError::NotFoundError)?;
        if !state.is_active {
            return Err(PointerCaptureError::InvalidStateError);
        }
        state.pending_capture_target = Some(target_id);
        Ok(())
    }

    /// W3C `Element.releasePointerCapture(pointerId)` — queues release if `target_id`
    /// currently holds or is pending capture for `pointer_id`.
    pub fn release_pointer_capture(
        &mut self,
        pointer_id: u32,
        target_id: u64,
    ) -> Result<(), PointerCaptureError> {
        let state = self
            .pointers
            .get_mut(&pointer_id)
            .ok_or(PointerCaptureError::NotFoundError)?;
        if state.pending_capture_target == Some(target_id)
            || state.active_capture_target == Some(target_id)
        {
            state.pending_capture_target = None;
        }
        Ok(())
    }

    /// W3C `Element.hasPointerCapture(pointerId)` — returns `true` if `target_id`
    /// is the pending pointer capture target override for `pointer_id` (W3C Section 10.4).
    pub fn has_pointer_capture(&self, pointer_id: u32, target_id: u64) -> bool {
        self.pointers
            .get(&pointer_id)
            .is_some_and(|s| s.pending_capture_target == Some(target_id))
    }

    /// Returns the effective active capture target for `pointer_id`, if any.
    pub fn active_capture_target(&self, pointer_id: u32) -> Option<u64> {
        self.pointers
            .get(&pointer_id)
            .and_then(|s| s.active_capture_target)
    }

    /// Dispatches a `pointerdown` contact/button press event.
    pub fn dispatch_pointer_down(&mut self, input: PointerInput) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();
        let is_primary = self.compute_is_primary(input.pointer_id, input.pointer_type);
        let chain = input.resolved_chain();
        let pressure = input.normalized_pressure();

        // Ensure pointer entry exists and emit over/enter if newly entering target.
        let prev_chain = self
            .pointers
            .get(&input.pointer_id)
            .map(|s| s.hover_chain.clone())
            .unwrap_or_default();

        let state = PointerState {
            pointer_id: input.pointer_id,
            pointer_type: input.pointer_type,
            is_primary,
            is_active: true,
            x: input.x,
            y: input.y,
            down_x: input.x,
            down_y: input.y,
            down_timestamp_ms: input.timestamp_ms,
            last_timestamp_ms: input.timestamp_ms,
            width: input.width.max(1.0),
            height: input.height.max(1.0),
            pressure,
            stylus: input.stylus,
            buttons: if input.buttons.is_empty() {
                input.button.to_mask()
            } else {
                input.buttons
            },
            modifiers: input.modifiers,
            hover_target: input.target_id,
            hover_chain: chain.clone(),
            active_capture_target: None,
            pending_capture_target: if self.implicit_touch_capture
                && input.pointer_type == PointerType::Touch
                && input.target_id != 0
            {
                Some(input.target_id)
            } else {
                None
            },
            touch_action: input.touch_action,
            pointerdown_prevented: false,
            claimed_by_compositor: false,
        };
        let state_snapshot = state.clone();
        self.pointers.insert(input.pointer_id, state);

        // Reset kinematic history for this stroke.
        let mut hist = MotionHistory::new(8);
        hist.push(input.to_sample());
        self.motion_history.insert(input.pointer_id, hist);

        // Emit pointerover / pointerenter boundary transitions.
        self.emit_boundary_transitions(&state_snapshot, &prev_chain, &chain, &mut out);

        // Process pending capture (if implicit touch capture was requested).
        self.process_pending_pointer_capture(input.pointer_id, &mut out);

        // Determine final delivery target (captured target overrides hit target).
        let delivery_target = self
            .pointers
            .get(&input.pointer_id)
            .and_then(|s| s.active_capture_target)
            .unwrap_or(input.target_id);

        let state_ref = self.pointers[&input.pointer_id].clone();
        let down_ev = self.build_pointer_event(
            &state_ref,
            PointerEventType::PointerDown,
            delivery_target,
            None,
            0.0,
            0.0,
            input.button,
            vec![input.to_sample()],
            Vec::new(),
        );
        self.push_pointer_event(&mut out, down_ev);

        // Compatibility mouse events for primary pointer (`mouseover` + `mousedown`).
        if state_ref.is_primary && !state_ref.pointerdown_prevented {
            self.push_compat_mouse(
                &mut out,
                MouseEventType::MouseDown,
                delivery_target,
                &state_ref,
                input.button,
            );
        }

        // Notify click synthesizer.
        self.click_synthesizer.on_pointer_down(
            state_ref.pointer_id,
            state_ref.pointer_type,
            state_ref.is_primary,
            delivery_target,
            state_ref.x,
            state_ref.y,
            input.button,
            state_ref.last_timestamp_ms,
        );

        out.touch_action_decision = Some(TouchActionDecision::DeliverToContent);
        out
    }

    /// Ingests a high-frequency motion sample (e.g. 120Hz/240Hz touch/stylus poll)
    /// into the coalescing buffer without immediately dispatching `pointermove`.
    /// Call [`Self::flush_frame`] at VSync to emit coalesced `pointermove` events
    /// carrying all intermediate samples in `get_coalesced_events()` and extrapolated
    /// points in `get_predicted_events()`.
    pub fn queue_raw_move(&mut self, input: PointerInput) -> Option<PointerEvent> {
        let raw_ev = if self.emit_raw_updates {
            let state = self.pointers.get(&input.pointer_id);
            let is_primary = state.map_or(true, |s| s.is_primary);
            let target = state
                .and_then(|s| s.active_capture_target)
                .unwrap_or(input.target_id);
            let prev_x = state.map_or(input.x, |s| s.x);
            let prev_y = state.map_or(input.y, |s| s.y);
            let seq = self.next_sequence();
            self.total_pointer_events += 1;
            Some(PointerEvent {
                event_type: PointerEventType::PointerRawUpdate,
                pointer_id: input.pointer_id,
                pointer_type: input.pointer_type,
                is_primary,
                target_id: target,
                related_target_id: None,
                x: input.x,
                y: input.y,
                movement_x: input.x - prev_x,
                movement_y: input.y - prev_y,
                width: input.width.max(1.0),
                height: input.height.max(1.0),
                pressure: input.normalized_pressure(),
                tangential_pressure: input.stylus.tangential_pressure,
                tilt_x: input.stylus.tilt_x,
                tilt_y: input.stylus.tilt_y,
                altitude_angle: input.stylus.altitude_angle,
                azimuth_angle: input.stylus.azimuth_angle,
                twist: input.stylus.twist,
                button: PointerButton::None,
                buttons: input.buttons,
                modifiers: input.modifiers,
                timestamp_ms: input.timestamp_ms,
                bubbles: true,
                cancelable: false,
                default_prevented: false,
                coalesced_events: vec![input.to_sample()],
                predicted_events: Vec::new(),
                sequence_id: seq,
            })
        } else {
            None
        };

        self.coalescing.push(input);
        raw_ev
    }

    /// Flushes all queued high-frequency moves at the VSync boundary, emitting one
    /// coalesced `pointermove` per pointer with full `coalesced_events` and
    /// `predicted_events`.
    pub fn flush_frame(&mut self) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();
        let pending = self.coalescing.drain_all();
        for batch in pending {
            let sub = self.dispatch_move_with_samples(batch.latest_input, batch.samples);
            out.extend(sub);
        }
        out
    }

    /// Returns the number of pointers with un-flushed coalesced moves.
    pub fn pending_coalesced_pointers(&self) -> usize {
        self.coalescing.pending_count()
    }

    /// Dispatches an immediate `pointermove` (including any previously queued
    /// coalesced samples for the same pointer).
    pub fn dispatch_pointer_move(&mut self, input: PointerInput) -> PointerDispatchOutput {
        let mut samples = match self.coalescing.take_pointer(input.pointer_id) {
            Some(batch) => batch.samples,
            None => Vec::new(),
        };
        samples.push(input.to_sample());
        self.dispatch_move_with_samples(input, samples)
    }

    /// Dispatches a `pointerup` contact/button release event, automatically flushing
    /// any pending coalesced moves first, releasing pointer capture, emitting
    /// compatibility `mouseup`, and synthesizing 300ms-free `click` / `dblclick`.
    pub fn dispatch_pointer_up(&mut self, input: PointerInput) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();

        // Flush any pending coalesced move before releasing.
        if let Some(batch) = self.coalescing.take_pointer(input.pointer_id) {
            let sub = self.dispatch_move_with_samples(batch.latest_input, batch.samples);
            out.extend(sub);
        }

        // Process any pending capture changes before pointerup.
        self.process_pending_pointer_capture(input.pointer_id, &mut out);

        let Some(prev_state) = self.pointers.get(&input.pointer_id).cloned() else {
            return out;
        };

        // If compositor already claimed this gesture, simply clean up state.
        if prev_state.claimed_by_compositor {
            self.pointers.remove(&input.pointer_id);
            self.motion_history.remove(&input.pointer_id);
            return out;
        }

        let delivery_target = prev_state.active_capture_target.unwrap_or(input.target_id);
        let dx = input.x - prev_state.x;
        let dy = input.y - prev_state.y;

        if let Some(state) = self.pointers.get_mut(&input.pointer_id) {
            state.x = input.x;
            state.y = input.y;
            state.pressure = 0.0;
            state.buttons = input.buttons;
            state.modifiers = input.modifiers;
            state.last_timestamp_ms = input.timestamp_ms;
            state.is_active = !input.buttons.is_empty();
        }

        let state_snapshot = self.pointers[&input.pointer_id].clone();
        let up_ev = self.build_pointer_event(
            &state_snapshot,
            PointerEventType::PointerUp,
            delivery_target,
            None,
            dx,
            dy,
            input.button,
            vec![input.to_sample()],
            Vec::new(),
        );
        self.push_pointer_event(&mut out, up_ev);

        // Compatibility mouse `mouseup` for primary pointer.
        if state_snapshot.is_primary && !state_snapshot.pointerdown_prevented {
            self.push_compat_mouse(
                &mut out,
                MouseEventType::MouseUp,
                delivery_target,
                &state_snapshot,
                input.button,
            );
        }

        // 300ms-free click / double-click / auxclick synthesis.
        let clicks = self.click_synthesizer.on_pointer_up(
            state_snapshot.pointer_id,
            delivery_target,
            state_snapshot.x,
            state_snapshot.y,
            state_snapshot.touch_action,
            state_snapshot.last_timestamp_ms,
        );
        out.click_results.extend(clicks);

        // Implicitly release pointer capture after `pointerup` per W3C spec.
        if state_snapshot.active_capture_target.is_some()
            || state_snapshot.pending_capture_target.is_some()
        {
            if let Some(state) = self.pointers.get_mut(&input.pointer_id) {
                state.pending_capture_target = None;
            }
            self.process_pending_pointer_capture(input.pointer_id, &mut out);
        }

        // For non-hover devices (touch), emit `pointerout` and `pointerleave` and remove pointer.
        if !state_snapshot.pointer_type.supports_hover() {
            let old_chain = state_snapshot.hover_chain.clone();
            self.emit_boundary_transitions(&state_snapshot, &old_chain, &[], &mut out);
            self.pointers.remove(&input.pointer_id);
            self.motion_history.remove(&input.pointer_id);
        }

        out
    }

    /// Dispatches a `pointercancel` event (e.g. OS gesture interruption, incoming call,
    /// or compositor pan/zoom takeover), releasing capture and cleaning up state.
    pub fn dispatch_pointer_cancel(
        &mut self,
        pointer_id: u32,
        timestamp_ms: f64,
    ) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();
        let _ = self.coalescing.take_pointer(pointer_id);
        self.click_synthesizer.on_pointer_cancel(pointer_id);

        let Some(mut state) = self.pointers.remove(&pointer_id) else {
            return out;
        };
        self.motion_history.remove(&pointer_id);

        state.is_active = false;
        state.pressure = 0.0;
        state.buttons = PointerButtons::NONE;
        state.last_timestamp_ms = timestamp_ms;

        let delivery_target = state.active_capture_target.unwrap_or(state.hover_target);
        let cancel_ev = self.build_pointer_event(
            &state,
            PointerEventType::PointerCancel,
            delivery_target,
            None,
            0.0,
            0.0,
            PointerButton::None,
            Vec::new(),
            Vec::new(),
        );
        self.push_pointer_event(&mut out, cancel_ev);

        if let Some(cap_target) = state.active_capture_target {
            let lost_ev = self.build_pointer_event(
                &state,
                PointerEventType::LostPointerCapture,
                cap_target,
                None,
                0.0,
                0.0,
                PointerButton::None,
                Vec::new(),
                Vec::new(),
            );
            self.push_pointer_event(&mut out, lost_ev);
            self.total_capture_releases += 1;
        }

        let old_chain = state.hover_chain.clone();
        self.emit_boundary_transitions(&state, &old_chain, &[], &mut out);
        out
    }

    /// Advances the dispatcher clock to `now_ms` (e.g. on each frame tick) to fire
    /// touch long-press `contextmenu` events once `long_press_ms` elapses.
    pub fn advance_time(&mut self, now_ms: f64) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();
        if let Some(lp) = self.click_synthesizer.advance_time(now_ms) {
            // Emit matching compatibility `contextmenu` event.
            if let Some(primary) = self
                .pointers
                .values()
                .find(|p| p.is_primary && p.is_active)
                .cloned()
            {
                self.push_compat_mouse(
                    &mut out,
                    MouseEventType::ContextMenu,
                    lp.target_id,
                    &primary,
                    PointerButton::Secondary,
                );
            }
            out.click_results.push(lp);
        }
        out
    }

    /// Returns a telemetry snapshot of pointer, capture, coalescing, and click counters.
    pub fn telemetry(&self) -> PointerTelemetrySnapshot {
        PointerTelemetrySnapshot {
            active_pointers: self.active_pointer_count(),
            captured_pointers: self
                .pointers
                .values()
                .filter(|p| p.active_capture_target.is_some())
                .count(),
            total_pointer_events: self.total_pointer_events,
            total_compat_mouse_events: self.total_compat_mouse_events,
            total_coalesced_samples_in: self.coalescing.total_ingested,
            total_coalesced_moves_out: self.coalescing.total_dispatched,
            total_clicks_synthesized: self.click_synthesizer.total_clicks,
            total_double_clicks_synthesized: self.click_synthesizer.total_double_clicks,
            total_long_presses_synthesized: self.click_synthesizer.total_long_presses,
            total_capture_grants: self.total_capture_grants,
            total_capture_releases: self.total_capture_releases,
            total_compositor_cancels: self.total_compositor_cancels,
        }
    }

    // ── Internal state-machine helpers ───────────────────────────────────────

    fn next_sequence(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        s
    }

    /// W3C Pointer Events Level 3 Section 5.1 primary pointer determination:
    /// - Mouse is always primary.
    /// - For Touch and Pen, a pointer is primary if it is already tracked as primary
    ///   or if no other active pointer of the same `PointerType` is currently primary.
    fn compute_is_primary(&self, pointer_id: u32, pointer_type: PointerType) -> bool {
        if pointer_type == PointerType::Mouse {
            return true;
        }
        if let Some(existing) = self.pointers.get(&pointer_id) {
            return existing.is_primary;
        }
        !self
            .pointers
            .values()
            .any(|p| p.pointer_type == pointer_type && p.is_active && p.is_primary)
    }

    fn dispatch_move_with_samples(
        &mut self,
        input: PointerInput,
        samples: Vec<CoalescedSample>,
    ) -> PointerDispatchOutput {
        let mut out = PointerDispatchOutput::default();

        // Ensure hovering mouse/pen pointer is registered even without prior pointerdown.
        if !self.pointers.contains_key(&input.pointer_id) {
            let is_primary = self.compute_is_primary(input.pointer_id, input.pointer_type);
            let chain = input.resolved_chain();
            let state = PointerState {
                pointer_id: input.pointer_id,
                pointer_type: input.pointer_type,
                is_primary,
                is_active: !input.buttons.is_empty(),
                x: input.x,
                y: input.y,
                down_x: input.x,
                down_y: input.y,
                down_timestamp_ms: input.timestamp_ms,
                last_timestamp_ms: input.timestamp_ms,
                width: input.width.max(1.0),
                height: input.height.max(1.0),
                pressure: input.normalized_pressure(),
                stylus: input.stylus,
                buttons: input.buttons,
                modifiers: input.modifiers,
                hover_target: input.target_id,
                hover_chain: chain.clone(),
                active_capture_target: None,
                pending_capture_target: None,
                touch_action: input.touch_action,
                pointerdown_prevented: false,
                claimed_by_compositor: false,
            };
            self.emit_boundary_transitions(&state, &[], &chain, &mut out);
            self.pointers.insert(input.pointer_id, state);
            self.motion_history
                .insert(input.pointer_id, MotionHistory::new(8));
        }

        // Process pending pointer capture before firing pointermove per W3C Section 10.3.
        self.process_pending_pointer_capture(input.pointer_id, &mut out);

        let prev_state = self.pointers[&input.pointer_id].clone();
        if prev_state.claimed_by_compositor {
            out.touch_action_decision = Some(TouchActionDecision::CompositorClaimed {
                pointer_id: input.pointer_id,
            });
            return out;
        }

        // Update click synthesizer slop check.
        self.click_synthesizer
            .on_pointer_move(input.pointer_id, input.x, input.y);

        // CSS `touch-action` compositor pan arbitration for uncaptured active touch pointers.
        if prev_state.pointer_type == PointerType::Touch
            && prev_state.is_active
            && prev_state.active_capture_target.is_none()
            && !prev_state.pointerdown_prevented
        {
            let drag_dx = input.x - prev_state.down_x;
            let drag_dy = input.y - prev_state.down_y;
            let drag_dist = (drag_dx * drag_dx + drag_dy * drag_dy).sqrt();
            if drag_dist >= self.click_synthesizer.config.pan_slop_px
                && prev_state.touch_action.allows_pan_delta(drag_dx, drag_dy)
            {
                if let Some(s) = self.pointers.get_mut(&input.pointer_id) {
                    s.claimed_by_compositor = true;
                }
                self.total_compositor_cancels += 1;
                let cancel_out = self.dispatch_pointer_cancel(input.pointer_id, input.timestamp_ms);
                out.extend(cancel_out);
                out.touch_action_decision = Some(TouchActionDecision::CompositorClaimed {
                    pointer_id: input.pointer_id,
                });
                return out;
            }
        }

        // Record coalesced samples into kinematic history and compute predicted samples.
        let hist = self
            .motion_history
            .entry(input.pointer_id)
            .or_insert_with(|| MotionHistory::new(8));
        for s in &samples {
            hist.push(*s);
        }
        let predicted = hist.predict(self.prediction_count, self.prediction_step_ms);

        let dx = input.x - prev_state.x;
        let dy = input.y - prev_state.y;
        let new_chain = input.resolved_chain();
        let delivery_target = prev_state.active_capture_target.unwrap_or(input.target_id);

        if let Some(state) = self.pointers.get_mut(&input.pointer_id) {
            state.x = input.x;
            state.y = input.y;
            state.width = input.width.max(1.0);
            state.height = input.height.max(1.0);
            state.pressure = input.normalized_pressure();
            state.stylus = input.stylus;
            state.buttons = input.buttons;
            state.modifiers = input.modifiers;
            state.last_timestamp_ms = input.timestamp_ms;
            state.hover_target = input.target_id;
            state.hover_chain = new_chain.clone();
        }

        let updated_state = self.pointers[&input.pointer_id].clone();

        // Only fire over/out/enter/leave boundary transitions if pointer is NOT captured.
        if updated_state.active_capture_target.is_none()
            && prev_state.hover_chain != updated_state.hover_chain
        {
            self.emit_boundary_transitions(
                &updated_state,
                &prev_state.hover_chain,
                &updated_state.hover_chain,
                &mut out,
            );
        }

        let move_ev = self.build_pointer_event(
            &updated_state,
            PointerEventType::PointerMove,
            delivery_target,
            None,
            dx,
            dy,
            PointerButton::None,
            samples,
            predicted,
        );
        self.push_pointer_event(&mut out, move_ev);

        // Compatibility mouse `mousemove` for primary pointer.
        if updated_state.is_primary && !updated_state.pointerdown_prevented {
            self.push_compat_mouse(
                &mut out,
                MouseEventType::MouseMove,
                delivery_target,
                &updated_state,
                PointerButton::None,
            );
        }

        out.touch_action_decision = Some(TouchActionDecision::DeliverToContent);
        out
    }

    /// W3C Pointer Events Level 3 Section 10.3: Process Pending Pointer Capture.
    /// Emits `lostpointercapture` on the previous capture target (if any) and
    /// `gotpointercapture` on the new capture target (if any).
    fn process_pending_pointer_capture(
        &mut self,
        pointer_id: u32,
        out: &mut PointerDispatchOutput,
    ) {
        let Some(state) = self.pointers.get(&pointer_id).cloned() else {
            return;
        };
        if state.active_capture_target == state.pending_capture_target {
            return;
        }

        if let Some(old_target) = state.active_capture_target {
            let lost_ev = self.build_pointer_event(
                &state,
                PointerEventType::LostPointerCapture,
                old_target,
                None,
                0.0,
                0.0,
                PointerButton::None,
                Vec::new(),
                Vec::new(),
            );
            self.push_pointer_event(out, lost_ev);
            self.total_capture_releases += 1;
        }

        if let Some(s) = self.pointers.get_mut(&pointer_id) {
            s.active_capture_target = state.pending_capture_target;
        }

        if let Some(new_target) = state.pending_capture_target {
            let updated = self.pointers[&pointer_id].clone();
            let got_ev = self.build_pointer_event(
                &updated,
                PointerEventType::GotPointerCapture,
                new_target,
                None,
                0.0,
                0.0,
                PointerButton::None,
                Vec::new(),
                Vec::new(),
            );
            self.push_pointer_event(out, got_ev);
            self.total_capture_grants += 1;
        }
    }

    /// Emits `pointerout` / `pointerleave` and `pointerover` / `pointerenter`
    /// along the diverging ancestor chains `[root, ..., target]`.
    fn emit_boundary_transitions(
        &mut self,
        state: &PointerState,
        old_chain: &[u64],
        new_chain: &[u64],
        out: &mut PointerDispatchOutput,
    ) {
        if old_chain == new_chain {
            return;
        }
        let common_len = old_chain
            .iter()
            .zip(new_chain.iter())
            .take_while(|(a, b)| a == b)
            .count();

        let old_leaf = old_chain.last().copied();
        let new_leaf = new_chain.last().copied();

        if let Some(old_id) = old_leaf {
            let out_ev = self.build_pointer_event(
                state,
                PointerEventType::PointerOut,
                old_id,
                new_leaf,
                0.0,
                0.0,
                PointerButton::None,
                Vec::new(),
                Vec::new(),
            );
            self.push_pointer_event(out, out_ev);
            // Non-bubbling pointerleave from deepest exited node up to LCA.
            for &node_id in old_chain[common_len..].iter().rev() {
                let leave_ev = self.build_pointer_event(
                    state,
                    PointerEventType::PointerLeave,
                    node_id,
                    new_leaf,
                    0.0,
                    0.0,
                    PointerButton::None,
                    Vec::new(),
                    Vec::new(),
                );
                self.push_pointer_event(out, leave_ev);
            }
        }

        if let Some(new_id) = new_leaf {
            let over_ev = self.build_pointer_event(
                state,
                PointerEventType::PointerOver,
                new_id,
                old_leaf,
                0.0,
                0.0,
                PointerButton::None,
                Vec::new(),
                Vec::new(),
            );
            self.push_pointer_event(out, over_ev);
            // Non-bubbling pointerenter from LCA down to deepest entered node.
            for &node_id in &new_chain[common_len..] {
                let enter_ev = self.build_pointer_event(
                    state,
                    PointerEventType::PointerEnter,
                    node_id,
                    old_leaf,
                    0.0,
                    0.0,
                    PointerButton::None,
                    Vec::new(),
                    Vec::new(),
                );
                self.push_pointer_event(out, enter_ev);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_pointer_event(
        &mut self,
        state: &PointerState,
        event_type: PointerEventType,
        target_id: u64,
        related_target_id: Option<u64>,
        movement_x: f32,
        movement_y: f32,
        button: PointerButton,
        coalesced_events: Vec<CoalescedSample>,
        predicted_events: Vec<PredictedSample>,
    ) -> PointerEvent {
        let seq = self.next_sequence();
        PointerEvent {
            event_type,
            pointer_id: state.pointer_id,
            pointer_type: state.pointer_type,
            is_primary: state.is_primary,
            target_id,
            related_target_id,
            x: state.x,
            y: state.y,
            movement_x,
            movement_y,
            width: state.width,
            height: state.height,
            pressure: state.pressure,
            tangential_pressure: state.stylus.tangential_pressure,
            tilt_x: state.stylus.tilt_x,
            tilt_y: state.stylus.tilt_y,
            altitude_angle: state.stylus.altitude_angle,
            azimuth_angle: state.stylus.azimuth_angle,
            twist: state.stylus.twist,
            button,
            buttons: state.buttons,
            modifiers: state.modifiers,
            timestamp_ms: state.last_timestamp_ms,
            bubbles: event_type.bubbles(),
            cancelable: event_type.cancelable(),
            default_prevented: false,
            coalesced_events,
            predicted_events,
            sequence_id: seq,
        }
    }

    fn push_pointer_event(&mut self, out: &mut PointerDispatchOutput, ev: PointerEvent) {
        self.total_pointer_events += 1;
        out.pointer_events.push(ev);
    }

    fn push_compat_mouse(
        &mut self,
        out: &mut PointerDispatchOutput,
        event_type: MouseEventType,
        target_id: u64,
        state: &PointerState,
        button: PointerButton,
    ) {
        self.total_compat_mouse_events += 1;
        out.compat_mouse_events.push(CompatMouseEvent {
            event_type,
            target_id,
            x: state.x,
            y: state.y,
            button,
            buttons: state.buttons,
            modifiers: state.modifiers,
            timestamp_ms: state.last_timestamp_ms,
            source_pointer_id: state.pointer_id,
        });
    }
}
