//! Background painting per CSS Backgrounds 3: every layer of `background-image` with its
//! own `background-size`, `-position`, `-repeat` (`repeat`, `space`, `round`,
//! `no-repeat` per axis), `-origin`, `-clip` and `-attachment`, bottom layer first.

use crate::display_list::{DisplayCommand, DisplayList};
use nirvana_core::geometry::Rect;
use nirvana_style::background::{Attachment, BgImage, BgLayer, BgSize, BoxArea, RepeatAxis, SizeAxis};

/// Most tiles a single layer may emit as separate commands. Small tiles beyond this
/// are painted by one tiled command instead.
const MAX_TILE_COMMANDS: usize = 256;
/// Hard cap for image tiles, which have no tiled command.
const MAX_IMAGE_TILES: usize = 4096;

/// The three boxes of an element, its outer corner radius and border widths
/// (top, right, bottom, left), used to place and clip backgrounds.
#[derive(Debug, Clone, Copy)]
pub struct BoxGeometry {
    pub border: Rect,
    pub padding: Rect,
    pub content: Rect,
    /// The border box's used corner radii.
    pub radius: nirvana_core::Radii,
    pub borders: [f32; 4],
    pub paddings: [f32; 4],
    /// The root element's background is painted over this whole canvas, whatever its
    /// `background-clip` (CSS Backgrounds 3 §2.11.2).
    pub canvas: Option<Rect>,
}

impl BoxGeometry {
    /// The area a layer with `background-clip: area` paints in.
    pub fn clip_rect(&self, area: BoxArea) -> Rect {
        self.canvas.unwrap_or_else(|| self.rect(area))
    }

    /// Corner radii of [`Self::clip_rect`].
    pub fn clip_radius(&self, area: BoxArea) -> nirvana_core::Radii {
        if self.canvas.is_some() { nirvana_core::Radii::ZERO } else { self.radius(area) }
    }

    pub fn rect(&self, area: BoxArea) -> Rect {
        match area {
            BoxArea::BorderBox => self.border,
            BoxArea::PaddingBox => self.padding,
            BoxArea::ContentBox => self.content,
        }
    }

    /// Corner radii of `area`'s edge: the outer radii shrunk by the widths inside it,
    /// each corner by its own two sides (CSS Backgrounds 3 §5.2).
    pub fn radius(&self, area: BoxArea) -> nirvana_core::Radii {
        let [bt, br, bb, bl] = self.borders;
        let [pt, pr, pb, pl] = self.paddings;
        match area {
            BoxArea::BorderBox => self.radius,
            BoxArea::PaddingBox => self.radius.inset(bt, br, bb, bl),
            BoxArea::ContentBox => self.radius.inset(bt + pt, br + pr, bb + pb, bl + pl),
        }
    }
}

/// Where one layer's tiles go along one axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisPlan {
    /// Position of the first tile.
    pub start: f32,
    /// Distance from one tile to the next (tile size plus any `space` gap).
    pub step: f32,
    /// Number of tiles.
    pub count: usize,
}

/// The tile size and the tile positions of one layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TilePlan {
    pub tile_w: f32,
    pub tile_h: f32,
    pub x: AxisPlan,
    pub y: AxisPlan,
}

impl TilePlan {
    pub fn tiles(&self) -> usize {
        self.x.count.saturating_mul(self.y.count)
    }
}

/// The used tile size (CSS Backgrounds 3 §3.9). `intrinsic` is the image's natural size;
/// gradients have none, so `auto` makes them fill the positioning area.
pub fn tile_size(size: BgSize, area_w: f32, area_h: f32, intrinsic: Option<(f32, f32)>) -> (f32, f32) {
    let nat = match intrinsic {
        Some((w, h)) => Natural {
            width: Some(w),
            height: Some(h),
            ratio: (w > 0.0 && h > 0.0).then_some(w / h),
        },
        None => Natural::default(),
    };
    tile_size_natural(size, area_w, area_h, nat)
}

/// An image's natural width, height and ratio, any of which may be missing: an SVG
/// with `width="100%"` has no natural width, a gradient has none of the three.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Natural {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub ratio: Option<f32>,
}

impl Natural {
    /// The natural sizing of a decoded image: an SVG's own, else its size.
    pub fn of(image: &crate::image::DecodedImage) -> Self {
        if let Some(v) = image.vector.as_ref() {
            return Natural { width: v.width, height: v.height, ratio: v.ratio.filter(|r| *r > 0.0 && r.is_finite()) };
        }
        let (w, h) = image.natural_size();
        Natural { width: Some(w), height: Some(h), ratio: (w > 0.0 && h > 0.0).then_some(w / h) }
    }
}

/// The used tile size from natural sizing that may lack any part (CSS Backgrounds 3
/// §3.9 with the CSS Images 3 §5.3 default sizing algorithm against the area).
pub fn tile_size_natural(size: BgSize, area_w: f32, area_h: f32, nat: Natural) -> (f32, f32) {
    let ratio = nat.ratio.filter(|r| *r > 0.0 && r.is_finite());
    match size {
        BgSize::Cover | BgSize::Contain => match ratio {
            None => (area_w, area_h),
            Some(r) => {
                let by_width = (area_w, area_w / r);
                let by_height = (area_h * r, area_h);
                let cover = matches!(size, BgSize::Cover);
                if (by_width.1 >= area_h) == cover { by_width } else { by_height }
            }
        },
        BgSize::Axes(w, h) => {
            let resolve = |a: SizeAxis, basis: f32| match a {
                SizeAxis::Auto => None,
                SizeAxis::Px(v) => Some(v),
                SizeAxis::Pct(p) => Some(basis * p / 100.0),
            };
            match (resolve(w, area_w), resolve(h, area_h)) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => match ratio {
                    Some(r) => (w, w / r),
                    None => (w, nat.height.unwrap_or(area_h)),
                },
                (None, Some(h)) => match ratio {
                    Some(r) => (h * r, h),
                    None => (nat.width.unwrap_or(area_w), h),
                },
                (None, None) => match (nat.width, nat.height, ratio) {
                    (Some(w), Some(h), _) => (w, h),
                    (Some(w), None, Some(r)) => (w, w / r),
                    (None, Some(h), Some(r)) => (h * r, h),
                    (Some(w), None, None) => (w, area_h),
                    (None, Some(h), None) => (area_w, h),
                    // Only a ratio: the largest box of that ratio inside the area.
                    (None, None, Some(r)) => {
                        if area_w / r <= area_h { (area_w, area_w / r) } else { (area_h * r, area_h) }
                    }
                    (None, None, None) => (area_w, area_h),
                },
            }
        }
    }
}

/// Plans one axis. `o0`/`len` is the positioning area, `c0..c1` the clip range,
/// `tile` the tile size and `offset` the resolved `background-position` (from `o0`).
fn plan_axis(repeat: RepeatAxis, o0: f32, len: f32, c0: f32, c1: f32, tile: f32, offset: f32) -> AxisPlan {
    let single = AxisPlan { start: o0 + offset, step: tile, count: 1 };
    let tiles_from = |phase: f32, step: f32| {
        if step.is_nan() || step <= 0.0 || !phase.is_finite() {
            return single;
        }
        // First tile whose far edge passes the clip start.
        let k = ((c0 - phase) / step).floor();
        let mut start = phase + k * step;
        // `k` already lands within a step of the clip; rounding can leave it one or two
        // short. Far down a tall page `start + step` can also round back to `start` (f32
        // spacing passes the step size), so the catch-up is bounded rather than a loop
        // that would never end.
        for _ in 0..4 {
            let next = start + step;
            if start + tile > c0 || next <= start {
                break;
            }
            start = next;
        }
        if !start.is_finite() {
            return single;
        }
        let count = (((c1 - start) / step).ceil().max(1.0)) as usize;
        AxisPlan { start, step, count }
    };
    match repeat {
        RepeatAxis::NoRepeat => single,
        RepeatAxis::Repeat | RepeatAxis::Round => tiles_from(o0 + offset, tile),
        RepeatAxis::Space => {
            let n = if tile > 0.0 { (len / tile + 1e-4).floor() } else { 0.0 };
            if n >= 2.0 {
                let gap = (len - n * tile) / (n - 1.0);
                tiles_from(o0, tile + gap)
            } else {
                single
            }
        }
    }
}

/// Plans one layer, or None when it paints nothing.
pub fn plan_layer(layer: &BgLayer, geo: &BoxGeometry, intrinsic: Option<(f32, f32)>) -> Option<TilePlan> {
    let nat = match intrinsic {
        Some((w, h)) => Natural { width: Some(w), height: Some(h), ratio: (w > 0.0 && h > 0.0).then_some(w / h) },
        None => Natural::default(),
    };
    plan_layer_natural(layer, geo, nat)
}

/// [`plan_layer`] for an image whose natural sizing may lack parts.
pub fn plan_layer_natural(layer: &BgLayer, geo: &BoxGeometry, nat: Natural) -> Option<TilePlan> {
    let area = geo.rect(layer.origin);
    let clip = geo.clip_rect(layer.clip);
    if clip.width() <= 0.0 || clip.height() <= 0.0 {
        return None;
    }
    let (aw, ah) = (area.width().max(0.0), area.height().max(0.0));
    let (mut tw, mut th) = tile_size_natural(layer.size, aw, ah, nat);
    let (rx, ry) = layer.repeat;
    // `round`: fit a whole number of tiles; an `auto` other axis keeps the aspect ratio.
    let auto_w = matches!(layer.size, BgSize::Axes(SizeAxis::Auto, _));
    let auto_h = matches!(layer.size, BgSize::Axes(_, SizeAxis::Auto));
    let (ow, oh) = (tw, th);
    if rx == RepeatAxis::Round && tw > 0.0 && aw > 0.0 {
        tw = aw / (aw / tw).round().max(1.0);
    }
    if ry == RepeatAxis::Round && th > 0.0 && ah > 0.0 {
        th = ah / (ah / th).round().max(1.0);
    }
    if rx == RepeatAxis::Round && ry != RepeatAxis::Round && auto_h && ow > 0.0 {
        th = oh * tw / ow;
    }
    if ry == RepeatAxis::Round && rx != RepeatAxis::Round && auto_w && oh > 0.0 {
        tw = ow * th / oh;
    }
    if !(tw > 0.0 && th > 0.0) || !tw.is_finite() || !th.is_finite() {
        return None;
    }
    // A single (unrepeated) tile thinner than half a pixel covers no pixel at all,
    // e.g. `contain` on an SVG whose ratio is 8 : 0.0000001.
    if (rx == RepeatAxis::NoRepeat && tw < 0.5) || (ry == RepeatAxis::NoRepeat && th < 0.5) {
        return None;
    }
    let ox = layer.position.x.resolve(aw, tw);
    let oy = layer.position.y.resolve(ah, th);
    let x = plan_axis(rx, area.x(), aw, clip.x(), clip.right(), tw, ox);
    let y = plan_axis(ry, area.y(), ah, clip.y(), clip.bottom(), th, oy);
    // A single tile that misses the clip paints nothing.
    if x.count == 1 && (x.start >= clip.right() || x.start + tw <= clip.x()) {
        return None;
    }
    if y.count == 1 && (y.start >= clip.bottom() || y.start + th <= clip.y()) {
        return None;
    }
    Some(TilePlan { tile_w: tw, tile_h: th, x, y })
}

fn push_clip(list: &mut DisplayList, geo: &BoxGeometry, area: BoxArea) {
    let rect = geo.clip_rect(area);
    let radius = geo.clip_radius(area);
    if radius.max_radius() > 0.5 {
        list.push(DisplayCommand::PushRoundedClip { rect, radius });
    } else {
        list.push(DisplayCommand::PushClip { rect });
    }
}

/// Emits one gradient layer.
pub fn paint_gradient_layer(
    list: &mut DisplayList,
    layer: &BgLayer,
    gradient: &nirvana_css::ast::Gradient,
    geo: &BoxGeometry,
) {
    let Some(plan) = plan_layer(layer, geo, None) else { return };
    push_clip(list, geo, layer.clip);
    let gapless = (plan.x.count == 1 || (plan.x.step - plan.tile_w).abs() < 0.01)
        && (plan.y.count == 1 || (plan.y.step - plan.tile_h).abs() < 0.01);
    if plan.tiles() > MAX_TILE_COMMANDS && gapless {
        let clip = geo.clip_rect(layer.clip);
        let x0 = plan.x.start;
        let y0 = plan.y.start;
        let x1 = if plan.x.count == 1 { x0 + plan.tile_w } else { clip.right() };
        let y1 = if plan.y.count == 1 { y0 + plan.tile_h } else { clip.bottom() };
        list.push(DisplayCommand::TiledGradient {
            rect: Rect::new(x0, y0, x1 - x0, y1 - y0),
            tile_w: plan.tile_w,
            tile_h: plan.tile_h,
            gradient: gradient.clone(),
        });
    } else {
        let mut emitted = 0usize;
        'rows: for j in 0..plan.y.count {
            let y = plan.y.start + j as f32 * plan.y.step;
            for i in 0..plan.x.count {
                let x = plan.x.start + i as f32 * plan.x.step;
                list.push(DisplayCommand::Gradient {
                    rect: Rect::new(x, y, plan.tile_w, plan.tile_h),
                    gradient: gradient.clone(),
                });
                emitted += 1;
                if emitted >= MAX_IMAGE_TILES {
                    break 'rows;
                }
            }
        }
    }
    list.push(DisplayCommand::PopClip);
}

/// Emits one image layer.
pub fn paint_image_layer(
    list: &mut DisplayList,
    layer: &BgLayer,
    image: std::sync::Arc<crate::image::DecodedImage>,
    geo: &BoxGeometry,
) {
    // The natural size, not the pixel size: an SVG icon is rasterized sharper than
    // its CSS size, and a huge photo smaller.
    let Some(plan) = plan_layer_natural(layer, geo, Natural::of(&image)) else { return };
    // An SVG is drawn again at the tile size, so it stays sharp.
    let image = crate::svg::vector_raster(&image, plan.tile_w, plan.tile_h);
    push_clip(list, geo, layer.clip);
    let gapless = (plan.x.count <= 1 || (plan.x.step - plan.tile_w).abs() < 1e-3)
        && (plan.y.count <= 1 || (plan.y.step - plan.tile_h).abs() < 1e-3);
    if plan.tiles() > MAX_IMAGE_TILES && gapless {
        paint_dense_tiles(list, &plan, &image);
    } else {
        let mut emitted = 0usize;
        'rows: for j in 0..plan.y.count {
            let y = plan.y.start + j as f32 * plan.y.step;
            for i in 0..plan.x.count {
                let x = plan.x.start + i as f32 * plan.x.step;
                list.push(DisplayCommand::DrawImage { rect: Rect::new(x, y, plan.tile_w, plan.tile_h), image: image.clone() });
                emitted += 1;
                if emitted >= MAX_IMAGE_TILES {
                    break 'rows;
                }
            }
        }
    }
    list.push(DisplayCommand::PopClip);
}

/// Most pixels a combined tile may hold (16 MB of RGBA).
const MAX_SUPER_TILE_PIXELS: u64 = 4 * 1024 * 1024;

/// Paints a gapless repeat with more tiles than [`MAX_IMAGE_TILES`]. Copies of the
/// image are combined into one larger tile, so the whole area takes at most
/// `MAX_IMAGE_TILES` draws. Tiles under a device pixel blend into the image's average
/// colour, which is what a filtered draw of them shows, so those become one fill.
fn paint_dense_tiles(list: &mut DisplayList, plan: &TilePlan, image: &std::sync::Arc<crate::image::DecodedImage>) {
    let area = Rect::new(
        plan.x.start,
        plan.y.start,
        plan.x.step * plan.x.count as f32,
        plan.y.step * plan.y.count as f32,
    );
    let side = (MAX_IMAGE_TILES as f64).sqrt().floor() as usize; // 64
    let kx = plan.x.count.div_ceil(side).max(1);
    let ky = plan.y.count.div_ceil(side).max(1);
    let super_px = u64::from(image.width) * kx as u64 * u64::from(image.height) * ky as u64;
    let tiny = plan.tile_w < 1.0 && plan.tile_h < 1.0;
    if tiny || super_px > MAX_SUPER_TILE_PIXELS {
        if let Some(color) = average_color(image) {
            list.push(DisplayCommand::SolidColor { rect: area, color });
        }
        return;
    }
    let big = super_tile(image, kx as u32, ky as u32);
    let (w, h) = (plan.tile_w * kx as f32, plan.tile_h * ky as f32);
    let (nx, ny) = (plan.x.count.div_ceil(kx), plan.y.count.div_ceil(ky));
    for j in 0..ny {
        for i in 0..nx {
            let rect = Rect::new(plan.x.start + i as f32 * w, plan.y.start + j as f32 * h, w, h);
            list.push(DisplayCommand::DrawImage { rect, image: big.clone() });
        }
    }
}

/// The image repeated `kx` by `ky` times at its natural size. Recently built ones are
/// kept, so repainting a page doesn't rebuild them every frame.
fn super_tile(
    image: &std::sync::Arc<crate::image::DecodedImage>,
    kx: u32,
    ky: u32,
) -> std::sync::Arc<crate::image::DecodedImage> {
    type Key = (usize, u32, u32);
    type ImageWeak = std::sync::Weak<crate::image::DecodedImage>;
    type ImageArc = std::sync::Arc<crate::image::DecodedImage>;
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<(Key, ImageWeak, ImageArc)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = (std::sync::Arc::as_ptr(image) as usize, kx, ky);
    let hit = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        // Drop entries whose source image is gone (its address may be reused).
        c.retain(|(_, src, _)| src.strong_count() > 0);
        c.iter().find(|(k, src, _)| *k == key && src.upgrade().is_some_and(|s| std::sync::Arc::ptr_eq(&s, image))).map(|(_, _, big)| big.clone())
    });
    if let Some(big) = hit {
        return big;
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let (bw, bh) = (w * kx as usize, h * ky as usize);
    let mut px = vec![0u8; bw * bh * 4];
    for y in 0..bh {
        let src_row = &image.rgba_pixels[(y % h) * w * 4..(y % h + 1) * w * 4];
        let dst_row = &mut px[y * bw * 4..(y + 1) * bw * 4];
        for chunk in dst_row.chunks_exact_mut(w * 4) {
            chunk.copy_from_slice(src_row);
        }
    }
    let big = std::sync::Arc::new(crate::image::DecodedImage::new(bw as u32, bh as u32, px));
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 8 {
            c.remove(0);
        }
        c.push((key, std::sync::Arc::downgrade(image), big.clone()));
    });
    big
}

/// The image's mean colour, alpha-weighted so transparent pixels don't darken it.
fn average_color(image: &crate::image::DecodedImage) -> Option<nirvana_core::color::Rgba> {
    let n = (image.width as u64) * (image.height as u64);
    if n == 0 {
        return None;
    }
    let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
    for p in image.rgba_pixels.as_chunks::<4>().0.iter() {
        let al = u64::from(p[3]);
        r += u64::from(p[0]) * al;
        g += u64::from(p[1]) * al;
        b += u64::from(p[2]) * al;
        a += al;
    }
    if a == 0 {
        return None;
    }
    let ch = |v: u64| ((v + a / 2) / a).min(255) as u8;
    Some(nirvana_core::color::Rgba::new(ch(r), ch(g), ch(b), ((a + n / 2) / n).min(255) as u8))
}

/// Paints `layers` (top layer first) bottom-up. `gradient_for` turns a layer's gradient
/// into the one to paint (currentcolor, opacity); `image_for` looks a URL up.
pub fn paint_layers(
    list: &mut DisplayList,
    layers: &[BgLayer],
    geo: &BoxGeometry,
    viewport: Option<Rect>,
    gradient_for: &dyn Fn(&nirvana_css::ast::Gradient) -> nirvana_css::ast::Gradient,
    image_for: &dyn Fn(&str) -> Option<std::sync::Arc<crate::image::DecodedImage>>,
) {
    for layer in layers.iter().rev() {
        if matches!(layer.image, BgImage::None) {
            continue;
        }
        if layer.attachment == Attachment::Fixed
            && let Some(vp) = viewport.filter(|v| v.width() > 0.0 && v.height() > 0.0)
        {
            // CSS Backgrounds 3 §3.3: the positioning area is the viewport, and the
            // image stays put while the page scrolls; it still shows only inside the
            // element's clip box.
            let clip = geo.clip_rect(layer.clip);
            if clip.width() <= 0.0 || clip.height() <= 0.0 {
                continue;
            }
            push_clip(list, geo, layer.clip);
            list.push(DisplayCommand::FixedBegin);
            let vgeo = BoxGeometry {
                border: vp,
                padding: vp,
                content: vp,
                radius: nirvana_core::Radii::ZERO,
                borders: [0.0; 4],
                paddings: [0.0; 4],
                canvas: None,
            };
            let fixed = BgLayer { origin: BoxArea::BorderBox, clip: BoxArea::BorderBox, ..layer.clone() };
            paint_one(list, &fixed, &vgeo, gradient_for, image_for);
            list.push(DisplayCommand::FixedEnd);
            list.push(DisplayCommand::PopClip);
        } else {
            paint_one(list, layer, geo, gradient_for, image_for);
        }
    }
}

fn paint_one(
    list: &mut DisplayList,
    layer: &BgLayer,
    geo: &BoxGeometry,
    gradient_for: &dyn Fn(&nirvana_css::ast::Gradient) -> nirvana_css::ast::Gradient,
    image_for: &dyn Fn(&str) -> Option<std::sync::Arc<crate::image::DecodedImage>>,
) {
    match &layer.image {
        BgImage::None => {}
        BgImage::Gradient(g) => paint_gradient_layer(list, layer, &gradient_for(g), geo),
        BgImage::Url(u) => {
            if let Some(img) = image_for(u) {
                paint_image_layer(list, layer, img, geo);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirvana_style::values::{BackgroundPosition, PosCoord};

    /// A billion px down a page f32 cannot step by a pixel: planning must still end.
    #[test]
    fn tiles_far_down_a_page_are_planned_without_looping_forever() {
        for (o0, c0) in [(1.0e9_f32, 1.0e9_f32 + 3.0), (1.0e9, 1.0e9 + 64.0), (3.0e9, 3.0e9 + 1.0)] {
            let started = std::time::Instant::now();
            let plan = plan_axis(RepeatAxis::Repeat, o0, 1.0, c0, c0 + 50.0, 0.25, 0.0);
            assert!(started.elapsed() < std::time::Duration::from_millis(100));
            assert!(plan.start.is_finite() && plan.count >= 1);
        }
    }

    fn geo(w: f32, h: f32, border: f32, pad: f32) -> BoxGeometry {
        let b = Rect::new(0.0, 0.0, w, h);
        let p = Rect::new(border, border, w - 2.0 * border, h - 2.0 * border);
        let c = Rect::new(border + pad, border + pad, w - 2.0 * (border + pad), h - 2.0 * (border + pad));
        BoxGeometry { border: b, padding: p, content: c, radius: nirvana_core::Radii::ZERO, borders: [border; 4], paddings: [pad; 4], canvas: None }
    }

    fn layer(size: BgSize, repeat: RepeatAxis) -> BgLayer {
        BgLayer {
            image: BgImage::None,
            size,
            position: BackgroundPosition::default(),
            repeat: (repeat, repeat),
            origin: BoxArea::PaddingBox,
            clip: BoxArea::BorderBox,
            attachment: nirvana_style::background::Attachment::Scroll,
        }
    }

    #[test]
    fn gradient_auto_fills_padding_box_and_repeats_into_border() {
        let g = geo(100.0, 50.0, 10.0, 0.0);
        let p = plan_layer(&layer(BgSize::default(), RepeatAxis::Repeat), &g, None).unwrap();
        assert_eq!((p.tile_w, p.tile_h), (80.0, 30.0));
        // Tiles start 70px left of the padding box so the border is covered too.
        assert_eq!(p.x, AxisPlan { start: -70.0, step: 80.0, count: 3 });
        assert_eq!(p.y, AxisPlan { start: -20.0, step: 30.0, count: 3 });
    }

    #[test]
    fn image_sizes() {
        assert_eq!(tile_size(BgSize::Cover, 200.0, 100.0, Some((50.0, 50.0))), (200.0, 200.0));
        assert_eq!(tile_size(BgSize::Contain, 200.0, 100.0, Some((50.0, 50.0))), (100.0, 100.0));
        let auto_h = BgSize::Axes(SizeAxis::Px(30.0), SizeAxis::Auto);
        assert_eq!(tile_size(auto_h, 200.0, 100.0, Some((60.0, 20.0))), (30.0, 10.0));
        let pct = BgSize::Axes(SizeAxis::Pct(50.0), SizeAxis::Pct(25.0));
        assert_eq!(tile_size(pct, 200.0, 100.0, None), (100.0, 25.0));
        assert_eq!(tile_size(BgSize::default(), 200.0, 100.0, Some((7.0, 9.0))), (7.0, 9.0));
    }

    #[test]
    fn space_puts_first_and_last_tiles_on_the_edges() {
        let g = geo(100.0, 100.0, 0.0, 0.0);
        let l = layer(BgSize::Axes(SizeAxis::Px(30.0), SizeAxis::Px(30.0)), RepeatAxis::Space);
        let p = plan_layer(&l, &g, None).unwrap();
        assert_eq!(p.x.start, 0.0);
        assert_eq!(p.x.count, 3);
        assert!((p.x.step - 35.0).abs() < 1e-4);
        assert!((p.x.start + 2.0 * p.x.step + 30.0 - 100.0).abs() < 1e-3);
    }

    #[test]
    fn space_with_room_for_one_tile_uses_position() {
        let g = geo(50.0, 50.0, 0.0, 0.0);
        let mut l = layer(BgSize::Axes(SizeAxis::Px(30.0), SizeAxis::Px(30.0)), RepeatAxis::Space);
        l.position = BackgroundPosition { x: PosCoord::CENTER, y: PosCoord::END };
        let p = plan_layer(&l, &g, None).unwrap();
        assert_eq!((p.x.start, p.x.count), (10.0, 1));
        assert_eq!((p.y.start, p.y.count), (20.0, 1));
    }

    #[test]
    fn round_fits_whole_tiles() {
        let g = geo(100.0, 100.0, 0.0, 0.0);
        let l = layer(BgSize::Axes(SizeAxis::Px(30.0), SizeAxis::Px(30.0)), RepeatAxis::Round);
        let p = plan_layer(&l, &g, None).unwrap();
        assert!((p.tile_w - 100.0 / 3.0).abs() < 1e-4);
        assert_eq!(p.x.count, 3);
    }

    #[test]
    fn no_repeat_outside_clip_paints_nothing() {
        let g = geo(100.0, 100.0, 0.0, 0.0);
        let mut l = layer(BgSize::Axes(SizeAxis::Px(10.0), SizeAxis::Px(10.0)), RepeatAxis::NoRepeat);
        l.position = BackgroundPosition { x: PosCoord::linear(0.0, 150.0), y: PosCoord::ZERO };
        assert!(plan_layer(&l, &g, None).is_none());
    }

    #[test]
    fn zero_size_paints_nothing() {
        let g = geo(100.0, 100.0, 0.0, 0.0);
        let l = layer(BgSize::Axes(SizeAxis::Px(0.0), SizeAxis::Px(10.0)), RepeatAxis::Repeat);
        assert!(plan_layer(&l, &g, None).is_none());
    }

    #[test]
    fn padding_and_content_radii_shrink() {
        let mut g = geo(100.0, 100.0, 4.0, 6.0);
        g.radius = nirvana_core::Radii::uniform(20.0);
        assert_eq!(g.radius(BoxArea::BorderBox).uniform_value(), Some(20.0));
        assert_eq!(g.radius(BoxArea::PaddingBox).uniform_value(), Some(16.0));
        assert_eq!(g.radius(BoxArea::ContentBox).uniform_value(), Some(10.0));
    }

    fn draws(list: &DisplayList) -> (usize, usize, Option<(u32, u32)>) {
        let mut images = 0;
        let mut fills = 0;
        let mut dims = None;
        for c in list.commands.iter() {
            match c {
                DisplayCommand::DrawImage { image, .. } => {
                    images += 1;
                    dims = Some((image.width, image.height));
                }
                DisplayCommand::SolidColor { .. } => fills += 1,
                _ => {}
            }
        }
        (images, fills, dims)
    }

    #[test]
    fn many_small_tiles_are_combined_into_bigger_ones() {
        let g = geo(400.0, 400.0, 0.0, 0.0);
        let img = std::sync::Arc::new(crate::image::DecodedImage::new(2, 2, vec![255; 16]));
        let l = layer(BgSize::Axes(SizeAxis::Px(2.0), SizeAxis::Px(2.0)), RepeatAxis::Repeat);
        let mut list = DisplayList::new();
        paint_image_layer(&mut list, &l, img, &g);
        let (images, fills, dims) = draws(&list);
        // 200 x 200 tiles become 4 x 4 copies per draw: 50 x 50 draws of an 8 x 8 image.
        assert_eq!((images, fills), (2500, 0));
        assert_eq!(dims, Some((8, 8)));
    }

    #[test]
    fn sub_pixel_tiles_fill_with_the_average_colour() {
        let g = geo(100.0, 100.0, 0.0, 0.0);
        // Half opaque red, half transparent: averages to red at half alpha.
        let px = vec![255, 0, 0, 255, 0, 0, 255, 0];
        let img = std::sync::Arc::new(crate::image::DecodedImage::new(2, 1, px));
        let l = layer(BgSize::Axes(SizeAxis::Px(0.2), SizeAxis::Px(0.2)), RepeatAxis::Repeat);
        let mut list = DisplayList::new();
        paint_image_layer(&mut list, &l, img, &g);
        let fill = list.commands.iter().find_map(|c| match c {
            DisplayCommand::SolidColor { color, rect } => Some((*color, *rect)),
            _ => None,
        });
        let (color, rect) = fill.expect("one fill");
        assert_eq!((color.r, color.g, color.b, color.a), (255, 0, 0, 128));
        assert!(rect.width() >= 100.0 && rect.height() >= 100.0);
        assert_eq!(draws(&list).0, 0);
    }
}
