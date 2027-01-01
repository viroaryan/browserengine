//! Web fonts as real sites use them: icon fonts that draw an icon as the ligature of its
//! name, families split into `unicode-range` files, and emoji next to text.

use nirvana_font::{measure_run, rasterize_run, register_web_font, registry::resolve_font};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/webfonts");

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{DIR}/{name}")).unwrap()
}

#[test]
fn icon_font_ligature_draws_one_icon_not_the_letters() {
    assert!(register_web_font("Test Material Icons", 400, false, &fixture("material_icons_home.woff2")));
    let r = resolve_font(&["Test Material Icons".to_string()], 400, false);
    assert!(r.face.font.ligates_ascii("home"));
    let glyphs = rasterize_run(&r, "home", 24.0, 0.0);
    assert_eq!(glyphs.len(), 1, "`home` is the house icon, one glyph");
    assert!(glyphs[0].bitmap.width > 10, "the icon has ink");
    // Layout measures what is drawn: one 24px icon, not four letters.
    assert!((measure_run(&r, "home", 24.0, 0.0) - glyphs[0].advance).abs() < 0.01);
    // Text that cannot ligate keeps the fast path.
    assert!(!r.face.font.ligates_ascii("e h"));
}

#[test]
fn every_unicode_range_subset_of_a_family_draws_its_own_characters() {
    let family = "Test Lobster Subsets";
    assert!(register_web_font(family, 400, false, &fixture("lobster_cyrillic_subset.woff2")));
    assert!(register_web_font(family, 400, false, &fixture("lobster_latin_subset.woff2")));
    let r = resolve_font(&[family.to_string()], 400, false);
    assert!(r.face.font.has_glyph('H'), "the Latin subset is the face text resolves to");
    let glyphs = rasterize_run(&r, "Hello Привет", 26.0, 0.0);
    assert_eq!(glyphs.len(), 12);
    for g in &glyphs {
        assert_eq!(g.face.family, family, "every letter is drawn with the page's font, not a system fallback");
    }
}

#[test]
fn a_space_after_an_emoji_is_the_text_font_space() {
    let r = resolve_font(&["sans-serif".to_string()], 400, false);
    let emoji = nirvana_font::font_for_char(&r, '😀');
    if !emoji.font.has_color() {
        return; // no colour emoji font installed here
    }
    let glyphs = rasterize_run(&r, "😀 😍", 26.0, 0.0);
    assert_eq!(glyphs.len(), 3);
    assert_eq!(glyphs[1].face.family, r.face.family);
    let space = measure_run(&r, " ", 26.0, 0.0);
    assert!((glyphs[1].advance - space).abs() < 0.01);
}

#[test]
fn a_character_the_first_family_lacks_comes_from_the_next_family_listed() {
    // font-family: "Latin Only", "Cyrillic Font", serif
    assert!(register_web_font("Test Latin Only", 400, false, &fixture("lobster_latin_subset.woff2")));
    assert!(register_web_font("Test Cyrillic Font", 400, false, &fixture("lobster_cyrillic_subset.woff2")));
    let list = ["Test Latin Only", "Test Cyrillic Font", "serif"].map(String::from);
    let r = resolve_font(&list, 400, false);
    assert_eq!(r.face.family, "Test Latin Only");
    let glyphs = rasterize_run(&r, "Hello Привет", 26.0, 0.0);
    let families: Vec<&str> = glyphs.iter().map(|g| g.face.family.as_str()).collect();
    assert!(families[..6].iter().all(|f| *f == "Test Latin Only"), "{families:?}");
    assert!(families[6..].iter().all(|f| *f == "Test Cyrillic Font"), "{families:?}");
    // Measuring agrees with drawing.
    let drawn: f32 = glyphs.iter().map(|g| g.advance).sum();
    assert!((measure_run(&r, "Hello Привет", 26.0, 0.0) - drawn).abs() < 0.05);
}

#[test]
fn text_in_an_icon_font_still_loading_takes_its_space_but_is_not_drawn() {
    use nirvana_font::registry::{begin_font_block, end_font_blocks};
    let list = ["Test Icons Still Loading", "sans-serif"].map(String::from);
    begin_font_block("Test Icons Still Loading");
    let r = resolve_font(&list, 400, false);
    assert!(r.hidden);
    let glyphs = rasterize_run(&r, "home", 24.0, 0.0);
    assert_eq!(glyphs.len(), 4, "laid out in the fallback face");
    assert!(glyphs.iter().all(|g| g.bitmap.width == 0 && g.advance > 0.0), "space kept, no ink");
    // The font arrives: drawn as the icon.
    assert!(register_web_font("Test Icons Still Loading", 400, false, &fixture("material_icons_home.woff2")));
    let r = resolve_font(&list, 400, false);
    assert!(!r.hidden);
    assert_eq!(rasterize_run(&r, "home", 24.0, 0.0).len(), 1);
    assert!(end_font_blocks(Some("Test Icons Still Loading")));
}

#[test]
fn a_font_that_never_arrives_shows_its_fallback_text_when_downloads_end() {
    use nirvana_font::registry::{begin_font_block, end_font_blocks};
    let list = ["Test Icons Never Loaded", "sans-serif"].map(String::from);
    begin_font_block("Test Icons Never Loaded");
    assert!(resolve_font(&list, 400, false).hidden);
    assert!(end_font_blocks(Some("Test Icons Never Loaded")));
    let r = resolve_font(&list, 400, false);
    assert!(!r.hidden);
    assert!(rasterize_run(&r, "home", 24.0, 0.0).iter().any(|g| g.bitmap.width > 0));
}
