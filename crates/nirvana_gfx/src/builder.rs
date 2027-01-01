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
    /// Scroll offset `(x, y)` of each scrolled scroll container (`overflow: auto`,
    /// `scroll` or `hidden`), in CSS px. Containers not listed are at `(0, 0)`.
    pub scroll_offsets: HashMap<NodeId, (f32, f32)>,
    /// The word the keyboard is still composing: the field, and the word's start and
    /// length in characters. It is underlined, as browsers show it.
    pub composition: Option<(NodeId, usize, usize)>,
    /// Find in page: every match of the words is highlighted, the current one brighter.
    pub find: Option<FindPaint>,
}

/// What Find in page highlights: the words, lower-cased character by character, and the
/// current match as (text node, index of its line run, first character in the run).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FindPaint {
    pub query: Vec<char>,
    pub active: Option<(NodeId, usize, usize)>,
}

/// The character positions where `query` (lower-cased by [`find_fold`]) starts in
/// `text`, case-insensitively, without overlaps.
pub fn find_matches(text: &str, query: &[char]) -> Vec<usize> {
    let hay: Vec<char> = text.chars().map(find_fold).collect();
    let mut out = Vec::new();
    if query.is_empty() || hay.len() < query.len() {
        return out;
    }
    let mut i = 0;
    while i + query.len() <= hay.len() {
        if hay[i..i + query.len()] == *query {
            out.push(i);
            i += query.len();
        } else {
            i += 1;
        }
    }
    out
}

/// One character as Find in page compares it: lower case (the first character of the
/// lower-case form, so positions stay one to one), no-break space as a space.
pub fn find_fold(c: char) -> char {
    if c == '\u{a0}' {
        return ' ';
    }
    c.to_lowercase().next().unwrap_or(c)
}

/// Chrome's colours: yellow for a match, orange for the current one.
const FIND_MATCH: Rgba = Rgba::new(255, 235, 59, 255);
const FIND_ACTIVE: Rgba = Rgba::new(255, 150, 50, 255);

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
    radius: nirvana_core::Radii,
    /// Scroll offset of the scroll container that set this clip: its contents move by
    /// `-scroll` inside the clip.
    scroll: (f32, f32),
}

impl ClipSpec {
    fn scrolled(&self) -> bool {
        self.scroll.0 != 0.0 || self.scroll.1 != 0.0
    }
}

struct PendingContext<'a> {
    layout_box: &'a LayoutBox,
    parent_bottom: f32,
    z_index: i32,
    tree_order: usize,
    clips: Vec<ClipSpec>,
    /// A positioned box with `z-index: auto`, already painted (with its clips) into this
    /// list; its descendant stacking contexts were collected into the parent's lists.
    prepainted: Option<DisplayList>,
}

#[derive(Default)]
struct StackingCollector<'a> {
    neg: Vec<PendingContext<'a>>,
    zero: Vec<PendingContext<'a>>,
    pos: Vec<PendingContext<'a>>,
    /// Non-positioned floats, painted whole after the block backgrounds of the in-flow
    /// content (CSS 2.1 Appendix E step 5), so a block that runs under a float does not
    /// cover it.
    floats: Vec<DisplayList>,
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
            prepainted: None,
        };
        if z_index < 0 {
            self.neg.push(item);
        } else if z_index > 0 {
            self.pos.push(item);
        } else {
            self.zero.push(item);
        }
    }

    /// Takes the next tree-order slot for a box whose entry is pushed later.
    fn reserve(&mut self) -> usize {
        let order = self.next_order;
        self.next_order += 1;
        order
    }
}

thread_local! {
    /// How many of the active clips belong to boxes at or above the nearest positioned
    /// ancestor: only those clip (and scroll) an absolutely positioned descendant.
    static ABS_CLIP_MARK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `true` when `overflow: hidden` leaves the box no area to show its children in.
fn clips_to_nothing(
    layout_box: &nirvana_layout::box_type::LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
) -> bool {
    let bbox = layout_box.dimensions.border_box();
    style.is_some_and(|s| s.overflow_hidden) && (bbox.width() <= 0.0 || bbox.height() <= 0.0)
}

fn push_clip_spec(list: &mut DisplayList, clip: ClipSpec) {
    if clip.radius.max_radius() > 0.5 {
        list.push(DisplayCommand::PushRoundedClip {
            rect: clip.rect,
            radius: clip.radius,
        });
    } else {
        list.push(DisplayCommand::PushClip { rect: clip.rect });
    }
    if clip.scrolled() {
        list.push(DisplayCommand::PushTransform {
            tx: -clip.scroll.0,
            ty: -clip.scroll.1,
            scale_x: 1.0,
            scale_y: 1.0,
            origin: Point::new(0.0, 0.0),
        });
    }
}

fn pop_clip_spec(list: &mut DisplayList, clip: ClipSpec) {
    if clip.scrolled() {
        list.push(DisplayCommand::PopTransform);
    }
    list.push(DisplayCommand::PopClip);
}

/// The clip an element sets on its contents: `overflow` other than `visible` clips to
/// the padding box (CSS Overflow 3 §3), and a scroll container also shifts its contents
/// by its scroll offset.
fn overflow_clip(
    layout_box: &LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
    form_state: &FormState,
) -> Option<ClipSpec> {
    let s = style?;
    if layout_box.node_id().is_some() && layout_box.node_id() == VIEWPORT_OVERFLOW_NODE.with(|c| c.get()) {
        return None;
    }
    let bbox = layout_box.dimensions.border_box();
    let paint_contained = s.paint_contained()
        && s.display.takes_paint_containment()
        && layout_box.display_mode.takes_paint_containment();
    if !(s.overflow_hidden || s.overflow_x_scroll || paint_contained)
        || layout_box.children.is_empty()
        || bbox.width() <= 0.0
        || bbox.height() <= 0.0
    {
        return None;
    }
    let rect = layout_box.dimensions.padding_box();
    let b = layout_box.dimensions.border;
    let outer = s.resolved_radii(bbox.width(), bbox.height());
    let radius = outer.inset(b.top, b.right, b.bottom, b.left);
    let scroll = if s.is_scroll_container() {
        layout_box
            .node_id()
            .and_then(|id| form_state.scroll_offsets.get(&id).copied())
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .unwrap_or((0.0, 0.0))
    } else {
        (0.0, 0.0)
    };
    Some(ClipSpec { rect, radius, scroll })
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
    let vp = nirvana_layout::layout::last_layout_viewport();
    build_display_list_full_with_viewport(layout_root, style_tree, dom, images, form_state, vp)
}

thread_local! {
    /// The viewport for the display list being built (for `background-attachment: fixed`).
    static PAINT_VIEWPORT: std::cell::Cell<Option<Rect>> = const { std::cell::Cell::new(None) };
}

/// [`build_display_list_full`] with the viewport size given by the caller.
pub fn build_display_list_full_with_viewport(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    viewport: nirvana_core::geometry::Size,
) -> DisplayList {
    let vp = (viewport.width > 0.0 && viewport.height > 0.0)
        .then(|| Rect::new(0.0, 0.0, viewport.width, viewport.height));
    let prev = PAINT_VIEWPORT.with(|c| c.replace(vp));
    let list = build_display_list_inner(layout_root, style_tree, dom, images, form_state);
    PAINT_VIEWPORT.with(|c| c.set(prev));
    list
}

thread_local! {
    /// Top layer elements the walk being run leaves out (they paint on their own, last).
    static TOP_LAYER_SKIP: std::cell::RefCell<Vec<nirvana_dom::NodeId>> = const { std::cell::RefCell::new(Vec::new()) };
    /// How many transformed stacking contexts enclose the box being painted.
    static TRANSFORM_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Offsets of sticky boxes that stick inside an element scroller, by box address.
    static ELEMENT_STICKY: std::cell::RefCell<HashMap<usize, (f32, f32)>> = std::cell::RefCell::new(HashMap::new());
    /// The element whose `overflow` applies to the viewport (CSS Overflow 3 §3.3): the
    /// root, or the body when the root's overflow is `visible`. It must not clip its own
    /// contents, or a page whose html/body is one screen tall would be cut off there.
    static VIEWPORT_OVERFLOW_NODE: std::cell::Cell<Option<nirvana_dom::NodeId>> = const { std::cell::Cell::new(None) };
    /// The element whose background is painted on the canvas instead of its own box.
    static CANVAS_BG_NODE: std::cell::Cell<Option<nirvana_dom::NodeId>> = const { std::cell::Cell::new(None) };
}

struct TransformScope;

impl TransformScope {
    fn enter() -> Self {
        TRANSFORM_DEPTH.with(|d| d.set(d.get() + 1));
        TransformScope
    }
}

impl Drop for TransformScope {
    fn drop(&mut self) {
        TRANSFORM_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

fn has_background(s: &nirvana_style::values::ComputedValues) -> bool {
    s.background_color.a > 0
        || s.background_image.is_some()
        || s.background_image_url.is_some()
        || s.bg.as_ref().is_some_and(|b| b.images.iter().any(|i| !matches!(i, nirvana_style::background::BgImage::None)))
}

fn find_layout_box(b: &LayoutBox, id: nirvana_dom::NodeId, depth: usize) -> Option<&LayoutBox> {
    if b.node_id() == Some(id) {
        return Some(b);
    }
    if depth == 0 {
        return None;
    }
    b.children.iter().find_map(|c| find_layout_box(c, id, depth - 1))
}

/// Right and bottom edge of everything laid out (the scrollable canvas).
fn content_extent(b: &LayoutBox, ext: &mut (f32, f32)) {
    let m = b.dimensions.margin_box();
    if m.width() > 0.0 || m.height() > 0.0 {
        ext.0 = ext.0.max(m.right());
        ext.1 = ext.1.max(m.bottom());
    }
    for c in &b.children {
        content_extent(c, ext);
    }
}

/// The element whose `overflow` is propagated to the viewport (CSS Overflow 3 §3.3).
fn viewport_overflow_node(style_tree: &StyleTree, dom: &DomTree) -> Option<nirvana_dom::NodeId> {
    let is_tag = |id: nirvana_dom::NodeId, t: &str| dom.tag_name(id).is_some_and(|n| n.eq_ignore_ascii_case(t));
    let html = dom.children(dom.root_id()).into_iter().find(|&c| is_tag(c, "html"))?;
    let html_style = style_tree.get_style(html)?;
    if html_style.overflow_hidden || html_style.overflow_x_scroll {
        return Some(html);
    }
    dom.children(html).into_iter().find(|&c| is_tag(c, "body"))
}

/// CSS Backgrounds 3 §2.11.2: the root element's background (or the body's, when the
/// root has none) covers the whole canvas, positioned against the root element's box.
/// Paints it and returns the element whose own box must then skip its background.
fn paint_canvas_background(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    list: &mut DisplayList,
) -> Option<nirvana_dom::NodeId> {
    let is_tag = |id: nirvana_dom::NodeId, t: &str| dom.tag_name(id).is_some_and(|n| n.eq_ignore_ascii_case(t));
    let html = dom.children(dom.root_id()).into_iter().find(|&c| is_tag(c, "html"))?;
    let html_style = style_tree.get_style(html)?;
    if html_style.display == nirvana_style::values::Display::None {
        return None;
    }
    let source = if has_background(html_style) {
        html
    } else {
        // The body gives its background to the canvas only when it makes a box and
        // neither it nor the root has paint containment (CSS Backgrounds 3 §2.11.2,
        // CSS Contain 2 §3.3); otherwise it paints its own background.
        if html_style.contain_paint {
            return None;
        }
        let body = dom.children(html).into_iter().find(|&c| is_tag(c, "body"))?;
        let st = style_tree.get_style(body)?;
        if !has_background(st)
            || st.contain_paint
            || matches!(st.display, nirvana_style::values::Display::None | nirvana_style::values::Display::Contents)
        {
            return None;
        }
        body
    };
    let s = style_tree.get_style(source)?;
    if s.visibility_hidden || s.background_clip_text {
        return None;
    }
    let root_box = find_layout_box(layout_root, html, 3)?;
    let mut ext = (0.0f32, 0.0f32);
    content_extent(layout_root, &mut ext);
    let vp = PAINT_VIEWPORT.with(|c| c.get());
    let (vw, vh) = vp.map(|r| (r.width(), r.height())).unwrap_or((0.0, 0.0));
    let canvas = Rect::new(0.0, 0.0, ext.0.max(vw).max(1.0), ext.1.max(vh).max(1.0));
    // Positioned against the root element's own boxes, painted over the whole canvas.
    let d = &root_box.dimensions;
    let mut geo = box_geometry_from_border(d.border_box(), nirvana_core::Radii::ZERO, d.border, d.padding);
    geo.canvas = Some(canvas);
    let (layers, _) = s.background_layers();
    let color = (s.background_color.a > 0).then(|| s.fade(s.background_color));
    paint_background(list, s, &geo, &layers, nirvana_style::background::BoxArea::BorderBox, color, images);
    Some(source)
}

fn build_display_list_inner(
    layout_root: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
) -> DisplayList {
    let mut list = DisplayList::new();
    let canvas_node = paint_canvas_background(layout_root, style_tree, dom, images, &mut list);
    let prev_canvas = CANVAS_BG_NODE.with(|c| c.replace(canvas_node));
    let prev_viewport_overflow = VIEWPORT_OVERFLOW_NODE.with(|c| c.replace(viewport_overflow_node(style_tree, dom)));
    let root_bottom = layout_root.dimensions.border_box().bottom();
    let sticky = crate::sticky::element_sticky_offsets(layout_root, style_tree, form_state);
    let prev_sticky = ELEMENT_STICKY.with(|c| c.replace(sticky));
    // The top layer (modal dialogs, showing popovers) paints after everything else, in
    // its own order, whatever its place in the tree and the stacking contexts around it
    // (CSS Positioned Layout 4 §3). The main walk leaves those boxes out.
    let layer = dom.top_layer().to_vec();
    let layer_ids: Vec<nirvana_dom::NodeId> = layer.iter().map(|&(id, _)| id).collect();
    let prev_skip = TOP_LAYER_SKIP.with(|c| c.replace(layer_ids.clone()));
    render_stacking_context(
        layout_root,
        style_tree,
        dom,
        images,
        form_state,
        root_bottom,
        &mut list,
    );
    for &(id, kind) in &layer {
        let Some(b) = find_layout_box(layout_root, id, usize::MAX) else { continue };
        if kind == nirvana_dom::TopLayerKind::Fullscreen {
            // The fullscreen `::backdrop` is black and takes every tap outside the element.
            let vp = PAINT_VIEWPORT.with(|c| c.get()).unwrap_or_else(|| {
                let v = nirvana_layout::layout::last_layout_viewport();
                Rect::new(0.0, 0.0, v.width, v.height)
            });
            list.push(DisplayCommand::FixedBegin);
            list.push(DisplayCommand::SolidColor { rect: vp, color: Rgba::new(0, 0, 0, 255) });
            list.push(DisplayCommand::HitBox { rect: vp, node: id });
            list.push(DisplayCommand::FixedEnd);
        }
        if kind == nirvana_dom::TopLayerKind::Modal {
            // `dialog::backdrop` (HTML §15.3.1): a light veil over the page that takes the
            // taps meant for the content under it.
            let vp = PAINT_VIEWPORT.with(|c| c.get()).unwrap_or_else(|| {
                let v = nirvana_layout::layout::last_layout_viewport();
                Rect::new(0.0, 0.0, v.width, v.height)
            });
            list.push(DisplayCommand::FixedBegin);
            list.push(DisplayCommand::SolidColor { rect: vp, color: Rgba::new(0, 0, 0, 26) });
            list.push(DisplayCommand::HitBox { rect: vp, node: id });
            list.push(DisplayCommand::FixedEnd);
        }
        TOP_LAYER_SKIP.with(|c| *c.borrow_mut() = layer_ids.iter().copied().filter(|&n| n != id).collect());
        render_stacking_context(b, style_tree, dom, images, form_state, root_bottom, &mut list);
    }
    TOP_LAYER_SKIP.with(|c| c.replace(prev_skip));
    CANVAS_BG_NODE.with(|c| c.set(prev_canvas));
    VIEWPORT_OVERFLOW_NODE.with(|c| c.set(prev_viewport_overflow));
    ELEMENT_STICKY.with(|c| c.replace(prev_sticky));
    if let Ok(needle) = std::env::var("NIRVANA_DEBUG_TEXT") {
        debug_dump_text(&list, &needle);
    }
    list
}

/// `NIRVANA_DEBUG_TEXT=<substring>`: prints each text command containing the substring,
/// with the clips and transforms in force when it is drawn.
fn debug_dump_text(list: &DisplayList, needle: &str) {
    let mut stack: Vec<String> = Vec::new();
    let mut hit: Option<(f32, f32)> = None;
    for cmd in &list.commands {
        match cmd {
            DisplayCommand::PushClip { rect } => stack.push(format!("clip{:?}", (rect.x(), rect.y(), rect.width(), rect.height()))),
            DisplayCommand::PushRoundedClip { rect, radius } => {
                stack.push(format!("rclip{:?}r{:?}", (rect.x(), rect.y(), rect.width(), rect.height()), radius.0))
            }
            DisplayCommand::PushTransform { tx, ty, scale_x, scale_y, .. } => {
                stack.push(format!("xf({tx},{ty},{scale_x},{scale_y})"))
            }
            DisplayCommand::FixedBegin => stack.push("fixed".into()),
            DisplayCommand::StickyBegin { .. } => stack.push("sticky".into()),
            DisplayCommand::PopClip | DisplayCommand::PopTransform | DisplayCommand::FixedEnd | DisplayCommand::StickyEnd => {
                stack.pop();
            }
            DisplayCommand::SolidColor { rect, color } | DisplayCommand::RoundedRect { rect, color, .. }
                if hit.is_some_and(|(x, y)| rect.x() <= x && x <= rect.x() + rect.width() && rect.y() <= y && y <= rect.y() + rect.height()) =>
            {
                eprintln!("  covered by fill {:?} {color:?} under {stack:?}", (rect.x(), rect.y(), rect.width(), rect.height()));
            }
            DisplayCommand::DrawImage { rect, .. }
                if hit.is_some_and(|(x, y)| rect.x() <= x && x <= rect.x() + rect.width() && rect.y() <= y && y <= rect.y() + rect.height()) =>
            {
                eprintln!("  covered by image {:?}", (rect.x(), rect.y(), rect.width(), rect.height()));
            }
            DisplayCommand::Text { text, origin, color, font_size, font, .. } if text.contains(needle) => {
                hit = Some((origin.x + 8.0, origin.y + font_size * 0.6));
                eprintln!("TEXT {text:?} at ({},{}) size {font_size} font {font:?} color {color:?} under {stack:?}", origin.x, origin.y);
            }
            _ => {}
        }
    }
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
    // A ::before/::after box carries its own style; its node is the host element's.
    let style = sc_root
        .pseudo_style()
        .or_else(|| sc_root.node_id().and_then(|id| style_tree.get_style(id)));

    let is_fixed = style.is_some_and(|s| s.position == nirvana_style::values::Position::Fixed);
    // Sticky inside an element scroller: resolved now, painted as a translation.
    let element_sticky = style
        .filter(|s| s.position == nirvana_style::values::Position::Sticky)
        .and_then(|_| ELEMENT_STICKY.with(|m| m.borrow().get(&crate::sticky::box_key(sc_root)).copied()));
    let sticky_params = style.and_then(|s| {
        if element_sticky.is_none()
            && s.position == nirvana_style::values::Position::Sticky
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
    // CSS Transforms 1 §6: under a transform, `background-attachment: fixed` acts as
    // `scroll`.
    let transformed = has_transform || style.is_some_and(|s| !s.transform_ops.is_empty());
    let _transform_scope = transformed.then(TransformScope::enter);
    if is_fixed {
        list.push(DisplayCommand::FixedBegin);
    } else if let Some((natural_y, sticky_top, max_y)) = sticky_params {
        list.push(DisplayCommand::StickyBegin {
            natural_y,
            sticky_top,
            max_y,
        });
    } else if let Some((dx, dy)) = element_sticky {
        list.push(DisplayCommand::PushTransform { tx: dx, ty: dy, scale_x: 1.0, scale_y: 1.0, origin: Point::new(0.0, 0.0) });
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

    let layer = style.and_then(|s| compositing_layer(sc_root, s, dom, images));
    if layer.as_ref().is_some_and(|l| l.is_none()) {
        // `backface-visibility: hidden` and turned away from the viewer.
        if has_transform {
            list.push(DisplayCommand::PopTransform);
        }
        if is_fixed {
            list.push(DisplayCommand::FixedEnd);
        } else if sticky_params.is_some() {
            list.push(DisplayCommand::StickyEnd);
        } else if element_sticky.is_some() {
            list.push(DisplayCommand::PopTransform);
        }
        return;
    }
    let mut layer = layer.flatten();
    // A transform is no Backdrop Root, so a `backdrop-filter` below a box that is only
    // moved must still see the page behind it: a pure translation is drawn as an offset
    // rather than in a layer of its own.
    let mut shifted = false;
    if let Some(l) = &layer
        && let Some(m) = l.matrix
        && l.filters.is_empty()
        && l.clip.is_none()
        && l.blend == nirvana_style::values::MixBlendMode::Normal
        && is_translation(&m)
        && (style.is_some_and(|s| !s.backdrop_filters.is_empty()) || subtree_has_backdrop(sc_root, style_tree))
    {
        list.push(DisplayCommand::PushTransform { tx: m[2], ty: m[5], scale_x: 1.0, scale_y: 1.0, origin: Point::new(0.0, 0.0) });
        layer = None;
        shifted = true;
    }
    // The element's own backdrop is what is painted behind it, so it reads the parent's
    // pixels before the element's own layer starts (Filter Effects 2 §3.1). A box under
    // a 3D/projective matrix keeps its backdrop inside the layer, in layer space.
    if let Some(s) = style
        && layer.as_ref().is_none_or(|l| l.matrix.is_none())
        && let Some(cmd) = backdrop_command(sc_root, s, dom)
    {
        list.push(cmd);
        BACKDROP_DONE.with(|d| d.set(sc_root.node_id()));
    }
    // A Backdrop Root with no layer of its own still isolates what a `backdrop-filter`
    // inside it can see: everything painted before the root is out of reach.
    if layer.is_none()
        && let Some(s) = style
        && s.is_backdrop_root()
        && subtree_has_backdrop(sc_root, style_tree)
    {
        layer = Some(crate::display_list::Layer {
            bounds: sc_root.dimensions.border_box(),
            opacity: 1.0,
            blend: nirvana_style::values::MixBlendMode::Normal,
            filters: Vec::new(),
            clip: None,
            matrix: None,
            mask: None,
        });
    }
    let has_layer = layer.is_some();
    if let Some(l) = layer {
        list.push(DisplayCommand::PushLayer(Box::new(l)));
    }

    if paint_box_self(sc_root, style_tree, dom, images, form_state, list) {
        paint_list_marker(sc_root, style, images, list);

        let own_clip = overflow_clip(sc_root, style, form_state);
        if let Some(clip) = own_clip {
            push_clip_spec(list, clip);
        }

        let mut collector = StackingCollector::default();
        let mut normal_list = DisplayList::new();
        let mut active_clips: Vec<ClipSpec> = Vec::new();
        let my_bottom = sc_root.dimensions.border_box().bottom();
        // An `overflow: hidden` box with no area clips away everything inside it
        // (collapsed accordions, hidden video players).
        let fully_clipped = clips_to_nothing(sc_root, style);

        let saved_mark = ABS_CLIP_MARK.with(|m| m.replace(0));
        for child in sc_root.children.iter().filter(|_| !fully_clipped) {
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
        ABS_CLIP_MARK.with(|m| m.set(saved_mark));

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
                for &clip in item.clips.iter().rev() {
                    pop_clip_spec(list, clip);
                }
            }
        }

        // 2. Non-stacking in-flow & normal descendants in tree order
        list.commands.extend(normal_list.commands);
        // 2b. Floats, each painted as if it were a stacking context.
        for pre in collector.floats.drain(..) {
            list.commands.extend(pre.commands);
        }

        // 3. z-index: 0 / auto-positioned stacking contexts (opacity, transform, sticky, fixed, z:0) in tree order
        collector.zero.sort_by_key(|item| item.tree_order);
        for item in collector.zero {
            if let Some(pre) = item.prepainted {
                list.commands.extend(pre.commands);
                continue;
            }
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
            for &clip in item.clips.iter().rev() {
                pop_clip_spec(list, clip);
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
                for &clip in item.clips.iter().rev() {
                    pop_clip_spec(list, clip);
                }
            }
        }

        if let Some(clip) = own_clip {
            pop_clip_spec(list, clip);
        }
    }

    if has_layer {
        list.push(DisplayCommand::PopLayer);
    }
    if shifted {
        list.push(DisplayCommand::PopTransform);
    }
    if has_transform {
        list.push(DisplayCommand::PopTransform);
    }
    if is_fixed {
        list.push(DisplayCommand::FixedEnd);
    } else if sticky_params.is_some() {
        list.push(DisplayCommand::StickyEnd);
    } else if element_sticky.is_some() {
        list.push(DisplayCommand::PopTransform);
    }
}

thread_local! {
    /// The element whose `backdrop-filter` its stacking context already painted, ahead
    /// of the element's own layer.
    static BACKDROP_DONE: std::cell::Cell<Option<nirvana_dom::NodeId>> = const { std::cell::Cell::new(None) };
}

/// The `backdrop-filter` command for a box, if it has one that paints (Filter Effects 2
/// §3). The root element's has no effect: nothing is painted behind it.
fn backdrop_command(b: &LayoutBox, s: &nirvana_style::values::ComputedValues, dom: &DomTree) -> Option<DisplayCommand> {
    if s.backdrop_filters.is_empty() || s.opacity <= 0.001 {
        return None;
    }
    let bbox = b.dimensions.border_box();
    if bbox.width() <= 0.0 || bbox.height() <= 0.0 {
        return None;
    }
    let id = b.node_id()?;
    if dom.parent(id) == Some(dom.root_id()) {
        return None;
    }
    // `url(#id)` names an SVG `<filter>`; one naming none drops the list.
    let filters = if s.backdrop_filters.iter().any(|f| matches!(f, nirvana_style::effects::FilterOp::Url(_))) {
        crate::svg_filter::resolve_urls(dom, &s.backdrop_filters, (bbox.width(), bbox.height())).unwrap_or_default()
    } else {
        s.backdrop_filters.clone()
    };
    if filters.is_empty() {
        return None;
    }
    let radius = s.resolved_radii(bbox.width(), bbox.height());
    Some(DisplayCommand::BackdropFilter { rect: bbox, radius, filters, opacity: s.opacity.min(1.0) })
}

/// Paints an element's mask layers (CSS Masking 1 §7), each into a display list of its
/// own. `None` when the mask names an SVG `<mask>` element, which is not drawn here.
fn mask_paint(
    b: &LayoutBox,
    s: &nirvana_style::values::ComputedValues,
    mask: &nirvana_style::background::MaskLists,
    dom: &DomTree,
    images: &ImageMap,
) -> Option<crate::display_list::LayerMask> {
    use nirvana_style::background::{BgImage, MaskMode};
    let bbox = b.dimensions.border_box();
    // An inline box split over lines is masked fragment by fragment.
    let geos: Vec<crate::background::BoxGeometry> = match inline_line_fragments(b, s) {
        Some(frags) if frags.len() > 1 => frags
            .into_iter()
            .map(|(r, edges)| {
                box_geometry_from_border(r, s.resolved_radii(r.width(), r.height()), edges, b.dimensions.padding)
            })
            .collect(),
        _ => vec![box_geometry_from_border(
            bbox,
            s.resolved_radii(bbox.width(), bbox.height()),
            b.dimensions.border,
            b.dimensions.padding,
        )],
    };
    let gradient_for = |g: &nirvana_css::ast::Gradient| {
        let mut painted = g.clone();
        for stop in &mut painted.stops {
            if stop.current_color {
                stop.color = s.color;
                stop.current_color = false;
            }
        }
        painted
    };
    let image_for = |u: &str| {
        images.get(u).map(|img| if s.image_orientation_none { crate::image::without_orientation(img) } else { img.clone() })
    };
    let viewport = PAINT_VIEWPORT.with(|c| c.get()).filter(|_| TRANSFORM_DEPTH.with(|d| d.get()) == 0);
    let mut layers = Vec::new();
    for ml in mask.layers() {
        let mut list = DisplayList::new();
        // `url(#id)` naming an SVG `<mask>` is not drawn here, so the element stays
        // unmasked; naming anything else, it is a transparent layer (CSS Masking 1 §7.1).
        let svg_ref = match &ml.layer.image {
            BgImage::Url(u) => u.strip_prefix('#'),
            _ => None,
        };
        let mut luminance = ml.mode == MaskMode::Luminance;
        if let Some(id) = svg_ref {
            if let Some((node, tag)) = b.node_id().and_then(|from| crate::svg_filter::element_by_id(dom, from, id))
                && tag == "mask"
            {
                // The `<mask>` covers the border box; `mask-size`, `-position` and
                // `-repeat` do not apply to it.
                let Some((img, alpha)) = crate::svg::rasterize_svg_mask(dom, node, bbox.width(), bbox.height()) else {
                    continue;
                };
                luminance = match ml.mode {
                    MaskMode::MatchSource => !alpha,
                    mode => mode == MaskMode::Luminance,
                };
                list.push(DisplayCommand::DrawImage { rect: bbox, image: std::sync::Arc::new(img) });
            }
        } else {
            for geo in &geos {
                let mut geo = *geo;
                if ml.no_clip {
                    // `no-clip`: the layer paints wherever the element's content can be.
                    let reach = geo.border.width().max(geo.border.height()) + 512.0;
                    let r = geo.border;
                    geo.canvas = Some(Rect::new(r.x() - reach, r.y() - reach, r.width() + 2.0 * reach, r.height() + 2.0 * reach));
                }
                crate::background::paint_layers(&mut list, std::slice::from_ref(&ml.layer), &geo, viewport, &gradient_for, &image_for);
            }
        }
        layers.push(crate::display_list::MaskPaint {
            list,
            luminance,
            composite: ml.composite,
        });
    }
    Some(crate::display_list::LayerMask { layers })
}

/// Whether a projective matrix only moves (row-major 3x3).
fn is_translation(m: &[f32; 9]) -> bool {
    (m[0] - 1.0).abs() < 1e-6
        && m[1].abs() < 1e-6
        && m[3].abs() < 1e-6
        && (m[4] - 1.0).abs() < 1e-6
        && m[6].abs() < 1e-9
        && m[7].abs() < 1e-9
        && (m[8] - 1.0).abs() < 1e-6
}

/// Whether any box below `b` has a `backdrop-filter`.
fn subtree_has_backdrop(b: &LayoutBox, style_tree: &StyleTree) -> bool {
    b.children.iter().any(|c| {
        c.pseudo_style()
            .or_else(|| c.node_id().and_then(|id| style_tree.get_style(id)))
            .is_some_and(|s| !s.backdrop_filters.is_empty())
            || subtree_has_backdrop(c, style_tree)
    })
}

/// The compositing layer an element needs for its visual effects: `None` when it needs
/// none, `Some(None)` when it is a hidden back face (paint nothing).
fn compositing_layer(
    b: &LayoutBox,
    s: &nirvana_style::values::ComputedValues,
    dom: &DomTree,
    images: &ImageMap,
) -> Option<Option<crate::display_list::Layer>> {
    let needs = !s.transform_ops.is_empty()
        || !s.filters.is_empty()
        || s.clip_path.is_some()
        || s.active_mask().is_some()
        || s.mix_blend_mode != nirvana_style::values::MixBlendMode::Normal;
    if !needs {
        return None;
    }
    let bb = b.dimensions.border_box();
    let (w, h) = (bb.width(), bb.height());
    let matrix = if let Some(f) = crate::transform_geometry::layer_matrix(b, s) {
        if s.backface_hidden {
            // Facing away when the projected box winds the other way round.
            let proj = |x: f32, y: f32| {
                let wq = f[6] * x + f[7] * y + f[8];
                ((f[0] * x + f[1] * y + f[2]) / wq, (f[3] * x + f[4] * y + f[5]) / wq, wq)
            };
            let (a, b2, c) = (proj(bb.x(), bb.y()), proj(bb.x() + w, bb.y()), proj(bb.x(), bb.y() + h));
            let cross = (b2.0 - a.0) * (c.1 - a.1) - (b2.1 - a.1) * (c.0 - a.0);
            if cross < 0.0 || a.2 <= 0.0 {
                return Some(None);
            }
        }
        let identity = (f[0] - 1.0).abs() < 1e-4
            && f[1].abs() < 1e-4
            && f[2].abs() < 1e-3
            && f[3].abs() < 1e-4
            && (f[4] - 1.0).abs() < 1e-4
            && f[5].abs() < 1e-3
            && f[6].abs() < 1e-7
            && f[7].abs() < 1e-7;
        (!identity).then_some(f)
    } else {
        None
    };
    let clip = s
        .clip_path
        .as_ref()
        .map(|shape| shape.polygon(w, h).into_iter().map(|(x, y)| (bb.x() + x, bb.y() + y)).collect());
    let layer = crate::display_list::Layer {
        bounds: bb,
        opacity: 1.0,
        blend: s.mix_blend_mode,
        // `url(#id)` filters become the SVG `<filter>` they name; one that names none
        // drops the whole list (Filter Effects 1 §5).
        filters: if s.filters.iter().any(|f| matches!(f, nirvana_style::effects::FilterOp::Url(_))) {
            crate::svg_filter::resolve_urls(dom, &s.filters, (w, h)).unwrap_or_default()
        } else {
            s.filters.clone()
        },
        clip,
        matrix,
        mask: s.active_mask().and_then(|m| mask_paint(b, s, m, dom, images)).map(std::sync::Arc::new),
    };
    let trivial = layer.matrix.is_none()
        && layer.filters.is_empty()
        && layer.mask.is_none()
        && layer.clip.is_none()
        && layer.blend == nirvana_style::values::MixBlendMode::Normal;
    if trivial { None } else { Some(Some(layer)) }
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
    use nirvana_style::values::Position;
    if let Some(id) = layout_box.node_id()
        && TOP_LAYER_SKIP.with(|c| c.borrow().contains(&id))
    {
        return;
    }
    // A ::before/::after box takes its own transform, opacity and position, not its
    // host's: a rotated chevron drawn with `h2::after` was painted unrotated, and the
    // pseudo box of a `position: relative` element was treated as positioned itself.
    let style = layout_box
        .pseudo_style()
        .or_else(|| layout_box.node_id().and_then(|id| style_tree.get_style(id)));
    // Stacking contexts, and positioned boxes with `z-index: auto` too: CSS 2.1 Appendix E
    // step 8 paints those after the in-flow content of the stacking context, in tree
    // order, as if they were stacking contexts (so a dropdown sits above later content).
    // Only the clips of boxes at or above an absolutely positioned box's containing block
    // (its nearest positioned ancestor) clip and scroll it (CSS Overflow 3 §3).
    let clips_for = |pos: Position, active: &[ClipSpec]| -> Vec<ClipSpec> {
        match pos {
            Position::Fixed => Vec::new(),
            Position::Absolute => active[..ABS_CLIP_MARK.with(|m| m.get()).min(active.len())].to_vec(),
            _ => active.to_vec(),
        }
    };
    if let Some(s) = style
        && s.creates_stacking_context()
    {
        let clips = clips_for(s.position, active_clips);
        collector.push(layout_box, parent_bottom, s.z_index.unwrap_or(0), clips);
        return;
    }
    // A positioned box with `z-index: auto` paints after the in-flow content of its
    // stacking context, in tree order with the z-index 0 layers, as if it were one (CSS 2.1
    // Appendix E step 8), but stacking contexts inside it still belong to the parent's.
    if let Some(s) = style
        && matches!(s.position, Position::Relative | Position::Absolute)
    {
        let order = collector.reserve();
        let clips = clips_for(s.position, active_clips);
        let mut pre = DisplayList::new();
        for &clip in &clips {
            push_clip_spec(&mut pre, clip);
        }
        let mut my_clips = clips.clone();
        // Floats inside this box paint within its layer, after its in-flow content.
        let outer_floats = std::mem::take(&mut collector.floats);
        walk_box_contents(
            layout_box, style, true, style_tree, dom, images, form_state, &mut my_clips, collector, &mut pre,
        );
        for &clip in clips.iter().rev() {
            pop_clip_spec(&mut pre, clip);
        }
        for inner in std::mem::replace(&mut collector.floats, outer_floats) {
            pre.commands.extend(inner.commands);
        }
        collector.zero.push(PendingContext {
            layout_box,
            parent_bottom,
            z_index: 0,
            tree_order: order,
            clips: Vec::new(),
            prepainted: Some(pre),
        });
        return;
    }
    if let Some(s) = style
        && s.float_mode != nirvana_style::values::FloatMode::None
        && s.position == Position::Static
    {
        let mut pre = DisplayList::new();
        for &clip in active_clips.iter() {
            push_clip_spec(&mut pre, clip);
        }
        let mut my_clips = active_clips.clone();
        // Floats nested in this one land in the collector before it; keep tree order.
        let slot = collector.floats.len();
        collector.floats.push(DisplayList::new());
        walk_box_contents(
            layout_box, style, false, style_tree, dom, images, form_state, &mut my_clips, collector, &mut pre,
        );
        for &clip in active_clips.iter().rev() {
            pop_clip_spec(&mut pre, clip);
        }
        collector.floats[slot] = pre;
        return;
    }
    walk_box_contents(
        layout_box, style, false, style_tree, dom, images, form_state, active_clips, collector, normal_list,
    );
}

/// Paints a box that is not a stacking context and walks its children. A positioned box
/// moves the absolute-positioning clip mark to below its own clip.
#[allow(clippy::too_many_arguments)]
fn walk_box_contents<'a>(
    layout_box: &'a LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
    positioned: bool,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    active_clips: &mut Vec<ClipSpec>,
    collector: &mut StackingCollector<'a>,
    normal_list: &mut DisplayList,
) {
    if !paint_box_self(layout_box, style_tree, dom, images, form_state, normal_list) {
        return;
    }

    paint_list_marker(layout_box, style, images, normal_list);

    let own_clip = overflow_clip(layout_box, style, form_state);
    if let Some(clip) = own_clip {
        push_clip_spec(normal_list, clip);
        active_clips.push(clip);
    }
    let saved_mark = positioned.then(|| ABS_CLIP_MARK.with(|m| m.replace(active_clips.len())));

    let my_bottom = layout_box.dimensions.border_box().bottom();
    let fully_clipped = clips_to_nothing(layout_box, style);
    for child in layout_box.children.iter().filter(|_| !fully_clipped) {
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

    if let Some(mark) = saved_mark {
        ABS_CLIP_MARK.with(|m| m.set(mark));
    }
    if let Some(clip) = own_clip {
        active_clips.pop();
        pop_clip_spec(normal_list, clip);
    }
}

/// Paints a layout box's own chrome and replaced/text content. Returns `true` if children
/// should be traversed, or `false` if this box is hidden, replaced, or an atomic SVG.
/// Returns `img` with its alpha scaled by an element's `opacity` (a copy only when needed).
fn with_opacity(
    img: &std::sync::Arc<crate::image::DecodedImage>,
    opacity: f32,
) -> std::sync::Arc<crate::image::DecodedImage> {
    if opacity >= 0.999 {
        return img.clone();
    }
    let mut pixels = img.rgba_pixels.clone();
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = (px[3] as f32 * opacity).round() as u8;
    }
    std::sync::Arc::new(crate::image::DecodedImage {
        width: img.width,
        height: img.height,
        rgba_pixels: pixels,
        natural: img.natural,
        vector: None,
        exif: img.exif,
    })
}

/// Groups a wrapped non-replaced `display: inline` box's descendant text runs and atomic inline
/// boxes by visual line so its background and border paint as tight per-line fragments instead of
/// one full-width union rectangle. Returns `None` when the inline fits on a single line (or is not
/// a non-replaced inline element).
fn inline_line_fragments(
    layout_box: &LayoutBox,
    style: &nirvana_style::values::ComputedValues,
) -> Option<Vec<(Rect, EdgeSizes)>> {
    use nirvana_style::values::Display;
    if style.display != Display::Inline || layout_box.is_replaced() {
        return None;
    }

    struct LineBand {
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    }

    fn add_rect(bands: &mut Vec<LineBand>, r: Rect) {
        if r.width() <= 0.0 && r.height() <= 0.0 {
            return;
        }
        let top = r.y();
        let bottom = r.bottom();
        let left = r.x();
        let right = r.right();
        for band in bands.iter_mut() {
            let overlaps = top < band.max_y - 1.0 && band.min_y < bottom - 1.0;
            let close_top = (top - band.min_y).abs() <= 4.0;
            if overlaps || close_top {
                band.min_x = band.min_x.min(left);
                band.min_y = band.min_y.min(top);
                band.max_x = band.max_x.max(right);
                band.max_y = band.max_y.max(bottom);
                return;
            }
        }
        bands.push(LineBand {
            min_x: left,
            min_y: top,
            max_x: right,
            max_y: bottom,
        });
    }

    fn collect_descendant_rects(b: &LayoutBox, bands: &mut Vec<LineBand>) {
        if !b.text_runs.is_empty() {
            for run in &b.text_runs {
                add_rect(bands, run.rect);
            }
            return;
        }
        if b.is_replaced()
            || matches!(
                b.display_mode,
                Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
            )
        {
            add_rect(bands, b.dimensions.border_box());
            return;
        }
        for child in &b.children {
            collect_descendant_rects(child, bands);
        }
    }

    let mut bands = Vec::new();
    collect_descendant_rects(layout_box, &mut bands);
    if bands.len() <= 1 {
        return None;
    }
    bands.sort_by(|a, b| a.min_y.total_cmp(&b.min_y));

    let pad = layout_box.dimensions.padding;
    let brd = layout_box.dimensions.border;
    let last_idx = bands.len() - 1;
    let fragments = bands
        .into_iter()
        .enumerate()
        .map(|(idx, band)| {
            let is_first = idx == 0;
            let is_last = idx == last_idx;
            let lp = if is_first { pad.left } else { 0.0 };
            let lb = if is_first { brd.left } else { 0.0 };
            let rp = if is_last { pad.right } else { 0.0 };
            let rb = if is_last { brd.right } else { 0.0 };
            let rect = Rect::new(
                band.min_x - lp - lb,
                band.min_y - pad.top - brd.top,
                (band.max_x - band.min_x).max(0.0) + lp + lb + rp + rb,
                (band.max_y - band.min_y).max(0.0) + pad.top + pad.bottom + brd.top + brd.bottom,
            );
            let widths = EdgeSizes::new(brd.top, rb, brd.bottom, lb);
            (rect, widths)
        })
        .collect();
    Some(fragments)
}

/// The display command for a box's border: the plain solid kinds when every painted
/// side is solid in one colour, a [`DisplayCommand::StyledBorder`] otherwise.
fn border_command(
    s: &nirvana_style::values::ComputedValues,
    rect: Rect,
    radius: nirvana_core::Radii,
    widths: EdgeSizes,
) -> Option<DisplayCommand> {
    let colors: [Rgba; 4] = std::array::from_fn(|i| s.fade(s.border_side_color(i)));
    styled_edges_command(rect, radius, widths, s.border_styles, colors)
}

/// `rect` grown to cover the border boxes of `layout_box`'s descendants, `depth` levels
/// down (boxes with no area are skipped).
fn descendant_bounds(layout_box: &LayoutBox, rect: Rect, depth: u32) -> Rect {
    if depth == 0 {
        return rect;
    }
    layout_box.children.iter().fold(rect, |acc, c| {
        if c.is_out_of_flow() || c.text_content.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return acc;
        }
        let b = c.dimensions.border_box();
        let acc = if b.width() > 0.0 && b.height() > 0.0 { acc.union(&b) } else { acc };
        descendant_bounds(c, acc, depth - 1)
    })
}

/// A border-like ring (a border or an outline) with a style and colour per side.
fn styled_edges_command(
    rect: Rect,
    radius: nirvana_core::Radii,
    widths: EdgeSizes,
    styles: [nirvana_style::values::BorderStyle; 4],
    colors: [Rgba; 4],
) -> Option<DisplayCommand> {
    use crate::border::{inset_color, BorderLine, BorderSide};
    use nirvana_style::values::BorderStyle;
    let w = [widths.top, widths.right, widths.bottom, widths.left];
    if w.iter().all(|v| *v <= 0.0) {
        return None;
    }
    // Border rings sit on whole device pixels, as in other engines: each edge rounds to
    // the nearest pixel, so a box at x = 122.5 and one sized to end there draw the same
    // border instead of two different anti-aliased halves.
    let rect = snap_rect(rect);
    let sides: [BorderSide; 4] = std::array::from_fn(|i| {
        let c = colors[i];
        let (color, line) = match styles[i] {
            BorderStyle::Dashed => (c, BorderLine::Dashed),
            BorderStyle::Dotted => (c, BorderLine::Dotted),
            BorderStyle::Double => (c, BorderLine::Double),
            BorderStyle::Groove => (c, BorderLine::Groove),
            BorderStyle::Ridge => (c, BorderLine::Ridge),
            BorderStyle::Inset => (inset_color(c, i, true), BorderLine::Solid),
            BorderStyle::Outset => (inset_color(c, i, false), BorderLine::Solid),
            _ => (c, BorderLine::Solid),
        };
        BorderSide { color, line }
    });
    let mut painted = (0..4).filter(|&i| w[i] > 0.0);
    let first = painted.next()?;
    let uniform = sides[first].line == BorderLine::Solid
        && painted.all(|i| sides[i] == sides[first]);
    if uniform {
        let color = sides[first].color;
        if color.a == 0 {
            return None;
        }
        return Some(if radius.max_radius() > 0.5 {
            DisplayCommand::RoundedBorder { rect, radius, widths, color }
        } else {
            DisplayCommand::Border { rect, widths, color }
        });
    }
    if (0..4).all(|i| w[i] <= 0.0 || sides[i].color.a == 0) {
        return None;
    }
    Some(DisplayCommand::StyledBorder { rect, radius, widths, sides })
}

/// Records where `layout_box` takes taps: its text runs for a box of text, otherwise its
/// border box. Nothing for `pointer-events: none` (a text box follows its element).
fn push_hit_boxes(
    layout_box: &LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
    style_tree: &StyleTree,
    dom: &DomTree,
    list: &mut DisplayList,
) {
    let Some(node) = layout_box.node_id() else { return };
    let style = style.or_else(|| dom.parent(node).and_then(|p| style_tree.get_style(p)));
    if style.is_some_and(|s| s.pointer_events_none || s.visibility_hidden) {
        return;
    }
    if !layout_box.text_runs.is_empty() {
        for run in &layout_box.text_runs {
            if run.rect.width() > 0.0 && run.rect.height() > 0.0 {
                list.push(DisplayCommand::HitBox { rect: run.rect, node });
            }
        }
        return;
    }
    let rect = layout_box.dimensions.border_box();
    if rect.width() > 0.0 && rect.height() > 0.0 {
        list.push(DisplayCommand::HitBox { rect, node });
    }
}

fn paint_box_self(
    layout_box: &LayoutBox,
    style_tree: &StyleTree,
    dom: &DomTree,
    images: &ImageMap,
    form_state: &FormState,
    list: &mut DisplayList,
) -> bool {
    let style = layout_box
        .pseudo_style()
        .or_else(|| layout_box.node_id().and_then(|id| style_tree.get_style(id)));

    if style.is_some_and(|s| s.opacity <= 0.001) {
        return false;
    }
    // `visibility: hidden` hides this box only: a descendant that sets
    // `visibility: visible` still paints and takes taps (CSS 2 §11.2).
    if style.is_some_and(|s| s.visibility_hidden) {
        return true;
    }
    push_hit_boxes(layout_box, style, style_tree, dom, list);

    // 1. Paint box-shadow BEHIND background, then background, gradient, and borders (CSS Backgrounds 3)
    if let Some(s) = style {
        let bbox = layout_box.dimensions.border_box();
        let eff_radius = s.resolved_radii(bbox.width(), bbox.height());

        // Outer shadows paint behind the background, the last layer first (the first
        // layer is on top). CSS Backgrounds 3 §7.1.
        if let Some(layers) = &s.box_shadows {
            for l in layers.iter().rev().filter(|l| !l.inset) {
                let color = s.fade(l.color.unwrap_or(s.color));
                if color.a == 0 {
                    continue;
                }
                list.push(DisplayCommand::BoxShadow {
                    rect: bbox,
                    radius: eff_radius,
                    offset_x: l.offset_x,
                    offset_y: l.offset_y,
                    blur: l.blur,
                    spread: l.spread,
                    color,
                    inset: false,
                });
            }
        }

        let done = BACKDROP_DONE.with(|d| d.get() == layout_box.node_id() && d.replace(None).is_some());
        if !done && let Some(cmd) = backdrop_command(layout_box, s, dom) {
            list.push(cmd);
        }

        // Only a box that paints a background or a border needs its line fragments, which
        // walk its whole subtree: skipping the rest keeps deep inline nesting linear.
        let brd = layout_box.dimensions.border;
        let on_canvas = layout_box.pseudo_style().is_none()
            && layout_box.node_id().is_some()
            && CANVAS_BG_NODE.with(|c| c.get()) == layout_box.node_id();
        let paints_box = (!on_canvas && has_background(s))
            || brd.top > 0.0
            || brd.right > 0.0
            || brd.bottom > 0.0
            || brd.left > 0.0;
        if !paints_box {
        } else if let Some(fragments) = inline_line_fragments(layout_box, s) {
            let paint_bg = !s.background_clip_text && !on_canvas;
            let (layers, color_clip) = s.background_layers();
            let bg = (paint_bg && s.background_color.a > 0).then(|| s.fade(s.background_color));
            let pad = layout_box.dimensions.padding;
            for (frag_rect, frag_b) in fragments {
                let frag_radius = s.resolved_radii(frag_rect.width(), frag_rect.height());
                let geo = box_geometry_from_border(frag_rect, frag_radius, frag_b, pad);
                if paint_bg {
                    paint_background(list, s, &geo, &layers, color_clip, bg, images);
                }
                if let Some(cmd) = border_command(s, frag_rect, frag_radius, frag_b) {
                    list.push(cmd);
                }
            }
        } else {
            if !s.background_clip_text && !on_canvas {
                let (layers, color_clip) = s.background_layers();
                let bg = (s.background_color.a > 0).then(|| s.fade(s.background_color));
                let geo = box_geometry_from_border(
                    bbox,
                    eff_radius,
                    layout_box.dimensions.border,
                    layout_box.dimensions.padding,
                );
                paint_background(list, s, &geo, &layers, color_clip, bg, images);
            }
            let b = layout_box.dimensions.border;
            if let Some(cmd) = border_command(s, bbox, eff_radius, b) {
                list.push(cmd);
            }
        }

        // Inset shadows paint above the background, inside the padding box.
        if let Some(layers) = &s.box_shadows
            && layers.iter().any(|l| l.inset)
        {
            let pbox = layout_box.dimensions.padding_box();
            let b = layout_box.dimensions.border;
            let inner_radius = eff_radius.inset(b.top, b.right, b.bottom, b.left);
            for l in layers.iter().rev().filter(|l| l.inset) {
                let color = s.fade(l.color.unwrap_or(s.color));
                if color.a == 0 {
                    continue;
                }
                list.push(DisplayCommand::BoxShadow {
                    rect: pbox,
                    radius: inner_radius,
                    offset_x: l.offset_x,
                    offset_y: l.offset_y,
                    blur: l.blur,
                    spread: l.spread,
                    color,
                    inset: true,
                });
            }
        }

        // CSS UI `outline` painted outside the border box without affecting layout geometry
        if s.outline_width > 0.05
            && !matches!(
                s.outline_style,
                nirvana_style::values::BorderStyle::None | nirvana_style::values::BorderStyle::Hidden
            )
        {
            let ow = s.outline_width;
            // `outline-offset: inset` draws the outline just inside the border box.
            let expand = if s.outline_offset_inset { 0.0 } else { ow + s.outline_offset };
            // An `auto` (focus-ring) outline goes round the content that overflows the
            // box too, as browsers draw it.
            let bbox = if s.outline_auto && !s.is_scroll_container() && !s.outline_offset_inset {
                descendant_bounds(layout_box, bbox, 3)
            } else {
                bbox
            };
            let orect = Rect::new(
                bbox.x() - expand,
                bbox.y() - expand,
                (bbox.width() + expand * 2.0).max(0.0),
                (bbox.height() + expand * 2.0).max(0.0),
            );
            let o_color = s.fade(match s.outline_color {
                Some(c) => c,
                None if s.outline_auto && s.outline_color_auto => s.accent_color.unwrap_or(s.color),
                None => s.color,
            });
            let ow_edges = EdgeSizes::new(ow, ow, ow, ow);
            // The outline follows the border's curves, grown by its distance from them.
            let e = expand.max(0.0);
            let radius = nirvana_core::Radii(eff_radius.0.map(|(x, y)| if x > 0.0 && y > 0.0 { (x + e, y + e) } else { (0.0, 0.0) }));
            if let Some(cmd) =
                styled_edges_command(orect, radius, ow_edges, [s.outline_style; 4], [o_color; 4])
            {
                list.push(cmd);
            }
        }
    }

    // 3. Paint image if this is an <img> element with decoded image asset, or inline <svg>
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("svg"))
        // `content-visibility: hidden` skips the contents: they are not drawn.
        && style.is_none_or(|s| s.content_visibility != nirvana_style::values::ContentVisibility::Hidden)
    {
        let rect = layout_box.dimensions.content;
        let current_color = style.map(|s| s.color).unwrap_or_else(|| Rgba::new(0, 0, 0, 255));
        let paint = |nid: NodeId| {
            style_tree
                .get_style(nid)
                .map(|s| (s.svg_fill.clone(), s.svg_stroke.clone(), s.svg_stop_color.clone()))
                .unwrap_or((None, None, None))
        };
        let xform = |nid: NodeId| {
            let Some(s) = style_tree.get_style(nid) else { return crate::svg::SvgCssProps::default() };
            let ops = if !s.transform_ops.is_empty() {
                Some(s.transform_ops.clone())
            } else if !s.transform.is_identity() {
                let t = s.transform;
                Some(vec![
                    nirvana_style::effects::TransformOp::Translate(
                        nirvana_style::values::Length::Px(t.tx),
                        nirvana_style::values::Length::Px(t.ty),
                        0.0,
                    ),
                    nirvana_style::effects::TransformOp::Scale(t.scale_x, t.scale_y, 1.0),
                ])
            } else {
                None
            };
            let mut decls = s.svg_decls.clone();
            // The text inside takes the page's font: the outer `<svg>` passes on what it
            // inherits, and an element inside passes on what page CSS changed on it.
            let parent = dom.parent(nid).and_then(|p| style_tree.get_style(p));
            let changed = |same: bool| nid == id || !same;
            if changed(parent.is_some_and(|p| (p.font_size - s.font_size).abs() < 0.01)) {
                decls.push(("font-size".to_string(), format!("{}px", s.font_size)));
            }
            if changed(parent.is_some_and(|p| p.font_family == s.font_family)) {
                decls.push(("font-family".to_string(), s.font_family.join(",")));
            }
            if changed(parent.is_some_and(|p| p.font_weight == s.font_weight)) {
                decls.push(("font-weight".to_string(), s.font_weight.to_string()));
            }
            if changed(parent.is_some_and(|p| p.font_style_italic == s.font_style_italic)) {
                decls.push(("font-style".to_string(), if s.font_style_italic { "italic" } else { "normal" }.to_string()));
            }
            crate::svg::SvgCssProps {
                ops,
                origin: s.transform_origin_set.then_some(s.transform_origin),
                transform_box: s.transform_box,
                decls,
            }
        };
        if let Some(img) =
            crate::svg::rasterize_svg_dom_css(dom, id, rect.width(), rect.height(), current_color, &paint, &xform)
        {
            let opacity = style.map(|s| s.opacity).unwrap_or(1.0);
            list.push(DisplayCommand::DrawImage {
                rect,
                image: with_opacity(&std::sync::Arc::new(img), opacity),
            });
        }
        return false;
    }

    // A script-drawn <canvas>: its bitmap sits in the image map under its canvas key.
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("canvas"))
    {
        if let Some(img) = dom
            .get_attribute(id, "data-nirvana-canvas")
            .and_then(|key| images.get(key.trim()))
        {
            let opacity = style.map(|s| s.opacity).unwrap_or(1.0);
            list.push(DisplayCommand::DrawImage {
                rect: layout_box.dimensions.content,
                image: with_opacity(img, opacity),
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
        let unturned = img_opt.filter(|_| style.is_some_and(|s| s.image_orientation_none)).map(crate::image::without_orientation);
        let img_opt = unturned.as_ref().or(img_opt);
        if let Some(img) = img_opt {
            let box_rect = layout_box.dimensions.content;
            let fit = style
                .map(|s| s.object_fit)
                .unwrap_or(nirvana_style::values::ObjectFit::Fill);
            let bw = box_rect.width().max(1.0);
            let bh = box_rect.height().max(1.0);

            // Size of the drawn image for each `object-fit`, then placed by `object-position`
            // (CSS Images 3 §5.5–5.6). An SVG may lack a natural width, height or ratio;
            // the default sizing algorithm against the content box fills those in.
            use nirvana_style::background::{BgSize, SizeAxis};
            let nat = crate::background::Natural::of(img);
            let sized = |size| crate::background::tile_size_natural(size, bw, bh, nat);
            let (dw, dh) = match fit {
                nirvana_style::values::ObjectFit::Fill => (bw, bh),
                nirvana_style::values::ObjectFit::Contain => sized(BgSize::Contain),
                nirvana_style::values::ObjectFit::Cover => sized(BgSize::Cover),
                nirvana_style::values::ObjectFit::None => sized(BgSize::Axes(SizeAxis::Auto, SizeAxis::Auto)),
                nirvana_style::values::ObjectFit::ScaleDown => {
                    let (nw, nh) = sized(BgSize::Axes(SizeAxis::Auto, SizeAxis::Auto));
                    let (cw, ch) = sized(BgSize::Contain);
                    if cw * ch < nw * nh { (cw, ch) } else { (nw, nh) }
                }
            };
            let pos = style.map(|s| s.object_position).unwrap_or_default();
            let draw_rect = Rect::new(
                box_rect.x() + pos.x.resolve(bw, dw),
                box_rect.y() + pos.y.resolve(bh, dh),
                dw,
                dh,
            );
            let spills = draw_rect.x() < box_rect.x() - 0.5
                || draw_rect.y() < box_rect.y() - 0.5
                || draw_rect.right() > box_rect.right() + 0.5
                || draw_rect.bottom() > box_rect.bottom() + 0.5;
            // Replaced content is clipped to the content box (`overflow: clip` in the UA
            // sheet) unless the page sets `overflow: visible` on the element.
            let visible = style.is_some_and(|s| s.overflow_visible_declared);
            let needs_clip = spills && !visible;

            // A replaced element's content is always clipped to its own rounded border
            // box (`img { border-radius: 50% }` avatars), with or without `overflow`.
            let bbox = layout_box.dimensions.border_box();
            let radius = style
                .map(|s| s.resolved_radii(bbox.width(), bbox.height()))
                .unwrap_or_default();
            let rounded = radius.max_radius() > 0.5;
            if rounded {
                list.push(DisplayCommand::PushRoundedClip { rect: bbox, radius });
            }
            if needs_clip {
                list.push(DisplayCommand::PushClip { rect: box_rect });
            }
            list.push(DisplayCommand::DrawImage {
                rect: draw_rect,
                // An SVG is drawn again at the shown size, so it stays sharp.
                image: with_opacity(
                    &crate::svg::vector_raster(img, draw_rect.width(), draw_rect.height()),
                    style.map(|s| s.opacity).unwrap_or(1.0),
                ),
            });
            if needs_clip {
                list.push(DisplayCommand::PopClip);
            }
            if rounded {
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
                rtl: false,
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
                // Posters are letterboxed inside the player box (object-fit: contain).
                list.push(DisplayCommand::SolidColor { rect, color: Rgba::new(0, 0, 0, 255) });
                let (iw, ih) = (img.width as f32, img.height as f32);
                let fitted = if iw > 0.0 && ih > 0.0 {
                    let scale = (rect.width() / iw).min(rect.height() / ih);
                    let (w, h) = (iw * scale, ih * scale);
                    Rect::new(rect.x() + (rect.width() - w) * 0.5, rect.y() + (rect.height() - h) * 0.5, w, h)
                } else {
                    rect
                };
                list.push(DisplayCommand::DrawImage { rect: fitted, image: img.clone() });
            } else {
                list.push(DisplayCommand::RoundedRect { rect, radius: nirvana_core::Radii::uniform(8.0), color: Rgba::new(15, 23, 42, 255) });
            }
            let badge_d = rect.width().min(rect.height()).clamp(28.0, 56.0);
            let bx = rect.x() + (rect.width() - badge_d) * 0.5;
            let by = rect.y() + (rect.height() - badge_d) * 0.5;
            list.push(DisplayCommand::DrawImage {
                rect: Rect::new(bx, by, badge_d, badge_d),
                image: play_badge_image(),
            });
        }
    }

    // 3b'. Paint a video embed (`<iframe>` of YouTube, Vimeo, Spotify ...) as a player card:
    // the frame's own page doesn't run here, so without this the embed was an empty hole.
    // A tap opens the video (see the Android hit test).
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("iframe"))
        && let Some(embed) = ["src", "data-src", "data-lazy-src"]
            .iter()
            .filter_map(|a| dom.get_attribute(id, a))
            .find_map(nirvana_core::media_embed::media_embed)
    {
        let rect = layout_box.dimensions.content;
        if rect.width() > 8.0 && rect.height() > 8.0 {
            let surface = if embed.audio { Rgba::new(24, 24, 27, 255) } else { Rgba::new(15, 15, 15, 255) };
            list.push(DisplayCommand::SolidColor { rect, color: surface });
            if let Some(img) = embed.thumbnail_url.as_deref().and_then(|u| images.get(u)) {
                // object-fit: cover, which also crops the letterbox bars of 4:3 thumbnails.
                let (iw, ih) = (img.width as f32, img.height as f32);
                if iw > 0.0 && ih > 0.0 {
                    let scale = (rect.width() / iw).max(rect.height() / ih);
                    let (w, h) = (iw * scale, ih * scale);
                    list.push(DisplayCommand::PushClip { rect });
                    list.push(DisplayCommand::DrawImage {
                        rect: Rect::new(rect.x() + (rect.width() - w) * 0.5, rect.y() + (rect.height() - h) * 0.5, w, h),
                        image: img.clone(),
                    });
                    list.push(DisplayCommand::PopClip);
                }
            }
            let badge_d = rect.width().min(rect.height()).clamp(28.0, 64.0);
            list.push(DisplayCommand::DrawImage {
                rect: Rect::new(
                    rect.x() + (rect.width() - badge_d) * 0.5,
                    rect.y() + (rect.height() - badge_d) * 0.5,
                    badge_d,
                    badge_d,
                ),
                image: play_badge_image(),
            });
            // The site's name in the corner, on a dark pill so it reads over any thumbnail.
            let label = dom
                .get_attribute(id, "title")
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.chars().count() <= 80)
                .map(|t| format!("{} · {t}", embed.provider))
                .unwrap_or_else(|| embed.provider.to_string());
            let font = nirvana_font::default_resolved();
            let font_size = 13.0;
            let max_w = (rect.width() - 24.0).max(0.0);
            let mut text = label;
            while !text.is_empty() && nirvana_font::measure_run(&font, &text, font_size, 0.0) > max_w {
                text.pop();
            }
            if max_w > 30.0 && rect.height() > 60.0 && !text.is_empty() {
                let tw = nirvana_font::measure_run(&font, &text, font_size, 0.0);
                let pill = Rect::new(rect.x() + 8.0, rect.y() + rect.height() - 30.0, tw + 16.0, 22.0);
                list.push(DisplayCommand::RoundedRect { rect: pill, radius: nirvana_core::Radii::uniform(11.0), color: Rgba::new(0, 0, 0, 170) });
                list.push(DisplayCommand::Text {
                    text,
                    origin: nirvana_core::geometry::Point::new(pill.x() + 8.0, pill.y() + 3.0),
                    color: Rgba::new(255, 255, 255, 255),
                    font_size,
                    font,
                    letter_spacing: 0.0,
                    underline: false,
                    rtl: false,
                });
            }
        }
    }

    // 3c. Paint an `<audio controls>` bar: a dark pill with a play badge. Tapping it
    // hands the address to the platform player, exactly like `<video>`.
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("audio"))
        && dom.get_attribute(id, "controls").is_some()
    {
        let rect = layout_box.dimensions.content;
        if rect.width() > 8.0 && rect.height() > 8.0 {
            list.push(DisplayCommand::RoundedRect {
                rect,
                radius: nirvana_core::Radii::uniform(12.0),
                color: Rgba::new(24, 24, 27, 255),
            });
            let badge_d = rect.height().min(24.0);
            let bx = rect.x() + 12.0;
            let by = rect.y() + (rect.height() - badge_d) * 0.5;
            list.push(DisplayCommand::DrawImage {
                rect: Rect::new(bx, by, badge_d, badge_d),
                image: play_badge_image(),
            });
        }
    }

    // 4a. Checkboxes, radios, sliders, colour wells, <progress> and <meter> draw their
    // native widget over the border box (their fallback content is not shown).
    if layout_box.pseudo_style().is_none()
        && let Some(id) = layout_box.node_id()
        && let Some(s) = style
        && let Some(widget) = crate::native_controls::native_widget(dom, id, s)
    {
        crate::native_controls::paint_native(list, dom, id, s, &widget, layout_box.dimensions.border_box());
        return false;
    }
    // A meter or progress bar in its primitive look still shows how full it is.
    if layout_box.pseudo_style().is_none()
        && let Some(id) = layout_box.node_id()
        && let Some(s) = style
        && s.appearance_none
        && let Some((rect, color)) = crate::native_controls::primitive_value_bar(dom, id, s, layout_box.dimensions.content)
    {
        list.push(DisplayCommand::SolidColor { rect, color: s.fade(color) });
        return false;
    }

    // 4. Paint Form Controls: <input>, <textarea>, <button>, <select>
    if let Some(id) = layout_box.node_id()
        && dom.node_type(id) == Some(NodeType::Element)
        && let Some(tag) = dom.tag_name(id)
    {
        let is_input = tag.eq_ignore_ascii_case("input");
        let is_textarea = tag.eq_ignore_ascii_case("textarea");
        let is_button = tag.eq_ignore_ascii_case("button") && layout_box.is_replaced();
        let is_select = tag.eq_ignore_ascii_case("select");

        if is_input || is_textarea || is_button || is_select {
            let is_focused = form_state.focused_node == Some(id);
            let font_size = style.map(|s| s.font_size).unwrap_or(16.0);

            let (raw_text, cursor_idx, selection_opt) = if is_select {
                (layout_box.text_content.clone().unwrap_or_default(), 0, None)
            } else if let Some(state) = form_state
                .inputs
                .get(&id)
                // A value that script set since the last keystroke wins over the edit buffer.
                .filter(|st| dom.dirty_control_value(id).is_none_or(|v| v == st.0))
            {
                (state.0.clone(), state.1, state.2)
            } else if let Some(val) = dom.dirty_control_value(id) {
                (val.to_string(), val.chars().count(), None)
            } else if let Some(val) = dom.get_attribute(id, "value") {
                (val.to_string(), val.chars().count(), None)
            } else {
                let mut child_text = collect_text_recursive(dom, id);
                if is_button && !style.is_some_and(|s| s.white_space.preserves_spaces() || s.white_space.preserves_newlines()) {
                    child_text = child_text.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
                }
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

            // Selection Highlight (a textarea's is drawn per line with its text)
            if let Some((sel_start, sel_end)) = selection_opt.filter(|_| !is_textarea) {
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
            let glyph_h = face.rounded_ascent(font_size) + face.rounded_descent(font_size);
            let v_center_y = if !is_textarea && content_rect.height() > glyph_h {
                content_rect.origin.y + (content_rect.height() - glyph_h) * 0.5
            } else {
                content_rect.origin.y
            };
            // A textarea's value wraps (`white-space: pre-wrap`): lines break at newlines
            // and, past its width, after the last space (or inside a word too long for a
            // line). Drawn as one run it went off the right edge while you typed.
            let ta_line_h = style
                .map(|s| s.line_height)
                .filter(|lh| *lh > 0.0)
                .unwrap_or_else(|| glyph_h.max(font_size * 1.15));
            let ta_lines: Vec<(usize, String)> = if is_textarea {
                wrap_textarea_text(&display_text, content_rect.width(), |c| {
                    nirvana_font::measure_run(&font, c.encode_utf8(&mut [0u8; 4]), font_size, letter_spacing)
                })
            } else {
                Vec::new()
            };
            // The line the caret is on, and how far the text scrolls up to keep it in view.
            let ta_caret_line = if is_textarea {
                let idx = cursor_idx.min(display_text.chars().count());
                ta_lines.iter().rposition(|(start, _)| *start <= idx).unwrap_or(0)
            } else {
                0
            };
            let ta_scroll = if is_textarea && is_focused {
                ((ta_caret_line as f32 + 1.0) * ta_line_h - content_rect.height()).max(0.0)
            } else {
                0.0
            };
            let is_submit_btn = is_button || (is_input && dom.get_attribute(id, "type").is_some_and(|t| {
                t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("button") || t.eq_ignore_ascii_case("reset")
            }));
            let mut clip_rect = layout_box.dimensions.padding_box();
            // A select's text stops short of its arrow.
            let select_arrow = is_select && !style.is_some_and(|s| s.appearance_none);
            let select_rtl = style.is_some_and(|s| s.direction == nirvana_style::values::Direction::Rtl);
            if select_arrow {
                let space = nirvana_layout::tree_builder::SELECT_ARROW_SPACE.min(clip_rect.width());
                clip_rect = if select_rtl {
                    Rect::new(clip_rect.x() + space, clip_rect.y(), clip_rect.width() - space, clip_rect.height())
                } else {
                    Rect::new(clip_rect.x(), clip_rect.y(), clip_rect.width() - space, clip_rect.height())
                };
            }
            let text_indent = style
                .map(|s| match s.text_indent {
                    nirvana_style::values::Length::Px(p) => p,
                    nirvana_style::values::Length::Percent(pct) => content_rect.width() * pct / 100.0,
                    nirvana_style::values::Length::Calc(c) => c.resolve(content_rect.width()),
                    nirvana_style::values::Length::Auto => 0.0,
                })
                .unwrap_or(0.0);
            list.push(DisplayCommand::PushClip { rect: clip_rect });
            if is_textarea && !display_text.is_empty() {
                let glyph_dy = ((ta_line_h - glyph_h) * 0.5).max(0.0);
                for (i, (start, line)) in ta_lines.iter().enumerate() {
                    let top = content_rect.origin.y + i as f32 * ta_line_h - ta_scroll;
                    if line.is_empty() || top + ta_line_h < clip_rect.y() || top > clip_rect.bottom() {
                        continue;
                    }
                    if let Some((a, b)) = selection_opt {
                        let n = line.chars().count();
                        let (lo, hi) = (a.min(b).saturating_sub(*start).min(n), a.max(b).saturating_sub(*start).min(n));
                        if lo < hi {
                            let pre: String = line.chars().take(lo).collect();
                            let sel: String = line.chars().skip(lo).take(hi - lo).collect();
                            let x = content_rect.origin.x + nirvana_font::measure_run(&font, &pre, font_size, letter_spacing);
                            list.push(DisplayCommand::TextSelection {
                                rect: Rect::new(x, top, nirvana_font::measure_run(&font, &sel, font_size, letter_spacing), ta_line_h),
                                color: Rgba::new(180, 215, 255, 128),
                            });
                        }
                    }
                    list.push(DisplayCommand::Text {
                        text: line.clone(),
                        origin: Point::new(content_rect.origin.x + if i == 0 { text_indent } else { 0.0 }, top + glyph_dy),
                        color: text_color,
                        font_size,
                        font: font.clone(),
                        letter_spacing,
                        underline: false,
                        rtl: false,
                    });
                }
            } else if !display_text.is_empty() {
                let text_w = nirvana_font::measure_run(&font, &display_text, font_size, letter_spacing);
                let text_x = if is_submit_btn && content_rect.width() > text_w {
                    content_rect.origin.x + (content_rect.width() - text_w) * 0.5
                } else {
                    content_rect.origin.x
                } + text_indent;
                if text_x + text_w > clip_rect.x() && text_x < clip_rect.right() {
                    list.push(DisplayCommand::Text {
                        text: display_text.clone(),
                        origin: Point::new(text_x, v_center_y),
                        color: text_color,
                        font_size,
                        font: font.clone(),
                        letter_spacing,
                        underline: false,
                        rtl: false,
                    });
                }
                // The keyboard's word in progress is underlined in the text colour.
                if let Some((_, start, len)) = form_state.composition.filter(|c| c.0 == id && is_focused && !is_password)
                    && len > 0
                {
                    let before: String = display_text.chars().take(start).collect();
                    let word: String = display_text.chars().skip(start).take(len).collect();
                    let x = text_x + nirvana_font::measure_run(&font, &before, font_size, letter_spacing);
                    let w = nirvana_font::measure_run(&font, &word, font_size, letter_spacing);
                    let thickness = (font_size / 14.0).clamp(1.0, 3.0);
                    let y = v_center_y + face.rounded_ascent(font_size) + thickness;
                    list.push(DisplayCommand::SolidColor {
                        rect: Rect::new(x, y, w, thickness),
                        color: text_color,
                    });
                }
            } else if let Some(placeholder) = dom.get_attribute(id, "placeholder") && !placeholder.is_empty() {
                let ph_style = style_tree.pseudo_style(id, nirvana_style::compute::PseudoKind::Placeholder);
                let visible = ph_style.is_none_or(|ps| {
                    !ps.visibility_hidden && ps.display != nirvana_style::values::Display::None
                });
                let ph_color = ph_style
                    .map(|ps| ps.painted_color())
                    .unwrap_or(Rgba::new(115, 120, 130, 255));
                if visible && ph_color.a > 0 {
                    list.push(DisplayCommand::Text {
                        text: placeholder.to_string(),
                        origin: Point::new(content_rect.origin.x + text_indent, v_center_y),
                        color: ph_color,
                        font_size,
                        font: font.clone(),
                        letter_spacing,
                        underline: false,
                        rtl: false,
                    });
                }
            }
            list.push(DisplayCommand::PopClip);
            if select_arrow {
                crate::native_controls::paint_select_arrow(list, layout_box.dimensions.border_box(), text_color, select_rtl);
            }

            // The caret of a focused text control, in `caret-color` (the text colour for
            // `auto`); a transparent caret-color hides it. The focus ring is the
            // `:focus-visible` outline, which the page's CSS can turn off.
            let caret_color = style.and_then(|s| s.caret_color).unwrap_or(text_color);
            if is_focused && !is_button && !is_select && caret_color.a > 0 {
                let bounded_idx = cursor_idx.min(display_text.chars().count());
                let (caret_x, caret_y, caret_h) = if is_textarea {
                    let (start, line) = ta_lines.get(ta_caret_line).cloned().unwrap_or_default();
                    let prefix: String = line.chars().take(bounded_idx.saturating_sub(start)).collect();
                    (
                        content_rect.origin.x + nirvana_font::measure_run(&font, &prefix, font_size, letter_spacing),
                        content_rect.origin.y + ta_caret_line as f32 * ta_line_h - ta_scroll,
                        ta_line_h,
                    )
                } else {
                    let prefix: String = display_text.chars().take(bounded_idx).collect();
                    (
                        layout_box.dimensions.content.origin.x + nirvana_font::measure_run(&font, &prefix, font_size, letter_spacing),
                        layout_box.dimensions.content.origin.y + 2.0,
                        (layout_box.dimensions.content.height() - 4.0).max(14.0),
                    )
                };

                list.push(DisplayCommand::Caret {
                    rect: Rect::new(caret_x, caret_y, 1.5, caret_h),
                    color: caret_color,
                });
            }
        }
    }

    // 4b. Generated content (`::before` / `::after`) boxes paint their own runs.
    if let Some(pseudo) = layout_box.pseudo_style() {
        let color = pseudo.painted_color();
        for run in &layout_box.text_runs {
            let face = &run.font.face.font;
            let half_leading = (run.rect.height() - (face.ascent(run.font_size) - face.descent(run.font_size)).max(run.font_size)) * 0.5;
            list.push(DisplayCommand::Text {
                text: run.text.clone(),
                origin: Point::new(run.rect.origin.x, run.rect.origin.y + half_leading),
                color,
                font_size: run.font_size,
                font: run.font.clone(),
                letter_spacing: run.letter_spacing,
                underline: pseudo.text_decoration_underline,
                rtl: pseudo.direction == nirvana_style::values::Direction::Rtl,
            });
        }
        // A block-level pseudo keeps its text in an anonymous child box.
        return !layout_box.children.is_empty();
    }

    // 5. Paint text content from laid-out per-line TextRuns (or fallback trimmed text)
    if let BoxType::InlineNode(id) = layout_box.box_type
        && dom.node_type(id) == Some(NodeType::Text)
    {
        let mut text_color = Rgba::new(0, 0, 0, 255);
        let mut text_font_size = 16.0;
        let mut underline = false;
        let mut rtl = false;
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
                rtl = s.direction == nirvana_style::values::Direction::Rtl;
                text_shadow = s.text_shadow.map(|(sx, sy, sb, sc)| (sx, sy, sb, s.fade(sc)));
                break;
            }
            curr = dom.parent(node_id);
        }

        // With a set `line-height`, the line's baseline comes from the element's first
        // available font (layout puts it there); glyphs from a fallback font sit on it.
        let primary = text_line_font(dom, style_tree, id);
        if !layout_box.text_runs.is_empty() {
            for (run_index, run) in layout_box.text_runs.iter().enumerate() {
                if let Some(find) = form_state.find.as_ref()
                    && !rtl
                {
                    // The font's box, not the whole line, as browsers highlight.
                    let f = &run.font.face.font;
                    let content_h = (f.ascent(run.font_size) - f.descent(run.font_size)).max(run.font_size).min(run.rect.height());
                    let top = run.rect.origin.y + (run.rect.height() - content_h) * 0.5;
                    for start in find_matches(&run.text, &find.query) {
                        let before: String = run.text.chars().take(start).collect();
                        let word: String = run.text.chars().skip(start).take(find.query.len()).collect();
                        let x = run.rect.origin.x + nirvana_font::measure_run(&run.font, &before, run.font_size, run.letter_spacing);
                        let w = nirvana_font::measure_run(&run.font, &word, run.font_size, run.letter_spacing);
                        let active = find.active == Some((id, run_index, start));
                        list.push(DisplayCommand::SolidColor {
                            rect: Rect::new(x, top, w.max(1.0), content_h),
                            color: if active { FIND_ACTIVE } else { FIND_MATCH },
                        });
                    }
                }
                let face = &run.font.face.font;
                let pface = primary.as_ref().map_or(face, |f| &f.face.font);
                // Negative when the line height is less than the font's content area: the
                // glyphs then overflow their line box (CSS 2.1 §10.8.1).
                let half_leading = (run.rect.height() - (pface.ascent(run.font_size) - pface.descent(run.font_size)).max(run.font_size)) * 0.5;
                let baseline_dy = pface.ascent(run.font_size) - face.ascent(run.font_size);
                let text_origin = Point::new(run.rect.origin.x, run.rect.origin.y + half_leading + baseline_dy);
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
                        rtl,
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
                    rtl,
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
                let line_h = font.face.font.normal_line_height(text_font_size);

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
                        rtl,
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
                || (t.eq_ignore_ascii_case("button") && layout_box.is_replaced())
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

/// The size a marker image is drawn at: its natural size, with any missing side taken
/// from its ratio or the 1em default object size (CSS Images 3 §4.3).
fn marker_image_size(img: &crate::image::DecodedImage, em: f32) -> (f32, f32) {
    let Some(v) = img.vector.as_deref() else {
        return img.natural.unwrap_or((img.width as f32, img.height as f32));
    };
    match (v.width, v.height, v.ratio.filter(|r| *r > 0.0)) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some(r)) => (w, w / r),
        (None, Some(h), Some(r)) => (h * r, h),
        (Some(w), None, None) => (w, em),
        (None, Some(h), None) => (em, h),
        (None, None, Some(r)) => if r >= 1.0 { (em, em / r) } else { (em * r, em) },
        (None, None, None) => (em, em),
    }
}

/// Paints an outside list marker (CSS Lists 3 §3.1): the `::marker` text the counters
/// walk produced (bullet, number in any counter style, or a string), or the
/// `list-style-image`, hanging in the margin before the item's first line.
fn paint_list_marker(
    layout_box: &LayoutBox,
    style: Option<&nirvana_style::values::ComputedValues>,
    images: &ImageMap,
    list: &mut DisplayList,
) {
    let Some(marker) = layout_box.list_marker.as_deref() else { return };
    let Some(id) = layout_box.node_id() else { return };
    let mstyle = marker.style.as_ref();
    if mstyle.visibility_hidden || style.is_some_and(|s| s.visibility_hidden) {
        return;
    }
    let content = layout_box.dimensions.content;
    let font_size = mstyle.font_size;
    let line_h = if mstyle.line_height > 0.0 { mstyle.line_height } else { font_size * 1.2 };
    // The marker hangs off the list item's inline start, which the item's direction sets;
    // the marker's own `direction` only orders its text (CSS Lists 3 §3.1).
    let rtl = style.is_some_and(|s| s.direction == nirvana_style::values::Direction::Rtl);
    // It hangs outside the item's border box, or beside the floats that push its first
    // line in.
    let border = layout_box.dimensions.border_box();
    let x = if marker.float_inset > 0.0 { content.x() + marker.float_inset } else { border.x() };
    let rtl_x = if marker.float_inset > 0.0 { content.x() + content.width() - marker.float_inset } else { border.x() + border.width() };
    let top = content.y();
    // An image with no natural size is drawn at the marker's default size, 1em square
    // (CSS Lists 3 §3.3); a gradient is one such image.
    if let Some(src) = marker.image.as_deref()
        && nirvana_style::lists::is_gradient_image(src)
        && let Some(mut gradient) = nirvana_css::parser::parse_gradient(src)
    {
        gradient.resolve_lengths(font_size, font_size, 8.0, 6.0);
        let gap = font_size * 0.5;
        let baseline = top + (line_h + font_size * 0.8) / 2.0;
        let rect = Rect::new(x - gap - font_size, (baseline - font_size).max(top - font_size), font_size, font_size);
        if !mstyle.pointer_events_none {
            list.push(DisplayCommand::HitBox { rect, node: id });
        }
        list.push(DisplayCommand::Gradient { rect, gradient });
        return;
    }
    let marker_img = marker.image.as_deref().and_then(|url| images.get(url.trim())).map(|img| {
        if mstyle.image_orientation_none { crate::image::without_orientation(img) } else { img.clone() }
    });
    if let Some(img) = marker_img.as_ref() {
        let (w, h) = marker_image_size(img, font_size);
        if w > 0.0 && h > 0.0 {
            // The image sits on the first line's baseline, a space's width before the text.
            let gap = font_size * 0.5;
            let baseline = top + (line_h + font_size * 0.8) / 2.0;
            let rect = Rect::new(x - gap - w, (baseline - h).max(top - h), w, h);
            if !mstyle.pointer_events_none {
                list.push(DisplayCommand::HitBox { rect, node: id });
            }
            list.push(DisplayCommand::DrawImage { rect, image: img.clone() });
            return;
        }
    }
    if marker.text.is_empty() {
        return;
    }
    let font = &mstyle.font;
    let width = nirvana_font::measure_run(font, &marker.text, font_size, mstyle.letter_spacing);
    if width <= 0.0 {
        return;
    }
    // CSS Lists 3 §3.1 / CSS 2.1 §12.5.1: the marker sits on the baseline of the item's
    // first line. Drawn from the line's top it sat half a leading too high (and higher
    // still beside a larger first line).
    let mface = &font.face.font;
    let m_ascent = mface.ascent(font_size);
    let baseline = first_text_baseline(layout_box).unwrap_or_else(|| {
        let content_h = (m_ascent - mface.descent(font_size)).max(font_size);
        top + (line_h - content_h) * 0.5 + m_ascent
    });
    let glyph_top = baseline - m_ascent;
    let origin = if rtl {
        Point::new(rtl_x, glyph_top)
    } else {
        Point::new(x - width, glyph_top)
    };
    // The marker box belongs to its list item (CSS Lists §3.1), so a tap or
    // `elementFromPoint` on an outside bullet lands on the `<li>`, not the list around it.
    if !mstyle.pointer_events_none {
        list.push(DisplayCommand::HitBox {
            rect: Rect::new(origin.x, origin.y, width, line_h),
            node: id,
        });
    }
    list.push(DisplayCommand::Text {
        text: marker.text.clone(),
        origin,
        color: mstyle.painted_color(),
        font_size,
        font: font.clone(),
        letter_spacing: mstyle.letter_spacing,
        underline: false,
        rtl: false,
    });
}

/// Lines of a textarea's value (`white-space: pre-wrap`) in a `width`-wide box, each with
/// the index (in chars of `text`) where it starts. Breaks at `\n`, and past the width after
/// the last space on the line (spaces hang at its end), or inside a word that does not fit
/// a line by itself.
pub(crate) fn wrap_textarea_text(text: &str, width: f32, char_w: impl Fn(char) -> f32) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut base = 0usize;
    for para in text.split('\n') {
        let chars: Vec<char> = para.chars().collect();
        let widths: Vec<f32> = chars.iter().map(|&c| char_w(c)).collect();
        let mut start = 0usize;
        let mut x = 0.0f32;
        let mut last_space: Option<usize> = None;
        for i in 0..chars.len() {
            if chars[i] == ' ' || chars[i] == '\t' {
                x += widths[i];
                last_space = Some(i);
                continue;
            }
            if x + widths[i] > width && i > start {
                let brk = match last_space {
                    Some(sp) if sp >= start => sp + 1,
                    _ => i,
                };
                out.push((base + start, chars[start..brk].iter().collect()));
                start = brk;
                x = widths[brk..i].iter().sum();
                last_space = None;
            }
            x += widths[i];
        }
        out.push((base + start, chars[start..].iter().collect()));
        base += chars.len() + 1;
    }
    out
}

/// Baseline of the first line of text in `b`'s in-flow subtree, as the painter places it.
fn first_text_baseline(b: &LayoutBox) -> Option<f32> {
    if let Some(run) = b.text_runs.first() {
        let face = &run.font.face.font;
        let ascent = face.ascent(run.font_size);
        let half_leading = (run.rect.height() - (ascent - face.descent(run.font_size)).max(run.font_size)) * 0.5;
        return Some(run.rect.origin.y + half_leading + ascent);
    }
    b.children
        .iter()
        .filter(|c| !c.is_out_of_flow() && c.list_marker.is_none())
        .find_map(first_text_baseline)
}

/// Round play badge (translucent dark disc, white triangle) drawn over `<video>` posters.
///
/// Rendered once at 160 px with 4x4 supersampling so it stays smooth at any size, and drawn
/// as an image so it doesn't depend on the page font having a "play" glyph.
fn play_badge_image() -> std::sync::Arc<crate::image::DecodedImage> {
    static BADGE: std::sync::OnceLock<std::sync::Arc<crate::image::DecodedImage>> =
        std::sync::OnceLock::new();
    BADGE
        .get_or_init(|| {
            const N: u32 = 160;
            const SS: u32 = 4;
            let size = N as f32;
            let c = size / 2.0;
            let r = size / 2.0 - 1.0;
            // Triangle pointing right, nudged right so it looks optically centred.
            let (ax, ay) = (size * 0.40, size * 0.30);
            let (bx, by) = (size * 0.40, size * 0.70);
            let (tx, ty) = (size * 0.72, size * 0.50);
            let edge = |px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32| {
                (x1 - x0) * (py - y0) - (y1 - y0) * (px - x0)
            };
            let mut px = vec![0u8; (N * N * 4) as usize];
            for y in 0..N {
                for x in 0..N {
                    let (mut disc, mut tri) = (0u32, 0u32);
                    for sy in 0..SS {
                        for sx in 0..SS {
                            let fx = x as f32 + (sx as f32 + 0.5) / SS as f32;
                            let fy = y as f32 + (sy as f32 + 0.5) / SS as f32;
                            if (fx - c).powi(2) + (fy - c).powi(2) <= r * r {
                                disc += 1;
                            }
                            let e0 = edge(fx, fy, ax, ay, tx, ty);
                            let e1 = edge(fx, fy, tx, ty, bx, by);
                            let e2 = edge(fx, fy, bx, by, ax, ay);
                            if (e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0) || (e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0) {
                                tri += 1;
                            }
                        }
                    }
                    let n = (SS * SS) as f32;
                    let tri_a = tri as f32 / n;
                    let disc_a = (disc as f32 / n) * 0.62;
                    // White triangle composited over the dark disc.
                    let out_a = tri_a + disc_a * (1.0 - tri_a);
                    let i = ((y * N + x) * 4) as usize;
                    if out_a > 0.0 {
                        let lum = (255.0 * tri_a + 18.0 * disc_a * (1.0 - tri_a)) / out_a;
                        let v = lum.round().clamp(0.0, 255.0) as u8;
                        px[i] = v;
                        px[i + 1] = v;
                        px[i + 2] = v;
                        px[i + 3] = (out_a * 255.0).round() as u8;
                    }
                }
            }
            std::sync::Arc::new(crate::image::DecodedImage {
                width: N,
                height: N,
                rgba_pixels: px,
                natural: None,
                vector: None,
                exif: None,
            })
        })
        .clone()
}

/// The border, padding and content boxes of a box from its border box and edges.
/// `r` with each edge rounded to the nearest device pixel (an empty rect stays as is).
fn snap_rect(r: Rect) -> Rect {
    if r.width() <= 0.0 || r.height() <= 0.0 {
        return r;
    }
    let (x0, y0) = (r.x().round(), r.y().round());
    let (x1, y1) = (r.right().round(), r.bottom().round());
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn box_geometry_from_border(
    border_box: Rect,
    radius: nirvana_core::Radii,
    b: EdgeSizes,
    p: EdgeSizes,
) -> crate::background::BoxGeometry {
    let shrink = |r: Rect, e: [f32; 4]| {
        Rect::new(
            r.x() + e[3],
            r.y() + e[0],
            (r.width() - e[1] - e[3]).max(0.0),
            (r.height() - e[0] - e[2]).max(0.0),
        )
    };
    let borders = [b.top, b.right, b.bottom, b.left];
    let paddings = [p.top, p.right, p.bottom, p.left];
    let padding = shrink(border_box, borders);
    let content = shrink(padding, paddings);
    crate::background::BoxGeometry { border: border_box, padding, content, radius, borders, paddings, canvas: None }
}

/// Paints `background-color` in the bottom layer's clip box, then every image layer.
fn paint_background(
    list: &mut DisplayList,
    s: &nirvana_style::values::ComputedValues,
    geo: &crate::background::BoxGeometry,
    layers: &[nirvana_style::background::BgLayer],
    color_clip: nirvana_style::background::BoxArea,
    color: Option<Rgba>,
    images: &ImageMap,
) {
    if let Some(color) = color {
        let rect = geo.clip_rect(color_clip);
        let radius = geo.clip_radius(color_clip);
        if rect.width() > 0.0 && rect.height() > 0.0 {
            if radius.max_radius() > 0.5 {
                list.push(DisplayCommand::RoundedRect { rect, radius, color });
            } else {
                list.push(DisplayCommand::SolidColor { rect, color });
            }
        }
    }
    if layers.is_empty() {
        return;
    }
    let gradient_for = |g: &nirvana_css::ast::Gradient| {
        let mut painted = g.clone();
        for stop in &mut painted.stops {
            if stop.current_color {
                stop.color = s.color;
                stop.current_color = false;
            }
            if s.opacity < 1.0 {
                stop.color = s.fade(stop.color);
            }
        }
        painted
    };
    let image_for = |u: &str| {
        images.get(u).map(|img| {
            if s.image_orientation_none {
                with_opacity(&crate::image::without_orientation(img), s.opacity)
            } else {
                with_opacity(img, s.opacity)
            }
        })
    };
    let viewport = PAINT_VIEWPORT.with(|c| c.get()).filter(|_| TRANSFORM_DEPTH.with(|d| d.get()) == 0);
    crate::background::paint_layers(list, layers, geo, viewport, &gradient_for, &image_for);
}

/// The first available font of a text node's element when its `line-height` is set (not
/// `normal`): the font whose metrics place the line's baseline.
fn text_line_font(dom: &DomTree, style_tree: &StyleTree, text: NodeId) -> Option<nirvana_font::ResolvedFont> {
    let mut curr = dom.parent(text);
    while let Some(id) = curr {
        if let Some(s) = style_tree.get_style(id) {
            return (s.line_height > 0.0).then(|| s.font.clone());
        }
        curr = dom.parent(id);
    }
    None
}
