//! CSS Backgrounds 3 layers: `background-image`, `-size`, `-position`, `-repeat`,
//! `-origin` and `-clip` as comma-separated lists, one entry per layer.
//!
//! The first layer is painted on top. When a property's list is shorter than the image
//! list it repeats (CSS Backgrounds 3 §2.2, "repeated as many times as needed").

use crate::values::{BackgroundPosition, PosCoord};
use nirvana_css::ast::Gradient;

/// One axis of `background-size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeAxis {
    Auto,
    Px(f32),
    /// Percentage of the positioning area (0..=100 scale).
    Pct(f32),
}

/// A computed `background-size` entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BgSize {
    Cover,
    Contain,
    Axes(SizeAxis, SizeAxis),
}

impl Default for BgSize {
    fn default() -> Self {
        BgSize::Axes(SizeAxis::Auto, SizeAxis::Auto)
    }
}

/// One axis of `background-repeat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatAxis {
    #[default]
    Repeat,
    Space,
    Round,
    NoRepeat,
}

/// `background-origin` / `background-clip` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxArea {
    BorderBox,
    PaddingBox,
    ContentBox,
}

/// `background-attachment`: what the layer's positioning area scrolls with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Attachment {
    /// Fixed to the element (scrolls with the page, not with the element's contents).
    #[default]
    Scroll,
    /// Fixed to the viewport.
    Fixed,
    /// Scrolls with the element's contents.
    Local,
}

/// One `background-image` entry.
#[derive(Debug, Clone, PartialEq)]
pub enum BgImage {
    None,
    Gradient(Gradient),
    Url(String),
}

/// The per-layer lists. `images` is empty when the element uses the single-image fields
/// (`background_image` / `background_image_url`) of [`crate::values::ComputedValues`].
#[derive(Debug, Clone, PartialEq)]
pub struct BgLists {
    pub images: Vec<BgImage>,
    pub sizes: Vec<BgSize>,
    pub positions: Vec<BackgroundPosition>,
    pub repeats: Vec<(RepeatAxis, RepeatAxis)>,
    pub origins: Vec<BoxArea>,
    pub clips: Vec<BoxArea>,
    pub attachments: Vec<Attachment>,
}

impl Default for BgLists {
    fn default() -> Self {
        BgLists {
            images: Vec::new(),
            sizes: vec![BgSize::default()],
            positions: vec![BackgroundPosition::default()],
            repeats: vec![(RepeatAxis::Repeat, RepeatAxis::Repeat)],
            origins: vec![BoxArea::PaddingBox],
            clips: vec![BoxArea::BorderBox],
            attachments: vec![Attachment::Scroll],
        }
    }
}

/// Everything needed to paint one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct BgLayer {
    pub image: BgImage,
    pub size: BgSize,
    pub position: BackgroundPosition,
    pub repeat: (RepeatAxis, RepeatAxis),
    pub origin: BoxArea,
    pub clip: BoxArea,
    pub attachment: Attachment,
}

fn pick<T: Copy>(list: &[T], i: usize, fallback: T) -> T {
    if list.is_empty() { fallback } else { list[i % list.len()] }
}

impl BgLists {
    /// The layers for `images`, top layer first.
    pub fn layers(&self, images: Vec<BgImage>) -> Vec<BgLayer> {
        images
            .into_iter()
            .enumerate()
            .map(|(i, image)| BgLayer {
                image,
                size: pick(&self.sizes, i, BgSize::default()),
                position: pick(&self.positions, i, BackgroundPosition::default()),
                repeat: pick(&self.repeats, i, (RepeatAxis::Repeat, RepeatAxis::Repeat)),
                origin: pick(&self.origins, i, BoxArea::PaddingBox),
                clip: pick(&self.clips, i, BoxArea::BorderBox),
                attachment: pick(&self.attachments, i, Attachment::Scroll),
            })
            .collect()
    }

    /// The clip box of the bottom layer, which also clips `background-color`.
    pub fn color_clip(&self, layer_count: usize) -> BoxArea {
        pick(&self.clips, layer_count.max(1) - 1, BoxArea::BorderBox)
    }
}

/// Splits a value list at commas that are not inside parentheses.
pub fn split_layers(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(text[start..].trim());
    out
}

/// Parses one `background-size` entry. `len` turns a length token into px.
pub fn parse_size(entry: &str, len: &dyn Fn(&str) -> Option<f32>) -> Option<BgSize> {
    let low = entry.trim().to_ascii_lowercase();
    match low.as_str() {
        "cover" => return Some(BgSize::Cover),
        "contain" => return Some(BgSize::Contain),
        _ => {}
    }
    let axis = |t: &str| -> Option<SizeAxis> {
        if t == "auto" {
            return Some(SizeAxis::Auto);
        }
        if let Some(p) = t.strip_suffix('%').and_then(|v| v.trim().parse::<f32>().ok()) {
            return (p >= 0.0).then_some(SizeAxis::Pct(p));
        }
        let v = if t == "0" { Some(0.0) } else { len(t) }?;
        (v >= 0.0).then_some(SizeAxis::Px(v))
    };
    let parts: Vec<&str> = low.split_whitespace().collect();
    match parts.as_slice() {
        [w] => Some(BgSize::Axes(axis(w)?, SizeAxis::Auto)),
        [w, h] => Some(BgSize::Axes(axis(w)?, axis(h)?)),
        _ => None,
    }
}

/// Parses one `background-repeat` entry.
pub fn parse_repeat(entry: &str) -> Option<(RepeatAxis, RepeatAxis)> {
    let one = |t: &str| match t {
        "repeat" => Some(RepeatAxis::Repeat),
        "space" => Some(RepeatAxis::Space),
        "round" => Some(RepeatAxis::Round),
        "no-repeat" => Some(RepeatAxis::NoRepeat),
        _ => None,
    };
    let low = entry.trim().to_ascii_lowercase();
    let parts: Vec<&str> = low.split_whitespace().collect();
    match parts.as_slice() {
        ["repeat-x"] => Some((RepeatAxis::Repeat, RepeatAxis::NoRepeat)),
        ["repeat-y"] => Some((RepeatAxis::NoRepeat, RepeatAxis::Repeat)),
        [a] => one(a).map(|r| (r, r)),
        [a, b] => Some((one(a)?, one(b)?)),
        _ => None,
    }
}

/// Parses a `background-origin` / `background-clip` box keyword.
pub fn parse_box(entry: &str) -> Option<BoxArea> {
    match entry.trim().to_ascii_lowercase().as_str() {
        "border-box" | "border" => Some(BoxArea::BorderBox),
        "padding-box" | "padding" => Some(BoxArea::PaddingBox),
        "content-box" | "content" => Some(BoxArea::ContentBox),
        _ => None,
    }
}

/// Parses one `background-attachment` entry.
pub fn parse_attachment(entry: &str) -> Option<Attachment> {
    match entry.trim().to_ascii_lowercase().as_str() {
        "scroll" => Some(Attachment::Scroll),
        "fixed" => Some(Attachment::Fixed),
        "local" => Some(Attachment::Local),
        _ => None,
    }
}

/// Parses a whole list with `entry`; any invalid entry rejects the declaration.
pub fn parse_list<T>(text: &str, entry: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    let parts = split_layers(text);
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    parts.into_iter().map(entry).collect()
}

/// `mask-mode`: what of a mask image becomes coverage (CSS Masking 1 §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskMode {
    /// Alpha for images and gradients, luminance for an SVG `<mask>`.
    #[default]
    MatchSource,
    Alpha,
    Luminance,
}

/// `mask-composite`: how a mask layer joins the layers below it (CSS Masking 1 §7.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaskComposite {
    #[default]
    Add,
    Subtract,
    Intersect,
    Exclude,
}

/// The per-layer `mask-*` lists (CSS Masking 1 §7). The positioning and painting boxes
/// default to the border box; `no_clips` marks layers whose `mask-clip` is `no-clip`.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskLists {
    pub lists: BgLists,
    pub modes: Vec<MaskMode>,
    pub composites: Vec<MaskComposite>,
    pub no_clips: Vec<bool>,
}

impl Default for MaskLists {
    fn default() -> Self {
        MaskLists {
            lists: BgLists { origins: vec![BoxArea::BorderBox], ..BgLists::default() },
            modes: vec![MaskMode::MatchSource],
            composites: vec![MaskComposite::Add],
            no_clips: vec![false],
        }
    }
}

/// One mask layer ready to paint.
#[derive(Debug, Clone, PartialEq)]
pub struct MaskLayer {
    pub layer: BgLayer,
    pub mode: MaskMode,
    pub composite: MaskComposite,
    pub no_clip: bool,
}

impl MaskLists {
    /// Whether any layer has an image: `mask-image: none` everywhere means no mask.
    pub fn is_active(&self) -> bool {
        self.lists.images.iter().any(|i| !matches!(i, BgImage::None))
    }

    /// The layers, top layer first.
    pub fn layers(&self) -> Vec<MaskLayer> {
        let mut lists = self.lists.clone();
        if lists.origins.is_empty() {
            lists.origins = vec![BoxArea::BorderBox];
        }
        let images = lists.images.clone();
        lists
            .layers(images)
            .into_iter()
            .enumerate()
            .map(|(i, mut layer)| {
                layer.origin = pick(&lists.origins, i, BoxArea::BorderBox);
                MaskLayer {
                    layer,
                    mode: pick(&self.modes, i, MaskMode::MatchSource),
                    composite: pick(&self.composites, i, MaskComposite::Add),
                    no_clip: pick(&self.no_clips, i, false),
                }
            })
            .collect()
    }
}

/// Parses one `mask-mode` entry.
pub fn parse_mask_mode(entry: &str) -> Option<MaskMode> {
    match entry.trim().to_ascii_lowercase().as_str() {
        "match-source" => Some(MaskMode::MatchSource),
        "alpha" => Some(MaskMode::Alpha),
        "luminance" => Some(MaskMode::Luminance),
        _ => None,
    }
}

/// Parses one `mask-composite` entry, with the `-webkit-mask-composite` Porter-Duff
/// names mapped onto the four standard operators.
pub fn parse_mask_composite(entry: &str) -> Option<MaskComposite> {
    match entry.trim().to_ascii_lowercase().as_str() {
        "add" | "source-over" => Some(MaskComposite::Add),
        "subtract" | "source-out" => Some(MaskComposite::Subtract),
        "intersect" | "source-in" => Some(MaskComposite::Intersect),
        "exclude" | "xor" => Some(MaskComposite::Exclude),
        _ => None,
    }
}

/// Parses one `mask-clip` / `mask-origin` entry: the box and whether it is `no-clip`.
/// The SVG boxes map onto the CSS boxes for HTML elements (CSS Masking 1 §7.6).
pub fn parse_mask_box(entry: &str, allow_no_clip: bool) -> Option<(BoxArea, bool)> {
    let low = entry.trim().to_ascii_lowercase();
    match low.as_str() {
        "no-clip" if allow_no_clip => Some((BoxArea::BorderBox, true)),
        "fill-box" => Some((BoxArea::ContentBox, false)),
        "stroke-box" | "view-box" => Some((BoxArea::BorderBox, false)),
        "padding" => Some((BoxArea::PaddingBox, false)),
        "border" => Some((BoxArea::BorderBox, false)),
        "content" => Some((BoxArea::ContentBox, false)),
        _ => parse_box(&low).map(|b| (b, false)),
    }
}

/// Top-left, the initial position.
pub const POSITION_ORIGIN: BackgroundPosition = BackgroundPosition { x: PosCoord::ZERO, y: PosCoord::ZERO };

#[cfg(test)]
mod tests {
    use super::*;

    fn px(t: &str) -> Option<f32> {
        t.strip_suffix("px").and_then(|v| v.parse().ok())
    }

    #[test]
    fn splits_outside_parens() {
        assert_eq!(split_layers("a, b(c, d), e"), vec!["a", "b(c, d)", "e"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("cover", &px), Some(BgSize::Cover));
        assert_eq!(parse_size("10px", &px), Some(BgSize::Axes(SizeAxis::Px(10.0), SizeAxis::Auto)));
        assert_eq!(parse_size("auto 50%", &px), Some(BgSize::Axes(SizeAxis::Auto, SizeAxis::Pct(50.0))));
        assert_eq!(parse_size("0 0", &px), Some(BgSize::Axes(SizeAxis::Px(0.0), SizeAxis::Px(0.0))));
        assert_eq!(parse_size("-5px", &px), None);
        assert_eq!(parse_size("1px 2px 3px", &px), None);
    }

    #[test]
    fn repeats() {
        assert_eq!(parse_repeat("repeat-x"), Some((RepeatAxis::Repeat, RepeatAxis::NoRepeat)));
        assert_eq!(parse_repeat("space round"), Some((RepeatAxis::Space, RepeatAxis::Round)));
        assert_eq!(parse_repeat("round"), Some((RepeatAxis::Round, RepeatAxis::Round)));
        assert_eq!(parse_repeat("repeat-x repeat"), None);
    }

    #[test]
    fn lists_cycle_to_the_image_count() {
        let lists = BgLists {
            sizes: vec![BgSize::Cover, BgSize::Contain],
            ..BgLists::default()
        };
        let layers = lists.layers(vec![BgImage::None, BgImage::None, BgImage::None]);
        assert_eq!(layers[0].size, BgSize::Cover);
        assert_eq!(layers[1].size, BgSize::Contain);
        assert_eq!(layers[2].size, BgSize::Cover);
        assert_eq!(layers[2].origin, BoxArea::PaddingBox);
        assert_eq!(lists.color_clip(3), BoxArea::BorderBox);
    }

    #[test]
    fn invalid_entry_rejects_the_list() {
        assert!(parse_list("repeat, bogus", parse_repeat).is_none());
        assert!(parse_list("repeat,", parse_repeat).is_none());
        assert_eq!(parse_list("padding-box, content-box", parse_box).map(|v| v.len()), Some(2));
    }
}
