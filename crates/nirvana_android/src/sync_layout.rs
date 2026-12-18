//! Forced synchronous style and layout for scripts.
//!
//! A script that changes the page and then reads geometry (`el.style.width = '50px';
//! el.offsetWidth`) expects the read to see the change: browsers run style and layout
//! right there ("forced synchronous layout"). The engine renders only between tasks, so
//! without this the read would return the last frame's boxes.
//!
//! The engine keeps a [`SyncLayoutState`] next to its own rendering state. After each
//! frame it records what scripts were shown (which DOM version, which stylesheets, the
//! layout inputs). When a script reads geometry and the DOM has changed since, the hook
//! installed by [`connect`] styles and lays out the live DOM with the same inputs and
//! hands the fresh geometry to the script runtime.
//!
//! A page that alternates writes and reads in a loop ("layout thrashing") would pay a
//! full pass per read. Each frame has an allowance ([`MAX_FORCED_PER_FRAME`] passes and
//! [`FORCED_BUDGET_MS`] of work); past it, reads see the last geometry until the next
//! frame, so a page cannot stall the engine.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use nirvana_core::geometry::Size;
use nirvana_css::ast::StyleSheet;
use nirvana_css::parser::parse_css_for_viewport;
use nirvana_dom::{DomTree, ElementState, NodeId};
use nirvana_js::{FlushKind, LayoutSnapshot};
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document_with_context;
use nirvana_layout::tree_builder::LayoutContext;
use nirvana_style::compute::{compute_styles_scrolled, ContainerSizes, StyleTree};
use nirvana_style::scroll_timeline::TimelineSnapshot;
use nirvana_style::animation::Timeline;

/// Forced passes allowed between two frames.
pub const MAX_FORCED_PER_FRAME: u32 = 2048;
/// Work (in ms) forced passes may take between two frames.
pub const FORCED_BUDGET_MS: f32 = 400.0;
/// Inline style sheets parsed by forced passes that are kept for reuse.
const CSS_CACHE_LIMIT: usize = 256;

/// Where the engine's sheet list came from, so a forced pass can swap in the current
/// `<style>` elements when a script added, removed or edited one.
#[derive(Debug, Default, Clone)]
pub struct SheetLayout {
    /// Sheets before the `<style>` elements (external sheets).
    pub prefix: usize,
    /// Sheets after them (the embedder's author sheet, cosmetic filters).
    pub suffix: usize,
    /// The text of each `<style>` element, in order, as the sheets were built.
    pub inline_texts: Vec<String>,
    /// False when the inline sheets went through checks a forced pass does not repeat
    /// (a content security policy, the sheet budget): forced passes then keep the
    /// engine's sheets as they are.
    pub inline_rebuildable: bool,
}

/// What forced passes need from the engine, and what they did since the last frame.
#[derive(Debug, Default)]
pub struct SyncLayoutState {
    /// The engine's sheets.
    pub sheets: Rc<Vec<StyleSheet>>,
    pub sheet_layout: SheetLayout,
    /// The layout viewport in CSS px.
    pub viewport: (f32, f32),
    /// `:hover`, `:focus` and `:target` as the last frame styled them.
    pub element_state: ElementState,
    /// Natural sizes of the loaded images.
    pub image_dims: HashMap<NodeId, (f32, f32)>,
    /// Measured query containers, for `@container` rules.
    pub container_sizes: Option<Arc<ContainerSizes>>,
    /// The scroll and view timelines measured after the last layout.
    pub scroll_timelines: Option<Arc<TimelineSnapshot>>,
    /// The layout box cap.
    pub max_boxes: usize,
    /// Element scroll offsets of the last frame.
    pub element_scroll: HashMap<NodeId, (f32, f32)>,
    /// `Some(bleed tolerance)` when the mobile viewport guard runs on layouts.
    pub mobile_guard: Option<f32>,
    /// The DOM version scripts' box geometry reflects.
    pub laid_out: Option<u64>,
    /// The DOM version scripts' computed styles reflect.
    pub styled: Option<u64>,
    /// The style tree of the last forced pass, for a layout pass that follows a style pass.
    fresh_style: Option<(u64, Arc<StyleTree>)>,
    /// Parsed `<style>` text, by text.
    css_cache: HashMap<String, StyleSheet>,
    /// Forced passes since the last frame, and their cost in ms.
    forced: (u32, f32),
    /// Forced passes since the page loaded.
    forced_total: u64,
    /// The font registry generation the recorded geometry was measured with. A web font
    /// that finishes loading changes text metrics without changing the DOM version.
    font_gen: u64,
}

impl SyncLayoutState {
    /// Called once per frame: the frame published fresh geometry for DOM `version`.
    pub fn frame_published(&mut self, version: u64, layout: bool) {
        self.font_gen = nirvana_font::font_generation();
        self.styled = Some(version);
        if layout {
            self.laid_out = Some(version);
        }
        self.fresh_style = None;
        self.forced = (0, 0.0);
    }

    /// Forgets the page (a new document is loading).
    pub fn reset(&mut self) {
        self.laid_out = None;
        self.styled = None;
        self.fresh_style = None;
        self.css_cache.clear();
        self.forced = (0, 0.0);
        self.forced_total = 0;
    }

    /// Whether forced passes may still run before the next frame.
    pub fn has_allowance(&self) -> bool {
        self.forced.0 < MAX_FORCED_PER_FRAME && self.forced.1 < FORCED_BUDGET_MS
    }

    /// Forced passes run since the last frame.
    pub fn forced_passes(&self) -> u32 {
        self.forced.0
    }

    /// Forced passes run since the page loaded.
    pub fn forced_total(&self) -> u64 {
        self.forced_total
    }

    /// The sheets for `dom`: the engine's, with its `<style>` sheets replaced by the
    /// document's current ones when a script changed them.
    fn sheets_for(&mut self, dom: &DomTree) -> Vec<StyleSheet> {
        let found = crate::engine::discover_inline_stylesheets(dom);
        let texts: Vec<String> = found.iter().map(|(t, _, _)| t.clone()).collect();
        let sl = &self.sheet_layout;
        let n = self.sheets.len();
        if !sl.inline_rebuildable || texts == sl.inline_texts || sl.prefix + sl.suffix > n {
            return self.sheets.iter().cloned().collect();
        }
        let (vw, vh) = self.viewport;
        let mut out: Vec<StyleSheet> = self.sheets[..sl.prefix].to_vec();
        for (t, _, owner) in &found {
            let mut sheet = match self.css_cache.get(t) {
                Some(s) => s.clone(),
                None => {
                    let s = parse_css_for_viewport(t, vw, vh);
                    if self.css_cache.len() < CSS_CACHE_LIMIT {
                        self.css_cache.insert(t.clone(), s.clone());
                    }
                    s
                }
            };
            sheet.implicit_scope_root = *owner;
            out.push(sheet);
        }
        out.extend(self.sheets[n - self.sheet_layout.suffix..].iter().cloned());
        out
    }
}

/// Box geometry scripts read, from a layout tree.
pub struct ScriptGeometry {
    pub rects: HashMap<NodeId, [f32; 5]>,
    pub sticky: HashMap<NodeId, (NodeId, nirvana_core::sticky::StickyBox)>,
    pub metrics: HashMap<NodeId, [f32; 5]>,
    /// Used box geometry for `getComputedStyle`'s resolved values.
    pub used: Arc<crate::resolved_style::UsedBoxes>,
}

/// The geometry scripts read for a laid-out page: border boxes, sticky constraints and
/// scroll metrics (with `<html>` reporting the viewport and the whole page).
pub fn script_geometry(root: &LayoutBox, st: &StyleTree, dom: &DomTree, viewport: (f32, f32)) -> ScriptGeometry {
    let (vw, vh) = viewport;
    let mut rects = HashMap::new();
    let mut metrics = HashMap::new();
    crate::engine::collect_js_layout_rects(root, &mut rects);
    // Boxes under a transform report where they are painted (CSSOM View 6.1).
    for (id, r) in nirvana_gfx::transform_geometry::transformed_border_boxes(root, st) {
        if let Some(e) = rects.get_mut(&id) {
            e[..4].copy_from_slice(&[r.x(), r.y(), r.width(), r.height()]);
        }
    }
    crate::engine::collect_js_scroll_metrics(root, st, &mut metrics);
    if let Some(html) = crate::engine::document_element_of(dom) {
        let (dw, dh) = crate::engine::calculate_content_extent(root, st, dom, vw);
        metrics.insert(html, [vw, vh, dw.max(vw), dh.max(vh), 0.0]);
    }
    let used = Arc::new(crate::resolved_style::collect_used_boxes(root, st, viewport));
    ScriptGeometry { rects, sticky: nirvana_gfx::element_sticky_boxes(root, st), metrics, used }
}

/// A computed style lookup over `tree`, for `getComputedStyle`.
pub fn style_lookup(tree: Arc<StyleTree>) -> nirvana_js::dom::ComputedStyleLookup {
    Rc::new(move |nid, prop| crate::engine::lookup_computed_style_prop(&tree, nid, prop))
}

/// A `getComputedStyle` lookup that reports resolved values: the used pixels of `used`
/// for the layout-dependent properties (sizes, margins, paddings, insets) and the
/// computed values of `tree` for the rest.
pub fn resolved_style_lookup(
    tree: Arc<StyleTree>,
    used: Arc<crate::resolved_style::UsedBoxes>,
) -> nirvana_js::dom::ComputedStyleLookup {
    Rc::new(move |nid, prop| {
        // Pseudo-element keys (`::before|width`) resolve against the generated box.
        let (kind, _, name) = crate::engine::split_pseudo_key(prop);
        if crate::resolved_style::is_layout_dependent(name) {
            use nirvana_style::compute::PseudoKind;
            let resolved = match kind {
                Some(k @ (PseudoKind::Before | PseudoKind::After)) => tree.pseudo_style(nid, k).and_then(|s| {
                    crate::resolved_style::resolved_value(s, used.pseudo(nid, k == PseudoKind::After), name)
                }),
                Some(_) => None,
                None if name.len() == prop.len() => tree
                    .get_style(nid)
                    .and_then(|s| crate::resolved_style::resolved_value(s, used.get(&nid), name)),
                None => None,
            };
            if let Some(v) = resolved {
                return Some(v);
            }
        }
        crate::engine::lookup_computed_style_prop(&tree, nid, prop)
    })
}

/// Lays out `dom` as a frame would, settling `@container` rules against the measured
/// container sizes. Returns the style tree the layout used and the layout.
pub fn layout_like_frame(
    dom: &DomTree,
    sheets: &[&StyleSheet],
    style: Option<Arc<StyleTree>>,
    state: &SyncLayoutState,
    timeline: &Timeline,
    now: f64,
) -> (Arc<StyleTree>, Option<LayoutBox>) {
    let (vw, vh) = state.viewport;
    let restyle = |sizes: Option<Arc<ContainerSizes>>| {
        Arc::new(compute_styles_scrolled(dom, sheets, vw, vh, Some(timeline), now, sizes, state.scroll_timelines.clone()))
    };
    let mut sizes = state.container_sizes.clone();
    let mut st = style.unwrap_or_else(|| restyle(sizes.clone()));
    let ctx = LayoutContext { viewport_width: vw, image_dimensions: state.image_dims.clone(), generated: None };
    let viewport = Size::new(vw, vh);
    let mut root = layout_document_with_context(dom, &st, viewport, &ctx);
    for _ in 0..3 {
        let measured = crate::engine::measure_query_containers(&st, root.as_ref());
        let unchanged = match sizes.as_deref() {
            Some(old) => crate::engine::same_container_sizes(old, &measured),
            None => measured.is_empty(),
        };
        if unchanged {
            break;
        }
        sizes = Some(Arc::new(measured));
        st = restyle(sizes.clone());
        root = layout_document_with_context(dom, &st, viewport, &ctx);
    }
    if let Some(ref mut r) = root
        && crate::sandbox::count_layout_boxes(r) > state.max_boxes
    {
        crate::sandbox::prune_layout_tree(r, state.max_boxes);
    }
    if let (Some(bleed), Some(r)) = (state.mobile_guard, root.as_mut()) {
        let mut cfg = nirvana_layout::mobile_viewport::ViewportContainmentConfig::for_viewport(vw, vh);
        cfg.bleed_tolerance_px = bleed;
        cfg.clamp_negative_origin_shifts = false;
        let guard = nirvana_layout::mobile_viewport::MobileViewportGuard::new(cfg);
        let _ = guard.enforce_and_measure(dom, &st, r);
    }
    (st, root)
}

/// Runs one forced pass of `kind` on the live document, if it changed since scripts last
/// saw it. See the module docs.
pub fn force(
    state: &RefCell<SyncLayoutState>,
    dom: &RefCell<DomTree>,
    timeline: &Timeline,
    kind: FlushKind,
) -> Option<LayoutSnapshot> {
    let live = dom.try_borrow().ok()?;
    let version = live.version();
    let mut s = state.try_borrow_mut().ok()?;
    let font_gen = nirvana_font::font_generation();
    if s.font_gen != font_gen {
        // A font loaded since the geometry scripts saw was measured: measure again.
        s.font_gen = font_gen;
        s.styled = None;
        s.laid_out = None;
        s.fresh_style = None;
    }
    let seen = match kind {
        FlushKind::Style => s.styled,
        FlushKind::Layout => s.laid_out,
    };
    if seen == Some(version) || !s.has_allowance() {
        return None;
    }
    let started = std::time::Instant::now();
    // Style against the interaction state the frame used, on a copy so the live
    // document's version stays the script's.
    let mut doc = live.clone();
    drop(live);
    doc.set_element_state(s.element_state);
    let owned = s.sheets_for(&doc);
    let sheets: Vec<&StyleSheet> = owned.iter().collect();
    let now = timeline.script_call("clock", &[]).parse::<f64>().unwrap_or(0.0);
    let cached = s.fresh_style.as_ref().filter(|(v, _)| *v == version).map(|(_, t)| t.clone());
    let snap = match kind {
        FlushKind::Style => {
            let tree = cached.unwrap_or_else(|| {
                let (vw, vh) = s.viewport;
                Arc::new(compute_styles_scrolled(
                    &doc,
                    &sheets,
                    vw,
                    vh,
                    Some(timeline),
                    now,
                    s.container_sizes.clone(),
                    s.scroll_timelines.clone(),
                ))
            });
            s.fresh_style = Some((version, tree.clone()));
            s.styled = Some(version);
            LayoutSnapshot { computed_style: Some(style_lookup(tree)), ..Default::default() }
        }
        FlushKind::Layout => {
            let (tree, root) = layout_like_frame(&doc, &sheets, cached, &s, timeline, now);
            let geo = root.as_ref().map(|r| script_geometry(r, &tree, &doc, s.viewport));
            let text_layout = root.as_ref().map(|r| text_layout(r, &doc));
            let hit_tester = root.map(|root| {
                lazy_hit_tester(ForcedLayout {
                    doc,
                    style: tree.clone(),
                    root,
                    viewport: s.viewport,
                    element_scroll: s.element_scroll.clone(),
                })
            });
            s.fresh_style = Some((version, tree.clone()));
            s.styled = Some(version);
            s.laid_out = Some(version);
            let (rects, sticky, metrics, used) = match geo {
                Some(g) => (g.rects, g.sticky, g.metrics, g.used),
                None => Default::default(),
            };
            LayoutSnapshot {
                rects: Some(rects),
                sticky: Some(sticky),
                metrics: Some(metrics),
                computed_style: Some(resolved_style_lookup(tree, used)),
                hit_tester,
                text_layout,
            }
        }
    };
    s.forced.0 += 1;
    s.forced_total += 1;
    s.forced.1 += started.elapsed().as_secs_f32() * 1000.0;
    Some(snap)
}

/// Where `root` put the characters of the page's text, for Range and caret geometry.
pub fn text_layout(root: &LayoutBox, dom: &DomTree) -> nirvana_js::TextLayoutRef {
    Rc::new(PageText(nirvana_layout::text_geometry::TextGeometry::collect(root, dom)))
}

/// [`nirvana_js::TextLayout`] over a page's text runs.
struct PageText(nirvana_layout::text_geometry::TextGeometry);

fn rect4(r: nirvana_core::geometry::Rect) -> [f32; 4] {
    [r.x(), r.y(), r.width(), r.height()]
}

impl nirvana_js::TextLayout for PageText {
    fn text_rects(&self, dom: &DomTree, text: NodeId, from: usize, to: usize) -> Vec<[f32; 4]> {
        self.0.text_rects(dom, text, from, to).into_iter().map(rect4).collect()
    }

    fn line_rects(&self, dom: &DomTree, element: NodeId) -> Vec<[f32; 4]> {
        self.0.line_rects(dom, element).into_iter().map(rect4).collect()
    }

    fn caret_at(&self, dom: &DomTree, scope: Option<NodeId>, x: f32, y: f32) -> Option<(NodeId, usize)> {
        self.0.caret_at(dom, scope, x, y)
    }
}

/// A forced layout kept for hit testing.
struct ForcedLayout {
    doc: DomTree,
    style: Arc<StyleTree>,
    root: LayoutBox,
    viewport: (f32, f32),
    element_scroll: HashMap<NodeId, (f32, f32)>,
}

/// Hit testing over a forced layout. Painting order, clips and transforms come from a
/// display list, built on the first hit test (most forced passes never hit test).
fn lazy_hit_tester(layout: ForcedLayout) -> nirvana_js::HitTester {
    let list: std::cell::OnceCell<nirvana_gfx::display_list::DisplayList> = std::cell::OnceCell::new();
    Rc::new(move |x, y, sx, sy| {
        let l = &layout;
        let list = list.get_or_init(|| {
            let form = nirvana_gfx::builder::FormState { scroll_offsets: l.element_scroll.clone(), ..Default::default() };
            nirvana_gfx::builder::build_display_list_full_with_viewport(
                &l.root,
                &l.style,
                &l.doc,
                &nirvana_gfx::image::ImageMap::new(),
                &form,
                Size::new(l.viewport.0, l.viewport.1),
            )
        });
        nirvana_gfx::hit::hit_test_all(list, x, y, sx, sy)
    })
}

/// Installs the forced pass on `js`, over the live document `dom`.
pub fn connect(
    js: &nirvana_js::JsRuntime,
    state: &Rc<RefCell<SyncLayoutState>>,
    dom: &Rc<RefCell<DomTree>>,
    timeline: &Timeline,
) {
    let state = Rc::downgrade(state);
    let dom: Weak<RefCell<DomTree>> = Rc::downgrade(dom);
    let timeline = timeline.clone();
    js.set_layout_flush(Rc::new(move |kind| {
        let state = state.upgrade()?;
        let dom = dom.upgrade()?;
        force(&state, &dom, &timeline, kind)
    }));
}
