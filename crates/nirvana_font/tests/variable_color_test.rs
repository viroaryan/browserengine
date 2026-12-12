//! Variable-font instances and colour (emoji) glyphs. Uses fonts the OS ships; each test
//! is skipped when its font is not installed.

use nirvana_font::Font;

fn system_font(names: &[&str]) -> Option<Vec<u8>> {
    let dirs = ["C:/Windows/Fonts", "/system/fonts", "/usr/share/fonts/truetype", "/Library/Fonts", "/System/Library/Fonts"];
    dirs.iter().flat_map(|d| names.iter().map(move |n| format!("{d}/{n}"))).find_map(|p| std::fs::read(p).ok())
}

fn ink(f: &Font, c: char, px: f32) -> u64 {
    f.rasterize_glyph(c, px).alpha_mask.iter().map(|&a| a as u64).sum()
}

#[test]
fn variable_font_instance_draws_bolder_at_wght_700() {
    let Some(bytes) = system_font(&["bahnschrift.ttf"]) else { return };
    let base = Font::from_bytes(&bytes).expect("parse");
    let wght = base.axes().iter().find(|a| &a.tag == b"wght").copied().expect("wght axis");
    let bold = base.instance(&[(*b"wght", 700.0_f32.min(wght.max))]).expect("instance");
    assert!(bold.is_instance());
    let (thin, thick) = (ink(&base, 'H', 64.0), ink(&bold, 'H', 64.0));
    assert!(thick > thin * 11 / 10, "bold instance should carry more ink: {thin} vs {thick}");
    // The instance still has advances (metrics come from the varied face).
    assert!(bold.rasterize_glyph('H', 64.0).advance_width > 10.0);
}

#[test]
fn colour_emoji_glyph_has_rgba_pixels() {
    let Some(bytes) = system_font(&["seguiemj.ttf", "NotoColorEmoji.ttf"]) else { return };
    let f = Font::from_bytes(&bytes).expect("parse");
    assert!(f.has_color());
    let g = f.rasterize_glyph('😀', 48.0);
    let rgba = g.color.as_ref().expect("colour glyph");
    assert_eq!(rgba.len(), g.width * g.height * 4);
    // Not monochrome: some pixel has distinct channels.
    assert!(rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 200 && (p[0] as i32 - p[2] as i32).abs() > 60));
    assert!(g.width > 20 && g.height > 20);
}
