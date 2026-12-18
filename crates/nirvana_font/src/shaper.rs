//! Sovereign Complex Script Shaper & OpenType `GSUB` / `GPOS` Table Engine (`#![forbid(unsafe_code)]`).
//!
//! Provides:
//! - OpenType `GSUB` binary lookup parser & substitution engine (Single, Multiple, Ligature lookups)
//! - OpenType `GPOS` binary pair-kerning lookup parser (PairPos Format 1)
//! - **Devanagari / Indic Script Shaper**: syllable clustering, pre-base short-I matra (`U+093F`)
//!   visual reordering, Reph (`Ra + Virama`) post-base reordering, and conjunct ligature hooks
//! - **Arabic Contextual Joining Shaper**: Dual-Joining / Right-Joining / Transparent state machine
//!   mapping logical Arabic code points to isolated/initial/medial/final Presentation Form-B glyphs
//!   plus mandatory `Lam + Alef` ligatures!
#![forbid(unsafe_code)]

use std::collections::HashMap;

/// OpenType GSUB lookup rules parsed from a font's `GSUB` table (or built programmatically).
#[derive(Debug, Clone, Default)]
pub struct GsubTable {
    /// Lookup Type 1: `glyph_id -> replacement_glyph_id`.
    pub single: HashMap<u16, u16>,
    /// Lookup Type 2: `glyph_id -> [glyph_id, ...]`.
    pub multiple: HashMap<u16, Vec<u16>>,
    /// Lookup Type 4: `first_glyph -> Vec<(remaining_glyphs, ligature_glyph)>` (longest match first).
    pub ligatures: HashMap<u16, Vec<(Vec<u16>, u16)>>,
}

impl GsubTable {
    /// Parses standard OpenType `GSUB` v1.0/v1.1 LookupList (Types 1, 2, and 4).
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let lookup_list_off = u16::from_be_bytes([data[8], data[9]]) as usize;
        if lookup_list_off + 2 > data.len() {
            return None;
        }
        let lookup_count = be_u16(data, lookup_list_off)? as usize;
        let mut table = Self::default();

        for i in 0..lookup_count {
            let loff_rel = be_u16(data, lookup_list_off + 2 + i * 2)? as usize;
            let loff = lookup_list_off + loff_rel;
            let lookup_type = be_u16(data, loff)?;
            let subtable_count = be_u16(data, loff + 4)? as usize;
            for s in 0..subtable_count {
                let soff_rel = be_u16(data, loff + 6 + s * 2)? as usize;
                let soff = loff + soff_rel;
                match lookup_type {
                    1 => parse_gsub_single(data, soff, &mut table),
                    2 => parse_gsub_multiple(data, soff, &mut table),
                    4 => parse_gsub_ligature(data, soff, &mut table),
                    _ => {}
                }
            }
        }
        // Sort ligatures longest-sequence-first per OpenType GSUB spec.
        for list in table.ligatures.values_mut() {
            list.sort_by_key(|b| std::cmp::Reverse(b.0.len()));
        }
        Some(table)
    }

    /// Applies GSUB ligature & single substitutions to a glyph sequence in-place.
    pub fn apply(&self, glyphs: &[u16]) -> Vec<u16> {
        let mut out = Vec::with_capacity(glyphs.len());
        let mut i = 0;
        while i < glyphs.len() {
            let g = glyphs[i];
            if let Some(cands) = self.ligatures.get(&g) {
                let mut matched = None;
                for (rest, lig) in cands {
                    if i + 1 + rest.len() <= glyphs.len()
                        && glyphs[i + 1..i + 1 + rest.len()] == rest[..]
                    {
                        matched = Some((rest.len(), *lig));
                        break;
                    }
                }
                if let Some((consumed, lig)) = matched {
                    out.push(lig);
                    i += 1 + consumed;
                    continue;
                }
            }
            if let Some(mult) = self.multiple.get(&g) {
                out.extend_from_slice(mult);
            } else if let Some(&rep) = self.single.get(&g) {
                out.push(rep);
            } else {
                out.push(g);
            }
            i += 1;
        }
        out
    }
}

/// OpenType `GPOS` pair-kerning table (`(left_glyph, right_glyph) -> x_advance_delta`).
#[derive(Debug, Clone, Default)]
pub struct GposKerningTable {
    pub pairs: HashMap<(u16, u16), i16>,
}

impl GposKerningTable {
    /// Parses OpenType `GPOS` PairPos Format 1 lookups (xAdvance kerning adjustments).
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let lookup_list_off = u16::from_be_bytes([data[8], data[9]]) as usize;
        let lookup_count = be_u16(data, lookup_list_off)? as usize;
        let mut table = Self::default();

        for i in 0..lookup_count {
            let loff_rel = be_u16(data, lookup_list_off + 2 + i * 2)? as usize;
            let loff = lookup_list_off + loff_rel;
            let lookup_type = be_u16(data, loff)?;
            if lookup_type != 2 {
                continue;
            }
            let subtable_count = be_u16(data, loff + 4)? as usize;
            for s in 0..subtable_count {
                let soff_rel = be_u16(data, loff + 6 + s * 2)? as usize;
                parse_gpos_pair_fmt1(data, loff + soff_rel, &mut table);
            }
        }
        Some(table)
    }

    pub fn kern(&self, left: u16, right: u16) -> i16 {
        self.pairs.get(&(left, right)).copied().unwrap_or(0)
    }
}

// ---- Devanagari / Indic Complex Script Shaper ----

const DEVANAGARI_VIRAMA: char = '\u{094D}';
const DEVANAGARI_RA: char = '\u{0930}';
const DEVANAGARI_SHORT_I: char = '\u{093F}';

fn is_devanagari_consonant(c: char) -> bool {
    matches!(c, '\u{0915}'..='\u{0939}' | '\u{0958}'..='\u{095F}')
}

fn is_devanagari_nukta(c: char) -> bool {
    c == '\u{093C}'
}

fn is_devanagari_matra_or_mark(c: char) -> bool {
    matches!(c, '\u{093E}'..='\u{094C}' | '\u{0901}'..='\u{0903}' | '\u{0951}'..='\u{0954}')
}

/// Visual-order shaped Devanagari glyph item with cluster index & OpenType feature tag hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndicGlyph {
    pub ch: char,
    /// Original character index inside the input string (for caret/selection mapping).
    pub cluster: usize,
    /// Feature hint (`"rphf"` for Reph, `"half"` for consonant+virama half-form, `"pref"` for pre-base matra).
    pub feature: Option<&'static str>,
}

/// Shapes a Devanagari text run into visual glyph order per Unicode / OpenType Indic2 spec:
/// 1. Segments consonant-virama conjunct syllables (`C (Nukta)? (Virama C (Nukta)?)* Matras*`)
/// 2. Marks pre-base half-forms (`C + Virama` before base consonant -> `"half"`)
/// 3. Moves short-I matra (`ि` `U+093F`) to the **start** of its orthographic syllable (`"pref"`)
/// 4. Moves Reph (`र्` `U+0930 + U+094D` at start of syllable) to **after** the base consonant + matra (`"rphf"`).
pub fn shape_devanagari(text: &str) -> Vec<IndicGlyph> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;

    while i < chars.len() {
        let (cluster_start, c0) = chars[i];
        if !is_devanagari_consonant(c0) {
            out.push(IndicGlyph { ch: c0, cluster: cluster_start, feature: None });
            i += 1;
            continue;
        }

        // Gather one orthographic syllable: consonant chain + dependent vowel signs/marks.
        let syl_start = i;
        i += 1;
        if i < chars.len() && is_devanagari_nukta(chars[i].1) {
            i += 1;
        }
        while i + 1 < chars.len()
            && chars[i].1 == DEVANAGARI_VIRAMA
            && is_devanagari_consonant(chars[i + 1].1)
        {
            i += 2;
            if i < chars.len() && is_devanagari_nukta(chars[i].1) {
                i += 1;
            }
        }
        // Trailing halant (explicit virama) or vowel matras / anusvara / chandrabindu.
        if i < chars.len() && chars[i].1 == DEVANAGARI_VIRAMA {
            i += 1;
        }
        while i < chars.len() && is_devanagari_matra_or_mark(chars[i].1) {
            i += 1;
        }

        let syl = &chars[syl_start..i];
        let mut items: Vec<IndicGlyph> = Vec::with_capacity(syl.len());
        let mut has_short_i = false;
        let mut has_reph = false;

        let mut start_idx = 0;
        // Detect leading Reph (`र` + `्` followed by another consonant)
        if syl.len() >= 3
            && syl[0].1 == DEVANAGARI_RA
            && syl[1].1 == DEVANAGARI_VIRAMA
            && is_devanagari_consonant(syl[2].1)
        {
            has_reph = true;
            start_idx = 2;
        }

        let mut j = start_idx;
        while j < syl.len() {
            let ch = syl[j].1;
            if ch == DEVANAGARI_SHORT_I {
                has_short_i = true;
                j += 1;
                continue;
            }
            let is_half = is_devanagari_consonant(ch)
                && j + 2 < syl.len()
                && syl[j + 1].1 == DEVANAGARI_VIRAMA
                && is_devanagari_consonant(syl[j + 2].1);
            items.push(IndicGlyph {
                ch,
                cluster: cluster_start,
                feature: if is_half { Some("half") } else { None },
            });
            j += 1;
        }

        // Pre-base short-I matra moves to visual start of the syllable!
        if has_short_i {
            out.push(IndicGlyph {
                ch: DEVANAGARI_SHORT_I,
                cluster: cluster_start,
                feature: Some("pref"),
            });
        }
        out.extend(items);
        // Reph moves to visual end of the syllable (over the base/matra)!
        if has_reph {
            out.push(IndicGlyph {
                ch: DEVANAGARI_RA,
                cluster: cluster_start,
                feature: Some("rphf"),
            });
        }
    }
    out
}

// ---- Arabic Contextual Joining Shaper (Unicode Standard §9.2) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinType {
    None,
    Right,       // Connects only to preceding (right) letter (e.g. Alef, Dal, Reh, Waw)
    Dual,        // Connects to both right & left (e.g. Beh, Teh, Seen, Meem, Lam)
    Transparent, // Harakat / tashkeel diacritics (do not break joining!)
}

/// Arabic contextual presentation forms (`isolated`, `final`, `initial`, `medial`).
fn arabic_forms(c: char) -> Option<(JoinType, char, char, char, char)> {
    match c {
        '\u{0622}' => Some((JoinType::Right, '\u{FE81}', '\u{FE82}', '\u{FE81}', '\u{FE82}')), // Alef Madda
        '\u{0623}' => Some((JoinType::Right, '\u{FE83}', '\u{FE84}', '\u{FE83}', '\u{FE84}')), // Alef Hamza Above
        '\u{0625}' => Some((JoinType::Right, '\u{FE87}', '\u{FE88}', '\u{FE87}', '\u{FE88}')), // Alef Hamza Below
        '\u{0627}' => Some((JoinType::Right, '\u{FE8D}', '\u{FE8E}', '\u{FE8D}', '\u{FE8E}')), // Alef
        '\u{0628}' => Some((JoinType::Dual,  '\u{FE8F}', '\u{FE90}', '\u{FE91}', '\u{FE92}')), // Beh
        '\u{0629}' => Some((JoinType::Right, '\u{FE93}', '\u{FE94}', '\u{FE93}', '\u{FE94}')), // Teh Marbuta
        '\u{062A}' => Some((JoinType::Dual,  '\u{FE95}', '\u{FE96}', '\u{FE97}', '\u{FE98}')), // Teh
        '\u{062B}' => Some((JoinType::Dual,  '\u{FE99}', '\u{FE9A}', '\u{FE9B}', '\u{FE9C}')), // Theh
        '\u{062C}' => Some((JoinType::Dual,  '\u{FE9D}', '\u{FE9E}', '\u{FE9F}', '\u{FEA0}')), // Jeem
        '\u{062D}' => Some((JoinType::Dual,  '\u{FEA1}', '\u{FEA2}', '\u{FEA3}', '\u{FEA4}')), // Hah
        '\u{062E}' => Some((JoinType::Dual,  '\u{FEA5}', '\u{FEA6}', '\u{FEA7}', '\u{FEA8}')), // Khah
        '\u{062F}' => Some((JoinType::Right, '\u{FEA9}', '\u{FEAA}', '\u{FEA9}', '\u{FEAA}')), // Dal
        '\u{0630}' => Some((JoinType::Right, '\u{FEAB}', '\u{FEAC}', '\u{FEAB}', '\u{FEAC}')), // Thal
        '\u{0631}' => Some((JoinType::Right, '\u{FEAD}', '\u{FEAE}', '\u{FEAD}', '\u{FEAE}')), // Reh
        '\u{0632}' => Some((JoinType::Right, '\u{FEAF}', '\u{FEB0}', '\u{FEAF}', '\u{FEB0}')), // Zain
        '\u{0633}' => Some((JoinType::Dual,  '\u{FEB1}', '\u{FEB2}', '\u{FEB3}', '\u{FEB4}')), // Seen
        '\u{0634}' => Some((JoinType::Dual,  '\u{FEB5}', '\u{FEB6}', '\u{FEB7}', '\u{FEB8}')), // Sheen
        '\u{0635}' => Some((JoinType::Dual,  '\u{FEB9}', '\u{FEBA}', '\u{FEBB}', '\u{FEBC}')), // Sad
        '\u{0636}' => Some((JoinType::Dual,  '\u{FEBD}', '\u{FEBE}', '\u{FEBF}', '\u{FEC0}')), // Dad
        '\u{0637}' => Some((JoinType::Dual,  '\u{FEC1}', '\u{FEC2}', '\u{FEC3}', '\u{FEC4}')), // Tah
        '\u{0638}' => Some((JoinType::Dual,  '\u{FEC5}', '\u{FEC6}', '\u{FEC7}', '\u{FEC8}')), // Zah
        '\u{0639}' => Some((JoinType::Dual,  '\u{FEC9}', '\u{FECA}', '\u{FECB}', '\u{FECC}')), // Ain
        '\u{063A}' => Some((JoinType::Dual,  '\u{FECD}', '\u{FECE}', '\u{FECF}', '\u{FED0}')), // Ghain
        '\u{0641}' => Some((JoinType::Dual,  '\u{FED1}', '\u{FED2}', '\u{FED3}', '\u{FED4}')), // Feh
        '\u{0642}' => Some((JoinType::Dual,  '\u{FED5}', '\u{FED6}', '\u{FED7}', '\u{FED8}')), // Qaf
        '\u{0643}' => Some((JoinType::Dual,  '\u{FED9}', '\u{FEDA}', '\u{FEDB}', '\u{FEDC}')), // Kaf
        '\u{0644}' => Some((JoinType::Dual,  '\u{FEDD}', '\u{FEDE}', '\u{FEDF}', '\u{FEE0}')), // Lam
        '\u{0645}' => Some((JoinType::Dual,  '\u{FEE1}', '\u{FEE2}', '\u{FEE3}', '\u{FEE4}')), // Meem
        '\u{0646}' => Some((JoinType::Dual,  '\u{FEE5}', '\u{FEE6}', '\u{FEE7}', '\u{FEE8}')), // Noon
        '\u{0647}' => Some((JoinType::Dual,  '\u{FEE9}', '\u{FEEA}', '\u{FEEB}', '\u{FEEC}')), // Heh
        '\u{0648}' => Some((JoinType::Right, '\u{FEED}', '\u{FEEE}', '\u{FEED}', '\u{FEEE}')), // Waw
        '\u{0649}' => Some((JoinType::Right, '\u{FEEF}', '\u{FEF0}', '\u{FEEF}', '\u{FEF0}')), // Alef Maksura
        '\u{064A}' => Some((JoinType::Dual,  '\u{FEF1}', '\u{FEF2}', '\u{FEF3}', '\u{FEF4}')), // Yeh
        _ => None,
    }
}

fn join_type(c: char) -> JoinType {
    if matches!(c, '\u{064B}'..='\u{065F}' | '\u{0670}') {
        return JoinType::Transparent;
    }
    arabic_forms(c).map(|(jt, _, _, _, _)| jt).unwrap_or(JoinType::None)
}

/// Shapes an Arabic string into Unicode Presentation Form-B contextual forms (`isol`/`init`/`medi`/`fina`)
/// including mandatory `Lam + Alef` ligatures (`لا` -> `U+FEFB` / `U+FEFC`).
pub fn shape_arabic(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() * 2);
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        // Check preceding non-transparent character's ability to join left (`Dual`).
        let prev_joins_left = (0..i)
            .rev()
            .map(|k| join_type(chars[k]))
            .find(|&jt| jt != JoinType::Transparent)
            .is_some_and(|jt| jt == JoinType::Dual);

        // Mandatory Lam + Alef ligature!
        if c == '\u{0644}' && i + 1 < chars.len() {
            let lig = match chars[i + 1] {
                '\u{0622}' => Some(if prev_joins_left { '\u{FEF6}' } else { '\u{FEF5}' }),
                '\u{0623}' => Some(if prev_joins_left { '\u{FEF8}' } else { '\u{FEF7}' }),
                '\u{0625}' => Some(if prev_joins_left { '\u{FEFA}' } else { '\u{FEF9}' }),
                '\u{0627}' => Some(if prev_joins_left { '\u{FEFC}' } else { '\u{FEFB}' }),
                _ => None,
            };
            if let Some(lch) = lig {
                out.push(lch);
                i += 2;
                continue;
            }
        }

        if let Some((jt, isol, fina, init, medi)) = arabic_forms(c) {
            let next_joins_right = (i + 1..chars.len())
                .map(|k| join_type(chars[k]))
                .find(|&t| t != JoinType::Transparent)
                .is_some_and(|t| matches!(t, JoinType::Right | JoinType::Dual));
            let shaped = match (prev_joins_left, jt == JoinType::Dual && next_joins_right) {
                (false, false) => isol,
                (true, false) => fina,
                (false, true) => init,
                (true, true) => medi,
            };
            out.push(shaped);
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

// ---- OpenType binary parsing helpers ----

fn be_u16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn be_i16(b: &[u8], o: usize) -> Option<i16> {
    b.get(o..o + 2).map(|s| i16::from_be_bytes([s[0], s[1]]))
}

fn parse_coverage(data: &[u8], off: usize) -> Vec<u16> {
    let Some(fmt) = be_u16(data, off) else { return Vec::new() };
    let mut glyphs = Vec::new();
    match fmt {
        1 => {
            let count = be_u16(data, off + 2).unwrap_or(0) as usize;
            for i in 0..count {
                if let Some(g) = be_u16(data, off + 4 + i * 2) {
                    glyphs.push(g);
                }
            }
        }
        2 => {
            let range_count = be_u16(data, off + 2).unwrap_or(0) as usize;
            for i in 0..range_count {
                let r = off + 4 + i * 6;
                let (Some(start), Some(end)) = (be_u16(data, r), be_u16(data, r + 2)) else {
                    break;
                };
                for g in start..=end {
                    glyphs.push(g);
                }
            }
        }
        _ => {}
    }
    glyphs
}

fn parse_gsub_single(data: &[u8], off: usize, out: &mut GsubTable) {
    let Some(fmt) = be_u16(data, off) else { return };
    let Some(cov_rel) = be_u16(data, off + 2) else { return };
    let cov = parse_coverage(data, off + cov_rel as usize);
    match fmt {
        1 => {
            if let Some(delta) = be_i16(data, off + 4) {
                for g in cov {
                    out.single.insert(g, (g as i32 + delta as i32) as u16);
                }
            }
        }
        2 => {
            let count = be_u16(data, off + 4).unwrap_or(0) as usize;
            for (i, g) in cov.into_iter().take(count).enumerate() {
                if let Some(rep) = be_u16(data, off + 6 + i * 2) {
                    out.single.insert(g, rep);
                }
            }
        }
        _ => {}
    }
}

fn parse_gsub_multiple(data: &[u8], off: usize, out: &mut GsubTable) {
    if be_u16(data, off) != Some(1) {
        return;
    }
    let Some(cov_rel) = be_u16(data, off + 2) else { return };
    let cov = parse_coverage(data, off + cov_rel as usize);
    let seq_count = be_u16(data, off + 4).unwrap_or(0) as usize;
    for (i, g) in cov.into_iter().take(seq_count).enumerate() {
        let Some(seq_rel) = be_u16(data, off + 6 + i * 2) else { continue };
        let seq_off = off + seq_rel as usize;
        let gcount = be_u16(data, seq_off).unwrap_or(0) as usize;
        let mut seq = Vec::with_capacity(gcount);
        for k in 0..gcount {
            if let Some(sg) = be_u16(data, seq_off + 2 + k * 2) {
                seq.push(sg);
            }
        }
        out.multiple.insert(g, seq);
    }
}

fn parse_gsub_ligature(data: &[u8], off: usize, out: &mut GsubTable) {
    if be_u16(data, off) != Some(1) {
        return;
    }
    let Some(cov_rel) = be_u16(data, off + 2) else { return };
    let cov = parse_coverage(data, off + cov_rel as usize);
    let set_count = be_u16(data, off + 4).unwrap_or(0) as usize;
    for (i, first_g) in cov.into_iter().take(set_count).enumerate() {
        let Some(set_rel) = be_u16(data, off + 6 + i * 2) else { continue };
        let set_off = off + set_rel as usize;
        let lig_count = be_u16(data, set_off).unwrap_or(0) as usize;
        for l in 0..lig_count {
            let Some(lig_rel) = be_u16(data, set_off + 2 + l * 2) else { continue };
            let loff = set_off + lig_rel as usize;
            let Some(lig_glyph) = be_u16(data, loff) else { continue };
            let comp_count = be_u16(data, loff + 2).unwrap_or(0) as usize;
            if comp_count < 2 {
                continue;
            }
            let mut rest = Vec::with_capacity(comp_count - 1);
            for c in 0..(comp_count - 1) {
                if let Some(cg) = be_u16(data, loff + 4 + c * 2) {
                    rest.push(cg);
                }
            }
            out.ligatures.entry(first_g).or_default().push((rest, lig_glyph));
        }
    }
}

fn parse_gpos_pair_fmt1(data: &[u8], off: usize, out: &mut GposKerningTable) {
    if be_u16(data, off) != Some(1) {
        return;
    }
    let Some(cov_rel) = be_u16(data, off + 2) else { return };
    let Some(vf1) = be_u16(data, off + 4) else { return };
    let Some(vf2) = be_u16(data, off + 6) else { return };
    // ValueRecord byte size = 2 * popcount(valueFormat)
    let vr1_bytes = (vf1.count_ones() as usize) * 2;
    let vr2_bytes = (vf2.count_ones() as usize) * 2;
    let rec_size = 2 + vr1_bytes + vr2_bytes;
    let x_adv_offset_in_vr1 = if (vf1 & 0x0004) != 0 {
        Some(((vf1 & 0x0003).count_ones() as usize) * 2)
    } else {
        None
    };

    let cov = parse_coverage(data, off + cov_rel as usize);
    let set_count = be_u16(data, off + 8).unwrap_or(0) as usize;
    for (i, left_g) in cov.into_iter().take(set_count).enumerate() {
        let Some(set_rel) = be_u16(data, off + 10 + i * 2) else { continue };
        let set_off = off + set_rel as usize;
        let pair_count = be_u16(data, set_off).unwrap_or(0) as usize;
        for p in 0..pair_count {
            let rec = set_off + 2 + p * rec_size;
            let Some(right_g) = be_u16(data, rec) else { continue };
            if let Some(xoff) = x_adv_offset_in_vr1
                && let Some(dx) = be_i16(data, rec + 2 + xoff)
                && dx != 0
            {
                out.pairs.insert((left_g, right_g), dx);
            }
        }
    }
}
