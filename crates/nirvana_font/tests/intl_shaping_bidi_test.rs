//! Integration & stress tests for Phase 5/10 Part A:
//! UAX #9 Unicode Bidi, UAX #14 Line Breaking & Kinsoku/Thai/CJK segmentation,
//! UAX #24 Script Run Resolution, Liang Pattern Hyphenation,
//! Arabic/Syriac/N'Ko Joining, Vertical CJK (`vert`/`vrt2`), `font-variant-*`,
//! and OpenType GSUB/GPOS shaping.

use nirvana_font::{
    ArabicForm, ArabicJoiningEngine, BIDI_MAX_DEPTH, BidiAnalyzer, BidiClass, BidiDirection,
    BidiPairedBracketType, BracketPairResolver, BreakOpportunity, CjkThaiSegmenter,
    DEFAULT_FONT_BYTES, FeatureTag, FontVariantCaps, FontVariantConfig, FontVariantLigatures,
    FontVariantNumeric, FontVariantPosition, FontVariantProcessor, GposAnchor, GposValueRecord,
    HyphenationLanguage, IntlLayoutError, KinsokuLevel, KinsokuRules, LineBreakClass,
    LineBreakOptions, LineHyphenator, NumericFigure, NumericFraction, NumericSpacing,
    OpenTypeGposTable, OpenTypeGsubTable, OpenTypeShaper, ParagraphBaseDirection,
    ScriptRunIterator, ShapingFeature, ShapingOptions, TextOrientation, Uax14LineBreaker,
    UnicodeScript, VerticalCjkLayout, VerticalOrientation, WritingMode, bidi_class,
    bidi_mirror_glyph, bidi_paired_bracket, line_break_class, unicode_script,
    vertical_orientation, vertical_presentation_char,
};

#[test]
fn bidi_paragraph_level_detection_p2_p3_and_isolates_skip() {
    let analyzer = BidiAnalyzer::new();

    // P2/P3: first strong is Latin -> level 0
    let p_ltr = analyzer.analyze("123 Hello שלום", ParagraphBaseDirection::Auto);
    assert_eq!(p_ltr.len(), 1);
    assert_eq!(p_ltr[0].base_level, 0);
    assert_eq!(p_ltr[0].base_direction, BidiDirection::Ltr);

    // P2/P3: first strong is Hebrew/Arabic -> level 1
    let p_rtl = analyzer.analyze("123 שלום Hello", ParagraphBaseDirection::Auto);
    assert_eq!(p_rtl[0].base_level, 1);
    assert_eq!(p_rtl[0].base_direction, BidiDirection::Rtl);

    // P2: isolate spans (LRI/RLI/FSI .. PDI) must be skipped when determining paragraph level!
    // Here an RTL isolate precedes an LTR word "abc", so paragraph level must be LTR (0).
    let text_iso = "\u{2067}שלום\u{2069} abc";
    let p_iso = analyzer.analyze(text_iso, ParagraphBaseDirection::Auto);
    assert_eq!(p_iso[0].base_level, 0);
    assert_eq!(p_iso[0].base_direction, BidiDirection::Ltr);

    // Forced base direction overrides P2/P3
    let forced_rtl = analyzer.analyze("Hello", ParagraphBaseDirection::Rtl);
    assert_eq!(forced_rtl[0].base_level, 1);

    // All-neutral defaults to LTR (level 0)
    let neutral = analyzer.analyze("123 --- !!!", ParagraphBaseDirection::Auto);
    assert_eq!(neutral[0].base_level, 0);
}

#[test]
fn bidi_explicit_embeddings_overrides_and_pdf_lre_rle_lro_rlo() {
    let analyzer = BidiAnalyzer::new();

    // RLO (U+202E) overrides LTR "abc" to RTL visual order "cba"
    let rlo_text = "\u{202E}abc\u{202C}";
    let visual = analyzer.visual_string(rlo_text, ParagraphBaseDirection::Ltr);
    assert_eq!(visual, "cba");

    // LRO (U+202D) overrides Hebrew "אבג" inside RTL paragraph to LTR visual order "אבג"
    let lro_text = "\u{202D}אבג\u{202C}";
    let visual_lro = analyzer.visual_string(lro_text, ParagraphBaseDirection::Rtl);
    assert_eq!(visual_lro, "אבג");

    // Nested RLE + LRE + PDF restores embedding levels accurately
    let nested = "A \u{202B}ב \u{202A}C\u{202C} ג\u{202C} D";
    let paras = analyzer.analyze(nested, ParagraphBaseDirection::Ltr);
    let levels = paras[0].levels();
    assert_eq!(paras[0].base_level, 0);
    // 'A' at 0, 'ב' at 1, 'C' at 2, 'ג' at 1, 'D' at 0
    assert_eq!(levels[0], 0);
    assert!(levels.contains(&1));
    assert!(levels.contains(&2));
    assert_eq!(*levels.last().unwrap(), 0);
}

#[test]
fn bidi_isolates_lri_rli_fsi_pdi_nested_reordering() {
    let analyzer = BidiAnalyzer::new();

    // Without isolates, "שלום 1 - 2" has tricky weak/neutral interactions;
    // With RLI..PDI inside LTR, the outer LTR sequence stays strictly ordered around the isolate.
    let text = "Item \u{2067}אבג\u{2069} (done)";
    let visual = analyzer.visual_string(text, ParagraphBaseDirection::Ltr);
    assert_eq!(visual, "Item גבא (done)");

    // FSI (U+2068) auto-detects RTL for Arabic content inside an LTR paragraph
    let fsi_rtl = "Title: \u{2068}مرحبا 123\u{2069}!";
    let paras = analyzer.analyze(fsi_rtl, ParagraphBaseDirection::Ltr);
    assert_eq!(paras[0].base_level, 0);
    let vis_fsi = analyzer.visual_string(fsi_rtl, ParagraphBaseDirection::Ltr);
    assert!(vis_fsi.starts_with("Title: "));
    assert!(vis_fsi.ends_with('!'));
    // Inside FSI RTL, "مرحبا" and "123" reverse relative to each other (123 appears left of Arabic)
    let pos_123 = vis_fsi.find("123").unwrap();
    let pos_ar = vis_fsi.find("ابحرم").unwrap();
    assert!(pos_123 < pos_ar);

    // LRI inside RTL paragraph keeps LTR phrase intact
    let lri_in_rtl = "שלום \u{2066}Rust 2024\u{2069} עולם";
    let vis_lri = analyzer.visual_string(lri_in_rtl, ParagraphBaseDirection::Rtl);
    assert!(vis_lri.contains("Rust 2024"));
}

#[test]
fn bidi_paired_bracket_algorithm_n0_and_mirroring_l4() {
    let analyzer = BidiAnalyzer::new();
    let resolver = BracketPairResolver::new();

    // Verify paired bracket lookup & canonical equivalence
    assert_eq!(bidi_paired_bracket('('), BidiPairedBracketType::Open(')'));
    assert_eq!(bidi_paired_bracket(')'), BidiPairedBracketType::Close('('));
    assert_eq!(bidi_mirror_glyph('('), Some(')'));
    assert_eq!(bidi_mirror_glyph('≤'), Some('≥'));

    // N0b: LTR paragraph, RTL text with an inner LTR-bracketed phrase -> brackets resolve to embedding L (0),
    // or RTL brackets around RTL text in an RTL paragraph -> brackets resolve to R (1) and mirror!
    let rtl_with_parens = "שלום (עולם)";
    let paras = analyzer.analyze(rtl_with_parens, ParagraphBaseDirection::Rtl);
    assert_eq!(paras[0].resolved_bracket_pairs.len(), 1);
    let vis = analyzer.visual_string(rtl_with_parens, ParagraphBaseDirection::Rtl);
    // Logical: ש ל ו ם ' ' ( ע ו ל ם )
    // At level 1: reversed char order with '(' mirrored to ')' and ')' mirrored to '(' -> "(םלוע) םולש"
    assert_eq!(vis, "(םלוע) םולש");

    // N0c: LTR paragraph where RTL text precedes "(עולם)" -> preceding context is R, inside is R ->
    // brackets resolve to R (level 1) and mirror properly!
    let mixed_n0c = "abc שלום (עולם)";
    let paras_n0c = analyzer.analyze(mixed_n0c, ParagraphBaseDirection::Ltr);
    let open_idx = mixed_n0c.chars().position(|c| c == '(').unwrap();
    let close_idx = mixed_n0c.chars().position(|c| c == ')').unwrap();
    assert_eq!(paras_n0c[0].chars[open_idx].level, 1);
    assert_eq!(paras_n0c[0].chars[close_idx].level, 1);

    // Direct BracketPairResolver test with canonical <U+2329, U+3009>
    let seq = vec![('\u{2329}', BidiClass::ON), ('A', BidiClass::L), ('\u{3009}', BidiClass::ON)];
    let pairs = resolver.find_pairs(&seq);
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].open_seq_idx, 0);
    assert_eq!(pairs[0].close_seq_idx, 2);
}

#[test]
fn bidi_n0_stack_depth_63_limit_and_125_max_depth() {
    let resolver = BracketPairResolver::new();
    // 70 nested brackets -> BD16 limit stops after 63 open brackets on stack
    let mut seq = Vec::new();
    for _ in 0..70 {
        seq.push(('(', BidiClass::ON));
    }
    seq.push(('A', BidiClass::L));
    for _ in 0..70 {
        seq.push((')', BidiClass::ON));
    }
    let pairs = resolver.find_pairs(&seq);
    assert!(pairs.len() <= 63);

    // 135 nested RLE/LRE embeddings -> UAX #9 max_depth = 125 must cap cleanly without panic
    let analyzer = BidiAnalyzer::new();
    let mut deep = String::new();
    for i in 0..135 {
        deep.push(if i % 2 == 0 { '\u{202B}' } else { '\u{202A}' });
    }
    deep.push_str("Hello שלום");
    for _ in 0..135 {
        deep.push('\u{202C}');
    }
    let paras = analyzer.analyze(&deep, ParagraphBaseDirection::Ltr);
    assert_eq!(paras.len(), 1);
    for info in &paras[0].chars {
        assert!(info.level <= BIDI_MAX_DEPTH + 2);
    }
}

#[test]
fn bidi_weak_types_w1_to_w7_and_numbers() {
    let analyzer = BidiAnalyzer::new();

    // W2 + W4: Arabic letter + European digits + separator -> AN, stays at level 2 inside level 1 RTL
    let ar_num = "رقم 1,234.56";
    let paras = analyzer.analyze(ar_num, ParagraphBaseDirection::Auto);
    assert_eq!(paras[0].base_level, 1);
    let digit_1 = paras[0].chars.iter().find(|c| c.ch == '1').unwrap();
    assert_eq!(digit_1.resolved_class, BidiClass::AN);
    assert_eq!(digit_1.level, 2);
    let visual = analyzer.visual_string(ar_num, ParagraphBaseDirection::Auto);
    assert!(visual.contains("1,234.56"));

    // W5: Currency / percent terminator adjacent to EN -> EN
    assert_eq!(bidi_class('$'), BidiClass::ET);
    assert_eq!(bidi_class('%'), BidiClass::ET);
    let he_price = "מחיר $100%";
    let vis_he = analyzer.visual_string(he_price, ParagraphBaseDirection::Rtl);
    assert!(vis_he.contains("$100%"));
}

#[test]
fn bidi_l1_trailing_whitespace_and_line_reordering() {
    let analyzer = BidiAnalyzer::new();

    // Multi-paragraph P1 handling with \r\n and \u{2029}
    let text = "Hello\r\nשלום   \u{2029}World";
    let paras = analyzer.analyze(text, ParagraphBaseDirection::Auto);
    assert_eq!(paras.len(), 3);
    assert_eq!(paras[0].base_direction, BidiDirection::Ltr);
    assert_eq!(paras[1].base_direction, BidiDirection::Rtl);
    assert_eq!(paras[2].base_direction, BidiDirection::Ltr);

    // L1: In an LTR paragraph containing trailing RTL + spaces "abc שלום   ",
    // trailing spaces reset to base level (0) so they appear at visual right end!
    let l1_text = "abc שלום   ";
    let p = &analyzer.analyze(l1_text, ParagraphBaseDirection::Ltr)[0];
    let runs = analyzer.reorder_line(p, 0, p.chars.len());
    let last_run = runs.last().unwrap();
    assert_eq!(last_run.level, 0);
    assert!(last_run.visual_chars.iter().all(|vc| vc.visual_char == ' '));
}

#[test]
fn uax14_hard_breaks_cr_lf_bk_and_eot() {
    let breaker = Uax14LineBreaker::new();
    let text = "Line1\r\nLine2\nLine3\u{2028}Line4";
    let pts = breaker.breaks(text);

    // Never break between \r and \n (LB5 CR × LF)
    let cr_pos = text.find('\r').unwrap();
    let lf_pos = text.find('\n').unwrap();
    assert_eq!(
        breaker.opportunity_at(text, cr_pos + 1),
        BreakOpportunity::Forbidden
    );
    // Mandatory break right after \r\n
    assert_eq!(
        breaker.opportunity_at(text, lf_pos + 1),
        BreakOpportunity::Mandatory
    );

    // Mandatory after \u{2028} (BK)
    let ls_pos = text.find('\u{2028}').unwrap();
    assert_eq!(
        breaker.opportunity_at(text, ls_pos + '\u{2028}'.len_utf8()),
        BreakOpportunity::Mandatory
    );

    // EOT is Mandatory
    assert_eq!(pts.last().unwrap().opportunity, BreakOpportunity::Mandatory);

    let hard_lines = breaker.split_hard_lines(text);
    assert_eq!(
        hard_lines,
        vec!["Line1\r\n", "Line2\n", "Line3\u{2028}", "Line4"]
    );
}

#[test]
fn uax14_emoji_zwj_sequences_and_regional_indicators() {
    let breaker = Uax14LineBreaker::new();

    // Family Emoji ZWJ sequence must NEVER break internally (LB8a + LB9)
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let pts = breaker.breaks(family);
    for pt in &pts[..pts.len() - 1] {
        assert_eq!(
            pt.opportunity,
            BreakOpportunity::Forbidden,
            "unexpected break inside Emoji ZWJ sequence at byte {}",
            pt.byte_offset
        );
    }

    // Fitzpatrick skin tone modifier (LB30b: EB × EM)
    let wave = "👋🏽";
    let wave_pts = breaker.breaks(wave);
    assert_eq!(wave_pts[0].opportunity, BreakOpportunity::Forbidden);

    // Regional Indicator flag pairs (LB30a): US + JP flags
    let flags = "🇺🇸🇯🇵";
    let flag_pts = breaker.breaks(flags);
    // Boundaries: [after 🇺 = Forbidden, after 🇸 = Allowed, after 🇯 = Forbidden, EOT = Mandatory]
    assert_eq!(flag_pts.len(), 4);
    assert_eq!(flag_pts[0].opportunity, BreakOpportunity::Forbidden);
    assert_eq!(flag_pts[1].opportunity, BreakOpportunity::Allowed);
    assert_eq!(flag_pts[2].opportunity, BreakOpportunity::Forbidden);
    assert_eq!(flag_pts[3].opportunity, BreakOpportunity::Mandatory);
}

#[test]
fn uax14_kinsoku_shori_strict_normal_loose() {
    // Line-start & line-end Kinsoku queries
    assert!(KinsokuRules::is_line_start_prohibited('。', KinsokuLevel::Normal));
    assert!(KinsokuRules::is_line_start_prohibited('っ', KinsokuLevel::Strict));
    assert!(!KinsokuRules::is_line_start_prohibited('っ', KinsokuLevel::Loose));
    assert!(KinsokuRules::is_line_end_prohibited('「', KinsokuLevel::Normal));
    assert!(KinsokuRules::is_hanging_punctuation('、'));

    // Japanese sentence with small kana 'っ' and closing punctuation '。'
    let jp = "やったね。";
    let strict_breaker = Uax14LineBreaker::with_options(LineBreakOptions {
        kinsoku_level: KinsokuLevel::Strict,
        ..Default::default()
    });
    let loose_breaker = Uax14LineBreaker::with_options(LineBreakOptions {
        kinsoku_level: KinsokuLevel::Loose,
        ..Default::default()
    });

    // Strict forbids breaking before small kana 'っ' (byte 3) and before '。' (byte 12)
    let small_tsu_off = jp.find('っ').unwrap();
    let kuten_off = jp.find('。').unwrap();
    assert_eq!(
        strict_breaker.opportunity_at(jp, small_tsu_off),
        BreakOpportunity::Forbidden
    );
    assert_eq!(
        strict_breaker.opportunity_at(jp, kuten_off),
        BreakOpportunity::Forbidden
    );

    // Loose allows breaking before small kana 'っ', while still forbidding before '。'
    assert_eq!(
        loose_breaker.opportunity_at(jp, small_tsu_off),
        BreakOpportunity::Allowed
    );
    assert_eq!(
        loose_breaker.opportunity_at(jp, kuten_off),
        BreakOpportunity::Forbidden
    );
}

#[test]
fn uax14_numbers_currency_glue_and_hebrew_hyphen() {
    let breaker = Uax14LineBreaker::new();

    // Numeric expression "$1,234.56%" has zero internal breaks (LB25)
    let money = "$1,234.56%";
    let pts = breaker.breaks(money);
    for pt in &pts[..pts.len() - 1] {
        assert_eq!(
            pt.opportunity,
            BreakOpportunity::Forbidden,
            "unexpected break inside currency number at byte {} ({})",
            pt.byte_offset,
            pt.rule
        );
    }

    // Word Joiner (U+2060) and NBSP (U+00A0) prevent breaks
    let glued = "foo\u{00A0}bar\u{2060}baz";
    for pt in &breaker.breaks(glued)[..glued.chars().count() - 1] {
        assert_eq!(pt.opportunity, BreakOpportunity::Forbidden);
    }

    // LineBreakClass sanity check for all required classes
    assert_eq!(line_break_class('\n'), LineBreakClass::LF);
    assert_eq!(line_break_class('\r'), LineBreakClass::CR);
    assert_eq!(line_break_class('\u{2028}'), LineBreakClass::BK);
    assert_eq!(line_break_class('\u{200D}'), LineBreakClass::ZWJ);
    assert_eq!(line_break_class('\u{2060}'), LineBreakClass::WJ);
    assert_eq!(line_break_class('\u{00A0}'), LineBreakClass::GL);
    assert_eq!(line_break_class('-'), LineBreakClass::HY);
    assert_eq!(line_break_class('/'), LineBreakClass::SY);
    assert_eq!(line_break_class('!'), LineBreakClass::EX);
    assert_eq!(line_break_class(','), LineBreakClass::IS);
    assert_eq!(line_break_class('$'), LineBreakClass::PR);
    assert_eq!(line_break_class('%'), LineBreakClass::PO);
}

#[test]
fn uax14_thai_lao_dictionary_segmentation() {
    let seg = CjkThaiSegmenter::new();
    let thai = "ภาษาไทยสวัสดีครับ";
    let words: Vec<&str> = seg.segment_thai_lao(thai).into_iter().map(|w| w.text).collect();
    assert_eq!(words, vec!["ภาษา", "ไทย", "สวัสดี", "ครับ"]);

    // Verify Uax14LineBreaker exposes Allowed breaks strictly at Thai word boundaries
    let breaker = Uax14LineBreaker::new();
    let allowed_offsets: Vec<usize> = breaker
        .breaks(thai)
        .into_iter()
        .filter(|p| p.opportunity == BreakOpportunity::Allowed)
        .map(|p| p.byte_offset)
        .collect();
    assert_eq!(
        allowed_offsets,
        vec![
            "ภาษา".len(),
            "ภาษาไทย".len(),
            "ภาษาไทยสวัสดี".len(),
        ]
    );

    // Lao segmentation + leading vowel เ (U+0EC0) never detaches from base consonant
    let lao = "ພາສາລາວຂອບໃຈ";
    let lao_words: Vec<&str> = seg.segment_thai_lao(lao).into_iter().map(|w| w.text).collect();
    assert_eq!(lao_words, vec!["ພາສາ", "ລາວ", "ຂອບໃຈ"]);
}

#[test]
fn uax14_cjk_phrase_segmentation_and_keep_all() {
    let seg = CjkThaiSegmenter::new();
    let jp = "日本語のテキストです。";
    let phrases: Vec<&str> = seg
        .segment_cjk_phrases(jp, KinsokuLevel::Normal)
        .into_iter()
        .map(|w| w.text)
        .collect();
    assert!(phrases.contains(&"日本語"));
    assert!(phrases.contains(&"テキスト"));
    // Hanging/closing punctuation '。' must stay attached to preceding segment ("です。")
    assert_eq!(*phrases.last().unwrap(), "です。");

    let keep_all_breaker = Uax14LineBreaker::with_options(LineBreakOptions {
        keep_all: true,
        ..Default::default()
    });
    let han = "国際化設計";
    let allowed: Vec<usize> = keep_all_breaker
        .breaks(han)
        .into_iter()
        .filter(|p| p.opportunity == BreakOpportunity::Allowed)
        .map(|p| p.byte_offset)
        .collect();
    assert!(allowed.is_empty());
}

#[test]
fn uax24_script_run_iterator_common_inherited_and_paired_brackets() {
    assert_eq!(unicode_script('A'), UnicodeScript::Latin);
    assert_eq!(unicode_script('ش'), UnicodeScript::Arabic);
    assert_eq!(unicode_script('अ'), UnicodeScript::Devanagari);
    assert_eq!(unicode_script('漢'), UnicodeScript::Han);
    assert_eq!(unicode_script('あ'), UnicodeScript::Hiragana);
    assert_eq!(unicode_script('ก'), UnicodeScript::Thai);

    // Mixed text: Common punctuation & spaces inherit surrounding script,
    // and paired brackets resolve closing ')' to the opener's script!
    let mixed = "Hello (مرحبا) world! 日本語";
    let runs: Vec<_> = ScriptRunIterator::new(mixed).collect();
    let reconstructed: String = runs.iter().map(|r| r.text).collect();
    assert_eq!(reconstructed, mixed);
    assert_eq!(runs[0].script, UnicodeScript::Latin);
    assert!(runs.iter().any(|r| r.script == UnicodeScript::Arabic));
    assert!(runs.iter().any(|r| r.script == UnicodeScript::Han));

    // Leading Common characters inherit first explicit script (Devanagari)
    let leading_common = "123 नमस्ते";
    let dev_runs: Vec<_> = ScriptRunIterator::new(leading_common).collect();
    assert_eq!(dev_runs.len(), 1);
    assert_eq!(dev_runs[0].script, UnicodeScript::Devanagari);
}

#[test]
fn liang_hyphenator_english_german_french_and_custom_patterns() {
    let en = LineHyphenator::new(HyphenationLanguage::EnglishUs);
    let segs = en.hyphenate_segments("international");
    assert_eq!(segs, vec!["in", "ter", "na", "tion", "al"]);

    let algo = en.hyphenate_segments("algorithm");
    assert_eq!(algo, vec!["al", "go", "rithm"]);

    let typo = en.hyphenate_segments("typography");
    assert_eq!(typo, vec!["ty", "pog", "ra", "phy"]);

    // Algorithmic pattern matching (without exception override)
    let pat_segs = en.hyphenate_segments("representation");
    assert!(pat_segs.len() >= 3);

    // German & French
    let de = LineHyphenator::new(HyphenationLanguage::German);
    assert!(de.hyphenate_word("Verantwortung").len() >= 2);
    let fr = LineHyphenator::new(HyphenationLanguage::French);
    assert!(fr.hyphenate_word("internationalisation").len() >= 2);

    // Custom pattern engine
    let mut custom = LineHyphenator::new(HyphenationLanguage::Custom);
    custom.min_left_chars = 2;
    custom.min_right_chars = 2;
    custom.load_patterns(&["hy3p", "p1h", "na1t"]).unwrap();
    let pts = custom.hyphenate_word("hypnat");
    assert!(!pts.is_empty());
}

#[test]
fn arabic_joining_engine_isol_init_medi_fina_and_transparent_marks() {
    let engine = ArabicJoiningEngine::new();

    // "كتب" (Kaf + Teh + Beh): all dual-joining -> Initial, Medial, Final
    let ktb = engine.analyze_joining("كتب");
    assert_eq!(ktb.len(), 3);
    assert_eq!(ktb[0].form, Some(ArabicForm::Initial));
    assert_eq!(ktb[1].form, Some(ArabicForm::Medial));
    assert_eq!(ktb[2].form, Some(ArabicForm::Final));
    assert_eq!(ktb[0].presentation_char, '\u{FEDB}'); // ﻛ
    assert_eq!(ktb[1].presentation_char, '\u{FE98}'); // ﺘ
    assert_eq!(ktb[2].presentation_char, '\u{FE90}'); // ﺐ

    // With transparent diacritics (Fatha, Shadda): joining must skip diacritics cleanly!
    let muhammad = "مُحَمَّد";
    let joined_m = engine.analyze_joining(muhammad);
    let forms: Vec<Option<ArabicForm>> = joined_m.iter().map(|j| j.form).collect();
    // م(Init), ُ(None), ح(Med), َ(None), م(Med), َّ(None,None), د(Final because Dal is RightJoining)
    assert_eq!(
        forms,
        vec![
            Some(ArabicForm::Initial),
            None,
            Some(ArabicForm::Medial),
            None,
            Some(ArabicForm::Medial),
            None,
            None,
            Some(ArabicForm::Final),
        ]
    );

    // Right-joining Dal breaks forward join: "دار" -> د(Isolated), ا(Isolated), ر(Isolated)
    let dar = engine.analyze_joining("دار");
    assert_eq!(dar[0].form, Some(ArabicForm::Isolated));
    assert_eq!(dar[1].form, Some(ArabicForm::Isolated));
    assert_eq!(dar[2].form, Some(ArabicForm::Isolated));

    // ZWNJ (U+200C) prevents joining, ZWJ (U+200D) forces joining
    let zwnj_test = engine.analyze_joining("ب\u{200C}ب");
    assert_eq!(zwnj_test[0].form, Some(ArabicForm::Isolated));
    assert_eq!(zwnj_test[2].form, Some(ArabicForm::Isolated));

    let zwj_test = engine.analyze_joining("ب\u{200D}");
    assert_eq!(zwj_test[0].form, Some(ArabicForm::Initial));
}

#[test]
fn arabic_mandatory_lam_alef_ligatures_with_diacritics() {
    let engine = ArabicJoiningEngine::new();

    // Isolated Lam+Alef: "لا" -> U+FEFB
    let la_iso = engine.shape_arabic_presentation("لا");
    assert_eq!(la_iso.len(), 1);
    assert!(la_iso[0].is_lam_alef_ligature);
    assert_eq!(la_iso[0].ch, '\u{FEFB}');
    assert_eq!(la_iso[0].form, Some(ArabicForm::Isolated));

    // Final Lam+Alef in "سلام": س(Init), ل+ا(Final ligature U+FEFC), م(Isolated because Alef is RightJoining)
    let salam = engine.shape_arabic_presentation("سلام");
    assert_eq!(salam.len(), 3);
    assert_eq!(salam[0].form, Some(ArabicForm::Initial));
    assert!(salam[1].is_lam_alef_ligature);
    assert_eq!(salam[1].ch, '\u{FEFC}');
    assert_eq!(salam[1].form, Some(ArabicForm::Final));
    assert_eq!(salam[2].form, Some(ArabicForm::Isolated));

    // Lam + Shadda + Alef with Hamza above ("لَّأ") still triggers Lam+Alef ligature!
    let lam_shadda_alef = engine.shape_arabic_presentation("ل\u{0651}أ");
    assert!(lam_shadda_alef[0].is_lam_alef_ligature);
    assert_eq!(lam_shadda_alef[0].ch, '\u{FEF7}'); // ﻷ
    assert_eq!(lam_shadda_alef[1].ch, '\u{0651}');
}

#[test]
fn syriac_and_nko_cursive_joining() {
    let engine = ArabicJoiningEngine::new();

    // Syriac "ܫܠܡܐ" (Shin [D], Lamadh [D], Mim [D], Alaph [R])
    let syriac = engine.analyze_joining("ܫܠܡܐ");
    assert_eq!(syriac[0].form, Some(ArabicForm::Initial));
    assert_eq!(syriac[1].form, Some(ArabicForm::Medial));
    assert_eq!(syriac[2].form, Some(ArabicForm::Medial));
    assert_eq!(syriac[3].form, Some(ArabicForm::Final));

    // N'Ko "ߒߞߏ" (Nko letters are DualJoining)
    let nko = engine.analyze_joining("ߒߞߏ");
    assert_eq!(nko[0].form, Some(ArabicForm::Initial));
    assert_eq!(nko[1].form, Some(ArabicForm::Medial));
    assert_eq!(nko[2].form, Some(ArabicForm::Final));
}

#[test]
fn vertical_cjk_layout_uax50_vert_vrt2_and_tate_chu_yoko() {
    let layout = VerticalCjkLayout::new(true);

    // UAX #50 checks
    assert_eq!(vertical_orientation('漢'), VerticalOrientation::Upright);
    assert_eq!(vertical_orientation('A'), VerticalOrientation::Rotated);
    assert_eq!(
        vertical_orientation('「'),
        VerticalOrientation::TransformedRotated
    );
    assert_eq!(vertical_presentation_char('「'), Some('﹁'));
    assert_eq!(vertical_presentation_char('」'), Some('﹂'));
    assert_eq!(vertical_presentation_char('。'), Some('︒'));

    // Mixed Japanese + Latin + 2-digit tate-chu-yoko
    let text = "東京Rust開発25年";
    let runs = layout.segment_vertical_runs(text, WritingMode::VerticalRl, TextOrientation::Mixed);
    // Expected runs: "東京" (upright), "Rust" (90 deg rotated), "開発25年" (upright with tate-chu-yoko!)
    assert_eq!(runs.len(), 3);
    assert!(runs[0].is_upright);
    assert_eq!(runs[0].rotation_deg, 0.0);
    assert!(!runs[1].is_upright);
    assert_eq!(runs[1].rotation_deg, 90.0);
    assert!(runs[2].is_upright);

    // Sideways rotates everything; Upright keeps everything upright
    let sideways_runs =
        layout.segment_vertical_runs(text, WritingMode::VerticalRl, TextOrientation::Sideways);
    assert!(sideways_runs.iter().all(|r| !r.is_upright && r.rotation_deg == 90.0));

    let upright_runs =
        layout.segment_vertical_runs(text, WritingMode::VerticalRl, TextOrientation::Upright);
    assert!(upright_runs.iter().all(|r| r.is_upright && r.rotation_deg == 0.0));

    // Vertical presentation glyph positioning for "「東京」"
    let positioned =
        layout.layout_vertical("「東京」", WritingMode::VerticalRl, TextOrientation::Mixed, 1000);
    assert_eq!(positioned[0].display_char, '﹁');
    assert_eq!(positioned[3].display_char, '﹂');
    assert!(positioned.iter().all(|g| g.y_advance == 1000));
}

#[test]
fn font_variant_caps_smcp_c2sc_pcap_and_synthesis() {
    let cfg = FontVariantConfig {
        caps: FontVariantCaps::AllSmallCaps,
        ..Default::default()
    };
    let proc = FontVariantProcessor::new(cfg.clone());
    let active: Vec<FeatureTag> = proc.active_features().into_iter().map(|f| f.tag).collect();
    assert!(active.contains(&FeatureTag::SMCP));
    assert!(active.contains(&FeatureTag::C2SC));

    let tokens = proc.process_text("Hello", true);
    assert_eq!(tokens.len(), 5);
    assert_eq!(tokens[0].ch, 'H');
    assert!(tokens[0].features.contains(&FeatureTag::C2SC));
    assert_eq!(tokens[1].ch, 'E');
    assert!(tokens[1].features.contains(&FeatureTag::SMCP));
    assert!((tokens[1].scale - 0.78).abs() < 1e-4);

    // Petite caps
    let pcap_proc = FontVariantProcessor::new(FontVariantConfig {
        caps: FontVariantCaps::PetiteCaps,
        ..Default::default()
    });
    let pcap_toks = pcap_proc.process_text("ab", true);
    assert!(pcap_toks[0].features.contains(&FeatureTag::PCAP));
    assert!((pcap_toks[0].scale - 0.70).abs() < 1e-4);
}

#[test]
fn font_variant_numeric_tnum_pnum_frac_zero_ordn() {
    let cfg = FontVariantConfig {
        numeric: FontVariantNumeric {
            figure: NumericFigure::Oldstyle,
            spacing: NumericSpacing::Tabular,
            fraction: NumericFraction::Diagonal,
            ordinal: true,
            slashed_zero: true,
        },
        ligatures: FontVariantLigatures::default(),
        position: FontVariantPosition::Normal,
        caps: FontVariantCaps::Normal,
    };
    let proc = FontVariantProcessor::new(cfg.clone());

    // 1/2 -> precomposed ½ with `frac`
    let frac_simple = proc.process_text("1/2", true);
    assert_eq!(frac_simple.len(), 1);
    assert_eq!(frac_simple[0].ch, '½');
    assert!(frac_simple[0].features.contains(&FeatureTag::FRAC));

    // Arbitrary fraction 13/32 -> superscript + U+2044 fraction slash + subscript
    let frac_arb = proc.process_text("13/32", true);
    assert_eq!(frac_arb.len(), 5);
    assert_eq!(frac_arb[0].ch, '\u{00B9}'); // ¹
    assert_eq!(frac_arb[1].ch, '\u{00B3}'); // ³
    assert_eq!(frac_arb[2].ch, '\u{2044}'); // ⁄
    assert_eq!(frac_arb[3].ch, '\u{2083}'); // ₃
    assert_eq!(frac_arb[4].ch, '\u{2082}'); // ₂

    // Ordinals: 1st, 2nd, 3rd, 4th
    let ord = proc.process_text("1st 2nd 3rd 4th", true);
    let ord_count = ord
        .iter()
        .filter(|t| t.features.contains(&FeatureTag::ORDN))
        .count();
    assert_eq!(ord_count, 8); // st, nd, rd, th (2 chars each)

    // Slashed zero + tabular numerals produce identical x_advance across '1' and '8' in OpenTypeShaper
    let shaper = OpenTypeShaper::new();
    let tnum_opts = ShapingOptions {
        font_variant: cfg,
        ..Default::default()
    };
    let run_tnum = shaper.shape_run("018", UnicodeScript::Latin, BidiDirection::Ltr, 0, &tnum_opts);
    assert_eq!(run_tnum.glyphs[0].x_advance, run_tnum.glyphs[1].x_advance);
    assert_eq!(run_tnum.glyphs[1].x_advance, run_tnum.glyphs[2].x_advance);
    assert!(run_tnum.glyphs[0].applied_features.contains(&FeatureTag::ZERO));
    assert!(run_tnum.glyphs[1].applied_features.contains(&FeatureTag::TNUM));

    // Proportional numerals give narrower advance for '1' than '8'
    let pnum_opts = ShapingOptions {
        font_variant: FontVariantConfig {
            numeric: FontVariantNumeric {
                spacing: NumericSpacing::Proportional,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let run_pnum = shaper.shape_run("18", UnicodeScript::Latin, BidiDirection::Ltr, 0, &pnum_opts);
    assert!(run_pnum.glyphs[0].x_advance < run_pnum.glyphs[1].x_advance);
}

fn build_synthetic_gsub_binary() -> Vec<u8> {
    // Minimal OpenType GSUB v1.0:
    // Header (10 bytes): version=1.0, ScriptList=10, FeatureList=12, LookupList=26
    // FeatureList at 12: count=1, tag="liga", off=8 -> FeatureTable at 20: params=0, lookupCount=1, lookup[0]=0
    // LookupList at 26: count=1, off[0]=4 -> Lookup at 30: type=4 (Ligature), flag=0, subCount=1, off=8 -> Subtable at 38
    // LigatureSubst Format 1 at 38: fmt=1, covOff=6 -> Cov at 44, ligSetCount=1, ligSetOff=12 -> LigSet at 50
    // Cov Format 1 at 44: fmt=1, count=1, glyph[0]=10 ('f') (6 bytes -> ends at 50)
    // LigSet at 50: count=1, ligOff=4 -> Ligature at 54
    // Ligature at 54: ligGlyph=99 ('fi'), compCount=2, comp2=20 ('i')
    let mut b = Vec::new();
    // Header
    b.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]); // major/minor
    b.extend_from_slice(&10u16.to_be_bytes()); // ScriptList
    b.extend_from_slice(&12u16.to_be_bytes()); // FeatureList
    b.extend_from_slice(&26u16.to_be_bytes()); // LookupList
    b.extend_from_slice(&0u16.to_be_bytes()); // empty ScriptList at 10
    // FeatureList at 12
    b.extend_from_slice(&1u16.to_be_bytes()); // count
    b.extend_from_slice(b"liga");
    b.extend_from_slice(&8u16.to_be_bytes()); // offset from 12 -> 20
    // FeatureTable at 20
    b.extend_from_slice(&0u16.to_be_bytes()); // featureParams
    b.extend_from_slice(&1u16.to_be_bytes()); // lookupIndexCount
    b.extend_from_slice(&0u16.to_be_bytes()); // lookup 0
    // LookupList at 26
    b.extend_from_slice(&1u16.to_be_bytes()); // lookupCount
    b.extend_from_slice(&4u16.to_be_bytes()); // offset from 26 -> 30
    // Lookup 0 at 30
    b.extend_from_slice(&4u16.to_be_bytes()); // type 4 = Ligature
    b.extend_from_slice(&0u16.to_be_bytes()); // flag
    b.extend_from_slice(&1u16.to_be_bytes()); // subTableCount
    b.extend_from_slice(&8u16.to_be_bytes()); // offset from 30 -> 38
    // Subtable at 38 (8 bytes header -> Coverage at 46, LigSet at 52)
    b.extend_from_slice(&1u16.to_be_bytes()); // format 1
    b.extend_from_slice(&8u16.to_be_bytes()); // coverageOff from 38 -> 46
    b.extend_from_slice(&1u16.to_be_bytes()); // ligSetCount
    b.extend_from_slice(&14u16.to_be_bytes()); // ligSetOff from 38 -> 52
    // Coverage Format 1 at 46 (6 bytes -> ends at 52)
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&10u16.to_be_bytes()); // glyph 10
    // LigSet at 52
    b.extend_from_slice(&1u16.to_be_bytes()); // ligCount
    b.extend_from_slice(&4u16.to_be_bytes()); // ligOff from 52 -> 56
    // Ligature at 56
    b.extend_from_slice(&99u16.to_be_bytes()); // ligGlyph
    b.extend_from_slice(&2u16.to_be_bytes()); // compCount
    b.extend_from_slice(&20u16.to_be_bytes()); // second glyph 20
    b
}

fn build_synthetic_gpos_binary() -> Vec<u8> {
    // Minimal OpenType GPOS v1.0 with PairPos Format 1 (`kern`): (10, 20) -> x_advance = -75
    let mut b = Vec::new();
    b.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    b.extend_from_slice(&10u16.to_be_bytes()); // ScriptList
    b.extend_from_slice(&12u16.to_be_bytes()); // FeatureList
    b.extend_from_slice(&26u16.to_be_bytes()); // LookupList
    b.extend_from_slice(&0u16.to_be_bytes()); // empty ScriptList at 10
    // FeatureList at 12
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(b"kern");
    b.extend_from_slice(&8u16.to_be_bytes()); // -> 20
    // FeatureTable at 20
    b.extend_from_slice(&0u16.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes());
    // LookupList at 26
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&4u16.to_be_bytes()); // -> 30
    // Lookup 0 at 30
    b.extend_from_slice(&2u16.to_be_bytes()); // type 2 = PairPos
    b.extend_from_slice(&0u16.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&8u16.to_be_bytes()); // -> 38
    // PairPos Format 1 at 38
    b.extend_from_slice(&1u16.to_be_bytes()); // format 1
    b.extend_from_slice(&12u16.to_be_bytes()); // coverageOff from 38 -> 50
    b.extend_from_slice(&0x0004u16.to_be_bytes()); // valueFormat1 = XAdvance
    b.extend_from_slice(&0x0000u16.to_be_bytes()); // valueFormat2 = none
    b.extend_from_slice(&1u16.to_be_bytes()); // pairSetCount
    b.extend_from_slice(&18u16.to_be_bytes()); // pairSetOff[0] from 38 -> 56
    // Coverage Format 1 at 50 (6 bytes)
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&10u16.to_be_bytes());
    // PairSet at 56
    b.extend_from_slice(&1u16.to_be_bytes()); // pairValueCount
    b.extend_from_slice(&20u16.to_be_bytes()); // secondGlyph = 20
    b.extend_from_slice(&(-75i16).to_be_bytes()); // xAdvance = -75
    b
}

#[test]
fn opentype_binary_gsub_gpos_parsing_and_default_font_shaping() {
    let gsub_bin = build_synthetic_gsub_binary();
    let gsub = OpenTypeGsubTable::parse(&gsub_bin).unwrap();
    let mut glyphs = vec![10u16, 20u16, 30u16];
    let mut clusters = vec![0u32, 1u32, 2u32];
    let mut applied = vec![vec![], vec![], vec![]];
    gsub.apply_features(&mut glyphs, &mut clusters, &mut applied, &[FeatureTag::LIGA]);
    assert_eq!(glyphs, vec![99u16, 30u16]);
    assert!(applied[0].contains(&FeatureTag::LIGA));

    let gpos_bin = build_synthetic_gpos_binary();
    let gpos = OpenTypeGposTable::parse(&gpos_bin).unwrap();
    assert_eq!(gpos.pair_kern.get(&(10, 20)).unwrap().x_advance, -75);

    // Load real Arimo default font bytes and shape a real string
    let shaper = OpenTypeShaper::from_font_bytes(DEFAULT_FONT_BYTES, 0).unwrap();
    assert!(shaper.sfnt.units_per_em > 0);
    assert!(!shaper.sfnt.cmap.is_empty());

    let shaped = shaper.shape_paragraph("Hello World! 123", &ShapingOptions::default());
    assert_eq!(shaped.len(), 1);
    assert!(!shaped[0].runs.is_empty());
    assert!(shaped[0].runs[0].total_x_advance > 0);
}

#[test]
fn opentype_shaper_ligatures_kerning_and_mark_attachment() {
    let mut shaper = OpenTypeShaper::new();
    let f_gid = 'f' as u16;
    let i_gid = 'i' as u16;
    let a_gid = 'A' as u16;
    let v_gid = 'V' as u16;
    let acute_gid = '\u{0301}' as u16;

    // Register longest-first ligatures: ffi -> 9002, fi -> 9001
    shaper
        .sfnt
        .gsub
        .add_ligature_rule(FeatureTag::LIGA, &[f_gid, f_gid, i_gid], 9002);
    shaper
        .sfnt
        .gsub
        .add_ligature_rule(FeatureTag::LIGA, &[f_gid, i_gid], 9001);

    // Register kerning AV -> -120 and MarkToBase A + U+0301
    shaper.sfnt.gpos.add_pair_kern(a_gid, v_gid, -120);
    shaper.sfnt.gpos.add_mark_to_base(
        a_gid,
        acute_gid,
        0,
        GposAnchor { x: 260, y: 720 },
        GposAnchor { x: 0, y: 500 },
    );

    let opts = ShapingOptions::default();
    let lig_run = shaper.shape_run("ffifi", UnicodeScript::Latin, BidiDirection::Ltr, 0, &opts);
    assert_eq!(lig_run.glyphs.len(), 2);
    assert_eq!(lig_run.glyphs[0].glyph_id, 9002);
    assert_eq!(lig_run.glyphs[1].glyph_id, 9001);
    assert!(lig_run.glyphs[0].is_ligature);

    let kern_run = shaper.shape_run("AV", UnicodeScript::Latin, BidiDirection::Ltr, 0, &opts);
    assert!(kern_run.glyphs[0].applied_features.contains(&FeatureTag::KERN));
    assert_eq!(
        kern_run.glyphs[0].x_advance,
        ((1000 * 52) / 100) - 120
    );

    let mark_run = shaper.shape_run("A\u{0301}", UnicodeScript::Latin, BidiDirection::Ltr, 0, &opts);
    assert_eq!(mark_run.glyphs.len(), 2);
    assert_eq!(mark_run.glyphs[1].x_advance, 0);
    assert_eq!(mark_run.glyphs[1].y_offset, 220);
    assert!(mark_run.glyphs[1].applied_features.contains(&FeatureTag::MARK));

    // Also verify SinglePos GPOS rule support
    shaper.sfnt.gpos.add_single_pos(
        FeatureTag::SMCP,
        a_gid,
        GposValueRecord {
            x_advance: 40,
            ..Default::default()
        },
    );
    let mut smcp_opts = ShapingOptions::default();
    smcp_opts
        .extra_features
        .push(ShapingFeature::global(FeatureTag::SMCP, 1));
    let smcp_run = shaper.shape_run("A", UnicodeScript::Latin, BidiDirection::Ltr, 0, &smcp_opts);
    assert_eq!(smcp_run.glyphs[0].x_advance, 520 + 40);
}

#[test]
fn unified_shape_paragraph_mixed_bidi_arabic_indic_cjk_latin() {
    let shaper = OpenTypeShaper::new();
    let text = "Hello مرحبا 123 (日本語) नमस्ते! 1/2 1st\nSecond line";
    let opts = ShapingOptions {
        font_variant: FontVariantConfig {
            numeric: FontVariantNumeric {
                fraction: NumericFraction::Diagonal,
                ordinal: true,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let paragraphs = shaper.shape_paragraph(text, &opts);
    assert_eq!(paragraphs.len(), 2);
    assert_eq!(paragraphs[0].base_direction, BidiDirection::Ltr);
    assert!(paragraphs[0].runs.iter().any(|r| r.script == UnicodeScript::Arabic));
    assert!(paragraphs[0].runs.iter().any(|r| r.script == UnicodeScript::Han));
    assert!(paragraphs[0].runs.iter().any(|r| r.script == UnicodeScript::Devanagari));
    assert!(paragraphs[0].runs.iter().any(|r| r.direction == BidiDirection::Rtl));
    assert!(!paragraphs[0].line_breaks.is_empty());
    // "Second" has no mandatory hyphens, check hyphenator ran cleanly on paragraph
    assert_eq!(paragraphs[1].runs.len(), 1);
}

#[test]
fn stress_fuzz_10000_char_mixed_scripts_zero_panics() {
    // Deterministic Xorshift64 PRNG producing a brutal 10,000+ character mixed-script torture string
    let pool: &[char] = &[
        'A', 'b', 'c', '1', '2', ' ', '.', ',', '(', ')', '[', ']', '{', '}', '<', '>', '-', '/',
        '$', '%', '\n', '\r', '\u{00A0}', '\u{200B}', '\u{200C}', '\u{200D}', '\u{202A}',
        '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
        '\u{2069}', '\u{0301}', // Combining acute
        'א', 'ב', 'ג', 'ש', 'ל', 'ו', 'ם', // Hebrew
        'م', 'ر', 'ح', 'ب', 'ا', 'ل', 'أ', 'إ', 'آ', 'د', 'ي', '\u{064E}', '\u{0651}', // Arabic + marks
        'ܫ', 'ܠ', 'ܡ', 'ܐ', // Syriac
        'ߒ', 'ߞ', 'ߏ', // N'Ko
        'न', 'म', 'स', '्', 'त', 'े', // Devanagari
        'ก', 'ข', 'เ', 'แ', 'โ', 'า', 'ะ', '่', '้', // Thai
        'ພ', 'າ', 'ສ', 'າ', 'ລ', 'າ', 'ວ', // Lao
        '日', '本', '語', '東', '京', 'あ', 'っ', 'ー', '「', '」', '。', '、', // CJK + Kana + Kinsoku
        '👨', '👩', '👧', '\u{1F1FA}', '\u{1F1F8}', '\u{1F1EF}', '\u{1F1F5}', '👍', '🏽', // Emoji + RI + Skin tone
    ];

    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut torture = String::with_capacity(30_000);
    for _ in 0..10_500 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let idx = (seed as usize) % pool.len();
        torture.push(pool[idx]);
    }
    assert!(torture.chars().count() >= 10_000);

    let bidi = BidiAnalyzer::new();
    let paras = bidi.analyze(&torture, ParagraphBaseDirection::Auto);
    assert!(!paras.is_empty());
    for p in &paras {
        let _ = bidi.reorder_visual(p);
    }

    let breaker = Uax14LineBreaker::new();
    let breaks = breaker.breaks(&torture);
    assert_eq!(breaks.last().unwrap().opportunity, BreakOpportunity::Mandatory);

    let scripts: Vec<_> = ScriptRunIterator::new(&torture).collect();
    let reassembled: String = scripts.iter().map(|s| s.text).collect();
    assert_eq!(reassembled, torture);

    let hyphenator = LineHyphenator::new(HyphenationLanguage::EnglishUs);
    let _ = hyphenator.hyphenation_points_in_text(&torture);

    let arabic = ArabicJoiningEngine::new();
    let _ = arabic.shape_arabic_presentation(&torture);

    let v_layout = VerticalCjkLayout::new(true);
    let v_runs = v_layout.segment_vertical_runs(&torture, WritingMode::VerticalRl, TextOrientation::Mixed);
    assert!(!v_runs.is_empty());

    let shaper = OpenTypeShaper::new();
    let shaped = shaper.shape_paragraph(&torture, &ShapingOptions::default());
    assert_eq!(shaped.len(), paras.len());
}

#[test]
fn malformed_binary_opentype_and_invalid_pattern_error_handling() {
    assert!(matches!(
        OpenTypeGsubTable::parse(&[0, 1, 2]),
        Err(IntlLayoutError::InvalidOpenTypeTable(_))
    ));
    assert!(matches!(
        OpenTypeGposTable::parse(&[0, 1, 2]),
        Err(IntlLayoutError::InvalidOpenTypeTable(_))
    ));
    assert!(matches!(
        OpenTypeShaper::from_font_bytes(b"not a font", 0),
        Err(IntlLayoutError::InvalidOpenTypeTable(_))
    ));
    assert!(matches!(
        FeatureTag::from_str_tag("too_long"),
        Err(IntlLayoutError::InvalidConfiguration(_))
    ));

    let mut hyph = LineHyphenator::new(HyphenationLanguage::Custom);
    assert!(matches!(
        hyph.load_patterns(&["12a"]),
        Err(IntlLayoutError::InvalidHyphenationPattern(_))
    ));
    assert!(matches!(
        hyph.load_patterns(&[""]),
        Err(IntlLayoutError::InvalidHyphenationPattern(_))
    ));
}
