//! Pan-Indian Complex Script Shaper & OpenType `GPOS` Mark Attachment Engine (`#![forbid(unsafe_code)]`).
//!
//! Supports all nine major Brahmic / Indic scripts of India:
//! - **Devanagari** (`U+0900..=U+097F`, OpenType `dev2` / `deva`)
//! - **Bengali / Assamese** (`U+0980..=U+09FF`, OpenType `bng2` / `beng`)
//! - **Gurmukhi / Punjabi** (`U+0A00..=U+0A7F`, OpenType `gur2` / `guru`)
//! - **Gujarati** (`U+0A80..=U+0AFF`, OpenType `gjr2` / `gujr`)
//! - **Odia / Oriya** (`U+0B00..=U+0B7F`, OpenType `ory2` / `orya`)
//! - **Tamil** (`U+0B80..=U+0BFF`, OpenType `tml2` / `taml`)
//! - **Telugu** (`U+0C00..=U+0C7F`, OpenType `tel2` / `telu`)
//! - **Kannada** (`U+0C80..=U+0CFF`, OpenType `knd2` / `knda`)
//! - **Malayalam** (`U+0D00..=U+0D7F`, OpenType `mlm2` / `mlym`)
//!
//! Pipeline stages (following the OpenType Indic Shaping Engine / HarfBuzz `indic` shaper):
//! 1. **Script Detection & Run Segmentation** — splits mixed Unicode text into script-homogeneous runs.
//! 2. **Canonical Two-Part Vowel Decomposition** — splits circumfix/two-part matras (e.g., Bengali `ো`,
//!    Tamil `ொ`/`ோ`/`ௌ`, Malayalam `ൊ`/`ോ`/`ௌ`, Odia `ୋ`/`ୌ`, Kannada `ೊ`/`ೋ`/`ೈ`, Telugu `ై`)
//!    into their left/pre-base and right/above/post-base components.
//! 3. **Malayalam Chillu & Script Normalization** — recognizes atomic Unicode 5.1 chillus (`U+0D7A..=U+0D7F`)
//!    and canonicalizes legacy `C + Virama + ZWJ` chillu sequences.
//! 4. **Syllable (Akshara) Clustering** — groups code points into valid consonant clusters, standalone
//!    vowels, broken clusters, and symbol runs.
//! 5. **Base Consonant Selection & Visual Reordering**:
//!    - Locates the base consonant in each cluster (accounting for post-base / below-base forms and
//!      explicit halant/ZWJ/ZWNJ controls).
//!    - Reorders pre-base vowel signs (`MatraPosition::PreBase`) to the visual start of the syllable
//!      or before the base consonant according to script rules.
//!    - Reorders Reph (`Ra + Virama`) from syllable-initial position to its visual target (after base,
//!      after post-base consonant, or after matra depending on script).
//!    - Detects Rakar (`Virama + Ra`) and script-specific post-base forms (e.g., Bengali Ya-phala,
//!      Gurmukhi Pairin-Haha/Rara/Vava, Malayalam/Kannada/Telugu post-base forms).
//! 6. **OpenType Feature Tag Assignment** — assigns `nukt`, `akhn`, `rphf`, `rkrf`, `pref`, `blwf`,
//!    `abvf`, `half`, `pstf`, `vatu`, `cjct`, `init`, `pres`, `abvs`, `blws`, `psts`, `haln` masks.
//! 7. **OpenType `GPOS` Mark-to-Base (Type 4) & Mark-to-Mark (Type 6) Positioning** — full binary
//!    OpenType `GPOS` table parser (Coverage Formats 1 & 2, Anchor Formats 1/2/3, MarkArray,
//!    BaseArray, Mark2Array) and mark-attachment layout engine computing exact `(x_offset, y_offset)`
//!    deltas for combining matras, nuktas, bindus, and stacked marks.
#![forbid(unsafe_code)]

use std::collections::HashMap;

// ─────────────────────────────────────────────────────────────────────────────
// 1. Indic Script Identification & Per-Script Metadata
// ─────────────────────────────────────────────────────────────────────────────

/// The nine major Indic scripts supported by the pan-Indian shaper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicScript {
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Odia,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
}

/// Where a script visually places a syllable-initial Reph (`Ra + Virama`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RephPosition {
    /// Script does not form a reordering Reph (Gurmukhi, Tamil).
    None,
    /// Visual Reph moves immediately after the base consonant (e.g. Devanagari/Gujarati before post-matra
    /// or after post-matra depending on matra class; classic Indic2 `AfterMain` / `AfterPost`).
    AfterMain,
    /// Visual Reph moves after post-base consonants and above/below matras (Devanagari, Gujarati, Bengali, Odia).
    AfterPost,
    /// Visual Reph moves after the entire syllable including spacing matras (Telugu, Kannada).
    AfterSub,
    /// Malayalam uses dot-reph (`U+0D4E`) or stays before main in modern orthography.
    BeforeMain,
}

/// How Reph is triggered at the start of a syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RephMode {
    /// No Reph reordering.
    None,
    /// Implicit: `Ra + Virama` before another consonant forms Reph (Devanagari, Bengali, Gujarati, Odia, Kannada, Telugu).
    Implicit,
    /// Explicit / Log-reph: Malayalam `U+0D4E` or `Ra + Virama + ZWJ` (when not chillu).
    LogReph,
}

/// Where pre-base vowel signs (`MatraPosition::PreBase`) visually land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreBaseMatraPlacement {
    /// Moves to the very beginning of the orthographic syllable (Devanagari, Bengali, Gujarati, Gurmukhi, Odia).
    BeforeSyllable,
    /// Moves immediately before the base consonant (Tamil, Malayalam, where half-forms don't precede the matra).
    BeforeBase,
}

/// Per-script shaping configuration table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptConfig {
    pub script: IndicScript,
    /// Modern OpenType v2 script tag (e.g. `b"dev2"`).
    pub ot_tag_v2: [u8; 4],
    /// Legacy OpenType v1 script tag (e.g. `b"deva"`).
    pub ot_tag_v1: [u8; 4],
    /// Unicode block start.
    pub block_start: u32,
    /// Unicode block end (inclusive).
    pub block_end: u32,
    /// Primary virama / halant code point.
    pub virama: char,
    /// Primary consonant `Ra` code point.
    pub ra: char,
    /// Nukta code point (if the script has one).
    pub nukta: Option<char>,
    /// Reph formation mode.
    pub reph_mode: RephMode,
    /// Reph visual target position.
    pub reph_pos: RephPosition,
    /// Pre-base matra visual placement rule.
    pub pre_matra_placement: PreBaseMatraPlacement,
    /// Whether the script uses half-forms (`half` feature) for pre-base consonants.
    pub has_half_forms: bool,
    /// Whether the script has a pre-base consonant form (`pref`, e.g., Malayalam Ra, Kannada/Telugu).
    pub has_pref: bool,
}

impl IndicScript {
    /// Detects which Indic script a Unicode scalar value belongs to, if any.
    #[inline]
    pub fn from_char(c: char) -> Option<Self> {
        match c as u32 {
            0x0900..=0x097F | 0xA8E0..=0xA8FF => Some(Self::Devanagari),
            0x0980..=0x09FF => Some(Self::Bengali),
            0x0A00..=0x0A7F => Some(Self::Gurmukhi),
            0x0A80..=0x0AFF => Some(Self::Gujarati),
            0x0B00..=0x0B7F => Some(Self::Odia),
            0x0B80..=0x0BFF => Some(Self::Tamil),
            0x0C00..=0x0C7F => Some(Self::Telugu),
            0x0C80..=0x0CFF => Some(Self::Kannada),
            0x0D00..=0x0D7F => Some(Self::Malayalam),
            _ => None,
        }
    }

    /// Returns all nine supported Indic scripts.
    pub const fn all() -> [Self; 9] {
        [
            Self::Devanagari,
            Self::Bengali,
            Self::Gurmukhi,
            Self::Gujarati,
            Self::Odia,
            Self::Tamil,
            Self::Telugu,
            Self::Kannada,
            Self::Malayalam,
        ]
    }

    /// Returns the static shaping configuration for this script.
    pub const fn config(self) -> ScriptConfig {
        match self {
            Self::Devanagari => ScriptConfig {
                script: Self::Devanagari,
                ot_tag_v2: *b"dev2",
                ot_tag_v1: *b"deva",
                block_start: 0x0900,
                block_end: 0x097F,
                virama: '\u{094D}',
                ra: '\u{0930}',
                nukta: Some('\u{093C}'),
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterPost,
                pre_matra_placement: PreBaseMatraPlacement::BeforeSyllable,
                has_half_forms: true,
                has_pref: false,
            },
            Self::Bengali => ScriptConfig {
                script: Self::Bengali,
                ot_tag_v2: *b"bng2",
                ot_tag_v1: *b"beng",
                block_start: 0x0980,
                block_end: 0x09FF,
                virama: '\u{09CD}',
                ra: '\u{09B0}',
                nukta: Some('\u{09BC}'),
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterPost,
                pre_matra_placement: PreBaseMatraPlacement::BeforeSyllable,
                has_half_forms: true,
                has_pref: false,
            },
            Self::Gurmukhi => ScriptConfig {
                script: Self::Gurmukhi,
                ot_tag_v2: *b"gur2",
                ot_tag_v1: *b"guru",
                block_start: 0x0A00,
                block_end: 0x0A7F,
                virama: '\u{0A4D}',
                ra: '\u{0A30}',
                nukta: Some('\u{0A3C}'),
                reph_mode: RephMode::None,
                reph_pos: RephPosition::None,
                pre_matra_placement: PreBaseMatraPlacement::BeforeSyllable,
                has_half_forms: false,
                has_pref: false,
            },
            Self::Gujarati => ScriptConfig {
                script: Self::Gujarati,
                ot_tag_v2: *b"gjr2",
                ot_tag_v1: *b"gujr",
                block_start: 0x0A80,
                block_end: 0x0AFF,
                virama: '\u{0ACD}',
                ra: '\u{0AB0}',
                nukta: Some('\u{0ABC}'),
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterPost,
                pre_matra_placement: PreBaseMatraPlacement::BeforeSyllable,
                has_half_forms: true,
                has_pref: false,
            },
            Self::Odia => ScriptConfig {
                script: Self::Odia,
                ot_tag_v2: *b"ory2",
                ot_tag_v1: *b"orya",
                block_start: 0x0B00,
                block_end: 0x0B7F,
                virama: '\u{0B4D}',
                ra: '\u{0B30}',
                nukta: Some('\u{0B3C}'),
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterMain,
                pre_matra_placement: PreBaseMatraPlacement::BeforeSyllable,
                has_half_forms: false,
                has_pref: false,
            },
            Self::Tamil => ScriptConfig {
                script: Self::Tamil,
                ot_tag_v2: *b"tml2",
                ot_tag_v1: *b"taml",
                block_start: 0x0B80,
                block_end: 0x0BFF,
                virama: '\u{0BCD}',
                ra: '\u{0BB0}',
                nukta: None,
                reph_mode: RephMode::None,
                reph_pos: RephPosition::None,
                pre_matra_placement: PreBaseMatraPlacement::BeforeBase,
                has_half_forms: false,
                has_pref: false,
            },
            Self::Telugu => ScriptConfig {
                script: Self::Telugu,
                ot_tag_v2: *b"tel2",
                ot_tag_v1: *b"telu",
                block_start: 0x0C00,
                block_end: 0x0C7F,
                virama: '\u{0C4D}',
                ra: '\u{0C30}',
                nukta: None,
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterPost,
                pre_matra_placement: PreBaseMatraPlacement::BeforeBase,
                has_half_forms: false,
                has_pref: false,
            },
            Self::Kannada => ScriptConfig {
                script: Self::Kannada,
                ot_tag_v2: *b"knd2",
                ot_tag_v1: *b"knda",
                block_start: 0x0C80,
                block_end: 0x0CFF,
                virama: '\u{0CCD}',
                ra: '\u{0CB0}',
                nukta: Some('\u{0CBC}'),
                reph_mode: RephMode::Implicit,
                reph_pos: RephPosition::AfterSub,
                pre_matra_placement: PreBaseMatraPlacement::BeforeBase,
                has_half_forms: false,
                has_pref: false,
            },
            Self::Malayalam => ScriptConfig {
                script: Self::Malayalam,
                ot_tag_v2: *b"mlm2",
                ot_tag_v1: *b"mlym",
                block_start: 0x0D00,
                block_end: 0x0D7F,
                virama: '\u{0D4D}',
                ra: '\u{0D30}',
                nukta: None,
                reph_mode: RephMode::LogReph,
                reph_pos: RephPosition::BeforeMain,
                pre_matra_placement: PreBaseMatraPlacement::BeforeBase,
                has_half_forms: false,
                has_pref: true,
            },
        }
    }

    /// Returns `true` if `c` is a script-specific alternate Ra (e.g. Bengali/Assamese `ৰ` U+09F0,
    /// Devanagari `ऱ` U+0931).
    #[inline]
    pub fn is_ra_char(self, c: char) -> bool {
        if c == self.config().ra {
            return true;
        }
        match self {
            Self::Bengali => c == '\u{09F0}', // Assamese Ra
            Self::Devanagari => c == '\u{0931}',
            _ => false,
        }
    }
}

/// Detects the dominant Indic script in a string (first Indic character encountered).
pub fn detect_indic_script(text: &str) -> Option<IndicScript> {
    text.chars().find_map(IndicScript::from_char)
}

/// A contiguous run of text belonging to one Indic script (or `None` for non-Indic text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRun {
    pub script: Option<IndicScript>,
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: String,
}

/// Splits arbitrary Unicode text into script-homogeneous runs, keeping ZWJ (`U+200D`),
/// ZWNJ (`U+200C`), and dotted circle (`U+25CC`) attached to the preceding Indic run.
pub fn segment_script_runs(text: &str) -> Vec<ScriptRun> {
    let mut runs: Vec<ScriptRun> = Vec::new();
    let mut current_script: Option<IndicScript> = None;
    let mut current_start: usize = 0;
    let mut started = false;

    for (byte_idx, ch) in text.char_indices() {
        let ch_script = match IndicScript::from_char(ch) {
            Some(s) => Some(s),
            None if matches!(ch, '\u{200C}' | '\u{200D}' | '\u{25CC}') && started => current_script,
            None => None,
        };
        if !started {
            current_script = ch_script;
            current_start = byte_idx;
            started = true;
        } else if ch_script != current_script {
            runs.push(ScriptRun {
                script: current_script,
                byte_start: current_start,
                byte_end: byte_idx,
                text: text[current_start..byte_idx].to_string(),
            });
            current_script = ch_script;
            current_start = byte_idx;
        }
    }
    if started && current_start < text.len() {
        runs.push(ScriptRun {
            script: current_script,
            byte_start: current_start,
            byte_end: text.len(),
            text: text[current_start..].to_string(),
        });
    }
    runs
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. Indic Syllabic & Positional Classification Tables
// ─────────────────────────────────────────────────────────────────────────────

/// Unicode Indic Syllabic Category (simplified for OpenType Indic2 shaping).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicCategory {
    Consonant,
    /// Consonant `Ra` (candidate for Reph / Rakar).
    Ra,
    /// Atomic dead consonant / chillu (e.g. Malayalam `U+0D7A..=U+0D7F`, Bengali Khanda Ta `U+09CE`).
    ConsonantDead,
    /// Independent vowel (e.g. अ, আ, ਅ, અ, ଅ, அ, అ, ಅ, അ).
    IndependentVowel,
    /// Dependent vowel sign (matra).
    DependentVowel,
    /// Virama / Halant / Chandrakkala / Pulli.
    Virama,
    /// Nukta diacritic.
    Nukta,
    /// Anusvara / Chandrabindu / Bindi / Tippi.
    Bindu,
    /// Visarga.
    Visarga,
    /// Malayalam dot-reph (`U+0D4E`) or similar explicit reph.
    DotReph,
    /// Gurmukhi Addak (`U+0A71`) gemination mark.
    GeminationMark,
    /// Zero Width Joiner (`U+200D`).
    Zwj,
    /// Zero Width Non-Joiner (`U+200C`).
    Zwnj,
    /// Dotted circle (`U+25CC`).
    DottedCircle,
    /// Indic digits and punctuation.
    Symbol,
    /// Non-Indic or unclassified character.
    Other,
}

/// Visual position of a dependent vowel sign (matra) relative to its base consonant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatraPosition {
    /// Rendered visually to the left of the base/syllable (e.g. Devanagari `ि`, Bengali `ি`/`ে`, Tamil `ெ`/`ே`/`ை`).
    PreBase,
    /// Rendered visually to the right of the base (e.g. `ा`, `ी`, `া`, `ா`).
    PostBase,
    /// Rendered above the base (e.g. `े`, `ै`, `ੇ`, `ੈ`).
    AboveBase,
    /// Rendered below the base (e.g. `ु`, `ू`, `ृ`, `ੁ`, `ੂ`).
    BelowBase,
    /// Two-part split matra (must be canonically decomposed before reordering).
    TwoPart,
}

/// Subjoined / post-base / pre-base form behavior of a consonant when preceded by Virama.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConjoiningForm {
    /// Standard half-form or conjunct.
    Default,
    /// Forms a post-base glyph (`pstf`), e.g. Bengali Ya-phala (`য`), Gurmukhi Ya (`ਯ`), Odia Ya (`ଯ`), Malayalam Ya/Va (`യ`/`വ`).
    PostBase,
    /// Forms a below-base glyph (`blwf`), e.g. Rakar (`र`), Gurmukhi Haha/Rara/Vava (`ਹ`/`ਰ`/`ਵ`), Telugu/Kannada/Odia below-forms.
    BelowBase,
    /// Forms a pre-base glyph (`pref`), e.g. Malayalam `ര` (Ra) in post-virama position.
    PreBase,
}

/// Classifies a Unicode character into its `IndicCategory` for a given `IndicScript`.
pub fn classify_indic_char(c: char, script: IndicScript) -> IndicCategory {
    if c == '\u{200D}' {
        return IndicCategory::Zwj;
    }
    if c == '\u{200C}' {
        return IndicCategory::Zwnj;
    }
    if c == '\u{25CC}' {
        return IndicCategory::DottedCircle;
    }

    let u = c as u32;
    let cfg = script.config();
    if c == cfg.virama {
        return IndicCategory::Virama;
    }
    if cfg.nukta == Some(c) {
        return IndicCategory::Nukta;
    }
    if script.is_ra_char(c) {
        return IndicCategory::Ra;
    }

    match script {
        IndicScript::Devanagari => match u {
            0x0900..=0x0902 => IndicCategory::Bindu,
            0x0903 => IndicCategory::Visarga,
            0x0904..=0x0914 | 0x0960..=0x0961 | 0x0972..=0x0977 => IndicCategory::IndependentVowel,
            0x0915..=0x0939 | 0x0958..=0x095F | 0x0978..=0x097F => IndicCategory::Consonant,
            0x093A..=0x093B | 0x093E..=0x094C | 0x094E..=0x094F | 0x0955..=0x0957 | 0x0962..=0x0963 => {
                IndicCategory::DependentVowel
            }
            0x093D | 0x0950..=0x0954 | 0x0964..=0x0971 => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Bengali => match u {
            0x0980..=0x0982 => IndicCategory::Bindu,
            0x0983 => IndicCategory::Visarga,
            0x0985..=0x0994 | 0x09E0..=0x09E1 => IndicCategory::IndependentVowel,
            0x09CE => IndicCategory::ConsonantDead, // Khanda Ta
            0x0995..=0x09B9 | 0x09DC..=0x09DF | 0x09F1 => IndicCategory::Consonant,
            0x09BE..=0x09CC | 0x09D7 | 0x09E2..=0x09E3 => IndicCategory::DependentVowel,
            0x09BD | 0x09E6..=0x09EF | 0x09F2..=0x09FE => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Gurmukhi => match u {
            0x0A01..=0x0A02 | 0x0A70 => IndicCategory::Bindu, // Adak Bindi, Bindi, Tippi
            0x0A03 => IndicCategory::Visarga,
            0x0A71 => IndicCategory::GeminationMark, // Addak
            0x0A05..=0x0A14 | 0x0A72..=0x0A73 => IndicCategory::IndependentVowel,
            0x0A15..=0x0A39 | 0x0A59..=0x0A5E => IndicCategory::Consonant,
            0x0A3E..=0x0A4C | 0x0A51 | 0x0A75 => IndicCategory::DependentVowel,
            0x0A66..=0x0A6F | 0x0A74 | 0x0A76 => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Gujarati => match u {
            0x0A81..=0x0A82 => IndicCategory::Bindu,
            0x0A83 => IndicCategory::Visarga,
            0x0A85..=0x0A94 | 0x0AE0..=0x0AE1 => IndicCategory::IndependentVowel,
            0x0A95..=0x0AB9 | 0x0AF9 => IndicCategory::Consonant,
            0x0ABE..=0x0ACC | 0x0AE2..=0x0AE3 | 0x0AFA..=0x0AFF => IndicCategory::DependentVowel,
            0x0ABD | 0x0AD0 | 0x0AE6..=0x0AF8 => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Odia => match u {
            0x0B01..=0x0B02 => IndicCategory::Bindu,
            0x0B03 => IndicCategory::Visarga,
            0x0B05..=0x0B14 | 0x0B60..=0x0B61 => IndicCategory::IndependentVowel,
            0x0B15..=0x0B39 | 0x0B5C..=0x0B5F | 0x0B71 => IndicCategory::Consonant,
            0x0B3E..=0x0B4C | 0x0B55..=0x0B57 | 0x0B62..=0x0B63 => IndicCategory::DependentVowel,
            0x0B3D | 0x0B66..=0x0B70 | 0x0B72..=0x0B77 => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Tamil => match u {
            0x0B82 => IndicCategory::Bindu,
            0x0B83 => IndicCategory::Visarga, // Aytham
            0x0B85..=0x0B94 => IndicCategory::IndependentVowel,
            0x0B95..=0x0BB9 => IndicCategory::Consonant,
            0x0BBE..=0x0BCC | 0x0BD7 => IndicCategory::DependentVowel,
            0x0BD0 | 0x0BE6..=0x0BFA => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Telugu => match u {
            0x0C00..=0x0C02 | 0x0C04 => IndicCategory::Bindu,
            0x0C03 => IndicCategory::Visarga,
            0x0C05..=0x0C14 | 0x0C60..=0x0C61 => IndicCategory::IndependentVowel,
            0x0C15..=0x0C39 | 0x0C58..=0x0C5A => IndicCategory::Consonant,
            0x0C3E..=0x0C4C | 0x0C55..=0x0C56 | 0x0C62..=0x0C63 => IndicCategory::DependentVowel,
            0x0C3C..=0x0C3D | 0x0C66..=0x0C7F => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Kannada => match u {
            0x0C80..=0x0C82 => IndicCategory::Bindu,
            0x0C83 => IndicCategory::Visarga,
            0x0C85..=0x0C94 | 0x0CE0..=0x0CE1 => IndicCategory::IndependentVowel,
            0x0C95..=0x0CB9 | 0x0CDD..=0x0CDE => IndicCategory::Consonant,
            0x0CBE..=0x0CCC | 0x0CD5..=0x0CD6 | 0x0CE2..=0x0CE3 => IndicCategory::DependentVowel,
            0x0CBD | 0x0CE6..=0x0CF3 => IndicCategory::Symbol,
            _ => IndicCategory::Other,
        },
        IndicScript::Malayalam => match u {
            0x0D00..=0x0D02 => IndicCategory::Bindu,
            0x0D03 => IndicCategory::Visarga,
            0x0D4E => IndicCategory::DotReph,
            0x0D7A..=0x0D7F => IndicCategory::ConsonantDead, // Atomic chillus: ൺ ൻ ർ ൽ ൾ ൿ
            0x0D04..=0x0D14 | 0x0D5F..=0x0D61 => IndicCategory::IndependentVowel,
            0x0D15..=0x0D3A => IndicCategory::Consonant,
            0x0D3E..=0x0D4C | 0x0D57 | 0x0D62..=0x0D63 => IndicCategory::DependentVowel,
            0x0D3B..=0x0D3D | 0x0D4F..=0x0D56 | 0x0D58..=0x0D5E | 0x0D66..=0x0D79 => {
                IndicCategory::Symbol
            }
            _ => IndicCategory::Other,
        },
    }
}

/// Returns the visual placement category of a dependent vowel sign (matra).
pub fn matra_position(c: char, script: IndicScript) -> Option<MatraPosition> {
    let u = c as u32;
    match script {
        IndicScript::Devanagari => match u {
            0x093F | 0x094E => Some(MatraPosition::PreBase),
            0x093E | 0x0940 | 0x0949..=0x094C | 0x094F | 0x093B => Some(MatraPosition::PostBase),
            0x093A | 0x0945..=0x0948 | 0x0955 => Some(MatraPosition::AboveBase),
            0x0941..=0x0944 | 0x0956..=0x0957 | 0x0962..=0x0963 => Some(MatraPosition::BelowBase),
            _ => None,
        },
        IndicScript::Bengali => match u {
            0x09BF | 0x09C7 | 0x09C8 => Some(MatraPosition::PreBase),
            0x09BE | 0x09C0 | 0x09D7 => Some(MatraPosition::PostBase),
            0x09C1..=0x09C4 | 0x09E2..=0x09E3 => Some(MatraPosition::BelowBase),
            0x09CB | 0x09CC => Some(MatraPosition::TwoPart),
            _ => None,
        },
        IndicScript::Gurmukhi => match u {
            0x0A3F => Some(MatraPosition::PreBase),
            0x0A3E | 0x0A40 => Some(MatraPosition::PostBase),
            0x0A47..=0x0A48 | 0x0A4B..=0x0A4C => Some(MatraPosition::AboveBase),
            0x0A41..=0x0A42 | 0x0A51 | 0x0A75 => Some(MatraPosition::BelowBase),
            _ => None,
        },
        IndicScript::Gujarati => match u {
            0x0ABF => Some(MatraPosition::PreBase),
            0x0ABE | 0x0AC0 | 0x0AC9 | 0x0ACB..=0x0ACC => Some(MatraPosition::PostBase),
            0x0AC5 | 0x0AC7..=0x0AC8 => Some(MatraPosition::AboveBase),
            0x0AC1..=0x0AC4 | 0x0AE2..=0x0AE3 => Some(MatraPosition::BelowBase),
            _ => None,
        },
        IndicScript::Odia => match u {
            0x0B47 => Some(MatraPosition::PreBase),
            0x0B3E | 0x0B40 | 0x0B57 => Some(MatraPosition::PostBase),
            0x0B3F | 0x0B56 => Some(MatraPosition::AboveBase),
            0x0B41..=0x0B44 | 0x0B62..=0x0B63 => Some(MatraPosition::BelowBase),
            0x0B48 | 0x0B4B | 0x0B4C => Some(MatraPosition::TwoPart),
            _ => None,
        },
        IndicScript::Tamil => match u {
            0x0BC6..=0x0BC8 => Some(MatraPosition::PreBase),
            0x0BBE | 0x0BBF | 0x0BC1..=0x0BC2 | 0x0BD7 => Some(MatraPosition::PostBase),
            0x0BC0 => Some(MatraPosition::AboveBase),
            0x0BCA..=0x0BCC => Some(MatraPosition::TwoPart),
            _ => None,
        },
        IndicScript::Telugu => match u {
            0x0C3E..=0x0C40 | 0x0C46..=0x0C47 | 0x0C4A..=0x0C4C | 0x0C55 => {
                Some(MatraPosition::AboveBase)
            }
            0x0C41..=0x0C44 => Some(MatraPosition::PostBase),
            0x0C56 | 0x0C62..=0x0C63 => Some(MatraPosition::BelowBase),
            0x0C48 => Some(MatraPosition::TwoPart),
            _ => None,
        },
        IndicScript::Kannada => match u {
            0x0CBF | 0x0CC6 | 0x0CCC => Some(MatraPosition::AboveBase),
            0x0CBE | 0x0CC0..=0x0CC4 | 0x0CD5..=0x0CD6 => Some(MatraPosition::PostBase),
            0x0CE2..=0x0CE3 => Some(MatraPosition::BelowBase),
            0x0CC7 | 0x0CC8 | 0x0CCA | 0x0CCB => Some(MatraPosition::TwoPart),
            _ => None,
        },
        IndicScript::Malayalam => match u {
            0x0D46..=0x0D48 => Some(MatraPosition::PreBase),
            0x0D3E..=0x0D42 | 0x0D57 => Some(MatraPosition::PostBase),
            0x0D43..=0x0D44 | 0x0D62..=0x0D63 => Some(MatraPosition::BelowBase),
            0x0D4A..=0x0D4C => Some(MatraPosition::TwoPart),
            _ => None,
        },
    }
}

/// Returns the conjoining form of a consonant when following a Virama in a cluster.
pub fn conjoining_form(c: char, script: IndicScript) -> ConjoiningForm {
    match script {
        IndicScript::Devanagari | IndicScript::Gujarati => {
            if c == script.config().ra {
                ConjoiningForm::BelowBase
            } else {
                ConjoiningForm::Default
            }
        }
        IndicScript::Bengali => match c {
            '\u{09AF}' => ConjoiningForm::PostBase, // Ya -> Ya-phala
            '\u{09B0}' | '\u{09F0}' => ConjoiningForm::BelowBase, // Ra -> Ra-phala
            _ => ConjoiningForm::Default,
        },
        IndicScript::Gurmukhi => match c {
            '\u{0A2F}' => ConjoiningForm::PostBase, // Ya -> Pairin Ya
            '\u{0A39}' | '\u{0A30}' | '\u{0A35}' => ConjoiningForm::BelowBase, // Haha, Rara, Vava
            _ => ConjoiningForm::Default,
        },
        IndicScript::Odia => match c {
            '\u{0B2F}' | '\u{0B5F}' => ConjoiningForm::PostBase, // Ya-phala
            _ => ConjoiningForm::BelowBase, // Most Odia subjoined consonants are below-base
        },
        IndicScript::Tamil => ConjoiningForm::Default,
        IndicScript::Telugu | IndicScript::Kannada => ConjoiningForm::BelowBase,
        IndicScript::Malayalam => match c {
            '\u{0D30}' => ConjoiningForm::PreBase,  // Ra -> pre-base sign (്ര)
            '\u{0D2F}' | '\u{0D35}' => ConjoiningForm::PostBase, // Ya (്യ), Va (്വ)
            '\u{0D32}' => ConjoiningForm::BelowBase, // La (്ല)
            _ => ConjoiningForm::Default,
        },
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Canonical Two-Part Vowel Sign Decomposition & Malayalam Chillu Mapping
// ─────────────────────────────────────────────────────────────────────────────

/// Decomposes a two-part (split) Indic vowel sign into its canonical Unicode components.
///
/// Examples:
/// - Bengali: `ো` (`U+09CB`) -> `['\u{09C7}', '\u{09BE}']`, `ৌ` (`U+09CC`) -> `['\u{09C7}', '\u{09D7}']`
/// - Tamil: `ொ` (`U+0BCA`) -> `['\u{0BC6}', '\u{0BBE}']`, `ோ` (`U+0BCB`) -> `['\u{0BC7}', '\u{0BBE}']`,
///   `ௌ` (`U+0BCC`) -> `['\u{0BC6}', '\u{0BD7}']`
/// - Malayalam: `ൊ` (`U+0D4A`) -> `['\u{0D46}', '\u{0D3E}']`, `ോ` (`U+0D4B`) -> `['\u{0D47}', '\u{0D3E}']`,
///   `ௌ` (`U+0D4C`) -> `['\u{0D46}', '\u{0D57}']`
/// - Odia: `ୈ` (`U+0B48`) -> `['\u{0B47}', '\u{0B56}']`, `ୋ` (`U+0B4B`) -> `['\u{0B47}', '\u{0B3E}']`,
///   `ୌ` (`U+0B4C`) -> `['\u{0B47}', '\u{0B57}']`
/// - Kannada: `ೇ` (`U+0CC7`) -> `['\u{0CC6}', '\u{0CD5}']`, `ೈ` (`U+0CC8`) -> `['\u{0CC6}', '\u{0CD6}']`,
///   `ೊ` (`U+0CCA`) -> `['\u{0CC6}', '\u{0CC2}']`, `ೋ` (`U+0CCB`) -> `['\u{0CC6}', '\u{0CC2}', '\u{0CD5}']`
/// - Telugu: `ై` (`U+0C48`) -> `['\u{0C46}', '\u{0C56}']`
pub fn decompose_split_vowel(c: char) -> Option<&'static [char]> {
    match c {
        // Bengali
        '\u{09CB}' => Some(&['\u{09C7}', '\u{09BE}']),
        '\u{09CC}' => Some(&['\u{09C7}', '\u{09D7}']),
        // Odia
        '\u{0B48}' => Some(&['\u{0B47}', '\u{0B56}']),
        '\u{0B4B}' => Some(&['\u{0B47}', '\u{0B3E}']),
        '\u{0B4C}' => Some(&['\u{0B47}', '\u{0B57}']),
        // Tamil
        '\u{0BCA}' => Some(&['\u{0BC6}', '\u{0BBE}']),
        '\u{0BCB}' => Some(&['\u{0BC7}', '\u{0BBE}']),
        '\u{0BCC}' => Some(&['\u{0BC6}', '\u{0BD7}']),
        // Telugu
        '\u{0C48}' => Some(&['\u{0C46}', '\u{0C56}']),
        // Kannada
        '\u{0CC7}' => Some(&['\u{0CC6}', '\u{0CD5}']),
        '\u{0CC8}' => Some(&['\u{0CC6}', '\u{0CD6}']),
        '\u{0CCA}' => Some(&['\u{0CC6}', '\u{0CC2}']),
        '\u{0CCB}' => Some(&['\u{0CC6}', '\u{0CC2}', '\u{0CD5}']),
        // Malayalam
        '\u{0D4A}' => Some(&['\u{0D46}', '\u{0D3E}']),
        '\u{0D4B}' => Some(&['\u{0D47}', '\u{0D3E}']),
        '\u{0D4C}' => Some(&['\u{0D46}', '\u{0D57}']),
        _ => None,
    }
}

/// Maps a Malayalam consonant to its atomic Unicode 5.1 Chillu code point when encoded as
/// the legacy sequence `Consonant + Virama (U+0D4D) + ZWJ (U+200D)`.
pub fn malayalam_legacy_chillu(consonant: char) -> Option<char> {
    match consonant {
        '\u{0D23}' => Some('\u{0D7A}'), // ണ + ് + ZWJ -> ൺ (CHILLU NN)
        '\u{0D28}' => Some('\u{0D7B}'), // ന + ് + ZWJ -> ൻ (CHILLU N)
        '\u{0D30}' => Some('\u{0D7C}'), // ര + ് + ZWJ -> ർ (CHILLU RR)
        '\u{0D31}' => Some('\u{0D7C}'), // റ + ് + ZWJ -> ർ (CHILLU RR)
        '\u{0D32}' => Some('\u{0D7D}'), // ല + ് + ZWJ -> ൽ (CHILLU L)
        '\u{0D33}' => Some('\u{0D7E}'), // ള + ് + ZWJ -> ൾ (CHILLU LL)
        '\u{0D15}' => Some('\u{0D7F}'), // ക + ് + ZWJ -> ൿ (CHILLU K)
        _ => None,
    }
}

/// Returns `true` if `c` is an atomic Malayalam Chillu (`U+0D7A..=U+0D7F`).
#[inline]
pub fn is_malayalam_chillu(c: char) -> bool {
    matches!(c as u32, 0x0D7A..=0x0D7F)
}

/// Canonicalizes a sequence of `(char, cluster_index)` items for a script:
/// - Expands two-part split vowels into their canonical components (preserving the cluster index).
/// - Collapses legacy Malayalam `C + 0x0D4D + ZWJ` sequences into atomic chillus (`U+0D7A..=U+0D7F`).
pub fn normalize_indic_chars(
    chars: &[(char, u32)],
    script: IndicScript,
) -> Vec<(char, u32)> {
    let mut out = Vec::with_capacity(chars.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let (c, cluster) = chars[i];
        // Legacy Malayalam chillu canonicalization: C + 0D4D + ZWJ
        if script == IndicScript::Malayalam
            && i + 2 < chars.len()
            && chars[i + 1].0 == '\u{0D4D}'
            && chars[i + 2].0 == '\u{200D}'
        {
            if let Some(chillu) = malayalam_legacy_chillu(c) {
                out.push((chillu, cluster));
                i += 3;
                continue;
            }
        }
        // Two-part split vowel sign decomposition
        if let Some(parts) = decompose_split_vowel(c) {
            for &p in parts {
                out.push((p, cluster));
            }
            i += 1;
            continue;
        }
        out.push((c, cluster));
        i += 1;
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. OpenType Indic Feature Flags & Syllable Clustering
// ─────────────────────────────────────────────────────────────────────────────

/// Bitmask of OpenType Indic shaping features attached to each shaped element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndicFeatureMask(pub u32);

impl IndicFeatureMask {
    pub const NONE: Self = Self(0);
    pub const NUKT: Self = Self(1 << 0);
    pub const AKHN: Self = Self(1 << 1);
    pub const RPHF: Self = Self(1 << 2);
    pub const RKRF: Self = Self(1 << 3);
    pub const PREF: Self = Self(1 << 4);
    pub const BLWF: Self = Self(1 << 5);
    pub const ABVF: Self = Self(1 << 6);
    pub const HALF: Self = Self(1 << 7);
    pub const PSTF: Self = Self(1 << 8);
    pub const VATU: Self = Self(1 << 9);
    pub const CJCT: Self = Self(1 << 10);
    pub const INIT: Self = Self(1 << 11);
    pub const PRES: Self = Self(1 << 12);
    pub const ABVS: Self = Self(1 << 13);
    pub const BLWS: Self = Self(1 << 14);
    pub const PSTS: Self = Self(1 << 15);
    pub const HALN: Self = Self(1 << 16);

    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Kind of Indic orthographic syllable (Akshara).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyllableKind {
    /// Standard consonant cluster: `[Reph] (C [N] H)* C [N] [H] [Matras] [Bindu/Visarga]`.
    ConsonantCluster,
    /// Standalone independent vowel with optional trailing signs.
    VowelCluster,
    /// Atomic dead consonant / chillu (e.g. Malayalam `ൺ`, Bengali `ৎ`).
    Chillu,
    /// Non-cluster symbol / digit / punctuation.
    NonIndicOrSymbol,
}

/// Internal working item inside a syllable during reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicItem {
    pub ch: char,
    pub cluster: u32,
    pub category: IndicCategory,
    pub matra_pos: Option<MatraPosition>,
    pub features: IndicFeatureMask,
    pub is_reph: bool,
    pub is_base: bool,
    pub is_rakar: bool,
    pub is_pref: bool,
}

/// A segmented Indic syllable prior to or after visual reordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicSyllable {
    pub script: IndicScript,
    pub kind: SyllableKind,
    pub items: Vec<IndicItem>,
    pub base_index: Option<usize>,
    pub has_reph: bool,
    pub has_rakar: bool,
}

/// Segments a normalized Indic character stream into orthographic syllables (Aksharas).
pub fn cluster_indic_syllables(
    normalized: &[(char, u32)],
    script: IndicScript,
) -> Vec<IndicSyllable> {
    let mut syllables = Vec::new();
    let n = normalized.len();
    let mut i = 0;

    let make_item = |c: char, cluster: u32| IndicItem {
        ch: c,
        cluster,
        category: classify_indic_char(c, script),
        matra_pos: matra_position(c, script),
        features: IndicFeatureMask::NONE,
        is_reph: false,
        is_base: false,
        is_rakar: false,
        is_pref: false,
    };

    while i < n {
        let (c, cl) = normalized[i];
        let cat = classify_indic_char(c, script);

        // 1. Atomic chillu / dead consonant
        if cat == IndicCategory::ConsonantDead {
            let mut items = vec![make_item(c, cl)];
            i += 1;
            // Attach trailing bindu/visarga if present
            while i < n
                && matches!(
                    classify_indic_char(normalized[i].0, script),
                    IndicCategory::Bindu | IndicCategory::Visarga
                )
            {
                items.push(make_item(normalized[i].0, normalized[i].1));
                i += 1;
            }
            syllables.push(IndicSyllable {
                script,
                kind: SyllableKind::Chillu,
                items,
                base_index: Some(0),
                has_reph: false,
                has_rakar: false,
            });
            continue;
        }

        // 2. Independent vowel syllable
        if cat == IndicCategory::IndependentVowel {
            let mut items = vec![make_item(c, cl)];
            i += 1;
            // Optional nukta, dependent vowel signs, bindu, visarga, gemination
            while i < n {
                let nc = classify_indic_char(normalized[i].0, script);
                if matches!(
                    nc,
                    IndicCategory::Nukta
                        | IndicCategory::DependentVowel
                        | IndicCategory::Bindu
                        | IndicCategory::Visarga
                        | IndicCategory::GeminationMark
                ) {
                    items.push(make_item(normalized[i].0, normalized[i].1));
                    i += 1;
                } else {
                    break;
                }
            }
            syllables.push(IndicSyllable {
                script,
                kind: SyllableKind::VowelCluster,
                items,
                base_index: Some(0),
                has_reph: false,
                has_rakar: false,
            });
            continue;
        }

        // 3. Consonant syllable (optionally starting with DotReph or Consonant/Ra)
        if matches!(
            cat,
            IndicCategory::Consonant | IndicCategory::Ra | IndicCategory::DotReph
        ) {
            let mut items = Vec::new();
            let mut has_dot_reph = false;
            if cat == IndicCategory::DotReph {
                let mut item = make_item(c, cl);
                item.is_reph = true;
                item.features = item.features.with(IndicFeatureMask::RPHF);
                items.push(item);
                has_dot_reph = true;
                i += 1;
            }

            // Parse consonant chain: C [Nukta] (Virama [ZWJ|ZWNJ] C [Nukta])* [Virama [ZWJ|ZWNJ]]
            while i < n {
                let cur_cat = classify_indic_char(normalized[i].0, script);
                if !matches!(cur_cat, IndicCategory::Consonant | IndicCategory::Ra) {
                    break;
                }
                items.push(make_item(normalized[i].0, normalized[i].1));
                i += 1;

                // Optional Nukta
                if i < n && classify_indic_char(normalized[i].0, script) == IndicCategory::Nukta {
                    let mut nukt = make_item(normalized[i].0, normalized[i].1);
                    nukt.features = nukt.features.with(IndicFeatureMask::NUKT);
                    items.push(nukt);
                    i += 1;
                }

                // Check for Virama
                if i < n && classify_indic_char(normalized[i].0, script) == IndicCategory::Virama {
                    items.push(make_item(normalized[i].0, normalized[i].1));
                    i += 1;
                    // Optional ZWJ/ZWNJ right after virama
                    if i < n
                        && matches!(
                            classify_indic_char(normalized[i].0, script),
                            IndicCategory::Zwj | IndicCategory::Zwnj
                        )
                    {
                        items.push(make_item(normalized[i].0, normalized[i].1));
                        i += 1;
                    }
                    // If next is another consonant/Ra, continue the cluster
                    if i < n
                        && matches!(
                            classify_indic_char(normalized[i].0, script),
                            IndicCategory::Consonant | IndicCategory::Ra
                        )
                    {
                        continue;
                    }
                    // Otherwise trailing halant ends consonant chain
                    break;
                } else {
                    break;
                }
            }

            // Trailing dependent vowel signs (matras), nuktas, bindus, visarga, gemination
            while i < n {
                let nc = classify_indic_char(normalized[i].0, script);
                if matches!(
                    nc,
                    IndicCategory::DependentVowel
                        | IndicCategory::Nukta
                        | IndicCategory::Bindu
                        | IndicCategory::Visarga
                        | IndicCategory::GeminationMark
                ) {
                    items.push(make_item(normalized[i].0, normalized[i].1));
                    i += 1;
                } else {
                    break;
                }
            }

            syllables.push(IndicSyllable {
                script,
                kind: SyllableKind::ConsonantCluster,
                items,
                base_index: None,
                has_reph: has_dot_reph,
                has_rakar: false,
            });
            continue;
        }

        // 4. Standalone symbol / dotted circle / non-Indic character
        syllables.push(IndicSyllable {
            script,
            kind: SyllableKind::NonIndicOrSymbol,
            items: vec![make_item(c, cl)],
            base_index: None,
            has_reph: false,
            has_rakar: false,
        });
        i += 1;
    }

    syllables
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. Syllable Analysis, Feature Tagging & Visual Reordering
// ─────────────────────────────────────────────────────────────────────────────

/// Analyzes and visually reorders a single Indic syllable in-place:
/// 1. Detects syllable-initial Reph (`Ra + Virama` before another consonant).
/// 2. Selects the base consonant (accounting for post-base / below-base / pre-base conjoining forms).
/// 3. Detects Rakar (`Virama + Ra`) and Malayalam pre-base `Ra` (`pref`).
/// 4. Assigns OpenType feature masks (`rphf`, `rkrf`, `pref`, `blwf`, `pstf`, `half`, `haln`, `pres`, `abvs`, `blws`, `psts`).
/// 5. Performs visual reordering of pre-base vowel signs, pre-base Ra, and Reph.
pub fn reorder_indic_syllable(syl: &mut IndicSyllable) {
    if syl.kind != SyllableKind::ConsonantCluster || syl.items.is_empty() {
        return;
    }
    let cfg = syl.script.config();

    // Collect indices of consonants/Ra in this syllable.
    let consonant_positions: Vec<usize> = syl
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| matches!(it.category, IndicCategory::Consonant | IndicCategory::Ra))
        .map(|(idx, _)| idx)
        .collect();

    if consonant_positions.is_empty() {
        return;
    }

    // Step 1: Detect implicit Reph at start of syllable: Ra + Virama followed by another consonant
    // (unless suppressed by ZWNJ immediately after Virama).
    let mut reph_len = 0usize;
    if cfg.reph_mode == RephMode::Implicit
        && consonant_positions.len() >= 2
        && syl.items[0].category == IndicCategory::Ra
        && syl.items.len() >= 3
        && syl.items[1].category == IndicCategory::Virama
        && syl.items[2].category != IndicCategory::Zwnj
        && syl.items[2].category != IndicCategory::Zwj
    {
        syl.has_reph = true;
        reph_len = 2;
        syl.items[0].is_reph = true;
        syl.items[1].is_reph = true;
        syl.items[0].features = syl.items[0].features.with(IndicFeatureMask::RPHF);
        syl.items[1].features = syl.items[1].features.with(IndicFeatureMask::RPHF);
    }

    // Step 2: Find base consonant (scan backwards from last consonant past post/below/pre-base forms).
    let candidate_consonants: Vec<usize> = consonant_positions
        .iter()
        .copied()
        .filter(|&idx| idx >= reph_len)
        .collect();

    let base_idx = if candidate_consonants.is_empty() {
        0
    } else {
        let mut chosen = *candidate_consonants.last().unwrap();
        // Walk backwards: if the current consonant is preceded by Virama and has a non-default
        // conjoining form (BelowBase / PostBase / PreBase), prefer an earlier consonant as base.
        for &c_idx in candidate_consonants.iter().rev() {
            let preceded_by_virama = c_idx > reph_len
                && syl.items[c_idx - 1].category == IndicCategory::Virama;
            let form = conjoining_form(syl.items[c_idx].ch, syl.script);
            if preceded_by_virama && form != ConjoiningForm::Default {
                // Skip this subjoined/post/pre consonant; keep looking for the real base.
                continue;
            }
            chosen = c_idx;
            break;
        }
        chosen
    };

    syl.base_index = Some(base_idx);
    syl.items[base_idx].is_base = true;

    // Step 3: Assign features to consonants before and after base.
    for i in reph_len..syl.items.len() {
        if i == base_idx {
            continue;
        }
        let cat = syl.items[i].category;
        if i < base_idx {
            // Pre-base consonants take half-forms (in scripts with half-forms) or akhn/cjct.
            if cfg.has_half_forms && matches!(cat, IndicCategory::Consonant | IndicCategory::Ra | IndicCategory::Virama) {
                syl.items[i].features = syl.items[i].features.with(IndicFeatureMask::HALF);
            }
        } else {
            // Post-base items: check for Rakar, PreBase (Malayalam Ra), BelowBase, PostBase, Matras.
            if matches!(cat, IndicCategory::Consonant | IndicCategory::Ra) {
                let form = conjoining_form(syl.items[i].ch, syl.script);
                let prev_is_virama = i > 0 && syl.items[i - 1].category == IndicCategory::Virama;
                if prev_is_virama && cat == IndicCategory::Ra {
                    syl.has_rakar = true;
                    syl.items[i].is_rakar = true;
                    if form == ConjoiningForm::PreBase && cfg.has_pref {
                        syl.items[i].is_pref = true;
                        syl.items[i - 1].is_pref = true;
                        syl.items[i - 1].features =
                            syl.items[i - 1].features.with(IndicFeatureMask::PREF);
                        syl.items[i].features =
                            syl.items[i].features.with(IndicFeatureMask::PREF);
                    } else {
                        syl.items[i - 1].features = syl.items[i - 1]
                            .features
                            .with(IndicFeatureMask::RKRF)
                            .with(IndicFeatureMask::BLWF);
                        syl.items[i].features = syl.items[i]
                            .features
                            .with(IndicFeatureMask::RKRF)
                            .with(IndicFeatureMask::BLWF);
                    }
                } else if prev_is_virama {
                    match form {
                        ConjoiningForm::PostBase => {
                            syl.items[i - 1].features =
                                syl.items[i - 1].features.with(IndicFeatureMask::PSTF);
                            syl.items[i].features =
                                syl.items[i].features.with(IndicFeatureMask::PSTF);
                        }
                        ConjoiningForm::BelowBase => {
                            syl.items[i - 1].features =
                                syl.items[i - 1].features.with(IndicFeatureMask::BLWF);
                            syl.items[i].features =
                                syl.items[i].features.with(IndicFeatureMask::BLWF);
                        }
                        ConjoiningForm::PreBase => {
                            syl.items[i - 1].features =
                                syl.items[i - 1].features.with(IndicFeatureMask::PREF);
                            syl.items[i].features =
                                syl.items[i].features.with(IndicFeatureMask::PREF);
                        }
                        ConjoiningForm::Default => {
                            syl.items[i - 1].features =
                                syl.items[i - 1].features.with(IndicFeatureMask::CJCT);
                            syl.items[i].features =
                                syl.items[i].features.with(IndicFeatureMask::CJCT);
                        }
                    }
                }
            } else if cat == IndicCategory::Virama {
                // Trailing virama (no following consonant) -> HALN
                let next_is_cons = i + 1 < syl.items.len()
                    && matches!(
                        syl.items[i + 1].category,
                        IndicCategory::Consonant | IndicCategory::Ra
                    );
                if !next_is_cons {
                    syl.items[i].features = syl.items[i].features.with(IndicFeatureMask::HALN);
                }
            } else if let Some(mp) = syl.items[i].matra_pos {
                let flag = match mp {
                    MatraPosition::PreBase => IndicFeatureMask::PRES,
                    MatraPosition::AboveBase => IndicFeatureMask::ABVS,
                    MatraPosition::BelowBase => IndicFeatureMask::BLWS,
                    MatraPosition::PostBase => IndicFeatureMask::PSTS,
                    MatraPosition::TwoPart => IndicFeatureMask::PSTS,
                };
                syl.items[i].features = syl.items[i].features.with(flag);
            }
        }
    }

    // Step 4: Reorder pre-base Ra (`pref`, e.g., Malayalam `Virama + Ra`) before the base consonant.
    if cfg.has_pref {
        if let Some(pref_start) = syl.items.iter().position(|it| it.is_pref) {
            let mut pref_items = Vec::new();
            let idx = pref_start;
            while idx < syl.items.len() && syl.items[idx].is_pref {
                pref_items.push(syl.items.remove(idx));
            }
            let cur_base = syl.items.iter().position(|it| it.is_base).unwrap_or(0);
            for (k, it) in pref_items.into_iter().enumerate() {
                syl.items.insert(cur_base + k, it);
            }
        }
    }

    // Step 5: Reorder pre-base vowel signs (`MatraPosition::PreBase`).
    let mut pre_matras = Vec::new();
    let mut keep = Vec::with_capacity(syl.items.len());
    for item in syl.items.drain(..) {
        if item.matra_pos == Some(MatraPosition::PreBase) {
            pre_matras.push(item);
        } else {
            keep.push(item);
        }
    }
    if !pre_matras.is_empty() {
        let insert_at = match cfg.pre_matra_placement {
            PreBaseMatraPlacement::BeforeSyllable => {
                // Insert right after any syllable-initial Reph (which will itself be moved later)
                // or at index 0.
                if syl.has_reph && reph_len > 0 {
                    reph_len.min(keep.len())
                } else {
                    0
                }
            }
            PreBaseMatraPlacement::BeforeBase => {
                // Insert before any `pref` or base consonant.
                keep.iter()
                    .position(|it| it.is_pref || it.is_base)
                    .unwrap_or(0)
            }
        };
        for (k, m) in pre_matras.into_iter().enumerate() {
            keep.insert(insert_at + k, m);
        }
    }
    syl.items = keep;

    // Step 6: Reorder Reph from syllable-initial position to its visual target.
    if syl.has_reph && reph_len > 0 && cfg.reph_pos != RephPosition::None && cfg.reph_pos != RephPosition::BeforeMain {
        let reph_items: Vec<IndicItem> = syl.items.drain(0..reph_len).collect();
        let target_pos = match cfg.reph_pos {
            RephPosition::AfterMain => {
                // Immediately after the base consonant (and any nukta).
                let b = syl.items.iter().position(|it| it.is_base).unwrap_or(0);
                let mut pos = b + 1;
                while pos < syl.items.len() && syl.items[pos].category == IndicCategory::Nukta {
                    pos += 1;
                }
                pos
            }
            RephPosition::AfterPost => {
                // After base + post/below-base consonants + post/above/below matras,
                // but before final Bindu/Visarga.
                let mut pos = syl.items.len();
                while pos > 0
                    && matches!(
                        syl.items[pos - 1].category,
                        IndicCategory::Bindu | IndicCategory::Visarga
                    )
                {
                    pos -= 1;
                }
                pos
            }
            RephPosition::AfterSub => {
                // After entire syllable (Telugu/Kannada visual Reph glyph sits at right end).
                syl.items.len()
            }
            RephPosition::None | RephPosition::BeforeMain => 0,
        };
        for (k, r) in reph_items.into_iter().enumerate() {
            syl.items.insert(target_pos + k, r);
        }
    }

    // Update final base_index after all moves.
    syl.base_index = syl.items.iter().position(|it| it.is_base);
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. OpenType `GPOS` Mark-to-Base (Type 4) & Mark-to-Mark (Type 6) Engine
// ─────────────────────────────────────────────────────────────────────────────

/// OpenType `Anchor` table (Formats 1, 2, 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Anchor {
    pub x: i16,
    pub y: i16,
    /// Optional contour point index (Anchor Format 2).
    pub anchor_point: Option<u16>,
}

/// Entry in an OpenType `MarkArray`: mark class index + anchor point on the mark glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkRecord {
    pub mark_class: u16,
    pub anchor: Anchor,
}

/// Parsed OpenType `GPOS` Lookup Type 4 (Mark-to-Base Attachment, Format 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkToBaseSubtable {
    pub mark_class_count: u16,
    /// `mark_glyph_id -> MarkRecord`.
    pub marks: HashMap<u16, MarkRecord>,
    /// `base_glyph_id -> Vec<Option<Anchor>>` indexed by `mark_class`.
    pub bases: HashMap<u16, Vec<Option<Anchor>>>,
}

impl MarkToBaseSubtable {
    /// Looks up the `(x_offset, y_offset)` needed to attach `mark_glyph` to `base_glyph`.
    /// Per the OpenType GPOS spec:
    /// `dx = base_anchor.x - mark_anchor.x`, `dy = base_anchor.y - mark_anchor.y`.
    pub fn attachment_offset(&self, base_glyph: u16, mark_glyph: u16) -> Option<(i16, i16)> {
        let mark_rec = self.marks.get(&mark_glyph)?;
        let base_anchors = self.bases.get(&base_glyph)?;
        let base_anchor = base_anchors.get(mark_rec.mark_class as usize)?.as_ref()?;
        let dx = base_anchor.x.saturating_sub(mark_rec.anchor.x);
        let dy = base_anchor.y.saturating_sub(mark_rec.anchor.y);
        Some((dx, dy))
    }
}

/// Parsed OpenType `GPOS` Lookup Type 6 (Mark-to-Mark Attachment, Format 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkToMarkSubtable {
    pub mark_class_count: u16,
    /// Attaching mark (`Mark1`): `mark1_glyph_id -> MarkRecord`.
    pub mark1: HashMap<u16, MarkRecord>,
    /// Base mark (`Mark2`): `mark2_glyph_id -> Vec<Option<Anchor>>` indexed by `mark1.mark_class`.
    pub mark2: HashMap<u16, Vec<Option<Anchor>>>,
}

impl MarkToMarkSubtable {
    /// Looks up the `(x_offset, y_offset)` needed to attach `mark1_glyph` onto `mark2_glyph`.
    pub fn attachment_offset(&self, mark2_glyph: u16, mark1_glyph: u16) -> Option<(i16, i16)> {
        let m1 = self.mark1.get(&mark1_glyph)?;
        let m2_anchors = self.mark2.get(&mark2_glyph)?;
        let m2_anchor = m2_anchors.get(m1.mark_class as usize)?.as_ref()?;
        let dx = m2_anchor.x.saturating_sub(m1.anchor.x);
        let dy = m2_anchor.y.saturating_sub(m1.anchor.y);
        Some((dx, dy))
    }
}

/// Complete parsed OpenType `GPOS` Mark Positioning Table (Lookup Types 4 & 6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GposMarkTable {
    pub mark_to_base: Vec<MarkToBaseSubtable>,
    pub mark_to_mark: Vec<MarkToMarkSubtable>,
}

/// A positioned glyph with GPOS attachment offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionedGlyph {
    pub glyph_id: u16,
    pub is_mark: bool,
    pub x_advance: i16,
    pub x_offset: i16,
    pub y_offset: i16,
    /// Index of the base or mark glyph this mark attached to, if any.
    pub attached_to: Option<usize>,
}

impl GposMarkTable {
    /// Parses OpenType `GPOS` v1.0 / v1.1 binary data, extracting all Lookup Type 4
    /// (Mark-to-Base) and Lookup Type 6 (Mark-to-Mark) subtables (including Type 9 Extension).
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let major = be_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let lookup_list_off = be_u16(data, 8)? as usize;
        if lookup_list_off + 2 > data.len() {
            return None;
        }
        let lookup_count = be_u16(data, lookup_list_off)? as usize;
        let mut table = Self::default();

        for i in 0..lookup_count {
            let loff_rel = be_u16(data, lookup_list_off + 2 + i * 2)? as usize;
            let loff = lookup_list_off.checked_add(loff_rel)?;
            let lookup_type = be_u16(data, loff)?;
            let subtable_count = be_u16(data, loff + 4)? as usize;
            for s in 0..subtable_count {
                let soff_rel = be_u16(data, loff + 6 + s * 2)? as usize;
                let soff = loff.checked_add(soff_rel)?;
                let (eff_type, eff_off) = if lookup_type == 9 {
                    // ExtensionPosFormat1
                    let ext_fmt = be_u16(data, soff)?;
                    if ext_fmt != 1 {
                        continue;
                    }
                    let inner_type = be_u16(data, soff + 2)?;
                    let inner_rel = be_u32(data, soff + 4)? as usize;
                    (inner_type, soff.checked_add(inner_rel)?)
                } else {
                    (lookup_type, soff)
                };
                match eff_type {
                    4 => {
                        if let Some(sub) = parse_mark_to_base_subtable(data, eff_off) {
                            table.mark_to_base.push(sub);
                        }
                    }
                    6 => {
                        if let Some(sub) = parse_mark_to_mark_subtable(data, eff_off) {
                            table.mark_to_mark.push(sub);
                        }
                    }
                    _ => {}
                }
            }
        }
        Some(table)
    }

    /// Queries Mark-to-Base attachment across all Type 4 subtables.
    pub fn mark_to_base_offset(&self, base_glyph: u16, mark_glyph: u16) -> Option<(i16, i16)> {
        for sub in &self.mark_to_base {
            if let Some(off) = sub.attachment_offset(base_glyph, mark_glyph) {
                return Some(off);
            }
        }
        None
    }

    /// Queries Mark-to-Mark attachment across all Type 6 subtables.
    pub fn mark_to_mark_offset(&self, mark2_glyph: u16, mark1_glyph: u16) -> Option<(i16, i16)> {
        for sub in &self.mark_to_mark {
            if let Some(off) = sub.attachment_offset(mark2_glyph, mark1_glyph) {
                return Some(off);
            }
        }
        None
    }

    /// Applies Mark-to-Base and Mark-to-Mark anchor positioning to a glyph run in-place.
    ///
    /// - Each mark glyph first checks for Mark-to-Mark attachment against the immediately preceding
    ///   mark (if any), accumulating the parent mark's `(x_offset, y_offset)` so stacked diacritics
    ///   (e.g., matra + bindu, nukta + u-matra) chain accurately.
    /// - Otherwise it checks Mark-to-Base attachment against the most recent non-mark base glyph,
    ///   compensating for the base glyph's advance width so the mark aligns over the base.
    pub fn position_marks(&self, glyphs: &mut [PositionedGlyph]) {
        let mut last_base_idx: Option<usize> = None;
        let mut last_mark_idx: Option<usize> = None;

        for i in 0..glyphs.len() {
            if !glyphs[i].is_mark {
                last_base_idx = Some(i);
                last_mark_idx = None;
                continue;
            }
            let cur_gid = glyphs[i].glyph_id;

            // Try Mark-to-Mark first if preceded by another mark.
            if let Some(prev_m) = last_mark_idx {
                let prev_gid = glyphs[prev_m].glyph_id;
                if let Some((dx, dy)) = self.mark_to_mark_offset(prev_gid, cur_gid) {
                    let parent_x = glyphs[prev_m].x_offset;
                    let parent_y = glyphs[prev_m].y_offset;
                    glyphs[i].x_offset = parent_x.saturating_add(dx);
                    glyphs[i].y_offset = parent_y.saturating_add(dy);
                    glyphs[i].attached_to = Some(prev_m);
                    last_mark_idx = Some(i);
                    continue;
                }
            }

            // Otherwise try Mark-to-Base against the last base glyph.
            if let Some(base_i) = last_base_idx {
                let base_gid = glyphs[base_i].glyph_id;
                if let Some((dx, dy)) = self.mark_to_base_offset(base_gid, cur_gid) {
                    // In HarfBuzz/OpenType positioning, after advancing past the base glyph,
                    // positioning the mark at `(base_anchor - mark_anchor)` requires subtracting
                    // the cumulative advance since `base_i`.
                    let mut adv_since_base: i32 = 0;
                    for g in &glyphs[base_i..i] {
                        adv_since_base += g.x_advance as i32;
                    }
                    let final_x = (dx as i32 - adv_since_base).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                    glyphs[i].x_offset = final_x;
                    glyphs[i].y_offset = dy;
                    glyphs[i].attached_to = Some(base_i);
                    last_mark_idx = Some(i);
                    continue;
                }
            }

            last_mark_idx = Some(i);
        }
    }
}

fn parse_coverage(data: &[u8], off: usize) -> Option<Vec<u16>> {
    let format = be_u16(data, off)?;
    match format {
        1 => {
            let count = be_u16(data, off + 2)? as usize;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                out.push(be_u16(data, off + 4 + i * 2)?);
            }
            Some(out)
        }
        2 => {
            let range_count = be_u16(data, off + 2)? as usize;
            let mut out = Vec::new();
            for i in 0..range_count {
                let base = off + 4 + i * 6;
                let start_gid = be_u16(data, base)?;
                let end_gid = be_u16(data, base + 2)?;
                let start_cov_idx = be_u16(data, base + 4)? as usize;
                if end_gid < start_gid {
                    return None;
                }
                let needed = start_cov_idx + (end_gid - start_gid) as usize + 1;
                if needed > 65536 {
                    return None;
                }
                if out.len() < needed {
                    out.resize(needed, 0);
                }
                for (k, gid) in (start_gid..=end_gid).enumerate() {
                    out[start_cov_idx + k] = gid;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn parse_anchor(data: &[u8], off: usize) -> Option<Anchor> {
    let format = be_u16(data, off)?;
    let x = be_i16(data, off + 2)?;
    let y = be_i16(data, off + 4)?;
    let anchor_point = if format == 2 {
        Some(be_u16(data, off + 6)?)
    } else {
        None
    };
    if matches!(format, 1 | 2 | 3) {
        Some(Anchor { x, y, anchor_point })
    } else {
        None
    }
}

fn parse_mark_array(
    data: &[u8],
    array_off: usize,
    mark_cov: &[u16],
) -> Option<HashMap<u16, MarkRecord>> {
    let mark_count = be_u16(data, array_off)? as usize;
    let mut map = HashMap::with_capacity(mark_count);
    for i in 0..mark_count.min(mark_cov.len()) {
        let rec_off = array_off + 2 + i * 4;
        let mark_class = be_u16(data, rec_off)?;
        let anchor_rel = be_u16(data, rec_off + 2)? as usize;
        if anchor_rel == 0 {
            continue;
        }
        if let Some(anchor) = parse_anchor(data, array_off + anchor_rel) {
            map.insert(mark_cov[i], MarkRecord { mark_class, anchor });
        }
    }
    Some(map)
}

fn parse_anchor_matrix(
    data: &[u8],
    array_off: usize,
    base_cov: &[u16],
    class_count: usize,
) -> Option<HashMap<u16, Vec<Option<Anchor>>>> {
    let count = be_u16(data, array_off)? as usize;
    let mut map = HashMap::with_capacity(count);
    for i in 0..count.min(base_cov.len()) {
        let row_off = array_off + 2 + i * class_count * 2;
        let mut anchors = Vec::with_capacity(class_count);
        for c in 0..class_count {
            let rel = be_u16(data, row_off + c * 2)? as usize;
            if rel == 0 {
                anchors.push(None);
            } else {
                anchors.push(parse_anchor(data, array_off + rel));
            }
        }
        map.insert(base_cov[i], anchors);
    }
    Some(map)
}

fn parse_mark_to_base_subtable(data: &[u8], off: usize) -> Option<MarkToBaseSubtable> {
    let format = be_u16(data, off)?;
    if format != 1 {
        return None;
    }
    let mark_cov_off = off + be_u16(data, off + 2)? as usize;
    let base_cov_off = off + be_u16(data, off + 4)? as usize;
    let mark_class_count = be_u16(data, off + 6)?;
    let mark_arr_off = off + be_u16(data, off + 8)? as usize;
    let base_arr_off = off + be_u16(data, off + 10)? as usize;

    let mark_cov = parse_coverage(data, mark_cov_off)?;
    let base_cov = parse_coverage(data, base_cov_off)?;
    let marks = parse_mark_array(data, mark_arr_off, &mark_cov)?;
    let bases = parse_anchor_matrix(data, base_arr_off, &base_cov, mark_class_count as usize)?;

    Some(MarkToBaseSubtable {
        mark_class_count,
        marks,
        bases,
    })
}

fn parse_mark_to_mark_subtable(data: &[u8], off: usize) -> Option<MarkToMarkSubtable> {
    let format = be_u16(data, off)?;
    if format != 1 {
        return None;
    }
    let mark1_cov_off = off + be_u16(data, off + 2)? as usize;
    let mark2_cov_off = off + be_u16(data, off + 4)? as usize;
    let mark_class_count = be_u16(data, off + 6)?;
    let mark1_arr_off = off + be_u16(data, off + 8)? as usize;
    let mark2_arr_off = off + be_u16(data, off + 10)? as usize;

    let mark1_cov = parse_coverage(data, mark1_cov_off)?;
    let mark2_cov = parse_coverage(data, mark2_cov_off)?;
    let mark1 = parse_mark_array(data, mark1_arr_off, &mark1_cov)?;
    let mark2 = parse_anchor_matrix(data, mark2_arr_off, &mark2_cov, mark_class_count as usize)?;

    Some(MarkToMarkSubtable {
        mark_class_count,
        mark1,
        mark2,
    })
}

/// Binary OpenType `GPOS` builder for Mark-to-Base (Type 4) and Mark-to-Mark (Type 6) tables.
/// Produces spec-compliant big-endian OpenType `GPOS` v1.0 bytes suitable for round-trip
/// verification or synthetic font table injection.
#[derive(Debug, Default)]
pub struct GposMarkBuilder {
    mark_to_base: Vec<MarkToBaseSubtable>,
    mark_to_mark: Vec<MarkToMarkSubtable>,
}

impl GposMarkBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_mark_to_base(&mut self, sub: MarkToBaseSubtable) -> &mut Self {
        self.mark_to_base.push(sub);
        self
    }

    pub fn add_mark_to_mark(&mut self, sub: MarkToMarkSubtable) -> &mut Self {
        self.mark_to_mark.push(sub);
        self
    }

    /// Serializes all added subtables into a valid OpenType `GPOS` v1.0 binary table.
    pub fn build(&self) -> Vec<u8> {
        let mut lookups: Vec<(u16, Vec<u8>)> = Vec::new();
        for sub in &self.mark_to_base {
            lookups.push((4, serialize_mark_subtable(sub.mark_class_count, &sub.marks, &sub.bases)));
        }
        for sub in &self.mark_to_mark {
            lookups.push((6, serialize_mark_subtable(sub.mark_class_count, &sub.mark1, &sub.mark2)));
        }

        // GPOS v1.0 header: major(2), minor(2), scriptListOff(2), featureListOff(2), lookupListOff(2)
        let mut out = Vec::new();
        push_be_u16(&mut out, 1);
        push_be_u16(&mut out, 0);
        push_be_u16(&mut out, 0); // scriptListOff (unused by LookupList parser)
        push_be_u16(&mut out, 0); // featureListOff
        let lookup_list_off = 10u16;
        push_be_u16(&mut out, lookup_list_off);

        // LookupList header: lookupCount(2) + lookupOffsets[count]
        let lookup_count = lookups.len() as u16;
        push_be_u16(&mut out, lookup_count);
        let offsets_pos = out.len();
        for _ in 0..lookups.len() {
            push_be_u16(&mut out, 0);
        }

        for (idx, (ltype, sub_bytes)) in lookups.iter().enumerate() {
            let lookup_rel = (out.len() - lookup_list_off as usize) as u16;
            write_be_u16(&mut out, offsets_pos + idx * 2, lookup_rel);

            // Lookup table: lookupType(2), lookupFlag(2), subTableCount(2), subtableOffset(2)
            push_be_u16(&mut out, *ltype);
            push_be_u16(&mut out, 0); // lookupFlag
            push_be_u16(&mut out, 1); // subTableCount
            push_be_u16(&mut out, 8); // subtable starts immediately after this 8-byte header
            out.extend_from_slice(sub_bytes);
        }
        out
    }
}

fn serialize_coverage_format1(gids: &[u16]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + gids.len() * 2);
    push_be_u16(&mut buf, 1); // format 1
    push_be_u16(&mut buf, gids.len() as u16);
    for &g in gids {
        push_be_u16(&mut buf, g);
    }
    buf
}

fn serialize_anchor(a: Anchor) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8);
    if let Some(pt) = a.anchor_point {
        push_be_u16(&mut buf, 2);
        push_be_i16(&mut buf, a.x);
        push_be_i16(&mut buf, a.y);
        push_be_u16(&mut buf, pt);
    } else {
        push_be_u16(&mut buf, 1);
        push_be_i16(&mut buf, a.x);
        push_be_i16(&mut buf, a.y);
    }
    buf
}

fn serialize_mark_subtable(
    class_count: u16,
    marks: &HashMap<u16, MarkRecord>,
    bases: &HashMap<u16, Vec<Option<Anchor>>>,
) -> Vec<u8> {
    let mut mark_gids: Vec<u16> = marks.keys().copied().collect();
    mark_gids.sort_unstable();
    let mut base_gids: Vec<u16> = bases.keys().copied().collect();
    base_gids.sort_unstable();

    let mark_cov = serialize_coverage_format1(&mark_gids);
    let base_cov = serialize_coverage_format1(&base_gids);

    // Serialize MarkArray
    let mut mark_arr = Vec::new();
    push_be_u16(&mut mark_arr, mark_gids.len() as u16);
    let mark_recs_start = mark_arr.len();
    for _ in 0..mark_gids.len() {
        push_be_u16(&mut mark_arr, 0);
        push_be_u16(&mut mark_arr, 0);
    }
    for (i, &gid) in mark_gids.iter().enumerate() {
        let rec = marks[&gid];
        let anchor_off = mark_arr.len() as u16;
        write_be_u16(&mut mark_arr, mark_recs_start + i * 4, rec.mark_class);
        write_be_u16(&mut mark_arr, mark_recs_start + i * 4 + 2, anchor_off);
        mark_arr.extend_from_slice(&serialize_anchor(rec.anchor));
    }

    // Serialize BaseArray / Mark2Array
    let mut base_arr = Vec::new();
    let cc = class_count as usize;
    push_be_u16(&mut base_arr, base_gids.len() as u16);
    let base_recs_start = base_arr.len();
    for _ in 0..(base_gids.len() * cc) {
        push_be_u16(&mut base_arr, 0);
    }
    for (i, &gid) in base_gids.iter().enumerate() {
        let row = &bases[&gid];
        for c in 0..cc {
            if let Some(Some(anchor)) = row.get(c) {
                let anchor_off = base_arr.len() as u16;
                write_be_u16(&mut base_arr, base_recs_start + (i * cc + c) * 2, anchor_off);
                base_arr.extend_from_slice(&serialize_anchor(*anchor));
            }
        }
    }

    // Subtable header (12 bytes): format(2), markCov(2), baseCov(2), classCount(2), markArr(2), baseArr(2)
    let mark_cov_off = 12usize;
    let base_cov_off = mark_cov_off + mark_cov.len();
    let mark_arr_off = base_cov_off + base_cov.len();
    let base_arr_off = mark_arr_off + mark_arr.len();

    let mut sub = Vec::with_capacity(base_arr_off + base_arr.len());
    push_be_u16(&mut sub, 1);
    push_be_u16(&mut sub, mark_cov_off as u16);
    push_be_u16(&mut sub, base_cov_off as u16);
    push_be_u16(&mut sub, class_count);
    push_be_u16(&mut sub, mark_arr_off as u16);
    push_be_u16(&mut sub, base_arr_off as u16);
    sub.extend_from_slice(&mark_cov);
    sub.extend_from_slice(&base_cov);
    sub.extend_from_slice(&mark_arr);
    sub.extend_from_slice(&base_arr);
    sub
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. End-to-End Pan-Indian Shaper API
// ─────────────────────────────────────────────────────────────────────────────

/// Output element of the pan-Indian complex script shaper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicShapedGlyph {
    pub ch: char,
    pub glyph_id: u16,
    pub cluster: u32,
    pub script: Option<IndicScript>,
    pub category: IndicCategory,
    pub features: IndicFeatureMask,
    pub is_reph: bool,
    pub is_base: bool,
    pub is_mark: bool,
    pub x_advance: i16,
    pub x_offset: i16,
    pub y_offset: i16,
}

/// Shapes a UTF-8 string across any combination of the nine Indian scripts (plus non-Indic runs),
/// applying:
/// 1. Script run segmentation
/// 2. Two-part vowel decomposition & Malayalam chillu canonicalization
/// 3. Akshara syllable clustering
/// 4. Pre-base vowel reordering, Reph reordering, Rakar/Pre-base Ra/Post-base tagging
/// 5. Glyph ID mapping via `cmap`
/// 6. Optional OpenType `GPOS` Mark-to-Base (Type 4) and Mark-to-Mark (Type 6) positioning
pub fn shape_indic_text<F, A>(
    text: &str,
    mut cmap: F,
    mut advance: A,
    gpos: Option<&GposMarkTable>,
) -> Vec<IndicShapedGlyph>
where
    F: FnMut(char) -> u16,
    A: FnMut(u16) -> i16,
{
    let runs = segment_script_runs(text);
    let mut output = Vec::new();

    for run in runs {
        match run.script {
            None => {
                for (rel_byte, ch) in run.text.char_indices() {
                    let gid = cmap(ch);
                    let adv = advance(gid);
                    output.push(IndicShapedGlyph {
                        ch,
                        glyph_id: gid,
                        cluster: (run.byte_start + rel_byte) as u32,
                        script: None,
                        category: IndicCategory::Other,
                        features: IndicFeatureMask::NONE,
                        is_reph: false,
                        is_base: false,
                        is_mark: false,
                        x_advance: adv,
                        x_offset: 0,
                        y_offset: 0,
                    });
                }
            }
            Some(script) => {
                let raw_chars: Vec<(char, u32)> = run
                    .text
                    .char_indices()
                    .map(|(rel_byte, ch)| (ch, (run.byte_start + rel_byte) as u32))
                    .collect();
                let normalized = normalize_indic_chars(&raw_chars, script);
                let mut syllables = cluster_indic_syllables(&normalized, script);
                for syl in &mut syllables {
                    reorder_indic_syllable(syl);
                }

                let run_start = output.len();
                for syl in syllables {
                    for item in syl.items {
                        let gid = cmap(item.ch);
                        let is_mark = matches!(
                            item.category,
                            IndicCategory::Nukta
                                | IndicCategory::Bindu
                                | IndicCategory::GeminationMark
                                | IndicCategory::Virama
                        ) || matches!(
                            item.matra_pos,
                            Some(MatraPosition::AboveBase | MatraPosition::BelowBase)
                        );
                        let adv = if is_mark { 0 } else { advance(gid) };
                        output.push(IndicShapedGlyph {
                            ch: item.ch,
                            glyph_id: gid,
                            cluster: item.cluster,
                            script: Some(script),
                            category: item.category,
                            features: item.features,
                            is_reph: item.is_reph,
                            is_base: item.is_base,
                            is_mark,
                            x_advance: adv,
                            x_offset: 0,
                            y_offset: 0,
                        });
                    }
                }

                // Apply GPOS Mark-to-Base and Mark-to-Mark positioning to this run.
                if let Some(gpos_table) = gpos {
                    let mut pos_slice: Vec<PositionedGlyph> = output[run_start..]
                        .iter()
                        .map(|g| PositionedGlyph {
                            glyph_id: g.glyph_id,
                            is_mark: g.is_mark,
                            x_advance: g.x_advance,
                            x_offset: g.x_offset,
                            y_offset: g.y_offset,
                            attached_to: None,
                        })
                        .collect();
                    gpos_table.position_marks(&mut pos_slice);
                    for (dst, src) in output[run_start..].iter_mut().zip(pos_slice.iter()) {
                        dst.x_offset = src.x_offset;
                        dst.y_offset = src.y_offset;
                    }
                }
            }
        }
    }

    output
}

/// Convenience helper: returns the visually reordered character sequence for an Indic string.
pub fn reorder_indic_string(text: &str) -> Vec<char> {
    shape_indic_text(text, |c| (c as u32 & 0xFFFF) as u16, |_| 600, None)
        .into_iter()
        .map(|g| g.ch)
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// 8. Script-Specific Diagnostics & Syllable Statistics
// ─────────────────────────────────────────────────────────────────────────────

/// Summary of shaping features detected in a string (useful for font fallback & telemetry).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndicShapingSummary {
    pub scripts_present: Vec<IndicScript>,
    pub syllable_count: usize,
    pub reph_count: usize,
    pub rakar_count: usize,
    pub chillu_count: usize,
    pub split_vowel_count: usize,
}

/// Analyzes an Indic text string and produces a structural shaping summary.
pub fn analyze_indic_text(text: &str) -> IndicShapingSummary {
    let mut summary = IndicShapingSummary::default();
    for ch in text.chars() {
        if decompose_split_vowel(ch).is_some() {
            summary.split_vowel_count += 1;
        }
    }
    for run in segment_script_runs(text) {
        if let Some(script) = run.script {
            if !summary.scripts_present.contains(&script) {
                summary.scripts_present.push(script);
            }
            let raw: Vec<(char, u32)> = run
                .text
                .char_indices()
                .map(|(b, c)| (c, (run.byte_start + b) as u32))
                .collect();
            let norm = normalize_indic_chars(&raw, script);
            let mut syls = cluster_indic_syllables(&norm, script);
            for s in &mut syls {
                reorder_indic_syllable(s);
                summary.syllable_count += 1;
                if s.has_reph {
                    summary.reph_count += 1;
                }
                if s.has_rakar {
                    summary.rakar_count += 1;
                }
                if s.kind == SyllableKind::Chillu {
                    summary.chillu_count += 1;
                }
            }
        }
    }
    summary
}

// ─────────────────────────────────────────────────────────────────────────────
// 9. Big-Endian Helpers
// ─────────────────────────────────────────────────────────────────────────────

#[inline]
fn be_u16(data: &[u8], off: usize) -> Option<u16> {
    let bytes = data.get(off..off + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

#[inline]
fn be_i16(data: &[u8], off: usize) -> Option<i16> {
    let bytes = data.get(off..off + 2)?;
    Some(i16::from_be_bytes([bytes[0], bytes[1]]))
}

#[inline]
fn be_u32(data: &[u8], off: usize) -> Option<u32> {
    let bytes = data.get(off..off + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[inline]
fn push_be_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

#[inline]
fn push_be_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

#[inline]
fn write_be_u16(out: &mut [u8], off: usize, v: u16) {
    let b = v.to_be_bytes();
    out[off] = b[0];
    out[off + 1] = b[1];
}

// ─────────────────────────────────────────────────────────────────────────────
// 10. OpenType `GDEF` Glyph Class Table & `ClassDef` (Formats 1 & 2)
// ─────────────────────────────────────────────────────────────────────────────

/// OpenType `GDEF` glyph class values (`GlyphClassDef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GdefGlyphClass {
    /// Class 0: unassigned.
    Unassigned = 0,
    /// Class 1: single character, spacing glyph (consonants, vowels).
    Base = 1,
    /// Class 2: ligature glyph (conjuncts such as क्ष, ক্ষ, ക്ഷ).
    Ligature = 2,
    /// Class 3: non-spacing combining mark (matras, nukta, bindu, virama).
    Mark = 3,
    /// Class 4: part of a single character (component).
    Component = 4,
}

impl GdefGlyphClass {
    #[inline]
    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::Base,
            2 => Self::Ligature,
            3 => Self::Mark,
            4 => Self::Component,
            _ => Self::Unassigned,
        }
    }
}

/// Parsed OpenType `ClassDef` table (Formats 1 and 2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassDefTable {
    pub classes: HashMap<u16, u16>,
}

impl ClassDefTable {
    /// Parses an OpenType `ClassDef` table at `off` (Format 1 array or Format 2 ranges).
    pub fn parse(data: &[u8], off: usize) -> Option<Self> {
        let format = be_u16(data, off)?;
        let mut classes = HashMap::new();
        match format {
            1 => {
                let start_gid = be_u16(data, off + 2)?;
                let count = be_u16(data, off + 4)? as usize;
                for i in 0..count {
                    let cls = be_u16(data, off + 6 + i * 2)?;
                    if cls != 0 {
                        classes.insert(start_gid.wrapping_add(i as u16), cls);
                    }
                }
                Some(Self { classes })
            }
            2 => {
                let range_count = be_u16(data, off + 2)? as usize;
                for i in 0..range_count {
                    let base = off + 4 + i * 6;
                    let start_gid = be_u16(data, base)?;
                    let end_gid = be_u16(data, base + 2)?;
                    let cls = be_u16(data, base + 4)?;
                    if end_gid < start_gid {
                        return None;
                    }
                    if cls != 0 {
                        for gid in start_gid..=end_gid {
                            classes.insert(gid, cls);
                        }
                    }
                }
                Some(Self { classes })
            }
            _ => None,
        }
    }

    #[inline]
    pub fn get(&self, gid: u16) -> u16 {
        self.classes.get(&gid).copied().unwrap_or(0)
    }
}

/// Parsed OpenType `GDEF` table (GlyphClassDef + MarkAttachClassDef).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GdefTable {
    pub glyph_class_def: ClassDefTable,
    pub mark_attach_class_def: ClassDefTable,
}

impl GdefTable {
    /// Parses an OpenType `GDEF` v1.0 / v1.2 / v1.3 table.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let major = be_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let glyph_class_off = be_u16(data, 4)? as usize;
        let mark_attach_off = be_u16(data, 10)? as usize;
        let glyph_class_def = if glyph_class_off != 0 {
            ClassDefTable::parse(data, glyph_class_off)?
        } else {
            ClassDefTable::default()
        };
        let mark_attach_class_def = if mark_attach_off != 0 {
            ClassDefTable::parse(data, mark_attach_off)?
        } else {
            ClassDefTable::default()
        };
        Some(Self {
            glyph_class_def,
            mark_attach_class_def,
        })
    }

    #[inline]
    pub fn glyph_class(&self, gid: u16) -> GdefGlyphClass {
        GdefGlyphClass::from_u16(self.glyph_class_def.get(gid))
    }

    #[inline]
    pub fn mark_attach_class(&self, gid: u16) -> u16 {
        self.mark_attach_class_def.get(gid)
    }

    /// Serializes this `GDEF` table into a valid OpenType `GDEF` v1.0 binary buffer.
    pub fn serialize(&self) -> Vec<u8> {
        let gc_bytes = serialize_class_def_format2(&self.glyph_class_def);
        let ma_bytes = serialize_class_def_format2(&self.mark_attach_class_def);
        let gc_off = 12u16;
        let ma_off = gc_off + gc_bytes.len() as u16;
        let mut out = Vec::with_capacity(ma_off as usize + ma_bytes.len());
        push_be_u16(&mut out, 1); // major
        push_be_u16(&mut out, 0); // minor
        push_be_u16(&mut out, gc_off);
        push_be_u16(&mut out, 0); // attachListOffset
        push_be_u16(&mut out, 0); // ligCaretListOffset
        push_be_u16(&mut out, ma_off);
        out.extend_from_slice(&gc_bytes);
        out.extend_from_slice(&ma_bytes);
        out
    }
}

fn serialize_class_def_format2(table: &ClassDefTable) -> Vec<u8> {
    let mut entries: Vec<(u16, u16)> = table.classes.iter().map(|(&g, &c)| (g, c)).collect();
    entries.sort_unstable_by_key(|&(g, _)| g);

    // Coalesce contiguous glyph IDs with identical class into ClassRangeRecords.
    let mut ranges: Vec<(u16, u16, u16)> = Vec::new();
    for (gid, cls) in entries {
        if let Some(last) = ranges.last_mut() {
            if last.2 == cls && last.1.checked_add(1) == Some(gid) {
                last.1 = gid;
                continue;
            }
        }
        ranges.push((gid, gid, cls));
    }

    let mut out = Vec::with_capacity(4 + ranges.len() * 6);
    push_be_u16(&mut out, 2); // Format 2
    push_be_u16(&mut out, ranges.len() as u16);
    for (start, end, cls) in ranges {
        push_be_u16(&mut out, start);
        push_be_u16(&mut out, end);
        push_be_u16(&mut out, cls);
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// 11. OpenType `GPOS` Lookup Type 5: Mark-to-Ligature Attachment
// ─────────────────────────────────────────────────────────────────────────────

/// Anchors for a single ligature glyph: one row per ligature component,
/// each row indexed by `mark_class`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LigatureAttach {
    pub components: Vec<Vec<Option<Anchor>>>,
}

/// Parsed OpenType `GPOS` Lookup Type 5 (Mark-to-Ligature Attachment, Format 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarkToLigatureSubtable {
    pub mark_class_count: u16,
    pub marks: HashMap<u16, MarkRecord>,
    pub ligatures: HashMap<u16, LigatureAttach>,
}

impl MarkToLigatureSubtable {
    /// Parses a `MarkLigPosFormat1` subtable at `off`.
    pub fn parse(data: &[u8], off: usize) -> Option<Self> {
        let format = be_u16(data, off)?;
        if format != 1 {
            return None;
        }
        let mark_cov_off = off + be_u16(data, off + 2)? as usize;
        let lig_cov_off = off + be_u16(data, off + 4)? as usize;
        let mark_class_count = be_u16(data, off + 6)?;
        let mark_arr_off = off + be_u16(data, off + 8)? as usize;
        let lig_arr_off = off + be_u16(data, off + 10)? as usize;

        let mark_cov = parse_coverage(data, mark_cov_off)?;
        let lig_cov = parse_coverage(data, lig_cov_off)?;
        let marks = parse_mark_array(data, mark_arr_off, &mark_cov)?;

        let lig_count = be_u16(data, lig_arr_off)? as usize;
        let cc = mark_class_count as usize;
        let mut ligatures = HashMap::with_capacity(lig_count);

        for i in 0..lig_count.min(lig_cov.len()) {
            let attach_rel = be_u16(data, lig_arr_off + 2 + i * 2)? as usize;
            if attach_rel == 0 {
                continue;
            }
            let attach_off = lig_arr_off + attach_rel;
            let comp_count = be_u16(data, attach_off)? as usize;
            let mut components = Vec::with_capacity(comp_count);
            for comp in 0..comp_count {
                let row_off = attach_off + 2 + comp * cc * 2;
                let mut anchors = Vec::with_capacity(cc);
                for c in 0..cc {
                    let a_rel = be_u16(data, row_off + c * 2)? as usize;
                    if a_rel == 0 {
                        anchors.push(None);
                    } else {
                        anchors.push(parse_anchor(data, attach_off + a_rel));
                    }
                }
                components.push(anchors);
            }
            ligatures.insert(lig_cov[i], LigatureAttach { components });
        }

        Some(Self {
            mark_class_count,
            marks,
            ligatures,
        })
    }

    /// Computes `(dx, dy)` for attaching `mark_glyph` to component `component_idx`
    /// of `ligature_glyph`.
    pub fn attachment_offset(
        &self,
        ligature_glyph: u16,
        component_idx: usize,
        mark_glyph: u16,
    ) -> Option<(i16, i16)> {
        let m = self.marks.get(&mark_glyph)?;
        let lig = self.ligatures.get(&ligature_glyph)?;
        let comp = lig.components.get(component_idx)?;
        let lig_anchor = comp.get(m.mark_class as usize)?.as_ref()?;
        let dx = lig_anchor.x.saturating_sub(m.anchor.x);
        let dy = lig_anchor.y.saturating_sub(m.anchor.y);
        Some((dx, dy))
    }

    /// Serializes this `MarkLigPosFormat1` subtable into big-endian OpenType bytes.
    pub fn serialize(&self) -> Vec<u8> {
        let mut mark_gids: Vec<u16> = self.marks.keys().copied().collect();
        mark_gids.sort_unstable();
        let mut lig_gids: Vec<u16> = self.ligatures.keys().copied().collect();
        lig_gids.sort_unstable();

        let mark_cov = serialize_coverage_format1(&mark_gids);
        let lig_cov = serialize_coverage_format1(&lig_gids);

        // MarkArray
        let mut mark_arr = Vec::new();
        push_be_u16(&mut mark_arr, mark_gids.len() as u16);
        let mrec_start = mark_arr.len();
        for _ in 0..mark_gids.len() {
            push_be_u16(&mut mark_arr, 0);
            push_be_u16(&mut mark_arr, 0);
        }
        for (i, &gid) in mark_gids.iter().enumerate() {
            let rec = self.marks[&gid];
            let a_off = mark_arr.len() as u16;
            write_be_u16(&mut mark_arr, mrec_start + i * 4, rec.mark_class);
            write_be_u16(&mut mark_arr, mrec_start + i * 4 + 2, a_off);
            mark_arr.extend_from_slice(&serialize_anchor(rec.anchor));
        }

        // LigatureArray
        let cc = self.mark_class_count as usize;
        let mut lig_arr = Vec::new();
        push_be_u16(&mut lig_arr, lig_gids.len() as u16);
        let lrec_start = lig_arr.len();
        for _ in 0..lig_gids.len() {
            push_be_u16(&mut lig_arr, 0);
        }
        for (i, &gid) in lig_gids.iter().enumerate() {
            let attach_off = lig_arr.len();
            write_be_u16(&mut lig_arr, lrec_start + i * 2, attach_off as u16);
            let lig = &self.ligatures[&gid];
            push_be_u16(&mut lig_arr, lig.components.len() as u16);
            let comp_table_start = lig_arr.len();
            for _ in 0..(lig.components.len() * cc) {
                push_be_u16(&mut lig_arr, 0);
            }
            for (comp_i, row) in lig.components.iter().enumerate() {
                for c in 0..cc {
                    if let Some(Some(anchor)) = row.get(c) {
                        let a_rel = (lig_arr.len() - attach_off) as u16;
                        write_be_u16(
                            &mut lig_arr,
                            comp_table_start + (comp_i * cc + c) * 2,
                            a_rel,
                        );
                        lig_arr.extend_from_slice(&serialize_anchor(*anchor));
                    }
                }
            }
        }

        let mark_cov_off = 12usize;
        let lig_cov_off = mark_cov_off + mark_cov.len();
        let mark_arr_off = lig_cov_off + lig_cov.len();
        let lig_arr_off = mark_arr_off + mark_arr.len();

        let mut sub = Vec::with_capacity(lig_arr_off + lig_arr.len());
        push_be_u16(&mut sub, 1);
        push_be_u16(&mut sub, mark_cov_off as u16);
        push_be_u16(&mut sub, lig_cov_off as u16);
        push_be_u16(&mut sub, self.mark_class_count);
        push_be_u16(&mut sub, mark_arr_off as u16);
        push_be_u16(&mut sub, lig_arr_off as u16);
        sub.extend_from_slice(&mark_cov);
        sub.extend_from_slice(&lig_cov);
        sub.extend_from_slice(&mark_arr);
        sub.extend_from_slice(&lig_arr);
        sub
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 12. Per-Script Mandatory Akhand Conjuncts & Nukta Canonicalization Tables
// ─────────────────────────────────────────────────────────────────────────────

/// A mandatory Akhand (`akhn`) or canonical conjunct sequence for an Indic script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AkhandRule {
    pub script: IndicScript,
    /// Human-readable name (e.g. `"KSSA"`, `"GYA"`, `"SHREE"`).
    pub name: &'static str,
    /// Exact Unicode scalar sequence forming the conjunct.
    pub sequence: &'static [char],
}

/// Curated table of mandatory Akhand (`akhn`) and canonical conjuncts across all nine Indic scripts.
pub const MANDATORY_AKHAND_RULES: &[AkhandRule] = &[
    // Devanagari
    AkhandRule {
        script: IndicScript::Devanagari,
        name: "DEVA_KSSA",
        sequence: &['\u{0915}', '\u{094D}', '\u{0937}'], // क्ष
    },
    AkhandRule {
        script: IndicScript::Devanagari,
        name: "DEVA_GYA",
        sequence: &['\u{091C}', '\u{094D}', '\u{091E}'], // ज्ञ
    },
    AkhandRule {
        script: IndicScript::Devanagari,
        name: "DEVA_TRA",
        sequence: &['\u{0924}', '\u{094D}', '\u{0930}'], // त्र
    },
    AkhandRule {
        script: IndicScript::Devanagari,
        name: "DEVA_SHRA",
        sequence: &['\u{0936}', '\u{094D}', '\u{0930}'], // श्र
    },
    // Bengali
    AkhandRule {
        script: IndicScript::Bengali,
        name: "BENG_KSSA",
        sequence: &['\u{0995}', '\u{09CD}', '\u{09B7}'], // ক্ষ
    },
    AkhandRule {
        script: IndicScript::Bengali,
        name: "BENG_GYA",
        sequence: &['\u{099C}', '\u{09CD}', '\u{099E}'], // জ্ঞ
    },
    AkhandRule {
        script: IndicScript::Bengali,
        name: "BENG_TTA",
        sequence: &['\u{09A4}', '\u{09CD}', '\u{09A4}'], // ত্ত
    },
    AkhandRule {
        script: IndicScript::Bengali,
        name: "BENG_NGA_KA",
        sequence: &['\u{0999}', '\u{09CD}', '\u{0995}'], // ঙ্ক
    },
    // Gujarati
    AkhandRule {
        script: IndicScript::Gujarati,
        name: "GUJR_KSSA",
        sequence: &['\u{0A95}', '\u{0ACD}', '\u{0AB7}'], // ક્ષ
    },
    AkhandRule {
        script: IndicScript::Gujarati,
        name: "GUJR_GYA",
        sequence: &['\u{0A9C}', '\u{0ACD}', '\u{0A9E}'], // જ્ઞ
    },
    AkhandRule {
        script: IndicScript::Gujarati,
        name: "GUJR_TRA",
        sequence: &['\u{0AA4}', '\u{0ACD}', '\u{0AB0}'], // ત્ર
    },
    AkhandRule {
        script: IndicScript::Gujarati,
        name: "GUJR_SHRA",
        sequence: &['\u{0AB6}', '\u{0ACD}', '\u{0AB0}'], // શ્ર
    },
    // Odia
    AkhandRule {
        script: IndicScript::Odia,
        name: "ORYA_KSSA",
        sequence: &['\u{0B15}', '\u{0B4D}', '\u{0B37}'], // କ୍ଷ
    },
    AkhandRule {
        script: IndicScript::Odia,
        name: "ORYA_GYA",
        sequence: &['\u{0B1C}', '\u{0B4D}', '\u{0B1E}'], // ଜ୍ଞ
    },
    // Tamil
    AkhandRule {
        script: IndicScript::Tamil,
        name: "TAML_KSSA",
        sequence: &['\u{0B95}', '\u{0BCD}', '\u{0BB7}'], // க்ஷ
    },
    AkhandRule {
        script: IndicScript::Tamil,
        name: "TAML_SHREE",
        sequence: &['\u{0BB6}', '\u{0BCD}', '\u{0BB0}', '\u{0BC0}'], // ஸ்ரீ
    },
    AkhandRule {
        script: IndicScript::Tamil,
        name: "TAML_SHREE_ALT",
        sequence: &['\u{0BB8}', '\u{0BCD}', '\u{0BB0}', '\u{0BC0}'], // ஸரீ
    },
    // Telugu
    AkhandRule {
        script: IndicScript::Telugu,
        name: "TELU_KSSA",
        sequence: &['\u{0C15}', '\u{0C4D}', '\u{0C37}'], // క్ష
    },
    AkhandRule {
        script: IndicScript::Telugu,
        name: "TELU_GYA",
        sequence: &['\u{0C1C}', '\u{0C4D}', '\u{0C1E}'], // జ్ఞ
    },
    // Kannada
    AkhandRule {
        script: IndicScript::Kannada,
        name: "KNDA_KSSA",
        sequence: &['\u{0C95}', '\u{0CCD}', '\u{0CB7}'], // ಕ್ಷ
    },
    AkhandRule {
        script: IndicScript::Kannada,
        name: "KNDA_GYA",
        sequence: &['\u{0C9C}', '\u{0CCD}', '\u{0C9E}'], // ಜ್ಞ
    },
    // Malayalam
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_KSSA",
        sequence: &['\u{0D15}', '\u{0D4D}', '\u{0D37}'], // ക്ഷ
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_GYA",
        sequence: &['\u{0D1C}', '\u{0D4D}', '\u{0D1E}'], // ജ്ഞ
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_NGKA",
        sequence: &['\u{0D19}', '\u{0D4D}', '\u{0D15}'], // ങ്ക
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_NCHA",
        sequence: &['\u{0D1E}', '\u{0D4D}', '\u{0D1A}'], // ഞ്ച
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_NTTA",
        sequence: &['\u{0D23}', '\u{0D4D}', '\u{0D1F}'], // ണ്ട
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_NTA",
        sequence: &['\u{0D28}', '\u{0D4D}', '\u{0D24}'], // ന്ത
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_MPA",
        sequence: &['\u{0D2E}', '\u{0D4D}', '\u{0D2A}'], // മ്പ
    },
    AkhandRule {
        script: IndicScript::Malayalam,
        name: "MLYM_TTA",
        sequence: &['\u{0D31}', '\u{0D4D}', '\u{0D31}'], // റ്റ
    },
];

/// Scans a syllable's items and tags any matching mandatory Akhand sequences with `IndicFeatureMask::AKHN`.
/// Returns the names of matched Akhand rules.
pub fn tag_akhand_conjuncts(syl: &mut IndicSyllable) -> Vec<&'static str> {
    let mut matched_names = Vec::new();
    let chars: Vec<char> = syl.items.iter().map(|it| it.ch).collect();

    for rule in MANDATORY_AKHAND_RULES {
        if rule.script != syl.script || rule.sequence.len() > chars.len() {
            continue;
        }
        let seq_len = rule.sequence.len();
        for start in 0..=(chars.len() - seq_len) {
            if chars[start..start + seq_len] == rule.sequence[..] {
                for item in &mut syl.items[start..start + seq_len] {
                    item.features = item.features.with(IndicFeatureMask::AKHN);
                }
                matched_names.push(rule.name);
            }
        }
    }
    matched_names
}

/// Decomposes precomposed Nukta consonants (NFC) into their canonical `Base + Nukta` (NFD) pair,
/// covering Devanagari, Bengali, Gurmukhi, and Odia.
pub fn decompose_nukta_consonant(c: char) -> Option<(char, char)> {
    match c {
        // Devanagari
        '\u{0958}' => Some(('\u{0915}', '\u{093C}')), // क़
        '\u{0959}' => Some(('\u{0916}', '\u{093C}')), // ख़
        '\u{095A}' => Some(('\u{0917}', '\u{093C}')), // ग़
        '\u{095B}' => Some(('\u{091C}', '\u{093C}')), // ज़
        '\u{095C}' => Some(('\u{0921}', '\u{093C}')), // ड़
        '\u{095D}' => Some(('\u{0922}', '\u{093C}')), // ढ़
        '\u{095E}' => Some(('\u{092B}', '\u{093C}')), // फ़
        '\u{095F}' => Some(('\u{092F}', '\u{093C}')), // य़
        // Bengali
        '\u{09DC}' => Some(('\u{09A1}', '\u{09BC}')), // ড়
        '\u{09DD}' => Some(('\u{09A2}', '\u{09BC}')), // ঢ়
        '\u{09DF}' => Some(('\u{09AF}', '\u{09BC}')), // য়
        // Gurmukhi
        '\u{0A33}' => Some(('\u{0A32}', '\u{0A3C}')), // ਲ਼
        '\u{0A36}' => Some(('\u{0A38}', '\u{0A3C}')), // ਸ਼
        '\u{0A59}' => Some(('\u{0A16}', '\u{0A3C}')), // ਖ਼
        '\u{0A5A}' => Some(('\u{0A17}', '\u{0A3C}')), // ਗ਼
        '\u{0A5B}' => Some(('\u{0A1C}', '\u{0A3C}')), // ਜ਼
        '\u{0A5E}' => Some(('\u{0A2B}', '\u{0A3C}')), // ਫ਼
        // Odia
        '\u{0B5C}' => Some(('\u{0B21}', '\u{0B3C}')), // ଡ଼
        '\u{0B5D}' => Some(('\u{0B22}', '\u{0B3C}')), // ଢ଼
        _ => None,
    }
}

/// Composes a `Base + Nukta` pair back into its precomposed NFC consonant if one exists.
pub fn compose_nukta_consonant(base: char, nukta: char) -> Option<char> {
    match (base, nukta) {
        ('\u{0915}', '\u{093C}') => Some('\u{0958}'),
        ('\u{0916}', '\u{093C}') => Some('\u{0959}'),
        ('\u{0917}', '\u{093C}') => Some('\u{095A}'),
        ('\u{091C}', '\u{093C}') => Some('\u{095B}'),
        ('\u{0921}', '\u{093C}') => Some('\u{095C}'),
        ('\u{0922}', '\u{093C}') => Some('\u{095D}'),
        ('\u{092B}', '\u{093C}') => Some('\u{095E}'),
        ('\u{092F}', '\u{093C}') => Some('\u{095F}'),
        ('\u{09A1}', '\u{09BC}') => Some('\u{09DC}'),
        ('\u{09A2}', '\u{09BC}') => Some('\u{09DD}'),
        ('\u{09AF}', '\u{09BC}') => Some('\u{09DF}'),
        ('\u{0A32}', '\u{0A3C}') => Some('\u{0A33}'),
        ('\u{0A38}', '\u{0A3C}') => Some('\u{0A36}'),
        ('\u{0A16}', '\u{0A3C}') => Some('\u{0A59}'),
        ('\u{0A17}', '\u{0A3C}') => Some('\u{0A5A}'),
        ('\u{0A1C}', '\u{0A3C}') => Some('\u{0A5B}'),
        ('\u{0A2B}', '\u{0A3C}') => Some('\u{0A5E}'),
        ('\u{0B21}', '\u{0B3C}') => Some('\u{0B5C}'),
        ('\u{0B22}', '\u{0B3C}') => Some('\u{0B5D}'),
        _ => None,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 13. Unicode 15.1+ UAX #29 Indic Conjunct Break (GB9c) Grapheme Clustering
// ─────────────────────────────────────────────────────────────────────────────

/// UAX #29 `Indic_Conjunct_Break` (`InCB`) property class for GB9c grapheme clustering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicConjunctBreak {
    None,
    /// Virama / Halant that joins two consonants into one extended grapheme cluster.
    Linker,
    /// Indic consonant capable of joining via a Linker.
    Consonant,
    /// Combining mark / nukta / ZWJ / ZWNJ that extends the cluster.
    Extend,
}

/// Classifies a character's Unicode 15.1 `Indic_Conjunct_Break` (`InCB`) property.
pub fn indic_conjunct_break(c: char) -> IndicConjunctBreak {
    if matches!(c, '\u{200C}' | '\u{200D}') {
        return IndicConjunctBreak::Extend;
    }
    let Some(script) = IndicScript::from_char(c) else {
        return IndicConjunctBreak::None;
    };
    match classify_indic_char(c, script) {
        IndicCategory::Virama => IndicConjunctBreak::Linker,
        IndicCategory::Consonant | IndicCategory::Ra => IndicConjunctBreak::Consonant,
        IndicCategory::DependentVowel
        | IndicCategory::Nukta
        | IndicCategory::Bindu
        | IndicCategory::Visarga
        | IndicCategory::GeminationMark => IndicConjunctBreak::Extend,
        _ => IndicConjunctBreak::None,
    }
}

/// Splits an Indic (or mixed) string into Extended Grapheme Clusters respecting Unicode 15.1
/// rule GB9c (`InCB=Consonant [InCB=Extend|Linker]* InCB=Linker [InCB=Extend|Linker]* × InCB=Consonant`)
/// so cursor navigation, text selection, and backspace never split a conjunct or matra.
pub fn indic_grapheme_clusters(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut clusters = Vec::new();
    let mut cluster_start = 0usize;
    let mut saw_consonant = indic_conjunct_break(chars[0].1) == IndicConjunctBreak::Consonant;
    let mut saw_linker = false;

    for i in 1..chars.len() {
        let (byte_pos, ch) = chars[i];
        let incb = indic_conjunct_break(ch);

        let should_join = match incb {
            IndicConjunctBreak::Extend => true,
            IndicConjunctBreak::Linker => {
                if saw_consonant {
                    saw_linker = true;
                }
                true
            }
            IndicConjunctBreak::Consonant => {
                // GB9c: join if preceded by Consonant + ... + Linker
                if saw_consonant && saw_linker {
                    saw_linker = false;
                    true
                } else {
                    false
                }
            }
            IndicConjunctBreak::None => false,
        };

        if !should_join {
            clusters.push(&text[cluster_start..byte_pos]);
            cluster_start = byte_pos;
            saw_consonant = incb == IndicConjunctBreak::Consonant;
            saw_linker = false;
        }
    }
    clusters.push(&text[cluster_start..]);
    clusters
}

// ─────────────────────────────────────────────────────────────────────────────
// 14. Script-Specific Numeral Transliteration & Formatting
// ─────────────────────────────────────────────────────────────────────────────

/// Returns the Unicode code point for digit `0` in the given Indic script.
pub const fn indic_zero_digit(script: IndicScript) -> char {
    match script {
        IndicScript::Devanagari => '\u{0966}', // ०
        IndicScript::Bengali => '\u{09E6}',    // ০
        IndicScript::Gurmukhi => '\u{0A66}',   // ੦
        IndicScript::Gujarati => '\u{0AE6}',   // ૦
        IndicScript::Odia => '\u{0B66}',       // ୦
        IndicScript::Tamil => '\u{0BE6}',      // ௦
        IndicScript::Telugu => '\u{0C66}',     // ౦
        IndicScript::Kannada => '\u{0CE6}',    // ೦
        IndicScript::Malayalam => '\u{0D66}',  // ൦
    }
}

/// Converts ASCII digits `'0'..='9'` in `input` into native digits of `script`.
pub fn format_indic_digits(input: &str, script: IndicScript) -> String {
    let base = indic_zero_digit(script) as u32;
    input
        .chars()
        .map(|c| {
            if c.is_ascii_digit() {
                char::from_u32(base + (c as u32 - '0' as u32)).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

/// Converts any Indic script digits (`०-९`, `০-৯`, `੦-੯`, `૦-૯`, `୦-୯`, `௦-௯`, `౦-౯`, `೦-೯`, `൦-൯`)
/// back to ASCII `'0'..='9'`.
pub fn normalize_indic_digits_to_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            let u = c as u32;
            for script in IndicScript::all() {
                let z = indic_zero_digit(script) as u32;
                if (z..=z + 9).contains(&u) {
                    return char::from_u32('0' as u32 + (u - z)).unwrap_or(c);
                }
            }
            c
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// 15. Script-Aware Visual Width & Caret-to-Cluster Mapping
// ─────────────────────────────────────────────────────────────────────────────

/// Caret hit-test entry mapping a visual horizontal span `[x_start, x_end)` to a logical
/// UTF-8 byte cluster index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretSpan {
    pub cluster: u32,
    pub x_start: i32,
    pub x_end: i32,
}

/// Computes visual caret hit-test spans from shaped Indic glyphs, coalescing all visual
/// glyphs that share the same logical `cluster` (including reordered pre-base matras,
/// split vowels, and combining marks) into contiguous selectable spans.
pub fn compute_caret_spans(glyphs: &[IndicShapedGlyph]) -> Vec<CaretSpan> {
    let mut spans: Vec<CaretSpan> = Vec::new();
    let mut pen_x: i32 = 0;

    for g in glyphs {
        let next_x = pen_x + g.x_advance as i32;
        if let Some(last) = spans.last_mut() {
            if last.cluster == g.cluster {
                last.x_end = last.x_end.max(next_x);
                pen_x = next_x;
                continue;
            }
        }
        spans.push(CaretSpan {
            cluster: g.cluster,
            x_start: pen_x,
            x_end: next_x,
        });
        pen_x = next_x;
    }
    spans
}

/// Resolves a horizontal pixel/font-unit coordinate `x` to the nearest logical UTF-8 byte
/// cluster offset using `spans`.
pub fn hit_test_indic_x(spans: &[CaretSpan], x: i32) -> Option<u32> {
    if spans.is_empty() {
        return None;
    }
    if x <= spans[0].x_start {
        return Some(spans[0].cluster);
    }
    for s in spans {
        if x < s.x_end {
            return Some(s.cluster);
        }
    }
    Some(spans.last().unwrap().cluster)
}
