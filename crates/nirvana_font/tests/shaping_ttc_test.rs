//! Integration tests for Phase 9 Typography: `ttcf` Font Collections, Devanagari/Indic
//! syllable shaping, Arabic contextual joining + Lam-Alef ligatures, and OpenType GSUB/GPOS.

use nirvana_font::shaper::{GsubTable, shape_arabic, shape_devanagari};
use nirvana_font::ttc::{FontCollection, build_ttc_v1};
use nirvana_font::{DEFAULT_FONT_BYTES, Font};

#[test]
fn ttc_collection_build_list_and_extract_valid_fonts() {
    let ttc = build_ttc_v1(&[DEFAULT_FONT_BYTES, DEFAULT_FONT_BYTES]).expect("build ttc");
    assert!(FontCollection::is_ttc(&ttc));

    let col = FontCollection::parse(&ttc).expect("parse ttc");
    assert_eq!(col.face_count(), 2);
    let faces = col.list_faces();
    assert_eq!(faces.len(), 2);
    assert!(faces[0].num_tables > 4);

    // Extract both faces and verify each parses cleanly as a standalone Font!
    for i in 0..2 {
        let sfnt = col.extract_face_sfnt(i).expect("extract sfnt");
        let font = Font::from_bytes(&sfnt).expect("load extracted sfnt font");
        assert!(font.units_per_em() > 0.0);
    }
}

#[test]
fn devanagari_reordering_arabic_joining_and_gsub_ligatures() {
    // 1. Devanagari short-I matra (`कि` = क + ि) MUST reorder visually to `[ि, क]`!
    let ki = shape_devanagari("कि");
    assert_eq!(ki.len(), 2);
    assert_eq!(ki[0].ch, '\u{093F}');
    assert_eq!(ki[0].feature, Some("pref"));
    assert_eq!(ki[1].ch, 'क');

    // 2. Devanagari Reph (`कर्म` = क + र + ् + म) -> Reph moves AFTER base `म`!
    let karma = shape_devanagari("कर्म");
    assert_eq!(karma[0].ch, 'क');
    assert_eq!(karma[1].ch, 'म');
    assert_eq!(karma[2].ch, 'र');
    assert_eq!(karma[2].feature, Some("rphf"));

    // 3. Conjunct half-form (`नमस्ते` -> स before ्+त gets `"half"` feature)
    let namaste = shape_devanagari("नमस्ते");
    assert!(namaste.iter().any(|g| g.ch == 'स' && g.feature == Some("half")));

    // 4. Arabic contextual joining + mandatory Lam-Alef ligature (`سلام`)
    let salam = shape_arabic("سلام");
    let chars: Vec<char> = salam.chars().collect();
    // Seen initial (U+FEB3), Lam-Alef final ligature (U+FEFC), Meem isolated (U+FEE1)!
    assert_eq!(chars[0], '\u{FEB3}', "Seen initial");
    assert_eq!(chars[1], '\u{FEFC}', "Lam-Alef final ligature");
    assert_eq!(chars[2], '\u{FEE1}', "Meem isolated");

    // 5. GSUB ligature + single substitution
    let mut gsub = GsubTable::default();
    gsub.ligatures.insert(10, vec![(vec![20, 30], 99), (vec![20], 88)]);
    gsub.single.insert(40, 41);
    assert_eq!(gsub.apply(&[10, 20, 30, 40, 10, 20]), vec![99, 41, 88]);
}
