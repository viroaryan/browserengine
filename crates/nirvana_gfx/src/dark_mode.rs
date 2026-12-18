//! Automatic dark mode for pages that have no dark theme of their own ("Dark web pages").
//!
//! Works like Chrome's paint-time dark mode filter rather than a stylesheet: every colour
//! in the display list is classified by the job it does and only flipped when it would
//! look wrong on a dark page.
//!
//! - Backgrounds (fills, gradients, selections) that are light get their lightness
//!   inverted in CIELAB, so hue and saturation survive: a pale blue card becomes a dark
//!   blue card, not a uniform grey.
//! - Foregrounds (text, borders, carets) that are dark get lightened the same way, so
//!   black text turns near-white and dark-blue links turn light blue.
//! - Images stay as they are (photos must not be inverted), except icon-like images:
//!   transparent images whose ink is dark and nearly colourless, such as a black logo
//!   wordmark or a black SVG icon, which would vanish on a dark background.
//!
//! A page that is already dark is left alone (see [`page_is_already_dark`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use nirvana_core::color::Rgba;

use crate::display_list::{DisplayCommand, DisplayList};
use crate::image::DecodedImage;

/// Backgrounds lighter than this CIELAB L* are darkened.
const BACKGROUND_THRESHOLD_L: f32 = 50.0;
/// Foregrounds darker than this CIELAB L* are lightened.
const FOREGROUND_THRESHOLD_L: f32 = 50.0;
/// The darkest an inverted background gets (white becomes about #121212).
const MIN_BACKGROUND_L: f32 = 6.0;
/// The lightest an inverted background gets, so mid-light fills stay clearly dark.
const MAX_BACKGROUND_L: f32 = 30.0;
/// The darkest an inverted foreground gets, so dark text stays readable on dark fills.
const MIN_FOREGROUND_L: f32 = 70.0;

/// True when the page's canvas colour is already dark: such pages have their own dark
/// theme (or are dark by design) and must not be flipped back to light.
pub fn page_is_already_dark(canvas: Rgba) -> bool {
    canvas.a > 128 && lab_l(canvas) < 40.0
}

/// The colour a light page background becomes.
pub fn darken_background(c: Rgba) -> Rgba {
    if c.a == 0 {
        return c;
    }
    let (l, a, b) = to_lab(c);
    if l <= BACKGROUND_THRESHOLD_L {
        return c;
    }
    // 100 → 6, 50 → 30: a straight line between the two ends of the range.
    let t = (l - BACKGROUND_THRESHOLD_L) / (100.0 - BACKGROUND_THRESHOLD_L);
    let new_l = MAX_BACKGROUND_L + (MIN_BACKGROUND_L - MAX_BACKGROUND_L) * t;
    from_lab(new_l, a * 0.8, b * 0.8, c.a)
}

/// The colour dark text or a dark border becomes.
pub fn lighten_foreground(c: Rgba) -> Rgba {
    if c.a == 0 {
        return c;
    }
    let (l, a, b) = to_lab(c);
    if l >= FOREGROUND_THRESHOLD_L {
        return c;
    }
    let new_l = (100.0 - l).max(MIN_FOREGROUND_L);
    from_lab(new_l, a, b, c.a)
}

/// Rewrites every colour of `list` for a dark page. Call it once per built display list.
pub fn apply(list: &mut DisplayList) {
    for cmd in &mut list.commands {
        match cmd {
            DisplayCommand::SolidColor { color, .. }
            | DisplayCommand::RoundedRect { color, .. }
            | DisplayCommand::TextSelection { color, .. } => *color = darken_background(*color),
            DisplayCommand::Gradient { gradient, .. } | DisplayCommand::TiledGradient { gradient, .. } => {
                for stop in &mut gradient.stops {
                    stop.color = darken_background(stop.color);
                }
                gradient.fallback = darken_background(gradient.fallback);
            }
            DisplayCommand::Text { color, .. }
            | DisplayCommand::Border { color, .. }
            | DisplayCommand::RoundedBorder { color, .. }
            | DisplayCommand::Caret { color, .. } => *color = lighten_foreground(*color),
            DisplayCommand::StyledBorder { sides, .. } => {
                for side in sides.iter_mut() {
                    side.color = lighten_foreground(side.color);
                }
            }
            DisplayCommand::DrawImage { image, .. } => {
                if let Some(flipped) = icon_for_dark_page(image) {
                    *image = flipped;
                }
            }
            // Shadows stay dark: a lightened shadow would read as a glow.
            _ => {}
        }
    }
}

/// Icons are small; anything bigger is treated as a picture and never touched.
const MAX_ICON_PIXELS: u64 = 1024 * 512;

type IconCache = HashMap<usize, (Weak<DecodedImage>, Option<Arc<DecodedImage>>)>;

fn icon_cache() -> &'static Mutex<IconCache> {
    static CACHE: std::sync::OnceLock<Mutex<IconCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The lightened copy of an icon-like image, or None when the image is a picture that
/// must keep its colours. Results are cached per image, so each frame costs a lookup.
pub fn icon_for_dark_page(image: &Arc<DecodedImage>) -> Option<Arc<DecodedImage>> {
    let key = Arc::as_ptr(image) as usize;
    let mut cache = icon_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((weak, result)) = cache.get(&key)
        && weak.upgrade().is_some_and(|alive| Arc::ptr_eq(&alive, image))
    {
        return result.clone();
    }
    let result = classify_and_flip(image).map(Arc::new);
    if cache.len() > 512 {
        cache.retain(|_, (weak, _)| weak.strong_count() > 0);
    }
    cache.insert(key, (Arc::downgrade(image), result.clone()));
    result
}

fn classify_and_flip(image: &DecodedImage) -> Option<DecodedImage> {
    let pixels = u64::from(image.width) * u64::from(image.height);
    if pixels == 0 || pixels > MAX_ICON_PIXELS || image.rgba_pixels.len() as u64 != pixels * 4 {
        return None;
    }
    let (mut transparent, mut inked, mut dark, mut colourful) = (0u64, 0u64, 0u64, 0u64);
    for px in image.rgba_pixels.as_chunks::<4>().0.iter() {
        if px[3] < 16 {
            transparent += 1;
            continue;
        }
        if px[3] < 128 {
            continue;
        }
        inked += 1;
        let c = Rgba { r: px[0], g: px[1], b: px[2], a: 255 };
        let (l, a, b) = to_lab(c);
        if l < 45.0 {
            dark += 1;
        }
        if (a * a + b * b).sqrt() > 20.0 {
            colourful += 1;
        }
    }
    // An icon has a see-through background, mostly dark ink and almost no colour.
    let icon_like = transparent * 5 >= pixels
        && inked > 0
        && dark * 10 >= inked * 7
        && colourful * 10 <= inked;
    if !icon_like {
        return None;
    }
    let mut rgba = image.rgba_pixels.clone();
    for px in rgba.as_chunks_mut::<4>().0.iter_mut() {
        if px[3] == 0 {
            continue;
        }
        let c = lighten_foreground(Rgba { r: px[0], g: px[1], b: px[2], a: px[3] });
        px[0] = c.r;
        px[1] = c.g;
        px[2] = c.b;
    }
    Some(DecodedImage { rgba_pixels: rgba, ..image.clone() })
}

fn lab_l(c: Rgba) -> f32 {
    to_lab(c).0
}

fn srgb_to_linear(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

// D65 white point.
const XN: f32 = 0.950_47;
const ZN: f32 = 1.088_83;

fn lab_f(t: f32) -> f32 {
    if t > 0.008_856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 }
}

fn lab_f_inv(t: f32) -> f32 {
    let t3 = t * t * t;
    if t3 > 0.008_856 { t3 } else { (t - 16.0 / 116.0) / 7.787 }
}

/// sRGB → CIELAB (L* 0..100).
fn to_lab(c: Rgba) -> (f32, f32, f32) {
    let (r, g, b) = (srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b));
    let x = 0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b;
    let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175 * b;
    let z = 0.019_333_9 * r + 0.119_192 * g + 0.950_304_1 * b;
    let (fx, fy, fz) = (lab_f(x / XN), lab_f(y), lab_f(z / ZN));
    (116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz))
}

/// CIELAB → sRGB. Colours outside sRGB lose chroma (hue and lightness kept) until they
/// fit, so a lightened deep blue stays light instead of being clipped dark.
fn from_lab(l: f32, a: f32, b: f32, alpha: u8) -> Rgba {
    if let Some(c) = lab_to_srgb_in_gamut(l, a, b, alpha) {
        return c;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..14 {
        let mid = (lo + hi) / 2.0;
        if lab_to_srgb_in_gamut(l, a * mid, b * mid, alpha).is_some() { lo = mid } else { hi = mid }
    }
    lab_to_srgb_in_gamut(l, a * lo, b * lo, alpha).unwrap_or_else(|| lab_to_srgb_clipped(l, 0.0, 0.0, alpha))
}

fn lab_to_linear(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let (x, y, z) = (lab_f_inv(fx) * XN, lab_f_inv(fy), lab_f_inv(fz) * ZN);
    let r = 3.240_454_2 * x - 1.537_138_5 * y - 0.498_531_4 * z;
    let g = -0.969_266 * x + 1.876_010_8 * y + 0.041_556 * z;
    let bl = 0.055_643_4 * x - 0.204_025_9 * y + 1.057_225_2 * z;
    (r, g, bl)
}

fn lab_to_srgb_in_gamut(l: f32, a: f32, b: f32, alpha: u8) -> Option<Rgba> {
    let (r, g, bl) = lab_to_linear(l, a, b);
    let ok = |v: f32| (-0.001..=1.001).contains(&v);
    (ok(r) && ok(g) && ok(bl)).then(|| Rgba { r: linear_to_srgb(r), g: linear_to_srgb(g), b: linear_to_srgb(bl), a: alpha })
}

fn lab_to_srgb_clipped(l: f32, a: f32, b: f32, alpha: u8) -> Rgba {
    let (r, g, bl) = lab_to_linear(l, a, b);
    Rgba { r: linear_to_srgb(r), g: linear_to_srgb(g), b: linear_to_srgb(bl), a: alpha }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirvana_core::geometry::{Point, Rect};

    fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    #[test]
    fn white_background_becomes_near_black_and_dark_stays() {
        let w = darken_background(rgb(255, 255, 255));
        assert!(lab_l(w) < 8.0, "{w:?}");
        assert_eq!(darken_background(rgb(20, 20, 20)), rgb(20, 20, 20));
    }

    #[test]
    fn black_text_becomes_light_and_light_text_stays() {
        let t = lighten_foreground(rgb(0, 0, 0));
        assert!(lab_l(t) > 95.0, "{t:?}");
        assert_eq!(lighten_foreground(rgb(240, 240, 240)), rgb(240, 240, 240));
    }

    #[test]
    fn hue_survives_so_blue_links_stay_blue_and_buttons_keep_colour() {
        let link = lighten_foreground(rgb(6, 69, 173)); // Wikipedia link blue
        assert!(link.b > link.r && link.b > link.g, "{link:?}");
        assert!(lab_l(link) >= MIN_FOREGROUND_L - 1.0);
        let card = darken_background(rgb(220, 235, 255)); // pale blue card
        assert!(card.b > card.r, "{card:?}");
        assert!(lab_l(card) < 30.0);
    }

    #[test]
    fn already_dark_pages_are_detected() {
        assert!(page_is_already_dark(rgb(18, 18, 18)));
        assert!(!page_is_already_dark(rgb(255, 255, 255)));
    }

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Arc<DecodedImage> {
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&f(x, y));
            }
        }
        Arc::new(DecodedImage { width: w, height: h, rgba_pixels: rgba, natural: None, vector: None, exif: None })
    }

    #[test]
    fn a_black_logo_on_transparency_is_lightened() {
        let logo = image(40, 10, |x, _| if x % 3 == 0 { [0, 0, 0, 255] } else { [0, 0, 0, 0] });
        let flipped = icon_for_dark_page(&logo).expect("logo is icon-like");
        assert!(flipped.rgba_pixels[0] > 200, "ink turned light");
        assert_eq!(flipped.rgba_pixels[7], 0, "transparent pixels stay transparent");
    }

    #[test]
    fn photos_and_colourful_icons_keep_their_colours() {
        let photo = image(30, 30, |x, y| [(x * 8) as u8, (y * 8) as u8, 90, 255]);
        assert!(icon_for_dark_page(&photo).is_none());
        let red_icon = image(20, 20, |x, _| if x % 2 == 0 { [200, 20, 20, 255] } else { [0, 0, 0, 0] });
        assert!(icon_for_dark_page(&red_icon).is_none());
    }

    #[test]
    fn apply_flips_backgrounds_and_text_in_a_list() {
        let mut list = DisplayList::new();
        list.push(DisplayCommand::SolidColor { rect: Rect::new(0.0, 0.0, 10.0, 10.0), color: rgb(255, 255, 255) });
        list.push(DisplayCommand::Caret { rect: Rect::new(0.0, 0.0, 1.0, 10.0), color: rgb(0, 0, 0) });
        apply(&mut list);
        let DisplayCommand::SolidColor { color: bg, .. } = list.commands[0] else { unreachable!() };
        let DisplayCommand::Caret { color: fg, .. } = list.commands[1] else { unreachable!() };
        assert!(lab_l(bg) < 10.0 && lab_l(fg) > 90.0);
        let _ = Point::new(0.0, 0.0);
    }
}
