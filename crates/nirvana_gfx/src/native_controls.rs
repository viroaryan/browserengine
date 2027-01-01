//! Native look of checkboxes, radio buttons, range sliders, colour wells, `<progress>`
//! and `<meter>` (HTML §15.5 "widgets"). Before, the display list had nothing for them:
//! a checkbox was an empty white square whether checked or not, a slider was an empty
//! text box, and a progress bar showed its fallback text. Each control is now drawn by
//! [`NativeControlPainter`] into a small bitmap at three times CSS resolution and placed
//! over the control's border box. `appearance: none` leaves the drawing to the page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use nirvana_core::geometry::Rect;
use nirvana_dom::{DomTree, NodeId};
use nirvana_style::values::ComputedValues as ComputedStyle;

use crate::display_list::{DisplayCommand, DisplayList};
use crate::image::DecodedImage;
use crate::paint_controls_svg::{
    AccentColor, CheckboxValue, ControlKind, ControlState, ControlTheme, MeterRegion, MeterSpec, NativeControlPainter, PaintSurface,
    ProgressSpec, Radii2D, RangeSpec, Rect2D, Rgba8,
};

/// Bitmap pixels per CSS pixel.
const SCALE: f32 = 3.0;
/// Largest control bitmap side, in pixels (a 1200px-wide progress bar stays cheap).
const MAX_SIDE: f32 = 4096.0;
/// Bitmaps kept between frames; the cache is emptied when it grows past this.
const CACHE_LIMIT: usize = 256;

thread_local! {
    static CACHE: RefCell<HashMap<String, Arc<DecodedImage>>> = RefCell::new(HashMap::new());
}

/// What to draw for one native control.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeWidget {
    Control(ControlKind),
    /// `<input type=color>`: a well filled with the value's colour.
    ColorWell(Rgba8),
}

fn num_attr(dom: &DomTree, id: NodeId, name: &str) -> Option<f32> {
    dom.get_attribute(id, name)
        .and_then(|v| nirvana_html::forms_custom_elements::parse_html_float(v.trim()))
        .map(|v| v as f32)
}

fn disabled(dom: &DomTree, id: NodeId) -> bool {
    if dom.get_attribute(id, "disabled").is_some() {
        return true;
    }
    let mut up = dom.parent(id);
    while let Some(a) = up {
        if dom.tag_name(a).is_some_and(|t| t.eq_ignore_ascii_case("fieldset")) && dom.get_attribute(a, "disabled").is_some() {
            return true;
        }
        up = dom.parent(a);
    }
    false
}

/// The widget an element draws natively, or None (other elements, `appearance: none`).
pub fn native_widget(dom: &DomTree, id: NodeId, style: &ComputedStyle) -> Option<NativeWidget> {
    if style.appearance_none {
        return None;
    }
    let tag = dom.tag_name(id)?.to_ascii_lowercase();
    match tag.as_str() {
        "input" => {
            let ty = dom.get_attribute(id, "type").unwrap_or("").trim().to_ascii_lowercase();
            match ty.as_str() {
                "checkbox" => Some(NativeWidget::Control(ControlKind::Checkbox(
                    if dom.get_attribute(id, "indeterminate").is_some() {
                        CheckboxValue::Indeterminate
                    } else if dom.checkedness(id) {
                        CheckboxValue::Checked
                    } else {
                        CheckboxValue::Unchecked
                    },
                ))),
                "radio" => Some(NativeWidget::Control(ControlKind::Radio { checked: dom.checkedness(id) })),
                "range" => {
                    let raw = dom.control_value(id).unwrap_or_default();
                    let v = nirvana_html::sanitized_input_value(dom, id, &raw);
                    let min = num_attr(dom, id, "min").unwrap_or(0.0);
                    let max = num_attr(dom, id, "max").filter(|m| *m >= min).unwrap_or(min.max(100.0));
                    let value = v.parse::<f32>().unwrap_or(min + (max - min) / 2.0);
                    Some(NativeWidget::Control(ControlKind::Range(RangeSpec::new(min, max, value))))
                }
                "color" => {
                    let raw = dom.control_value(id).unwrap_or_default();
                    let v = nirvana_html::sanitized_input_value(dom, id, &raw);
                    let hex = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).unwrap_or(0);
                    Some(NativeWidget::ColorWell(Rgba8::new(hex(1), hex(3), hex(5), 255)))
                }
                _ => None,
            }
        }
        "progress" => {
            let max = num_attr(dom, id, "max").filter(|m| *m > 0.0).unwrap_or(1.0);
            let spec = match num_attr(dom, id, "value") {
                Some(v) => ProgressSpec::determinate(v.clamp(0.0, max), max),
                None => ProgressSpec { value: None, max, indeterminate_phase: 0.0 },
            };
            Some(NativeWidget::Control(ControlKind::Progress(spec)))
        }
        "meter" => {
            let min = num_attr(dom, id, "min").unwrap_or(0.0);
            let max = num_attr(dom, id, "max").filter(|m| *m >= min).unwrap_or(min.max(1.0));
            let value = num_attr(dom, id, "value").unwrap_or(0.0).clamp(min, max);
            let low = num_attr(dom, id, "low").map(|v| v.clamp(min, max));
            let high = num_attr(dom, id, "high").map(|v| v.clamp(low.unwrap_or(min), max));
            let optimum = num_attr(dom, id, "optimum").map(|v| v.clamp(min, max));
            let mut spec = MeterSpec::new(value, min, max);
            spec.low = low;
            spec.high = high;
            spec.optimum = optimum;
            Some(NativeWidget::Control(ControlKind::Meter(spec)))
        }
        _ => None,
    }
}

/// Draws a `<select>`'s drop-down arrow at the end of its border box `rect` in `color`.
pub fn paint_select_arrow(list: &mut DisplayList, rect: Rect, color: nirvana_core::color::Rgba, rtl: bool) {
    let space = nirvana_layout::tree_builder::SELECT_ARROW_SPACE;
    let side = space.min(rect.height());
    if side < 4.0 || rect.width() < space {
        return;
    }
    let x = if rtl { rect.origin.x } else { rect.origin.x + rect.width() - space };
    let at = Rect::new(x, rect.origin.y + (rect.height() - side) / 2.0, space, side);
    let fg = to_rgba8(color);
    let key = format!("arrow|{fg:?}|{}x{}", (space * SCALE) as u32, (side * SCALE) as u32);
    let cached = CACHE.with(|c| c.borrow().get(&key).cloned());
    let image = cached.unwrap_or_else(|| {
        let (pw, ph) = ((space * SCALE).ceil() as u32, (side * SCALE).ceil() as u32);
        let mut surface = PaintSurface::new(pw, ph);
        let (cx, cy) = (pw as f32 / 2.0, ph as f32 / 2.0);
        let half = 3.5 * SCALE;
        let pts = [
            crate::paint_controls_svg::Point2D::new(cx - half, cy - half * 0.5),
            crate::paint_controls_svg::Point2D::new(cx, cy + half * 0.5),
            crate::paint_controls_svg::Point2D::new(cx + half, cy - half * 0.5),
        ];
        surface.stroke_polyline_round_aa(&pts, 1.5 * SCALE, fg);
        let img = Arc::new(DecodedImage::new(pw, ph, surface.pixels));
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= CACHE_LIMIT {
                c.clear();
            }
            c.insert(key, img.clone());
        });
        img
    });
    list.push(DisplayCommand::DrawImage { rect: at, image });
}

fn to_rgba8(c: nirvana_core::color::Rgba) -> Rgba8 {
    Rgba8::new(c.r, c.g, c.b, c.a)
}

/// Draws `widget` over `rect` (the control's border box, CSS px). Returns false when the
/// box is too small to draw.
pub fn paint_native(list: &mut DisplayList, dom: &DomTree, id: NodeId, style: &ComputedStyle, widget: &NativeWidget, rect: Rect) -> bool {
    let (w, h) = (rect.width(), rect.height());
    if w < 1.0 || h < 1.0 {
        return false;
    }
    let pw = (w * SCALE).ceil().min(MAX_SIDE) as u32;
    let ph = (h * SCALE).ceil().min(MAX_SIDE) as u32;
    let state = ControlState { disabled: disabled(dom, id), device_pixel_ratio: SCALE, ..ControlState::default() };
    let accent = style.accent_color.map(|c| AccentColor::Custom(to_rgba8(c))).unwrap_or(AccentColor::Auto);
    let key = format!("{widget:?}|{accent:?}|{}|{pw}x{ph}", state.disabled);
    let cached = CACHE.with(|c| c.borrow().get(&key).cloned());
    let image = match cached {
        Some(img) => img,
        None => {
            let painter = NativeControlPainter::new(ControlTheme::Light, accent);
            let mut surface = PaintSurface::new(pw, ph);
            let area = Rect2D::new(0.0, 0.0, pw as f32, ph as f32);
            match widget {
                NativeWidget::Control(kind) => {
                    painter.paint_control(&mut surface, area, kind, &state);
                }
                NativeWidget::ColorWell(color) => {
                    // A swatch inset in the control, with a thin edge so white shows.
                    let pad = 4.0 * SCALE;
                    let well = area.inset(pad, pad);
                    let r = Radii2D::uniform(2.0 * SCALE);
                    let mut fill = *color;
                    if state.disabled {
                        fill.a = 110;
                    }
                    surface.fill_rounded_rect_aa(well, r, fill);
                    surface.stroke_rounded_rect_aa(well, r, SCALE, Rgba8::new(0, 0, 0, 70));
                }
            }
            let img = Arc::new(DecodedImage::new(pw, ph, surface.pixels));
            CACHE.with(|c| {
                let mut c = c.borrow_mut();
                if c.len() >= CACHE_LIMIT {
                    c.clear();
                }
                c.insert(key, img.clone());
            });
            img
        }
    };
    list.push(DisplayCommand::DrawImage { rect, image });
    true
}

/// The value fill a `<progress>` or `<meter>` keeps when it draws its primitive look
/// (`appearance: none`, or a background or border its author set): a bar across the start
/// of its content box, as the controls' inner parts draw in browsers. None for other
/// elements and for an indeterminate progress bar.
pub fn primitive_value_bar(dom: &DomTree, id: NodeId, style: &ComputedStyle, content: Rect) -> Option<(Rect, nirvana_core::color::Rgba)> {
    use nirvana_core::color::Rgba;
    let tag = dom.tag_name(id)?.to_ascii_lowercase();
    let mut plain = style.clone();
    plain.appearance_none = false;
    let (fraction, color) = match native_widget(dom, id, &plain)? {
        NativeWidget::Control(ControlKind::Progress(spec)) if tag == "progress" => {
            (spec.value? / spec.max, style.accent_color.unwrap_or(Rgba::new(0, 117, 255, 255)))
        }
        NativeWidget::Control(ControlKind::Meter(spec)) if tag == "meter" => {
            let color = match spec.region() {
                MeterRegion::Optimum => Rgba::new(16, 124, 16, 255),
                MeterRegion::Suboptimum => Rgba::new(255, 185, 0, 255),
                MeterRegion::EvenLessGood => Rgba::new(196, 43, 28, 255),
            };
            (spec.fraction(), color)
        }
        _ => return None,
    };
    let w = content.width() * fraction.clamp(0.0, 1.0);
    let rtl = style.direction == nirvana_style::values::Direction::Rtl;
    let x = if rtl { content.x() + content.width() - w } else { content.x() };
    (w > 0.0 && content.height() > 0.0).then(|| (Rect::new(x, content.y(), w, content.height()), color))
}
