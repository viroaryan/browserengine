//! `ch`, `ex`, `cap` and `ic`: lengths of the element's own font (CSS Values 4 §6.1.1),
//! measured from the face that its `font-family`, `font-weight` and `font-style` pick.

use std::cell::RefCell;
use std::collections::HashMap;

use nirvana_css::ast::FontRelUnit;

/// Per-em ratios `[ch, ex, cap, ic]` of one face choice.
type Ratios = [f32; 4];

/// A face choice: `font-family` list, `font-weight`, italic.
type FaceKey = (Vec<String>, u16, bool);

thread_local! {
    /// The face last asked for each `(families, weight, italic)`: resolving a face and
    /// shaping "0" costs far more than the lookup, and few pages use more than a few fonts.
    static RATIOS: RefCell<HashMap<FaceKey, Ratios>> = RefCell::new(HashMap::new());
}

fn ratios(families: &[String], weight: u16, italic: bool) -> Ratios {
    RATIOS.with(|cache| {
        if let Some(r) = cache.borrow().get(&(families.to_vec(), weight, italic)) {
            return *r;
        }
        let resolved = nirvana_font::resolve_font(families, weight, italic);
        let em = 1000.0;
        let u = nirvana_font::font_units(&resolved, em);
        let r = [u.ch / em, u.ex / em, u.cap / em, u.ic / em];
        let r = r.map(|v| if v.is_finite() && v > 0.0 { v } else { 0.5 });
        cache.borrow_mut().insert((families.to_vec(), weight, italic), r);
        r
    })
}

/// `n` units of `unit` in px for a font of `families`, `weight`, `italic` at `font_size`.
pub fn font_rel_px(n: f32, unit: FontRelUnit, families: &[String], weight: u16, italic: bool, font_size: f32) -> f32 {
    let r = ratios(families, weight, italic);
    let k = match unit {
        FontRelUnit::Ch => r[0],
        FontRelUnit::Ex => r[1],
        FontRelUnit::Cap => r[2],
        FontRelUnit::Ic => r[3],
    };
    n * k * font_size
}
