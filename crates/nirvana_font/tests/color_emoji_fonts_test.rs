//! Comprehensive integration tests for Phase 8/10 Part A:
//! - CSS Font Loading Level 3 (`document.fonts` / `FontFaceSet`, `FontDisplay`)
//! - `unicode-range` Subset Matcher & `SubsetLoadPlanner`
//! - OpenType `COLRv1` + `CPAL` Vector Color Emoji parser, DAG cycle guard & rasterizer
//! - OpenType `CBDT` / `CBLC` Bitmap Color Emoji strike selection & decoder

use std::collections::HashMap;

use nirvana_font::color_emoji_fonts::{
    Affine2x3, BigGlyphMetrics, CbdtCblcDecoder, CbdtGlyphSpec, CbdtStrikeSpec, CblcCbdtBuilder,
    ClipBox, ColorEmojiFormat, ColorLine, ColorStop, ColrError, ColrEvalConfig, ColrV1Builder,
    ColrV0LayerRecord, ColrV1Evaluator, ColrV1Table, CompositeMode, CpalBuilder, CpalPaletteType,
    CpalTable, CssFontShorthand, ExtendMode, FontDisplay, FontDisplayPhase, FontFace,
    FontFaceDescriptors, FontFaceLoadStatus, FontFaceSet, FontFaceSetEvent, FontFaceSetLoadStatus,
    FontFormat, FontRenderAction, FontSource, FontStretchRange, FontStyleValue, FontWeightRange,
    GlyphOutline, InMemoryFontLoader, PaintNodeSpec, RgbaColor, SimpleGlyphOutlines,
    SmallGlyphMetrics, SubsetDescriptor, SubsetLoadPlanner, UnicodeRange, UnicodeRangeError,
    UnicodeRangeSet, build_sfnt_container, detect_color_emoji_format, encode_rgba8_to_png,
    inspect_png_header, CPAL_FOREGROUND_COLOR_INDEX,
};

fn make_solid_png(width: u32, height: u32, color: RgbaColor) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for _ in 0..(width * height) {
        rgba.push(color.r);
        rgba.push(color.g);
        rgba.push(color.b);
        rgba.push(color.a);
    }
    encode_rgba8_to_png(width, height, &rgba).expect("encode_rgba8_to_png should succeed")
}

#[test]
fn test_font_face_set_add_delete_clear_and_css_connected() {
    let mut set = FontFaceSet::new();
    assert_eq!(set.size(), 0);
    assert_eq!(set.status(), FontFaceSetLoadStatus::Loaded);
    assert!(set.is_ready());

    let id1 = set
        .add_new(
            "Inter",
            FontSource::url("https://cdn.example/inter-regular.woff2"),
            FontFaceDescriptors::default(),
        )
        .expect("add_new should succeed");

    let css_id = set.allocate_id();
    let css_face = FontFace::new(
        css_id,
        "Inter",
        FontSource::url("https://cdn.example/inter-bold.woff2"),
        FontFaceDescriptors::default().with_weight(FontWeightRange::single(700.0)),
    )
    .expect("FontFace::new should succeed")
    .with_css_connected(true);
    set.add(css_face);

    assert_eq!(set.size(), 2);
    assert!(set.has(id1));
    assert!(set.has(css_id));

    // CSS-connected faces must not be removed by script delete() or clear().
    assert!(!set.delete(css_id));
    assert!(set.delete(id1));
    assert_eq!(set.size(), 1);
    assert!(set.has(css_id));

    let id3 = set
        .add_new(
            "Roboto",
            FontSource::binary(vec![0, 1, 2, 3]),
            FontFaceDescriptors::default(),
        )
        .expect("binary face");
    assert_eq!(set.get(id3).unwrap().status, FontFaceLoadStatus::Loaded);
    assert_eq!(set.size(), 2);

    set.clear();
    assert_eq!(set.size(), 1);
    assert!(set.has(css_id));

    set.clear_all();
    assert_eq!(set.size(), 0);
}

#[test]
fn test_font_face_set_load_check_ready_and_events() {
    let mut set = FontFaceSet::new();
    let id = set
        .add_new(
            "Noto Sans",
            FontSource::url_with_format("https://fonts.example/noto.woff2", FontFormat::Woff2),
            FontFaceDescriptors::default().with_display(FontDisplay::Swap),
        )
        .unwrap();

    // Unloaded face => check() returns false.
    assert!(!set.check("16px 'Noto Sans'", Some("Hello")).unwrap());
    // Unknown family => system fallback => check() returns true per CSS Font Loading spec.
    assert!(set.check("16px 'SystemFallback'", Some("Hello")).unwrap());

    let mut loader = InMemoryFontLoader::new();
    loader.register_url("https://fonts.example/noto.woff2", vec![0x77, 0x4F, 0x46, 0x32]);

    let loaded_ids = set
        .load("16px 'Noto Sans'", Some("Hello"), 100, &mut loader)
        .unwrap();
    assert_eq!(loaded_ids, vec![id]);
    assert!(set.check("16px 'Noto Sans'", Some("Hello")).unwrap());
    assert_eq!(set.status(), FontFaceSetLoadStatus::Loaded);
    assert!(set.is_ready());
    assert_eq!(set.ready_generation(), 1);

    let events = set.drain_events();
    assert_eq!(
        events,
        vec![
            FontFaceSetEvent::Loading(vec![id]),
            FontFaceSetEvent::LoadingDone(vec![id]),
        ]
    );

    // Second load should be a cache hit without re-fetching.
    let loaded_again = set
        .load("16px 'Noto Sans'", Some("World"), 200, &mut loader)
        .unwrap();
    assert_eq!(loaded_again, vec![id]);
    assert_eq!(loader.request_log.len(), 1);
    assert_eq!(set.metrics().cache_hits, 1);
}

#[test]
fn test_font_face_set_family_weight_style_stretch_matching() {
    let mut set = FontFaceSet::new();
    let regular = set
        .add_new(
            "Merriweather",
            FontSource::url("https://fonts.example/mw-400.woff2"),
            FontFaceDescriptors::default()
                .with_weight(FontWeightRange::single(400.0))
                .with_style(FontStyleValue::Normal),
        )
        .unwrap();
    let bold_italic = set
        .add_new(
            "Merriweather",
            FontSource::url("https://fonts.example/mw-700i.woff2"),
            FontFaceDescriptors::default()
                .with_weight(FontWeightRange::single(700.0))
                .with_style(FontStyleValue::Italic),
        )
        .unwrap();
    let condensed = set
        .add_new(
            "Merriweather",
            FontSource::url("https://fonts.example/mw-condensed.woff2"),
            FontFaceDescriptors::default()
                .with_stretch(FontStretchRange::single(75.0))
                .with_weight(FontWeightRange::single(400.0)),
        )
        .unwrap();

    let q_reg = CssFontShorthand::parse("16px Merriweather").unwrap();
    assert_eq!(set.match_faces(&q_reg, "abc"), vec![regular]);

    let q_bi = CssFontShorthand::parse("italic bold 20px 'Merriweather', serif").unwrap();
    assert_eq!(set.match_faces(&q_bi, "abc"), vec![bold_italic]);

    let q_cond = CssFontShorthand::parse("condensed 14px Merriweather").unwrap();
    assert_eq!(set.match_faces(&q_cond, "abc"), vec![condensed]);
}

#[test]
fn test_font_display_swap_block_fallback_optional_timeline() {
    let mut set = FontFaceSet::new();
    let block_id = set
        .add_new(
            "BlockFont",
            FontSource::url("https://fonts.example/block.woff2"),
            FontFaceDescriptors::default().with_display(FontDisplay::Block),
        )
        .unwrap();
    let swap_id = set
        .add_new(
            "SwapFont",
            FontSource::url("https://fonts.example/swap.woff2"),
            FontFaceDescriptors::default().with_display(FontDisplay::Swap),
        )
        .unwrap();
    let fallback_id = set
        .add_new(
            "FallbackFont",
            FontSource::url("https://fonts.example/fallback.woff2"),
            FontFaceDescriptors::default().with_display(FontDisplay::Fallback),
        )
        .unwrap();
    let optional_id = set
        .add_new(
            "OptionalFont",
            FontSource::url("https://fonts.example/optional.woff2"),
            FontFaceDescriptors::default().with_display(FontDisplay::Optional),
        )
        .unwrap();

    set.start_async_load("16px BlockFont", Some("A"), 0).unwrap();
    set.start_async_load("16px SwapFont", Some("A"), 0).unwrap();
    set.start_async_load("16px FallbackFont", Some("A"), 0).unwrap();
    set.start_async_load("16px OptionalFont", Some("A"), 0).unwrap();

    assert_eq!(set.status(), FontFaceSetLoadStatus::Loading);

    // At t = 50ms:
    // - Block: Block (invisible fallback)
    // - Swap: Swap (visible fallback)
    // - Fallback: Block (< 100ms)
    // - Optional: Block (< 100ms)
    assert_eq!(set.get(block_id).unwrap().display_phase(50), FontDisplayPhase::Block);
    assert_eq!(
        set.get(block_id).unwrap().render_action(50),
        FontRenderAction::UseInvisibleFallback
    );
    assert_eq!(set.get(swap_id).unwrap().display_phase(50), FontDisplayPhase::Swap);
    assert_eq!(
        set.get(swap_id).unwrap().render_action(50),
        FontRenderAction::UseVisibleFallback
    );
    assert_eq!(set.get(fallback_id).unwrap().display_phase(50), FontDisplayPhase::Block);
    assert_eq!(set.get(optional_id).unwrap().display_phase(50), FontDisplayPhase::Block);

    // At t = 150ms:
    // - Optional has passed its 100ms block period and has 0ms swap => Failure!
    // - Fallback has entered its 3000ms swap period => Swap!
    assert_eq!(set.get(optional_id).unwrap().display_phase(150), FontDisplayPhase::Failure);
    assert_eq!(set.get(fallback_id).unwrap().display_phase(150), FontDisplayPhase::Swap);

    // Late completion for Optional at t = 200ms remains locked to Failure (no layout shift).
    let opt_phase = set.complete_async_load(optional_id, vec![1, 2, 3], 200).unwrap();
    assert_eq!(opt_phase, FontDisplayPhase::Failure);

    // Completion for Fallback at t = 1500ms (within 3100ms) transitions to Loaded!
    let fb_phase = set.complete_async_load(fallback_id, vec![1, 2, 3], 1500).unwrap();
    assert_eq!(fb_phase, FontDisplayPhase::Loaded);

    // At t = 4000ms, Block has entered Swap, and late completion at t = 5000ms still swaps to Loaded.
    assert_eq!(set.get(block_id).unwrap().display_phase(4000), FontDisplayPhase::Swap);
    let blk_phase = set.complete_async_load(block_id, vec![1, 2, 3], 5000).unwrap();
    assert_eq!(blk_phase, FontDisplayPhase::Loaded);

    let swap_phase = set.complete_async_load(swap_id, vec![1, 2, 3], 5000).unwrap();
    assert_eq!(swap_phase, FontDisplayPhase::Loaded);
    assert!(set.is_ready());
}

#[test]
fn test_font_face_set_async_load_and_failure_transitions() {
    let mut set = FontFaceSet::new();
    let id = set
        .add_new(
            "BrokenFont",
            FontSource::url("https://fonts.example/404.woff2"),
            FontFaceDescriptors::default(),
        )
        .unwrap();

    let mut loader = InMemoryFontLoader::new();
    loader.register_failure("https://fonts.example/404.woff2", "HTTP 404");

    set.load("16px BrokenFont", Some("x"), 10, &mut loader).unwrap();
    let face = set.get(id).unwrap();
    assert_eq!(face.status, FontFaceLoadStatus::Error);
    assert_eq!(face.last_error.as_deref(), Some("HTTP 404"));
    assert_eq!(face.display_phase(20), FontDisplayPhase::Failure);
    assert_eq!(set.metrics().loads_failed, 1);

    let events = set.drain_events();
    assert_eq!(
        events,
        vec![
            FontFaceSetEvent::Loading(vec![id]),
            FontFaceSetEvent::LoadingError(vec![id]),
        ]
    );
}

#[test]
fn test_css_font_shorthand_parser_edge_cases() {
    let parsed =
        CssFontShorthand::parse("italic 700 18px/1.4 \"Fira Code\", 'Noto Color Emoji', monospace")
            .unwrap();
    assert_eq!(parsed.style, FontStyleValue::Italic);
    assert!((parsed.weight - 700.0).abs() < 1e-4);
    assert!((parsed.size_px - 18.0).abs() < 1e-4);
    assert_eq!(
        parsed.families,
        vec![
            "fira code".to_string(),
            "noto color emoji".to_string(),
            "monospace".to_string()
        ]
    );

    assert!(CssFontShorthand::parse("").is_err());
    assert!(CssFontShorthand::parse("bold serif").is_err());
    assert!(CssFontShorthand::parse("16px").is_err());
}

#[test]
fn test_unicode_range_parsing_single_explicit_wildcard_and_errors() {
    let single = UnicodeRange::parse("U+0131").unwrap();
    assert_eq!(single, UnicodeRange { start: 0x0131, end: 0x0131 });

    let explicit = UnicodeRange::parse("u+0000-00ff").unwrap();
    assert_eq!(explicit, UnicodeRange { start: 0x0000, end: 0x00FF });

    let wildcard = UnicodeRange::parse("U+20??").unwrap();
    assert_eq!(wildcard, UnicodeRange { start: 0x2000, end: 0x20FF });

    let huge_wildcard = UnicodeRange::parse("U+??????").unwrap();
    assert_eq!(huge_wildcard, UnicodeRange { start: 0, end: 0x10_FFFF });

    // Error cases
    assert!(matches!(UnicodeRange::parse("0041"), Err(UnicodeRangeError::MissingPrefix(_))));
    assert!(matches!(
        UnicodeRange::parse("U+0100-0050"),
        Err(UnicodeRangeError::InvertedRange { .. })
    ));
    assert!(matches!(
        UnicodeRange::parse("U+2?00"),
        Err(UnicodeRangeError::InvalidSyntax(_))
    ));
    assert!(matches!(
        UnicodeRange::parse("U+110000"),
        Err(UnicodeRangeError::OutOfRange(0x110000))
    ));
}

#[test]
fn test_unicode_range_set_merge_binary_search_and_algebra() {
    // Unsorted, overlapping, and adjacent ranges should merge cleanly.
    let set = UnicodeRangeSet::parse("U+0050-007F, U+0000-004F, U+20??, U+0030-0060, U+0131")
        .unwrap();
    assert_eq!(set.range_count(), 3);
    assert_eq!(
        set.ranges(),
        &[
            UnicodeRange { start: 0x0000, end: 0x007F },
            UnicodeRange { start: 0x0131, end: 0x0131 },
            UnicodeRange { start: 0x2000, end: 0x20FF },
        ]
    );

    assert!(set.contains_char('A'));
    assert!(set.contains_codepoint(0x0131));
    assert!(set.contains_codepoint(0x20AC)); // Euro sign in U+20??
    assert!(!set.contains_codepoint(0x0132));
    assert!(!set.contains_codepoint(0x0905)); // Devanagari अ

    let a = UnicodeRangeSet::parse("U+0000-00FF").unwrap();
    let b = UnicodeRangeSet::parse("U+0080-017F").unwrap();
    let inter = a.intersection(&b);
    assert_eq!(inter.ranges(), &[UnicodeRange { start: 0x0080, end: 0x00FF }]);
    let diff = a.difference(&b);
    assert_eq!(diff.ranges(), &[UnicodeRange { start: 0x0000, end: 0x007F }]);
}

#[test]
fn test_subset_load_planner_selects_only_intersecting_subsets() {
    let mut planner = SubsetLoadPlanner::new();
    planner.add_subset(
        SubsetDescriptor::new("latin", "/fonts/latin.woff2", "U+0000-00FF", 18_000).unwrap(),
    );
    planner.add_subset(
        SubsetDescriptor::new("cyrillic", "/fonts/cyrillic.woff2", "U+0400-04FF", 22_000).unwrap(),
    );
    planner.add_subset(
        SubsetDescriptor::new("devanagari", "/fonts/devanagari.woff2", "U+0900-097F", 34_000)
            .unwrap(),
    );
    planner.add_subset(
        SubsetDescriptor::new("emoji", "/fonts/emoji.woff2", "U+1F300-1FAFF", 120_000).unwrap(),
    );

    // Pure English text: must select ONLY `latin` and skip cyrillic, devanagari, emoji!
    let plan_en = planner.plan_for_text("Hello, Nirvana Browser!");
    let names_en: Vec<&str> = plan_en.selected.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names_en, vec!["latin"]);
    assert_eq!(plan_en.total_selected_bytes, 18_000);
    assert_eq!(plan_en.estimated_bytes_saved, 22_000 + 34_000 + 120_000);
    assert!(plan_en.uncovered_codepoints.is_empty());

    // Mixed English + Hindi + Emoji text: must select latin + devanagari + emoji, skipping cyrillic!
    let plan_mix = planner.plan_for_text("Hello नमस्ते 🚀");
    let mut names_mix: Vec<&str> = plan_mix.selected.iter().map(|s| s.name.as_str()).collect();
    names_mix.sort();
    assert_eq!(names_mix, vec!["devanagari", "emoji", "latin"]);
    assert_eq!(plan_mix.skipped_names, vec!["cyrillic"]);
}

#[test]
fn test_subset_load_planner_incremental_and_minimal_cover() {
    let mut planner = SubsetLoadPlanner::new();
    let latin_idx = planner.add_subset(
        SubsetDescriptor::new("latin", "/latin.woff2", "U+0000-00FF", 15_000).unwrap(),
    );
    planner.add_subset(
        SubsetDescriptor::new("greek", "/greek.woff2", "U+0370-03FF", 14_000).unwrap(),
    );
    planner.add_subset(
        SubsetDescriptor::new("mega", "/mega.woff2", "U+0000-04FF", 100_000).unwrap(),
    );

    // Incremental load when latin is already loaded should not re-select latin.
    let inc = planner.plan_incremental("Hello Ω", &[latin_idx]);
    assert!(inc.selected.iter().all(|s| s.name != "latin"));
    assert!(inc.selected.iter().any(|s| s.name == "greek"));

    // Minimal cover for "Hello Ω" prefers latin (15KB) + greek (14KB) = 29KB over mega (100KB).
    let cover = planner.plan_minimal_cover("Hello Ω");
    assert_eq!(cover.total_selected_bytes, 29_000);
    assert_eq!(cover.estimated_bytes_saved, 100_000);
}

#[test]
fn test_font_face_set_subset_selective_loading_via_unicode_range() {
    let mut set = FontFaceSet::new();
    let latin_id = set
        .add_new(
            "Noto Sans",
            FontSource::url("https://fonts.example/noto-latin.woff2"),
            FontFaceDescriptors::default().with_unicode_range("U+0000-00FF"),
        )
        .unwrap();
    let cyrillic_id = set
        .add_new(
            "Noto Sans",
            FontSource::url("https://fonts.example/noto-cyrillic.woff2"),
            FontFaceDescriptors::default().with_unicode_range("U+0400-04FF"),
        )
        .unwrap();
    let devanagari_id = set
        .add_new(
            "Noto Sans",
            FontSource::url("https://fonts.example/noto-devanagari.woff2"),
            FontFaceDescriptors::default().with_unicode_range("U+0900-097F"),
        )
        .unwrap();

    let mut loader = InMemoryFontLoader::new();
    loader.register_url("https://fonts.example/noto-latin.woff2", vec![1; 16]);
    loader.register_url("https://fonts.example/noto-cyrillic.woff2", vec![2; 16]);
    loader.register_url("https://fonts.example/noto-devanagari.woff2", vec![3; 16]);

    // Loading for Latin-only text MUST only fetch the latin subset!
    let loaded = set
        .load("16px 'Noto Sans'", Some("Nirvana"), 0, &mut loader)
        .unwrap();
    assert_eq!(loaded, vec![latin_id]);
    assert_eq!(loader.request_log, vec!["https://fonts.example/noto-latin.woff2"]);
    assert_eq!(set.get(latin_id).unwrap().status, FontFaceLoadStatus::Loaded);
    assert_eq!(set.get(cyrillic_id).unwrap().status, FontFaceLoadStatus::Unloaded);
    assert_eq!(set.get(devanagari_id).unwrap().status, FontFaceLoadStatus::Unloaded);
    assert_eq!(set.metrics().subset_skips, 2);

    // check() for Cyrillic text must still return false until Cyrillic is loaded.
    assert!(!set.check("16px 'Noto Sans'", Some("Привет")).unwrap());
}

#[test]
fn test_cpal_v0_and_v1_binary_parse_theme_and_foreground_override() {
    let mut builder = CpalBuilder::new();
    builder.add_palette(
        vec![
            RgbaColor::new(255, 0, 0, 255),
            RgbaColor::new(0, 128, 255, 200),
        ],
        CpalPaletteType(CpalPaletteType::USABLE_WITH_LIGHT_BACKGROUND),
    );
    builder.add_palette(
        vec![
            RgbaColor::new(255, 220, 0, 255),
            RgbaColor::new(200, 255, 200, 255),
        ],
        CpalPaletteType(CpalPaletteType::USABLE_WITH_DARK_BACKGROUND),
    );

    let bytes = builder.build();
    let cpal = CpalTable::parse(&bytes).expect("CPAL v1 parse");
    assert_eq!(cpal.version, 1);
    assert_eq!(cpal.num_palettes(), 2);
    assert_eq!(cpal.find_palette_for_theme(false), 0);
    assert_eq!(cpal.find_palette_for_theme(true), 1);

    let fg = RgbaColor::new(10, 20, 30, 255);
    assert_eq!(
        cpal.resolve_color(0, 0, fg, 1.0, None),
        RgbaColor::new(255, 0, 0, 255)
    );
    assert_eq!(
        cpal.resolve_color(1, 0, fg, 0.5, None),
        RgbaColor::new(255, 220, 0, 128)
    );
    // 0xFFFF resolves to foreground text color.
    assert_eq!(
        cpal.resolve_color(0, CPAL_FOREGROUND_COLOR_INDEX, fg, 1.0, None),
        fg
    );
    // CSS @font-palette-values override takes precedence.
    let mut ov = HashMap::new();
    ov.insert(0u16, RgbaColor::new(42, 43, 44, 255));
    assert_eq!(
        cpal.resolve_color(0, 0, fg, 1.0, Some(&ov)),
        RgbaColor::new(42, 43, 44, 255)
    );
}

#[test]
fn test_colr_v0_layered_glyph_rasterization() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(
        vec![
            RgbaColor::new(255, 200, 0, 255), // yellow face
            RgbaColor::new(20, 20, 20, 255),  // dark eyes
        ],
        CpalPaletteType::default(),
    );
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v0_glyph(
        10,
        vec![
            ColrV0LayerRecord {
                glyph_id: 11,
                palette_index: 0,
            },
            ColrV0LayerRecord {
                glyph_id: 12,
                palette_index: 1,
            },
        ],
    );
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();
    assert!(colr.has_glyph(10));

    let mut outlines = SimpleGlyphOutlines::new();
    outlines.insert(11, GlyphOutline::rect(4.0, 4.0, 28.0, 28.0));
    outlines.insert(12, GlyphOutline::rect(12.0, 12.0, 20.0, 20.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let canvas = eval
        .rasterize_glyph(10, 32, 32, Affine2x3::IDENTITY)
        .expect("v0 rasterize");

    // Outer pixel inside layer 11 only -> yellow
    assert_eq!(canvas.pixel_rgba8(6, 6).unwrap(), RgbaColor::new(255, 200, 0, 255));
    // Inner pixel inside layer 12 -> dark
    assert_eq!(canvas.pixel_rgba8(16, 16).unwrap(), RgbaColor::new(20, 20, 20, 255));
    // Corner pixel outside both -> transparent
    assert_eq!(canvas.pixel_rgba8(0, 0).unwrap(), RgbaColor::TRANSPARENT);
}

#[test]
fn test_colr_v1_solid_and_linear_gradient_rasterization() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(
        vec![
            RgbaColor::new(255, 0, 0, 255), // red at t=0
            RgbaColor::new(0, 0, 255, 255), // blue at t=1
        ],
        CpalPaletteType::default(),
    );
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    let grad = PaintNodeSpec::Glyph {
        glyph_id: 1,
        paint: Box::new(PaintNodeSpec::LinearGradient {
            color_line: ColorLine {
                extend: ExtendMode::Pad,
                stops: vec![
                    ColorStop {
                        stop_offset: 0.0,
                        palette_index: 0,
                        alpha: 1.0,
                    },
                    ColorStop {
                        stop_offset: 1.0,
                        palette_index: 1,
                        alpha: 1.0,
                    },
                ],
            },
            p0: (0, 0),
            p1: (32, 0),
            p2: (0, 32),
        }),
    };

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(1, grad);
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let mut outlines = SimpleGlyphOutlines::new();
    outlines.insert(1, GlyphOutline::rect(0.0, 0.0, 32.0, 32.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let canvas = eval
        .rasterize_glyph(1, 32, 32, Affine2x3::IDENTITY)
        .expect("linear gradient rasterize");

    let left = canvas.pixel_rgba8(1, 16).unwrap();
    let mid = canvas.pixel_rgba8(16, 16).unwrap();
    let right = canvas.pixel_rgba8(30, 16).unwrap();

    assert!(left.r > 230 && left.b < 30, "left should be red: {left:?}");
    assert!(
        (mid.r as i32 - mid.b as i32).abs() < 20,
        "mid should be ~purple: {mid:?}"
    );
    assert!(right.b > 230 && right.r < 30, "right should be blue: {right:?}");
}

#[test]
fn test_colr_v1_radial_and_sweep_gradient_extend_modes() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(
        vec![
            RgbaColor::new(255, 255, 0, 255),
            RgbaColor::new(255, 0, 128, 255),
        ],
        CpalPaletteType::default(),
    );
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    let radial = PaintNodeSpec::Glyph {
        glyph_id: 2,
        paint: Box::new(PaintNodeSpec::RadialGradient {
            color_line: ColorLine {
                extend: ExtendMode::Reflect,
                stops: vec![
                    ColorStop {
                        stop_offset: 0.0,
                        palette_index: 0,
                        alpha: 1.0,
                    },
                    ColorStop {
                        stop_offset: 1.0,
                        palette_index: 1,
                        alpha: 1.0,
                    },
                ],
            },
            c0: (16, 16, 0),
            c1: (16, 16, 12),
        }),
    };
    let sweep = PaintNodeSpec::Glyph {
        glyph_id: 3,
        paint: Box::new(PaintNodeSpec::SweepGradient {
            color_line: ColorLine {
                extend: ExtendMode::Repeat,
                stops: vec![
                    ColorStop {
                        stop_offset: 0.0,
                        palette_index: 0,
                        alpha: 1.0,
                    },
                    ColorStop {
                        stop_offset: 1.0,
                        palette_index: 1,
                        alpha: 1.0,
                    },
                ],
            },
            center: (16, 16),
            start_angle: 0.0,
            end_angle: 1.0,
        }),
    };

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(2, radial);
    colr_b.add_v1_glyph(3, sweep);
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let mut outlines = SimpleGlyphOutlines::new();
    outlines.insert(2, GlyphOutline::circle(16.0, 16.0, 14.0, 32));
    outlines.insert(3, GlyphOutline::rect(0.0, 0.0, 32.0, 32.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let c_rad = eval.rasterize_glyph(2, 32, 32, Affine2x3::IDENTITY).unwrap();
    let center_px = c_rad.pixel_rgba8(16, 16).unwrap();
    let ring_px = c_rad.pixel_rgba8(27, 16).unwrap();
    assert!(center_px.g > 200, "radial center should be yellow: {center_px:?}");
    assert!(ring_px.b > 80, "radial ring should be magenta: {ring_px:?}");

    let c_swp = eval.rasterize_glyph(3, 32, 32, Affine2x3::IDENTITY).unwrap();
    assert_eq!(c_swp.non_transparent_pixel_count(), 32 * 32);
}

#[test]
fn test_colr_v1_transforms_translate_scale_rotate_skew_affine() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(vec![RgbaColor::new(0, 200, 100, 255)], CpalPaletteType::default());
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    // Translate (0..8, 0..8) by (+16, +12) -> lands at (16..24, 12..20)
    let translated = PaintNodeSpec::Translate {
        dx: 16,
        dy: 12,
        paint: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 5,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 0,
                alpha: 1.0,
            }),
        }),
    };
    // Scale (0..8, 0..8) by (1.5, 1.5) -> lands at (0..12, 0..12)
    let scaled = PaintNodeSpec::Scale {
        scale_x: 1.5,
        scale_y: 1.5,
        paint: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 5,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 0,
                alpha: 1.0,
            }),
        }),
    };
    // Rotate + Skew + Transform smoke test
    let composed_tf = PaintNodeSpec::Transform {
        transform: Affine2x3::translate(16.0, 16.0),
        paint: Box::new(PaintNodeSpec::Rotate {
            angle: 0.25,
            paint: Box::new(PaintNodeSpec::Skew {
                x_skew: 0.1,
                y_skew: 0.0,
                paint: Box::new(PaintNodeSpec::Glyph {
                    glyph_id: 5,
                    paint: Box::new(PaintNodeSpec::Solid {
                        palette_index: 0,
                        alpha: 1.0,
                    }),
                }),
            }),
        }),
    };

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(20, translated);
    colr_b.add_v1_glyph(21, scaled);
    colr_b.add_v1_glyph(22, composed_tf);
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let mut outlines = SimpleGlyphOutlines::new();
    outlines.insert(5, GlyphOutline::rect(0.0, 0.0, 8.0, 8.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let c_tr = eval.rasterize_glyph(20, 32, 32, Affine2x3::IDENTITY).unwrap();
    assert_eq!(c_tr.pixel_rgba8(2, 2).unwrap().a, 0);
    assert_eq!(c_tr.pixel_rgba8(20, 16).unwrap(), RgbaColor::new(0, 200, 100, 255));

    let c_sc = eval.rasterize_glyph(21, 32, 32, Affine2x3::IDENTITY).unwrap();
    assert_eq!(c_sc.pixel_rgba8(10, 10).unwrap(), RgbaColor::new(0, 200, 100, 255));
    assert_eq!(c_sc.pixel_rgba8(14, 14).unwrap().a, 0);

    let c_rot = eval.rasterize_glyph(22, 32, 32, Affine2x3::IDENTITY).unwrap();
    assert!(c_rot.non_transparent_pixel_count() > 20);
}

#[test]
fn test_colr_v1_composite_porter_duff_and_css_blend_modes() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(
        vec![
            RgbaColor::new(200, 100, 50, 255),  // backdrop
            RgbaColor::new(100, 200, 200, 255), // source
        ],
        CpalPaletteType::default(),
    );
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    let multiply_node = PaintNodeSpec::Composite {
        source: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 1,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 1,
                alpha: 1.0,
            }),
        }),
        mode: CompositeMode::Multiply,
        backdrop: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 2,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 0,
                alpha: 1.0,
            }),
        }),
    };

    let xor_node = PaintNodeSpec::Composite {
        source: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 1,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 1,
                alpha: 1.0,
            }),
        }),
        mode: CompositeMode::Xor,
        backdrop: Box::new(PaintNodeSpec::Glyph {
            glyph_id: 2,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 0,
                alpha: 1.0,
            }),
        }),
    };

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(30, multiply_node);
    colr_b.add_v1_glyph(31, xor_node);
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let mut outlines = SimpleGlyphOutlines::new();
    // Overlap on [8..16] x [8..16]
    outlines.insert(1, GlyphOutline::rect(8.0, 8.0, 24.0, 24.0));
    outlines.insert(2, GlyphOutline::rect(0.0, 0.0, 16.0, 16.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let c_mul = eval.rasterize_glyph(30, 24, 24, Affine2x3::IDENTITY).unwrap();
    let overlap = c_mul.pixel_rgba8(12, 12).unwrap();
    // Multiply: R = (200/255)*(100/255)*255 ≈ 78, G = (100/255)*(200/255)*255 ≈ 78
    assert!((overlap.r as i32 - 78).abs() <= 2, "overlap={overlap:?}");
    assert!((overlap.g as i32 - 78).abs() <= 2, "overlap={overlap:?}");

    let c_xor = eval.rasterize_glyph(31, 24, 24, Affine2x3::IDENTITY).unwrap();
    // XOR region must be transparent where both opaque shapes overlap!
    assert_eq!(c_xor.pixel_rgba8(12, 12).unwrap().a, 0);
    assert_eq!(c_xor.pixel_rgba8(4, 4).unwrap(), RgbaColor::new(200, 100, 50, 255));
    assert_eq!(c_xor.pixel_rgba8(20, 20).unwrap(), RgbaColor::new(100, 200, 200, 255));
}

#[test]
fn test_colr_v1_paint_colr_glyph_and_clip_box() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(vec![RgbaColor::new(255, 64, 64, 255)], CpalPaletteType::default());
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(
        100,
        PaintNodeSpec::Glyph {
            glyph_id: 1,
            paint: Box::new(PaintNodeSpec::Solid {
                palette_index: 0,
                alpha: 1.0,
            }),
        },
    );
    colr_b.add_v1_glyph(101, PaintNodeSpec::ColrGlyph { glyph_id: 100 });
    colr_b.add_clip_box(
        101,
        ClipBox {
            x_min: 4.0,
            y_min: 4.0,
            x_max: 12.0,
            y_max: 12.0,
        },
    );
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let mut outlines = SimpleGlyphOutlines::new();
    outlines.insert(1, GlyphOutline::rect(0.0, 0.0, 20.0, 20.0));

    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let canvas = eval.rasterize_glyph(101, 20, 20, Affine2x3::IDENTITY).unwrap();
    assert_eq!(canvas.pixel_rgba8(8, 8).unwrap(), RgbaColor::new(255, 64, 64, 255));
    // Outside ClipBox [4, 12] must be clipped to transparent!
    assert_eq!(canvas.pixel_rgba8(1, 1).unwrap().a, 0);
    assert_eq!(canvas.pixel_rgba8(16, 16).unwrap().a, 0);
}

#[test]
fn test_colr_v1_cycle_detection_paint_offset_and_colr_glyph_cycle() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(vec![RgbaColor::WHITE], CpalPaletteType::default());
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    // 1. Mutual PaintColrGlyph cycle: glyph 50 -> glyph 51 -> glyph 50.
    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(50, PaintNodeSpec::ColrGlyph { glyph_id: 51 });
    colr_b.add_v1_glyph(51, PaintNodeSpec::ColrGlyph { glyph_id: 50 });
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let outlines = SimpleGlyphOutlines::new();
    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, ColrEvalConfig::default());
    let err = eval.validate_glyph_dag(50).unwrap_err();
    assert!(
        matches!(err, ColrError::CycleDetected { .. }),
        "expected CycleDetected, got {err:?}"
    );

    // 2. Direct self-referencing PaintTranslate offset = 0 cycle in raw binary COLR v1 table.
    let mut raw = vec![0u8; 34];
    raw[0..2].copy_from_slice(&1u16.to_be_bytes()); // version 1
    raw[14..18].copy_from_slice(&34u32.to_be_bytes()); // BaseGlyphList at offset 34
    // BaseGlyphList: 1 record -> glyph 7 at relative offset 10 (abs 44)
    raw.extend_from_slice(&1u32.to_be_bytes());
    raw.extend_from_slice(&7u16.to_be_bytes());
    raw.extend_from_slice(&10u32.to_be_bytes());
    // PaintTranslate (format 14) at offset 44 with paintOffset = 0 (points to itself!)
    raw.push(14u8);
    raw.extend_from_slice(&[0u8, 0u8, 0u8]); // rel = 0 -> self-cycle!
    raw.extend_from_slice(&0i16.to_be_bytes());
    raw.extend_from_slice(&0i16.to_be_bytes());

    let cyclic_colr = ColrV1Table::parse(&raw).unwrap();
    let eval2 = ColrV1Evaluator::new(&cyclic_colr, &cpal, &outlines, ColrEvalConfig::default());
    let err2 = eval2.rasterize_glyph(7, 8, 8, Affine2x3::IDENTITY).unwrap_err();
    assert!(
        matches!(err2, ColrError::CycleDetected { node: 44 }),
        "expected self-cycle at offset 44, got {err2:?}"
    );
}

#[test]
fn test_colr_v1_max_depth_guard() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(vec![RgbaColor::WHITE], CpalPaletteType::default());
    let cpal = CpalTable::parse(&cpal_b.build()).unwrap();

    // Chain of 10 nested Translate nodes with max_depth = 4.
    let mut node = PaintNodeSpec::Solid {
        palette_index: 0,
        alpha: 1.0,
    };
    for _ in 0..10 {
        node = PaintNodeSpec::Translate {
            dx: 1,
            dy: 0,
            paint: Box::new(node),
        };
    }

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(9, node);
    let colr = ColrV1Table::parse(&colr_b.build()).unwrap();

    let outlines = SimpleGlyphOutlines::new();
    let cfg = ColrEvalConfig {
        max_depth: 4,
        ..ColrEvalConfig::default()
    };
    let eval = ColrV1Evaluator::new(&colr, &cpal, &outlines, cfg);
    let err = eval.validate_glyph_dag(9).unwrap_err();
    assert_eq!(err, ColrError::MaxDepthExceeded { limit: 4 });
}

#[test]
fn test_cbdt_cblc_formats_17_18_19_parse_and_decode() {
    let png_red = make_solid_png(8, 8, RgbaColor::new(240, 40, 40, 255));
    let png_green = make_solid_png(12, 12, RgbaColor::new(40, 220, 80, 255));
    let png_blue = make_solid_png(10, 10, RgbaColor::new(30, 90, 250, 255));

    let hdr = inspect_png_header(&png_red).expect("PNG IHDR valid");
    assert_eq!((hdr.width, hdr.height), (8, 8));

    let mut builder = CblcCbdtBuilder::new();
    builder.add_strike(CbdtStrikeSpec {
        ppem_x: 32,
        ppem_y: 32,
        bit_depth: 32,
        glyphs: vec![
            CbdtGlyphSpec::Format17Png {
                glyph_id: 100,
                metrics: SmallGlyphMetrics {
                    height: 8,
                    width: 8,
                    bearing_x: 1,
                    bearing_y: 7,
                    advance: 10,
                },
                png_bytes: png_red,
            },
            CbdtGlyphSpec::Format18Png {
                glyph_id: 101,
                metrics: BigGlyphMetrics {
                    height: 12,
                    width: 12,
                    hori_bearing_x: 2,
                    hori_bearing_y: 10,
                    hori_advance: 14,
                    vert_bearing_x: -6,
                    vert_bearing_y: -1,
                    vert_advance: 14,
                },
                png_bytes: png_green,
            },
            CbdtGlyphSpec::Format19Png {
                glyph_id: 102,
                metrics: BigGlyphMetrics {
                    height: 10,
                    width: 10,
                    hori_bearing_x: 0,
                    hori_bearing_y: 9,
                    hori_advance: 10,
                    vert_bearing_x: -5,
                    vert_bearing_y: 0,
                    vert_advance: 10,
                },
                png_bytes: png_blue,
            },
        ],
    });

    let (cblc_bytes, cbdt_bytes) = builder.build();
    let decoder = CbdtCblcDecoder::from_tables(&cblc_bytes, &cbdt_bytes).expect("CBDT/CBLC parse");

    let g17 = decoder.decode_glyph(100, 32).expect("decode fmt 17");
    assert_eq!(g17.image_format, 17);
    assert_eq!((g17.pixel_width, g17.pixel_height), (8, 8));
    assert_eq!(g17.metrics.hori_advance, 10);
    assert_eq!(&g17.rgba8[0..4], &[240, 40, 40, 255]);

    let g18 = decoder.decode_glyph(101, 32).expect("decode fmt 18");
    assert_eq!(g18.image_format, 18);
    assert_eq!((g18.pixel_width, g18.pixel_height), (12, 12));
    assert_eq!(g18.metrics.vert_advance, 14);
    assert_eq!(&g18.rgba8[0..4], &[40, 220, 80, 255]);

    let g19 = decoder.decode_glyph(102, 32).expect("decode fmt 19");
    assert_eq!(g19.image_format, 19);
    assert_eq!((g19.pixel_width, g19.pixel_height), (10, 10));
    assert_eq!(g19.metrics.hori_bearing_y, 9);
    assert_eq!(&g19.rgba8[0..4], &[30, 90, 250, 255]);
}

#[test]
fn test_cbdt_cblc_best_strike_selection_and_ppem_scaling() {
    let mut builder = CblcCbdtBuilder::new();
    for &(ppem, color) in &[
        (32u8, RgbaColor::new(255, 0, 0, 255)),
        (64u8, RgbaColor::new(0, 255, 0, 255)),
        (128u8, RgbaColor::new(0, 0, 255, 255)),
    ] {
        builder.add_strike(CbdtStrikeSpec {
            ppem_x: ppem,
            ppem_y: ppem,
            bit_depth: 32,
            glyphs: vec![CbdtGlyphSpec::Format17Png {
                glyph_id: 42,
                metrics: SmallGlyphMetrics {
                    height: 8,
                    width: 8,
                    bearing_x: 0,
                    bearing_y: 8,
                    advance: 8,
                },
                png_bytes: make_solid_png(8, 8, color),
            }],
        });
    }

    let (cblc_bytes, cbdt_bytes) = builder.build();
    let decoder = CbdtCblcDecoder::from_tables(&cblc_bytes, &cbdt_bytes).unwrap();
    assert_eq!(decoder.available_strikes().len(), 3);

    // Exact match 64 -> green strike.
    let g_exact = decoder.decode_glyph(42, 64).unwrap();
    assert_eq!(g_exact.strike_ppem_y, 64);
    assert_eq!(&g_exact.rgba8[0..4], &[0, 255, 0, 255]);

    // Requested 48 -> smallest strike >= 48 is 64 (downscale for crispness).
    let g_down = decoder.decode_glyph(42, 48).unwrap();
    assert_eq!(g_down.strike_ppem_y, 64);

    // Requested 200 -> largest available strike < 200 is 128 (blue).
    let g_up = decoder.decode_glyph(42, 200).unwrap();
    assert_eq!(g_up.strike_ppem_y, 128);
    assert_eq!(&g_up.rgba8[0..4], &[0, 0, 255, 255]);

    // Scale 64-ppem 8x8 glyph to 32-ppem -> 4x4 RGBA8 output.
    let (sw, sh, scaled) = g_exact.scale_to_ppem(32);
    assert_eq!((sw, sh), (4, 4));
    assert_eq!(scaled.len(), 4 * 4 * 4);
    assert_eq!(&scaled[0..4], &[0, 255, 0, 255]);
}

#[test]
fn test_sfnt_container_detection_for_colrv1_and_cbdt() {
    let mut cpal_b = CpalBuilder::new();
    cpal_b.add_palette(vec![RgbaColor::WHITE], CpalPaletteType::default());
    let cpal_bytes = cpal_b.build();

    let mut colr_b = ColrV1Builder::new();
    colr_b.add_v1_glyph(
        1,
        PaintNodeSpec::Solid {
            palette_index: 0,
            alpha: 1.0,
        },
    );
    let colr_bytes = colr_b.build();

    let sfnt_colr = build_sfnt_container(&[(*b"CPAL", &cpal_bytes), (*b"COLR", &colr_bytes)]);
    assert_eq!(detect_color_emoji_format(&sfnt_colr), ColorEmojiFormat::ColrV1);

    let mut cbdt_b = CblcCbdtBuilder::new();
    cbdt_b.add_strike(CbdtStrikeSpec {
        ppem_x: 32,
        ppem_y: 32,
        bit_depth: 32,
        glyphs: vec![CbdtGlyphSpec::Format17Png {
            glyph_id: 7,
            metrics: SmallGlyphMetrics {
                height: 4,
                width: 4,
                bearing_x: 0,
                bearing_y: 4,
                advance: 4,
            },
            png_bytes: make_solid_png(4, 4, RgbaColor::new(12, 34, 56, 255)),
        }],
    });
    let (cblc_bytes, cbdt_bytes) = cbdt_b.build();
    let sfnt_cbdt = build_sfnt_container(&[(*b"CBLC", &cblc_bytes), (*b"CBDT", &cbdt_bytes)]);
    assert_eq!(detect_color_emoji_format(&sfnt_cbdt), ColorEmojiFormat::CbdtCblc);

    let dec = CbdtCblcDecoder::from_sfnt(&sfnt_cbdt).expect("from_sfnt decode");
    let g = dec.decode_glyph(7, 32).unwrap();
    assert_eq!(&g.rgba8[0..4], &[12, 34, 56, 255]);
}
