//! Measuring the scroll and view timelines of scroll-driven animations (Scroll-driven
//! Animations 1) from a laid-out page.
//!
//! A style pass that meets an animation on a progress-based timeline asks the
//! [`TimelineSnapshot`] it was given for that timeline and records the request. After
//! layout the engine answers every request here: it finds the scroll container the
//! timeline follows (the nearest ancestor scroll container, the root, the element itself,
//! or the element that declares a named timeline), reads its scroll offset and range, and
//! for a view timeline where the subject sits in that scroller. When the answers differ
//! from what the style pass read, the engine styles again.

use std::collections::HashMap;

use nirvana_dom::node::NodeId;
use nirvana_dom::DomTree;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_style::animation::AnimTarget;
use nirvana_style::compute::StyleTree;
use nirvana_style::container_scroll_anim::{LayoutRect, ScrollAxis, ScrollerMetrics, ScrollerRef};
use nirvana_style::scroll_timeline::{
    element_scroller, resolve_named_timeline, view_subject, DeclaredTimeline, TimelineDecls, TimelineRef,
    TimelineSnapshot, TimelineSource, TimelineTree,
};
use nirvana_style::values::{ComputedValues, Overflow};

/// The page's own scrolling: the root scroller of every `scroll(root)` timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageScroll {
    /// The page's scroll offset `(x, y)`.
    pub offset: (f32, f32),
    /// The size of the document's scrollable area.
    pub extent: (f32, f32),
    /// The viewport (the root scrollport).
    pub viewport: (f32, f32),
}

/// The id the timeline calculator knows a scroller or subject by: the root scroller is 0,
/// an element is its node index plus one.
fn element_key(id: NodeId) -> u64 {
    u64::from(id.raw()) + 1
}

const ROOT_KEY: u64 = 0;

/// Everything needed to answer the timeline requests of one style pass.
pub struct TimelineMeasurer<'a> {
    dom: &'a DomTree,
    styles: &'a StyleTree,
    boxes: HashMap<NodeId, &'a LayoutBox>,
    element_scroll: &'a HashMap<NodeId, (f32, f32)>,
    page: PageScroll,
    html: Option<NodeId>,
    body: Option<NodeId>,
}

impl<'a> TimelineMeasurer<'a> {
    /// Indexes the element boxes of `layout` (`None` before the first layout: every
    /// timeline is then inactive).
    pub fn new(
        dom: &'a DomTree,
        styles: &'a StyleTree,
        layout: Option<&'a LayoutBox>,
        element_scroll: &'a HashMap<NodeId, (f32, f32)>,
        page: PageScroll,
    ) -> Self {
        let mut boxes = HashMap::new();
        if let Some(root) = layout {
            let mut stack = vec![root];
            while let Some(b) = stack.pop() {
                if let BoxType::BlockNode(id) | BoxType::InlineNode(id) = b.box_type {
                    // The first box of an element is its principal box.
                    boxes.entry(id).or_insert(b);
                }
                stack.extend(b.children.iter());
            }
        }
        let html = dom
            .children(dom.root_id())
            .into_iter()
            .find(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("html")));
        let body = html.and_then(|h| {
            dom.children(h).into_iter().find(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("body")))
        });
        Self { dom, styles, boxes, element_scroll, page, html, body }
    }

    fn style(&self, id: NodeId) -> Option<&ComputedValues> {
        self.styles.get_style(id)
    }

    /// The root element, and the body whose overflow propagates to the viewport, scroll
    /// with the page.
    fn is_root_scroller(&self, id: NodeId) -> bool {
        Some(id) == self.html || (Some(id) == self.body && self.html.and_then(|h| self.style(h)).is_none_or(|s| s.overflow_x == Overflow::Visible && s.overflow_y == Overflow::Visible))
    }

    /// CSS Overflow 3: a box whose overflow is `hidden`, `scroll` or `auto` on either axis
    /// is a scroll container (`clip` is not).
    fn is_scroll_container(&self, id: NodeId) -> bool {
        if self.is_root_scroller(id) {
            return true;
        }
        let Some(s) = self.style(id) else { return false };
        let scrolls = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
        (scrolls(s.overflow_x) || scrolls(s.overflow_y)) && self.boxes.contains_key(&id)
    }

    /// `None` for the root scroller, else the element.
    fn nearest_scroller(&self, from: NodeId) -> Option<NodeId> {
        let mut cur = self.dom.parent(from);
        while let Some(id) = cur {
            self.dom.tag_name(id)?;
            if self.is_root_scroller(id) {
                return None;
            }
            if self.is_scroll_container(id) {
                return Some(id);
            }
            cur = self.dom.parent(id);
        }
        None
    }

    fn root_metrics(&self) -> ScrollerMetrics {
        let p = self.page;
        let (vw, vh) = (f64::from(p.viewport.0), f64::from(p.viewport.1));
        let (sw, sh) = (f64::from(p.extent.0).max(vw), f64::from(p.extent.1).max(vh));
        let left = f64::from(p.offset.0).clamp(0.0, sw - vw);
        let top = f64::from(p.offset.1).clamp(0.0, sh - vh);
        element_scroller(ROOT_KEY, (left, top), (sw, sh), (vw, vh))
    }

    fn element_metrics(&self, id: NodeId) -> Option<ScrollerMetrics> {
        let b = *self.boxes.get(&id)?;
        let geo = scroll_geometry(b, self.styles);
        let (max_x, max_y) = geo.max_scroll();
        let (left, top) = self.element_scroll.get(&id).copied().unwrap_or((0.0, 0.0));
        Some(element_scroller(
            element_key(id),
            (f64::from(left.clamp(0.0, max_x)), f64::from(top.clamp(0.0, max_y))),
            (f64::from(geo.scroll_width), f64::from(geo.scroll_height)),
            (f64::from(geo.client.width()), f64::from(geo.client.height())),
        ))
    }

    /// The metrics of scroller `id` (`None` = the root scroller), when it has a box.
    fn scroller_metrics(&self, id: Option<NodeId>) -> Option<ScrollerMetrics> {
        match id {
            None => Some(self.root_metrics()),
            Some(id) if self.is_root_scroller(id) => Some(self.root_metrics()),
            Some(id) => self.element_metrics(id),
        }
    }

    /// The scrollport origin of scroller `id` in layout coordinates.
    fn scrollport_origin(&self, id: Option<NodeId>) -> (f32, f32) {
        match id {
            Some(id) if !self.is_root_scroller(id) => {
                self.boxes.get(&id).map_or((0.0, 0.0), |b| {
                    let pb = b.dimensions.padding_box();
                    (pb.x(), pb.y())
                })
            }
            _ => (0.0, 0.0),
        }
    }

    /// The timeline of `subject` in its nearest scroller.
    fn view_source(&self, subject: NodeId, axis: ScrollAxis, inset: nirvana_style::container_scroll_anim::ViewTimelineInset) -> TimelineSource {
        let Some(sb) = self.boxes.get(&subject) else { return TimelineSource::Inactive };
        let scroller = self.nearest_scroller(subject);
        let Some(metrics) = self.scroller_metrics(scroller) else { return TimelineSource::Inactive };
        let (ox, oy) = self.scrollport_origin(scroller);
        let bb = sb.dimensions.border_box();
        let rect = LayoutRect {
            x: f64::from(bb.x() - ox),
            y: f64::from(bb.y() - oy),
            width: f64::from(bb.width()),
            height: f64::from(bb.height()),
        };
        let scroller_key = scroller.filter(|s| !self.is_root_scroller(*s)).map_or(ROOT_KEY, element_key);
        TimelineSource::View { scroller: metrics, subject: view_subject(element_key(subject), scroller_key, rect), axis, inset }
    }

    fn scroll_source(&self, scroller: Option<NodeId>, axis: ScrollAxis) -> TimelineSource {
        match self.scroller_metrics(scroller) {
            Some(scroller) => TimelineSource::Scroll { scroller, axis },
            None => TimelineSource::Inactive,
        }
    }

    /// What the timeline `timeline` of the animation on `target` follows now.
    pub fn source(&self, target: AnimTarget, timeline: &TimelineRef) -> TimelineSource {
        let node = NodeId::from_raw(target.0);
        if self.dom.tag_name(node).is_none() {
            return TimelineSource::Inactive;
        }
        match timeline {
            TimelineRef::Auto | TimelineRef::None => TimelineSource::Inactive,
            TimelineRef::Scroll { scroller, axis } => match scroller {
                ScrollerRef::Root => self.scroll_source(None, *axis),
                ScrollerRef::Nearest => self.scroll_source(self.nearest_scroller(node), *axis),
                ScrollerRef::SelfElement => {
                    if self.is_scroll_container(node) {
                        self.scroll_source(Some(node), *axis)
                    } else {
                        TimelineSource::Inactive
                    }
                }
            },
            TimelineRef::View { axis, inset } => self.view_source(node, *axis, *inset),
            // `new ScrollTimeline({source})`: the document (0), the root element or the
            // body that scrolls with the page follow the viewport; any other element must
            // be a scroll container.
            TimelineRef::Source { node: src, axis } => {
                let src = (*src != 0).then(|| NodeId::from_raw(*src)).filter(|&id| self.dom.tag_name(id).is_some());
                match src {
                    None => self.scroll_source(None, *axis),
                    Some(id) if self.is_root_scroller(id) => self.scroll_source(None, *axis),
                    Some(id) if self.is_scroll_container(id) => self.scroll_source(Some(id), *axis),
                    Some(_) => TimelineSource::Inactive,
                }
            }
            // `new ViewTimeline({subject})`.
            TimelineRef::Subject { node: subject, axis, inset } => {
                let subject = NodeId::from_raw(*subject);
                if self.dom.tag_name(subject).is_none() {
                    TimelineSource::Inactive
                } else {
                    self.view_source(subject, *axis, *inset)
                }
            }
            TimelineRef::Named(name) => match resolve_named_timeline(self, node, name) {
                Some((decl, DeclaredTimeline::Scroll(axis))) => {
                    if self.is_scroll_container(decl) {
                        self.scroll_source(Some(decl), axis)
                    } else {
                        TimelineSource::Inactive
                    }
                }
                Some((decl, DeclaredTimeline::View(axis, inset))) => self.view_source(decl, axis, inset),
                None => TimelineSource::Inactive,
            },
        }
    }

    /// Answers every request of a style pass.
    pub fn measure(&self, requests: &[(AnimTarget, TimelineRef)], root_font_size: f64) -> TimelineSnapshot {
        let mut snap = TimelineSnapshot::new(f64::from(self.page.viewport.0), f64::from(self.page.viewport.1), root_font_size);
        for (target, timeline) in requests {
            snap.insert(*target, timeline, self.source(*target, timeline));
        }
        snap
    }
}

impl TimelineTree for TimelineMeasurer<'_> {
    type Node = NodeId;

    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node).filter(|&p| self.dom.tag_name(p).is_some())
    }

    fn children(&self, node: NodeId) -> Vec<NodeId> {
        self.dom.children(node).into_iter().filter(|&c| self.dom.tag_name(c).is_some()).collect()
    }

    fn decls(&self, node: NodeId) -> Option<&TimelineDecls> {
        self.style(node).and_then(|s| s.timelines.as_deref())
    }
}

/// Scroll geometry of box `b` (overflow clips where a style says so).
fn scroll_geometry(b: &LayoutBox, st: &StyleTree) -> nirvana_layout::scroll::ScrollGeometry {
    nirvana_layout::scroll::scroll_geometry_with(
        b,
        &|n| st.get_style(n).is_some_and(|s| s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible),
        &|n| st.get_style(n).map_or((0.0, 0.0), |s| (s.transform.tx, s.transform.ty)),
    )
}

/// Whether two snapshots answer the same requests the same way.
pub fn unchanged(old: Option<&TimelineSnapshot>, new: &TimelineSnapshot) -> bool {
    match old {
        Some(old) => old.same_as(new),
        None => new.is_empty(),
    }
}
