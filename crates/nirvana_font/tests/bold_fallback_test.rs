//! Text that falls back to another font keeps the run's weight: Devanagari in a bold
//! Latin run is drawn with the Devanagari family's bold face, not its regular one.

use nirvana_font::registry::registry;
use nirvana_font::run::rasterize_run;

fn faces(weight: u16) -> Vec<(String, u16)> {
    let resolved = registry().resolve(&["sans-serif".to_string()], weight, false);
    rasterize_run(&resolved, "नमस्ते", 20.0, 0.0)
        .iter()
        .map(|g| (g.face.family.clone(), g.face.weight))
        .collect()
}

#[test]
fn bold_devanagari_uses_the_bold_face_of_its_fallback_family() {
    let regular = faces(400);
    let bold = faces(700);
    assert!(!regular.is_empty() && !bold.is_empty());
    // Only meaningful where a Devanagari font with a bold face is installed.
    let has_bold_devanagari = regular.first().is_some_and(|(family, _)| {
        let key = family.to_ascii_lowercase();
        key.contains("devanagari") && registry().local_face(family, 700, false).is_some_and(|f| f.weight >= 600)
    });
    if !has_bold_devanagari {
        return;
    }
    assert!(regular.iter().all(|(_, w)| *w < 600), "regular run: {regular:?}");
    assert!(bold.iter().all(|(_, w)| *w >= 600), "bold run: {bold:?}");
}
