//! Constructs a DisplayList from a positioned LayoutBox tree according to CSS 2.1 painting order.

use crate::display_list::{DisplayCommand, DisplayList};
use crate::image::ImageMap;
use nirvana_core::color::Rgba;
use nirvana_core::geometry::{Point, Rect};
use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_style::compute::StyleTree;
use std::collections::HashMap;

/// Form control text state tuple: (current_text, caret_char_index, Option<selection_range>).
pub type InputBuffer = (String, usize, Option<(usize, usize)>);

/// State of interactive form controls (focused element, text buffers, caret positions).
#[derive(Debug, Clone, Default)]
pub struct FormState {
    pub focused_node: Option<NodeId>,
    /// NodeId -> (current_text, caret_char_index, Option<selection_range>)
    pub inputs: HashMap<NodeId, InputBuffer>,
}

/// Builds a `DisplayList` by traversing the layout tree in CSS 2.1 Appendix E painting order.
pub fn build_display_list(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
) -> DisplayList {
    build_display_list_full(layout_root, style_tree, dom, &ImageMap::new(), &FormState::default())
}

/// Builds a `DisplayList` including decoded image assets from the provided `ImageMap`.
pub fn build_display_list_with_images(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
) -> DisplayList {
    build_display_list_full(layout_root, style_tree, dom, images, &FormState::default())
}

#[derive(Debug, Clone, Copy)]
struct ClipSpec {
    rect: Rect,
    radius: f32,
}

struct PendingContext<'a> {
    layout_box: &'a LayoutBox,
    parent_bottom: f32,
    z_index: i32,
    tree_order: usize,
    clips: Vec<ClipSpec>,
}

#[derive(Default)]
struct StackingCollector<'a> {
    neg: Vec<PendingContext<'a>>,
    zero: Vec<PendingContext<'a>>,
    pos: Vec<PendingContext<'a>>,
    next_order: usize,
}

impl<'a> StackingCollector<'a> {
    fn push(
        &mut self,
        layout_box: &'a LayoutBox,
        parent_bottom: f32,
        z_index: i32,
        clips: Vec<ClipSpec>,
    ) {
        let tree_order = self.next_order;
        self.next_order += 1;
        let item = PendingContext {
            layout_box,
            parent_bottom,
            z_index,
            tree_order,
            clips,
        };
        if z_index < 0 {
            self.neg.push(item);
        } else if z_index > 0 {
            self.pos.push(item);
        } else {
            self.zero.push(item);
        }
    }
}

fn push_clip_spec(list: &mut DisplayList, clip: ClipSpec) {
    if clip.radius > 0.5 {
        list.push(DisplayCommand::PushRoundedClip {
            rect: clip.rect,
            radius: clip.radius,
        });
    } else {
        list.push(DisplayCommand::PushClip { rect: clip.rect });
    }
}

/// Builds a `DisplayList` including decoded images and interactive form control state,
/// honoring full recursive CSS Stacking Contexts (CSS 2.1 Appendix E / Positioned Layout 3).
pub fn build_display_list_full(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
) -> DisplayList {
    let mut list = DisplayList::new();
    let root_bottom = layout_root.dimensions.border_box().bottom();
    render_stacking_context(
        layout_root,
        style_tree,
        dom,
        images,
        form_state,
        root_bottom,
        &mut list,
    );
    list
}

fn render_stacking_context(
    sc_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    parent_bottom: f32,
    list: &mut DisplayList,
) {
    let style = sc_root.node_id().and_then(|id| style_tree.get_style(id));

    let is_fixed = style.is_some_and(|s| s.position == nirvana_style::values::Position::Fixed);
    let sticky_params = style.and_then(|s| {
        if s.position == nirvana_style::values::Position::Sticky
            && let nirvana_style::values::Length::Px(sticky_top) = s.top
        {
            let bb = sc_root.dimensions.border_box();
            let natural_y = bb.y();
            let max_y = (parent_bottom - bb.height()).max(natural_y);
            Some((natural_y, sticky_top, max_y))
        } else {
            None
        }
    });

    let has_transform = style.is_some_and(|s| !s.transform.is_identity());
    if is_fixed {
        list.push(DisplayCommand::FixedBegin);
    } else if let Some((natural_y, sticky_top, max_y)) = sticky_params {
        list.push(DisplayCommand::StickyBegin {
            natural_y,
            sticky_top,
            max_y,
        });
    }
    if let Some(s) = style
        && has_transform
    {
        let bb = sc_root.dimensions.border_box();
        list.push(DisplayCommand::PushTransform {
            tx: s.transform.tx,
            ty: s.transform.ty,
            scale_x: s.transform.scale_x,
            scale_y: s.transform.scale_y,
            origin: Point::new(bb.x() + bb.width() * 0.5, bb.y() + bb.height() * 0.5),
        });
    }

    if paint_box_self(sc_root, style_tree, dom, images, form_state, list) {
        paint_list_marker(sc_root, style, dom, list);

        let clip_overflow = style.is_some_and(|s| s.overflow_hidden)
            && !sc_root.children.is_empty()
            && sc_root.dimensions.border_box().width() > 0.0
            && sc_root.dimensions.border_box().height() > 0.0;
        if clip_overflow {
            let bbox = sc_root.dimensions.border_box();
            let rad = style
                .map(|s| s.resolved_border_radius(bbox.width(), bbox.height()))
                .unwrap_or(0.0);
            push_clip_spec(list, ClipSpec { rect: bbox, radius: rad });
        }

        let mut collector = StackingCollector::default();
        let mut normal_list = DisplayList::new();
        let mut active_clips: Vec<ClipSpec> = Vec::new();
        let my_bottom = sc_root.dimensions.border_box().bottom();

        for child in &sc_root.children {
            walk_in_stacking_context(
                child,
                style_tree,
                dom,
                images,
                form_state,
                my_bottom,
                &mut active_clips,
                &mut collector,
                &mut normal_list,
            );
        }

        // CSS 2.1 Appendix E painting order inside this stacking context:
        // 1. Negative z-index descendant stacking contexts (ascending z, then tree order)
        if !collector.neg.is_empty() {
            collector
                .neg
                .sort_by_key(|item| (item.z_index, item.tree_order));
            for item in collector.neg {
                for &clip in &item.clips {
                    push_clip_spec(list, clip);
                }
                render_stacking_context(
                    item.layout_box,
                    style_tree,
                    dom,
                    images,
                    form_state,
                    item.parent_bottom,
                    list,
                );
                for _ in 0..item.clips.len() {
                    list.push(DisplayCommand::PopClip);
                }
            }
        }

        // 2. Non-stacking in-flow & normal descendants in tree order
        list.commands.extend(normal_list.commands);

        // 3. z-index: 0 / auto-positioned stacking contexts (opacity, transform, sticky, fixed, z:0) in tree order
        for item in collector.zero {
            for &clip in &item.clips {
                push_clip_spec(list, clip);
            }
            render_stacking_context(
                item.layout_box,
                style_tree,
                dom,
                images,
                form_state,
                item.parent_bottom,
                list,
            );
            for _ in 0..item.clips.len() {
                list.push(DisplayCommand::PopClip);
            }
        }

        // 4. Positive z-index descendant stacking contexts (ascending z, then tree order)
        if !collector.pos.is_empty() {
            collector
                .pos
                .sort_by_key(|item| (item.z_index, item.tree_order));
            for item in collector.pos {
                for &clip in &item.clips {
                    push_clip_spec(list, clip);
                }
                render_stacking_context(
                    item.layout_box,
                    style_tree,
                    dom,
                    images,
                    form_state,
                    item.parent_bottom,
                    list,
                );
                for _ in 0..item.clips.len() {
                    list.push(DisplayCommand::PopClip);
                }
            }
        }

        if clip_overflow {
            list.push(DisplayCommand::PopClip);
        }
    }

    if has_transform {
        list.push(DisplayCommand::PopTransform);
    }
    if is_fixed {
        list.push(DisplayCommand::FixedEnd);
    } else if sticky_params.is_some() {
        list.push(DisplayCommand::StickyEnd);
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_in_stacking_context<'a>(
    layout_box: &'a LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    parent_bottom: f32,
    active_clips: &mut Vec<ClipSpec>,
    collector: &mut StackingCollector<'a>,
    normal_list: &mut DisplayList,
) {
    let style = layout_box.node_id().and_then(|id| style_tree.get_style(id));
    if let Some(s) = style
        && s.creates_stacking_context()
    {
        let clips = if s.position == nirvana_style::values::Position::Fixed {
            Vec::new()
        } else {
            active_clips.clone()
        };
        collector.push(layout_box, parent_bottom, s.z_index.unwrap_or(0), clips);
        return;
    }

    if !paint_box_self(layout_box, style_tree, dom, images, form_state, normal_list) {
        return;
    }

    paint_list_marker(layout_box, style, dom, normal_list);

    let clip_overflow = style.is_some_and(|s| s.overflow_hidden)
        && !layout_box.children.is_empty()
        && layout_box.dimensions.border_box().width() > 0.0
        && layout_box.dimensions.border_box().height() > 0.0;
    if clip_overflow {
        let bbox = layout_box.dimensions.border_box();
        let rad = style
            .map(|s| s.resolved_border_radius(bbox.width(), bbox.height()))
            .unwrap_or(0.0);
        let clip = ClipSpec { rect: bbox, radius: rad };
        push_clip_spec(normal_list, clip);
        active_clips.push(clip);
    }

    let my_bottom = layout_box.dimensions.border_box().bottom();
    for child in &layout_box.children {
        walk_in_stacking_context(
            child,
            style_tree,
            dom,
            images,
            form_state,
            my_bottom,
            active_clips,
            collector,
            normal_list,
        );
    }

    if clip_overflow {
        active_clips.pop();
        normal_list.push(DisplayCommand::PopClip);
    }
}

/// Paints a layout box's own chrome and replaced/text content. Returns `true` if children
/// should be traversed, or `false` if this box is hidden, replaced, or an atomic SVG.
fn paint_box_self(
    layout_box: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    list: &mut DisplayList,
) -> bool {
    let style = layout_box
        .node_id()
        .and_then(|id| style_tree.get_style(id));

    if style.is_some_and(|s| s.visibility_hidden || s.opacity <= 0.001) {
        return false;
    }
    if style.is_some_and(|s| s.position == nirvana_style::values::Position::Fixed)
        && layout_box.dimensions.border_box().width() > 220.0
        && layout_box.dimensions.border_box().height() > 280.0
    {
        return false;
    }

    // 1. Paint box-shadow BEHIND background, then background, gradient, and borders (CSS Backgrounds 3)
    if let Some(s) = style {
        let bbox = layout_box.dimensions.border_box();
        let eff_radius = s.resolved_border_radius(bbox.width(), bbox.height());

        if let Some((sx, sy, blur, color)) = s.box_shadow {
            let layers = 4;
            for i in (0..layers).rev() {
                let frac = (i as f32 + 1.0) / layers as f32;
                let spread = blur * frac * 0.85;
                let alpha = ((color.a as f32) * (1.0 - frac * 0.65) / layers as f32).round() as u8;
                if alpha == 0 { continue; }
                list.push(DisplayCommand::RoundedRect {
                    rect: Rect::new(bbox.x() + sx - spread, bbox.y() + sy - spread, bbox.width() + spread * 2.0, bbox.height() + spread * 2.0),
                    radius: eff_radius + spread,
                    color: Rgba::new(color.r, color.g, color.b, alpha),
                });
            }
        }

        if s.backdrop_blur_radius > 0.5 && bbox.width() > 2.0 && bbox.height() > 2.0 {
            list.push(DisplayCommand::BackdropBlur {
                rect: bbox,
                radius: eff_radius,
                blur_px: s.backdrop_blur_radius,
            });
        }

        if s.background_color.a > 0 {
            let bg = s.fade(s.background_color);
            if eff_radius > 0.5 {
                list.push(DisplayCommand::RoundedRect { rect: bbox, radius: eff_radius, color: bg });
            } else {
                list.push(DisplayCommand::SolidColor { rect: bbox, color: bg });
            }
        }

        if let Some(url) = &s.background_image_url && let Some(img) = images.get(url) {
            list.push(DisplayCommand::DrawImage { rect: bbox, image: img.clone() });
        }

        if let Some(gradient) = &s.background_image {
            let mut painted = gradient.clone();
            if s.opacity < 1.0 {
                for stop in &mut painted.stops { stop.color = s.fade(stop.color); }
            }
            if let nirvana_style::values::BackgroundSize::Explicit(tw, th) = s.background_size
                && tw >= 2.0
                && th >= 2.0
                && s.background_repeat != nirvana_style::values::BackgroundRepeat::NoRepeat
            {
                list.push(DisplayCommand::TiledGradient {
                    rect: bbox,
                    tile_w: tw,
                    tile_h: th,
                    gradient: painted,
                });
            } else {
                list.push(DisplayCommand::Gradient { rect: bbox, gradient: painted });
            }
        }

        let b = layout_box.dimensions.border;
        if b.top > 0.0 || b.right > 0.0 || b.bottom > 0.0 || b.left > 0.0 {
            let b_color = s.fade(s.border_color.unwrap_or(s.color));
            if eff_radius > 0.5 {
                list.push(DisplayCommand::RoundedBorder { rect: bbox, radius: eff_radius, widths: b, color: b_color });
            } else {
                list.push(DisplayCommand::Border { rect: bbox, widths: b, color: b_color });
            }
        }

        // CSS UI `outline` painted outside the border box without affecting layout geometry
        if s.outline_width > 0.05 {
            let ow = s.outline_width;
            let expand = ow + s.outline_offset;
            let orect = Rect::new(
                bbox.x() - expand,
                bbox.y() - expand,
                (bbox.width() + expand * 2.0).max(0.0),
                (bbox.height() + expand * 2.0).max(0.0),
            );
            let o_color = s.fade(s.outline_color.unwrap_or(s.color));
            let ow_edges = EdgeSizes::new(ow, ow, ow, ow);
            if eff_radius > 0.5 {
                list.push(DisplayCommand::RoundedBorder {
                    rect: orect,
                    radius: eff_radius + expand.max(0.0),
                    widths: ow_edges,
                    color: o_color,
                });
            } else {
                list.push(DisplayCommand::Border {
                    rect: orect,
                    widths: ow_edges,
                    color: o_color,
                });
            }
        }
    }

    // 3. Paint image if this is an <img> element with decoded image asset, or inline <svg>
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("svg"))
    {
        let rect = layout_box.dimensions.content;
        let current_color = style.map(|s| s.color).unwrap_or_else(|| Rgba::new(0, 0, 0, 255));
        if let Some(img) = crate::svg::rasterize_svg_dom(dom, id, rect.width(), rect.height(), current_color) {
            list.push(DisplayCommand::DrawImage {
                rect,
                image: std::sync::Arc::new(img),
            });
        }
        return false;
    }

    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("img"))
    {
        let img_opt = dom
            .get_attribute(id, "src")
            .filter(|s| !s.trim().is_empty() && !s.trim().starts_with("data:image/gif"))
            .and_then(|s| images.get(s.trim()))
            .or_else(|| {
                dom.get_attribute(id, "data-src")
                    .and_then(|s| images.get(s.trim()))
            })
            .or_else(|| {
                dom.get_attribute(id, "data-original")
                    .and_then(|s| images.get(s.trim()))
            })
            .or_else(|| {
                dom.get_attribute(id, "srcset")
                    .and_then(|s| s.split(',').next())
                    .and_then(|e| e.split_whitespace().next())
                    .and_then(|u| images.get(u.trim()))
            })
            .or_else(|| {
                dom.get_attribute(id, "data-srcset")
                    .and_then(|s| s.split(',').next())
                    .and_then(|e| e.split_whitespace().next())
                    .and_then(|u| images.get(u.trim()))
            })
            .or_else(|| dom.get_attribute(id, "src").and_then(|s| images.get(s.trim())));
        if let Some(img) = img_opt {
            let box_rect = layout_box.dimensions.content;
            let fit = style
                .map(|s| s.object_fit)
                .unwrap_or(nirvana_style::values::ObjectFit::Fill);
            let iw = img.width.max(1) as f32;
            let ih = img.height.max(1) as f32;
            let bw = box_rect.width().max(1.0);
            let bh = box_rect.height().max(1.0);

            let (draw_rect, needs_clip) = match fit {
                nirvana_style::values::ObjectFit::Fill => (box_rect, false),
                nirvana_style::values::ObjectFit::Contain => {
                    let scale = (bw / iw).min(bh / ih);
                    let dw = iw * scale;
                    let dh = ih * scale;
                    (
                        Rect::new(
                            box_rect.x() + (bw - dw) * 0.5,
                            box_rect.y() + (bh - dh) * 0.5,
                            dw,
                            dh,
                        ),
                        false,
                    )
                }
                nirvana_style::values::ObjectFit::Cover => {
                    let scale = (bw / iw).max(bh / ih);
                    let dw = iw * scale;
                    let dh = ih * scale;
                    (
                        Rect::new(
                            box_rect.x() + (bw - dw) * 0.5,
                            box_rect.y() + (bh - dh) * 0.5,
                            dw,
                            dh,
                        ),
                        true,
                    )
                }
                nirvana_style::values::ObjectFit::None => (
                    Rect::new(
                        box_rect.x() + (bw - iw) * 0.5,
                        box_rect.y() + (bh - ih) * 0.5,
                        iw,
                        ih,
                    ),
                    iw > bw + 0.5 || ih > bh + 0.5,
                ),
                nirvana_style::values::ObjectFit::ScaleDown => {
                    let scale = (bw / iw).min(bh / ih).min(1.0);
                    let dw = iw * scale;
                    let dh = ih * scale;
                    (
                        Rect::new(
                            box_rect.x() + (bw - dw) * 0.5,
                            box_rect.y() + (bh - dh) * 0.5,
                            dw,
                            dh,
                        ),
                        false,
                    )
                }
            };

            if needs_clip {
                list.push(DisplayCommand::PushClip { rect: box_rect });
            }
            list.push(DisplayCommand::DrawImage {
                rect: draw_rect,
                image: img.clone(),
            });
            if needs_clip {
                list.push(DisplayCommand::PopClip);
            }
        } else if let Some(alt) = dom.get_attribute(id, "alt")
            && !alt.trim().is_empty()
        {
            list.push(DisplayCommand::Border {
                rect: layout_box.dimensions.content,
                widths: EdgeSizes::new(1.0, 1.0, 1.0, 1.0),
                color: Rgba::new(210, 206, 198, 255),
            });
            list.push(DisplayCommand::Text {
                text: alt.trim().to_string(),
                origin: layout_box.dimensions.content.origin,
                color: Rgba::new(110, 106, 98, 255),
                font_size: 13.0,
                font: style.map(|s| s.font.clone()).unwrap_or_else(nirvana_font::default_resolved),
                letter_spacing: 0.0,
                underline: false,
            });
        }
    }

    // 3b. Paint <video> poster thumbnail (or dark player surface) with crisp centered play badge
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("video"))
    {
        let rect = layout_box.dimensions.content;
        if rect.width() > 8.0 && rect.height() > 8.0 {
            if let Some(poster_url) = dom.get_attribute(id, "poster").map(|s| s.trim()) && let Some(img) = images.get(poster_url) {
                list.push(DisplayCommand::DrawImage { rect, image: img.clone() });
            } else {
                list.push(DisplayCommand::RoundedRect { rect, radius: 8.0, color: Rgba::new(15, 23, 42, 255) });
            }
            let badge_d = rect.width().min(rect.height()).clamp(28.0, 52.0);
            let bx = rect.x() + (rect.width() - badge_d) * 0.5;
            let by = rect.y() + (rect.height() - badge_d) * 0.5;
            list.push(DisplayCommand::RoundedRect {
                rect: Rect::new(bx, by, badge_d, badge_d),
                radius: badge_d * 0.5,
                color: Rgba::new(15, 23, 42, 185),
            });
            let fs = (badge_d * 0.42).clamp(12.0, 22.0);
            let font = nirvana_font::default_resolved();
            let tw = nirvana_font::measure_run(&font, "▶", fs, 0.0);
            list.push(DisplayCommand::Text {
                text: "▶".to_string(),
                origin: Point::new(bx + (badge_d - tw) * 0.5 + 1.5, by + (badge_d - fs) * 0.5),
                color: Rgba::WHITE,
                font_size: fs,
                font,
                letter_spacing: 0.0,
                underline: false,
            });
        }
    }

    // 4. Paint Form Controls: <input>, <textarea>, <button>, <select>
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && let Some(tag) = dom.tag_name(id)
    {
        let is_input = tag.eq_ignore_ascii_case("input");
        let is_textarea = tag.eq_ignore_ascii_case("textarea");
        let is_button = tag.eq_ignore_ascii_case("button")
            && !dom
                .children(id)
                .into_iter()
                .any(|c| dom.node_type(c) == Some(NodeType::Element));
        let is_select = tag.eq_ignore_ascii_case("select");

        if is_input || is_textarea || is_button || is_select {
            let is_focused = form_state.focused_node == Some(id);
            let font_size = style.map(|s| s.font_size).unwrap_or(16.0);

            // Active focus ring / outline
            if is_focused {
                list.push(DisplayCommand::Border {
                    rect: layout_box.dimensions.border_box(),
                    widths: EdgeSizes::new(2.0, 2.0, 2.0, 2.0),
                    color: Rgba::new(0, 122, 255, 255),
                });
            }

            let (raw_text, cursor_idx, selection_opt) = if is_select {
                (layout_box.text_content.clone().unwrap_or_default(), 0, None)
            } else if let Some(state) = form_state.inputs.get(&id) {
                (state.0.clone(), state.1, state.2)
            } else if let Some(val) = dom.get_attribute(id, "value") {
                (val.to_string(), val.chars().count(), None)
            } else {
                let child_text = collect_text_recursive(dom, id);
                let len = child_text.chars().count();
                (child_text, len, None)
            };

            let is_password = is_input
                && dom
                    .get_attribute(id, "type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("password"));
            let display_text = if is_password {
                "\u{2022}".repeat(raw_text.chars().count())
            } else {
                raw_text
            };

            let font = style
                .map(|s| s.font.clone())
                .unwrap_or_else(nirvana_font::default_resolved);
            let letter_spacing = style.map(|s| s.letter_spacing).unwrap_or(0.0);
            let text_color = style.map(|s| s.painted_color()).unwrap_or(Rgba::new(0, 0, 0, 255));

            // Selection Highlight
            if let Some((sel_start, sel_end)) = selection_opt {
                let start = sel_start.min(sel_end);
                let end = sel_start.max(sel_end);
                if start != end {
                    let pre_str: String = display_text.chars().take(start).collect();
                    let sel_str: String = display_text.chars().skip(start).take(end - start).collect();
                    let sel_x =
                        layout_box.dimensions.content.origin.x + nirvana_font::measure_run(&font, &pre_str, font_size, letter_spacing);
                    let sel_w = nirvana_font::measure_run(&font, &sel_str, font_size, letter_spacing);
                    list.push(DisplayCommand::TextSelection {
                        rect: Rect::new(
                            sel_x,
                            layout_box.dimensions.content.origin.y,
                            sel_w,
                            layout_box.dimensions.content.height(),
                        ),
                        color: Rgba::new(180, 215, 255, 128),
                    });
                }
            }

            let content_rect = layout_box.dimensions.content;
            let face = &font.face.font;
            let glyph_h = (face.ascent(font_size) - face.descent(font_size)).max(font_size);
            let v_center_y = if !is_textarea && content_rect.height() > glyph_h {
                content_rect.origin.y + (content_rect.height() - glyph_h) * 0.5
            } else {
                content_rect.origin.y
            };
            let is_submit_btn = is_button || (is_input && dom.get_attribute(id, "type").is_some_and(|t| {
                t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("button") || t.eq_ignore_ascii_case("reset")
            }));
            if !display_text.is_empty() {
                let text_w = nirvana_font::measure_run(&font, &display_text, font_size, letter_spacing);
                let text_x = if is_submit_btn && content_rect.width() > text_w {
                    content_rect.origin.x + (content_rect.width() - text_w) * 0.5
                } else {
                    content_rect.origin.x
                };
                list.push(DisplayCommand::Text {
                    text: display_text.clone(),
                    origin: Point::new(text_x, v_center_y),
                    color: text_color,
                    font_size,
                    font: font.clone(),
                    letter_spacing,
                    underline: false,
                });
            } else if let Some(placeholder) = dom.get_attribute(id, "placeholder") && !placeholder.is_empty() {
                list.push(DisplayCommand::Text {
                    text: placeholder.to_string(),
                    origin: Point::new(content_rect.origin.x, v_center_y),
                    color: Rgba::new(115, 120, 130, 255),
                    font_size,
                    font: font.clone(),
                    letter_spacing,
                    underline: false,
                });
            }

            // Blinking Caret cursor if focused
            if is_focused && !is_button && !is_select {
                let bounded_idx = cursor_idx.min(display_text.chars().count());
                let prefix: String = display_text.chars().take(bounded_idx).collect();
                let caret_x =
                    layout_box.dimensions.content.origin.x + nirvana_font::measure_run(&font, &prefix, font_size, letter_spacing);
                let caret_y = layout_box.dimensions.content.origin.y + 2.0;
                let caret_h = (layout_box.dimensions.content.height() - 4.0).max(14.0);

                list.push(DisplayCommand::Caret {
                    rect: Rect::new(caret_x, caret_y, 1.5, caret_h),
                    color: text_color,
                });
            }
        }
    }

    // 4b. Generated content (`::before` / `::after`) boxes paint their own runs.
    if let Some(pseudo) = layout_box.pseudo_style() {
        let color = pseudo.painted_color();
        for run in &layout_box.text_runs {
            let face = &run.font.face.font;
            let glyph_h = (face.ascent(run.font_size) - face.descent(run.font_size)).max(run.font_size);
            let half_leading = ((run.rect.height() - glyph_h) * 0.5).max(0.0);
            list.push(DisplayCommand::Text {
                text: run.text.clone(),
                origin: Point::new(run.rect.origin.x, run.rect.origin.y + half_leading),
                color,
                font_size: run.font_size,
                font: run.font.clone(),
                letter_spacing: run.letter_spacing,
                underline: pseudo.text_decoration_underline,
            });
        }
        return false;
    }

    // 5. Paint text content from laid-out per-line TextRuns (or fallback trimmed text)
    if let BoxType::InlineNode(id) = layout_box.box_type
        && dom.node_type(id) == Some(NodeType::Text)
    {
        let mut text_color = Rgba::new(0, 0, 0, 255);
        let mut text_font_size = 16.0;
        let mut underline = false;
        let mut text_shadow: Option<(f32, f32, f32, Rgba)> = None;
        let mut curr = Some(id);
        while let Some(node_id) = curr {
            if let Some(s) = style_tree.get_style(node_id) {
                if s.visibility_hidden {
                    return false;
                }
                text_color = s.painted_color();
                text_font_size = s.font_size;
                underline = s.text_decoration_underline;
                text_shadow = s.text_shadow.map(|(sx, sy, sb, sc)| (sx, sy, sb, s.fade(sc)));
                break;
            }
            curr = dom.parent(node_id);
        }

        if !layout_box.text_runs.is_empty() {
            for run in &layout_box.text_runs {
                let face = &run.font.face.font;
                let glyph_h =
                    (face.ascent(run.font_size) - face.descent(run.font_size)).max(run.font_size);
                let half_leading = ((run.rect.height() - glyph_h) * 0.5).max(0.0);
                let text_origin = Point::new(run.rect.origin.x, run.rect.origin.y + half_leading);
                if let Some((sx, sy, _sb, sc)) = text_shadow
                    && sc.a > 0
                {
                    list.push(DisplayCommand::Text {
                        text: run.text.clone(),
                        origin: Point::new(text_origin.x + sx, text_origin.y + sy),
                        color: sc,
                        font_size: run.font_size,
                        font: run.font.clone(),
                        letter_spacing: run.letter_spacing,
                        underline: false,
                    });
                }
                list.push(DisplayCommand::Text {
                    text: run.text.clone(),
                    origin: text_origin,
                    color: text_color,
                    font_size: run.font_size,
                    font: run.font.clone(),
                    letter_spacing: run.letter_spacing,
                    underline,
                });
            }
        } else if let Some(node) = dom.get_node(id)
            && let NodeData::Text(ref text) = node.data
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let font = nirvana_font::default_resolved();
                let max_w = (layout_box.dimensions.content.width()).max(200.0);
                let lines = nirvana_layout::tree_builder::wrap_text_into_lines(
                    trimmed,
                    &font,
                    text_font_size,
                    0.0,
                    max_w,
                );
                let line_h = font
                    .face
                    .font
                    .measure_text("Ay", text_font_size)
                    .line_height
                    .max(text_font_size * 1.28);

                let mut cur_y = layout_box.dimensions.content.origin.y;
                for line in lines {
                    list.push(DisplayCommand::Text {
                        text: line,
                        origin: Point::new(layout_box.dimensions.content.origin.x, cur_y),
                        color: text_color,
                        font_size: text_font_size,
                        font: font.clone(),
                        letter_spacing: 0.0,
                        underline,
                    });
                    cur_y += line_h;
                }
            }
        }
    }

    // 6. Report whether children should be traversed (skip replaced form controls)
    let is_replaced_form = layout_box.node_id().is_some_and(|id| {
        dom.tag_name(id).is_some_and(|t| {
            t.eq_ignore_ascii_case("input")
                || t.eq_ignore_ascii_case("textarea")
                || t.eq_ignore_ascii_case("select")
                || (t.eq_ignore_ascii_case("button")
                    && !dom
                        .children(id)
                        .into_iter()
                        .any(|c| dom.node_type(c) == Some(NodeType::Element)))
        })
    });
    !is_replaced_form
}

fn collect_text_recursive(dom: &DomTree, node_id: NodeId) -> String {
    let mut s = String::new();
    for child in dom.children(node_id) {
        match dom.node_type(child) {
            Some(NodeType::Text) => {
                if let Some(node) = dom.get_node(child)
                    && let NodeData::Text(ref t) = node.data
                {
                    s.push_str(t);
                }
            }
            Some(NodeType::Element) => s.push_str(&collect_text_recursive(dom, child)),
            _ => {}
        }
    }
    s
}

/// Paints the `list-style` marker for an `<li>` box: a bullet, or the ordered index.
fn paint_list_marker(
    layout_box: &LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
    dom: &nirvana_dom::DomTree,
    list: &mut DisplayList,
) {
    let Some(id) = layout_box.node_id() else {
        return;
    };
    if !dom
        .tag_name(id)
        .is_some_and(|t| t.eq_ignore_ascii_case("li"))
    {
        return;
    }
    let Some(style) = style else { return };
    if style.display == nirvana_style::values::Display::None || style.list_style_none {
        return;
    }
    let Some(parent) = dom.parent(id) else { return };
    let ordered = dom
        .tag_name(parent)
        .is_some_and(|t| t.eq_ignore_ascii_case("ol"));

    let marker = if ordered {
        let siblings = dom.children(parent);
        let start = dom
            .get_attribute(parent, "start")
            .and_then(|s| s.trim().parse::<i32>().ok())
            .unwrap_or(1);
        let mut index = start;
        for sibling in siblings {
            if sibling == id {
                break;
            }
            if dom
                .tag_name(sibling)
                .is_some_and(|t| t.eq_ignore_ascii_case("li"))
            {
                index += 1;
            }
        }
        format!("{index}.")
    } else {
        "•".to_string()
    };

    let font_size = style.font_size;
    let font = &style.font;
    let width = nirvana_font::measure_run(font, &marker, font_size, 0.0);
    let content = layout_box.dimensions.content;
    list.push(DisplayCommand::Text {
        text: marker,
        origin: Point::new((content.x() - width - 6.0).max(0.0), content.y()),
        color: style.painted_color(),
        font_size,
        font: font.clone(),
        letter_spacing: 0.0,
        underline: false,
    });
}