//! Integration tests for the pan-Indian complex script shaper & OpenType `GPOS` Mark Attachment engine.

use nirvana_font::indic_scripts::*;
use std::collections::HashMap;

#[test]
fn script_detection_all_nine_scripts() {
    assert_eq!(detect_indic_script("नमस्ते"), Some(IndicScript::Devanagari));
    assert_eq!(detect_indic_script("বাংলাদেশ"), Some(IndicScript::Bengali));
    assert_eq!(detect_indic_script("ਪੰਜਾਬੀ"), Some(IndicScript::Gurmukhi));
    assert_eq!(detect_indic_script("ગુજરાતી"), Some(IndicScript::Gujarati));
    assert_eq!(detect_indic_script("ଓଡ଼ିଆ"), Some(IndicScript::Odia));
    assert_eq!(detect_indic_script("தமிழ்"), Some(IndicScript::Tamil));
    assert_eq!(detect_indic_script("తెలుగు"), Some(IndicScript::Telugu));
    assert_eq!(detect_indic_script("ಕನ್ನಡ"), Some(IndicScript::Kannada));
    assert_eq!(detect_indic_script("മലയാളം"), Some(IndicScript::Malayalam));
    assert_eq!(detect_indic_script("Hello World"), None);
}

#[test]
fn mixed_script_run_segmentation() {
    let text = "Hello বাংলা தமிழ் മലയാളം!";
    let runs = segment_script_runs(text);
    let scripts: Vec<Option<IndicScript>> = runs.iter().map(|r| r.script).collect();
    assert_eq!(
        scripts,
        vec![
            None,
            Some(IndicScript::Bengali),
            None,
            Some(IndicScript::Tamil),
            None,
            Some(IndicScript::Malayalam),
            None,
        ]
    );
    let reconstructed: String = runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(reconstructed, text);
}

#[test]
fn bengali_two_part_vowel_decomposition_and_reordering() {
    // ক + ো (U+09CB) -> decomposes to ে (U+09C7, pre-base) + া (U+09BE, post-base)
    // Visual order: ে + ক + া
    let visual = reorder_indic_string("কো");
    assert_eq!(visual, vec!['\u{09C7}', '\u{0995}', '\u{09BE}']);

    // ক + ৌ (U+09CC) -> ে + ক + ৗ
    let visual_au = reorder_indic_string("কৌ");
    assert_eq!(visual_au, vec!['\u{09C7}', '\u{0995}', '\u{09D7}']);

    // Bengali pre-base short-i: কি -> ি + ক
    let visual_i = reorder_indic_string("কি");
    assert_eq!(visual_i, vec!['\u{09BF}', '\u{0995}']);
}

#[test]
fn tamil_two_part_vowels_and_pre_base_reordering() {
    // கொ -> ெ + க + ா
    assert_eq!(
        reorder_indic_string("கொ"),
        vec!['\u{0BC6}', '\u{0B95}', '\u{0BBE}']
    );
    // கோ -> ே + க + ா
    assert_eq!(
        reorder_indic_string("கோ"),
        vec!['\u{0BC7}', '\u{0B95}', '\u{0BBE}']
    );
    // கௌ -> ெ + க + ௗ
    assert_eq!(
        reorder_indic_string("கௌ"),
        vec!['\u{0BC6}', '\u{0B95}', '\u{0BD7}']
    );
    // கை -> ை + க
    assert_eq!(reorder_indic_string("கை"), vec!['\u{0BC8}', '\u{0B95}']);
}

#[test]
fn malayalam_two_part_vowels_pre_base_ra_and_chillus() {
    // കൊ -> െ + ക + ാ
    assert_eq!(
        reorder_indic_string("കൊ"),
        vec!['\u{0D46}', '\u{0D15}', '\u{0D3E}']
    );
    // കോ -> േ + ക + ാ
    assert_eq!(
        reorder_indic_string("കോ"),
        vec!['\u{0D47}', '\u{0D15}', '\u{0D3E}']
    );
    // ക + ൌ (U+0D4C) -> െ + ക + ൗ
    assert_eq!(
        reorder_indic_string("\u{0D15}\u{0D4C}"),
        vec!['\u{0D46}', '\u{0D15}', '\u{0D57}']
    );

    // Pre-base Ra (`pref`): ക്ര (ക + ് + ര) -> reorders ് + ര before ക
    let kra = reorder_indic_string("ക്ര");
    assert_eq!(kra, vec!['\u{0D4D}', '\u{0D30}', '\u{0D15}']);

    // Atomic chillus: അവൻ (a-va-chillu_n)
    let summary = analyze_indic_text("അവൻ");
    assert_eq!(summary.chillu_count, 1);

    // Legacy chillu: ന + ് + ZWJ -> canonicalizes to ൻ (U+0D7B)
    let legacy = "ന\u{0D4D}\u{200D}";
    let shaped = reorder_indic_string(legacy);
    assert_eq!(shaped, vec!['\u{0D7B}']);
    assert!(is_malayalam_chillu('\u{0D7B}'));
}

#[test]
fn odia_two_part_vowels_and_reph() {
    // କୋ -> େ + କ + ା
    assert_eq!(
        reorder_indic_string("କୋ"),
        vec!['\u{0B47}', '\u{0B15}', '\u{0B3E}']
    );
    // କୌ -> େ + କ + ୗ
    assert_eq!(
        reorder_indic_string("କୌ"),
        vec!['\u{0B47}', '\u{0B15}', '\u{0B57}']
    );
    // Reph in Odia: ର୍କ (Ra + Virama + Ka) -> Ka + Ra + Virama
    assert_eq!(
        reorder_indic_string("ର୍କ"),
        vec!['\u{0B15}', '\u{0B30}', '\u{0B4D}']
    );
}

#[test]
fn devanagari_gujarati_reph_rakar_and_pre_base_matra() {
    // Devanagari: कर्म (ka + ra + virama + ma) -> क | म + र + ्
    let karma = reorder_indic_string("कर्म");
    assert_eq!(karma, vec!['\u{0915}', '\u{092E}', '\u{0930}', '\u{094D}']);

    // Devanagari: क्रि (ka + virama + ra + short_i) -> short_i moves before cluster
    let kri = reorder_indic_string("क्रि");
    assert_eq!(kri[0], '\u{093F}');

    // Gujarati: કિ (ka + short_i) -> િ + ક
    assert_eq!(reorder_indic_string("કિ"), vec!['\u{0ABF}', '\u{0A95}']);

    // Gujarati Reph: કર્મ -> ક | મ + ર + ્
    let guj_karma = reorder_indic_string("કર્મ");
    assert_eq!(
        guj_karma,
        vec!['\u{0A95}', '\u{0AAE}', '\u{0AB0}', '\u{0ACD}']
    );
}

#[test]
fn gurmukhi_kannada_telugu_shaping() {
    // Gurmukhi: ਕਿ -> ਿ + ਕ (no reph in Gurmukhi)
    assert_eq!(reorder_indic_string("ਕਿ"), vec!['\u{0A3F}', '\u{0A15}']);
    let guru_summary = analyze_indic_text("ਰ੍ਕ");
    assert_eq!(guru_summary.reph_count, 0);

    // Telugu split vowel: కై -> క + ె + ౖ
    let tel_kai = reorder_indic_string("కై");
    assert_eq!(tel_kai, vec!['\u{0C15}', '\u{0C46}', '\u{0C56}']);

    // Kannada 3-part split vowel: ಕೋ -> ಕ + ೆ + ೂ + ೕ
    let kan_ko = reorder_indic_string("ಕೋ");
    assert_eq!(
        kan_ko,
        vec!['\u{0C95}', '\u{0CC6}', '\u{0CC2}', '\u{0CD5}']
    );

    // Kannada Reph moves after syllable: ರ್ಕ -> ಕ + ರ + ್
    let kan_reph = reorder_indic_string("ರ್ಕ");
    assert_eq!(kan_reph, vec!['\u{0C95}', '\u{0CB0}', '\u{0CCD}']);
}

#[test]
fn gpos_mark_to_base_and_mark_to_mark_binary_roundtrip_and_positioning() {
    // Build a GPOS table with:
    // - Type 4 Mark-to-Base: base glyph 10 (e.g. क) has class-0 anchor (250, 700);
    //   mark glyph 50 (e.g. े) has class-0 anchor (100, 650).
    //   Expected raw delta: dx = 250 - 100 = 150, dy = 700 - 650 = 50.
    //   After advancing past base (advance = 600), x_offset = 150 - 600 = -450, y_offset = 50.
    // - Type 6 Mark-to-Mark: mark2 glyph 50 (े) has class-0 anchor (110, 820);
    //   mark1 glyph 51 (ं bindu) has class-0 anchor (90, 780).
    //   Expected delta from mark2: dx = +20, dy = +40 => accumulated x_offset = -430, y_offset = 90.
    let mut m2b = MarkToBaseSubtable {
        mark_class_count: 1,
        marks: HashMap::new(),
        bases: HashMap::new(),
    };
    m2b.marks.insert(
        50,
        MarkRecord {
            mark_class: 0,
            anchor: Anchor {
                x: 100,
                y: 650,
                anchor_point: None,
            },
        },
    );
    m2b.bases.insert(
        10,
        vec![Some(Anchor {
            x: 250,
            y: 700,
            anchor_point: Some(3),
        })],
    );

    let mut m2m = MarkToMarkSubtable {
        mark_class_count: 1,
        mark1: HashMap::new(),
        mark2: HashMap::new(),
    };
    m2m.mark1.insert(
        51,
        MarkRecord {
            mark_class: 0,
            anchor: Anchor {
                x: 90,
                y: 780,
                anchor_point: None,
            },
        },
    );
    m2m.mark2.insert(
        50,
        vec![Some(Anchor {
            x: 110,
            y: 820,
            anchor_point: None,
        })],
    );

    let mut builder = GposMarkBuilder::new();
    builder.add_mark_to_base(m2b).add_mark_to_mark(m2m);
    let binary = builder.build();

    let parsed = GposMarkTable::parse(&binary).expect("valid GPOS binary must parse");
    assert_eq!(parsed.mark_to_base.len(), 1);
    assert_eq!(parsed.mark_to_mark.len(), 1);
    assert_eq!(parsed.mark_to_base_offset(10, 50), Some((150, 50)));
    assert_eq!(parsed.mark_to_mark_offset(50, 51), Some((20, 40)));

    // Run end-to-end shaping with GPOS attached on "कें" (Ka + E-matra + Anusvara).
    let shaped = shape_indic_text(
        "कें",
        |c| match c {
            '\u{0915}' => 10,
            '\u{0947}' => 50,
            '\u{0902}' => 51,
            _ => 0,
        },
        |gid| if gid == 10 { 600 } else { 0 },
        Some(&parsed),
    );
    assert_eq!(shaped.len(), 3);
    assert_eq!((shaped[0].x_offset, shaped[0].y_offset), (0, 0));
    assert_eq!((shaped[1].x_offset, shaped[1].y_offset), (-450, 50));
    assert_eq!((shaped[2].x_offset, shaped[2].y_offset), (-430, 90));
}

#[test]
fn gpos_mark_to_ligature_and_gdef_roundtrip() {
    let mut m2l = MarkToLigatureSubtable {
        mark_class_count: 1,
        marks: HashMap::new(),
        ligatures: HashMap::new(),
    };
    m2l.marks.insert(
        80,
        MarkRecord {
            mark_class: 0,
            anchor: Anchor {
                x: 50,
                y: 600,
                anchor_point: None,
            },
        },
    );
    m2l.ligatures.insert(
        200,
        LigatureAttach {
            components: vec![
                vec![Some(Anchor {
                    x: 150,
                    y: 720,
                    anchor_point: None,
                })],
                vec![Some(Anchor {
                    x: 420,
                    y: 720,
                    anchor_point: None,
                })],
            ],
        },
    );
    let bytes = m2l.serialize();
    let parsed = MarkToLigatureSubtable::parse(&bytes, 0).expect("MarkToLigature must parse");
    assert_eq!(parsed.attachment_offset(200, 0, 80), Some((100, 120)));
    assert_eq!(parsed.attachment_offset(200, 1, 80), Some((370, 120)));

    let mut gdef = GdefTable::default();
    gdef.glyph_class_def.classes.insert(10, 1); // Base
    gdef.glyph_class_def.classes.insert(200, 2); // Ligature
    gdef.glyph_class_def.classes.insert(50, 3); // Mark
    gdef.glyph_class_def.classes.insert(51, 3); // Mark
    let gdef_bytes = gdef.serialize();
    let parsed_gdef = GdefTable::parse(&gdef_bytes).expect("GDEF must parse");
    assert_eq!(parsed_gdef.glyph_class(10), GdefGlyphClass::Base);
    assert_eq!(parsed_gdef.glyph_class(200), GdefGlyphClass::Ligature);
    assert_eq!(parsed_gdef.glyph_class(50), GdefGlyphClass::Mark);
}

#[test]
fn akhand_tagging_nukta_graphemes_and_digits() {
    let raw: Vec<(char, u32)> = "क्ष".char_indices().map(|(b, c)| (c, b as u32)).collect();
    let mut syls = cluster_indic_syllables(&raw, IndicScript::Devanagari);
    let matched = tag_akhand_conjuncts(&mut syls[0]);
    assert_eq!(matched, vec!["DEVA_KSSA"]);
    assert!(syls[0].items[0].features.contains(IndicFeatureMask::AKHN));

    // Nukta roundtrip
    assert_eq!(decompose_nukta_consonant('\u{0958}'), Some(('क', '\u{093C}')));
    assert_eq!(compose_nukta_consonant('क', '\u{093C}'), Some('\u{0958}'));

    // UAX #29 GB9c Indic Conjunct Break grapheme clusters
    let clusters = indic_grapheme_clusters("क्षेत्र");
    assert_eq!(clusters, vec!["क्षे", "त्र"]);

    // Digit transliteration across scripts
    let bn = format_indic_digits("2026", IndicScript::Bengali);
    assert_eq!(bn, "২০২৬");
    assert_eq!(normalize_indic_digits_to_ascii(&bn), "2026");

    let ml = format_indic_digits("9876", IndicScript::Malayalam);
    assert_eq!(ml, "൯൮൭൬");
    assert_eq!(normalize_indic_digits_to_ascii(&ml), "9876");
}
