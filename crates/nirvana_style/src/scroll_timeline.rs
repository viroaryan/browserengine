//! CSS Scroll-driven Animations 1 in the live style system.
//!
//! This module is the style side of scroll-driven animations:
//!
//! - the properties: `animation-timeline`, `animation-range(-start|-end)`,
//!   `scroll-timeline(-name|-axis)`, `view-timeline(-name|-axis|-inset)` and
//!   `timeline-scope`, parsed into computed values ([`TimelineRef`], [`RangeEdge`],
//!   [`TimelineDecls`]);
//! - the [`TimelineSnapshot`]: the scroll positions and box geometry the engine measured
//!   after layout, keyed by the animated box and the timeline it asked for. A style pass
//!   reads it to sample scroll-driven animations, and writes down which timelines it
//!   asked for, so the engine knows what to measure for the next pass;
//! - [`TimelinePosition`]: where the scroll position is in an animation's attachment
//!   range, computed with [`TimelineProgressCalculator`];
//! - the conversion of an animation's time-based timing into the proportional timing a
//!   progress-based timeline uses (Web Animations 2, converting time values to proportions).
//!
//! The parsing and range math reuse the scroll timeline types of
//! [`crate::container_scroll_anim`]. Which element is a timeline's scroller or subject is
//! decided by the engine, which has the DOM, the computed styles and the layout boxes;
//! the rules it follows are implemented here too ([`resolve_named_timeline`],
//! [`TimelineTree`]) so they can be tested without an engine.

use crate::animation::{AnimTarget, AnimationSpec, FillMode};
use crate::container_scroll_anim::{
    AnimationRangeName, CssLength, CssLengthUnit, LayoutRect, ScrollAxis, ScrollTimeline, ScrollerMetrics, ScrollerRef,
    TimelineProgressCalculator, ViewInsetValue, ViewSubjectMetrics, ViewTimeline, ViewTimelineInset, ViewportMetrics,
};
use crate::values::ComputedValues;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------
// Serialization helpers
// ---------------------------------------------------------------------------------------

/// A number as CSS serializes it: no trailing `.0`, at most six decimals.
fn num_css(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// A `<length-percentage>` as CSS text (`10px`, `25%`, `0px`).
pub fn length_css(l: CssLength) -> String {
    format!("{}{}", num_css(l.value), l.unit.as_css())
}

fn inset_value_css(v: ViewInsetValue) -> String {
    match v {
        ViewInsetValue::Auto => "auto".into(),
        ViewInsetValue::Length(l) => length_css(l),
    }
}

/// `view-timeline-inset` as CSS text: one value when both edges agree.
pub fn inset_css(inset: &ViewTimelineInset) -> String {
    if inset.start == inset.end {
        inset_value_css(inset.start)
    } else {
        format!("{} {}", inset_value_css(inset.start), inset_value_css(inset.end))
    }
}

fn axis_css(axis: ScrollAxis) -> &'static str {
    axis.as_css()
}

/// Whether `word` is a `<dashed-ident>` (`--name`), the only kind of timeline name.
pub fn is_dashed_ident(word: &str) -> bool {
    let Some(rest) = word.strip_prefix("--") else { return false };
    !rest.is_empty()
        && rest.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
}

/// Splits on commas outside parentheses.
fn split_list(text: &str) -> Vec<String> {
    crate::animation::split_commas(text)
}

/// Splits on whitespace outside parentheses.
fn split_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A `<length-percentage>` for ranges and insets. `calc()` is not supported here.
fn parse_length_percentage(word: &str) -> Option<CssLength> {
    let l = CssLength::parse(word).ok()?;
    // Container query units make no sense for a scroller's range: keep them out so a
    // typo does not resolve to a surprising viewport size.
    (!l.unit.is_container_unit()).then_some(l)
}

// ---------------------------------------------------------------------------------------
// animation-timeline
// ---------------------------------------------------------------------------------------

/// One value of `animation-timeline` (CSS Animations 2 §3.1, Scroll-driven Animations 1).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum TimelineRef {
    /// The document timeline: the animation runs in time.
    #[default]
    Auto,
    /// No timeline: the animation has no effect.
    None,
    /// A named scroll or view progress timeline declared by this element or an
    /// ancestor (or hoisted by `timeline-scope`).
    Named(String),
    /// `scroll(<scroller> <axis>)`: an anonymous scroll progress timeline.
    Scroll { scroller: ScrollerRef, axis: ScrollAxis },
    /// `view(<axis> <inset>)`: an anonymous view progress timeline whose subject is the
    /// animated element.
    View { axis: ScrollAxis, inset: ViewTimelineInset },
    /// A script's `new ScrollTimeline({source})`: the scroll progress of element `node`
    /// (the document node: the page's own scroller).
    Source { node: u32, axis: ScrollAxis },
    /// A script's `new ViewTimeline({subject})`: the view progress of element `node` in
    /// its nearest scroller.
    Subject { node: u32, axis: ScrollAxis, inset: ViewTimelineInset },
}

impl TimelineRef {
    /// Parses one item of `animation-timeline`.
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        let low = t.to_ascii_lowercase();
        match low.as_str() {
            "auto" => return Some(Self::Auto),
            "none" => return Some(Self::None),
            _ => {}
        }
        if is_dashed_ident(t) {
            return Some(Self::Named(t.to_string()));
        }
        if low.starts_with("scroll(") && low.ends_with(')') {
            let st = ScrollTimeline::parse_function(&low).ok()?;
            return Some(Self::Scroll { scroller: st.scroller, axis: st.axis });
        }
        if low.starts_with("view(") && low.ends_with(')') {
            let inner = &low["view(".len()..low.len() - 1];
            // `view()` takes an axis and at most two inset values.
            let mut lengths = 0;
            for tok in split_tokens(inner) {
                if ScrollAxis::parse(&tok).is_some() {
                    continue;
                }
                if tok != "auto" && parse_length_percentage(&tok).is_none() {
                    return None;
                }
                lengths += 1;
            }
            if lengths > 2 {
                return None;
            }
            let vt = ViewTimeline::parse_function(&low).ok()?;
            return Some(Self::View { axis: vt.axis, inset: vt.inset });
        }
        None
    }

    /// The timeline a script gave an animation (`Animation.timeline`): `kind` is `scroll`
    /// or `view`, `node` the source or subject element's node id (empty: the document),
    /// `inset` a `view-timeline-inset` value. Anything else is the document timeline.
    pub fn from_script(kind: &str, node: &str, axis: &str, inset: &str) -> Option<Self> {
        let axis = if axis.trim().is_empty() { ScrollAxis::Block } else { ScrollAxis::parse(axis.trim())? };
        match kind {
            "scroll" => Some(Self::Source { node: node.trim().parse().unwrap_or(0), axis }),
            "view" => {
                let node = node.trim().parse().ok()?;
                let inset = if inset.trim().is_empty() { ViewTimelineInset::default() } else { parse_inset(inset)? };
                Some(Self::Subject { node, axis, inset })
            }
            "none" => Some(Self::None),
            _ => Some(Self::Auto),
        }
    }

    /// Whether the animation is driven by scrolling instead of time (`none` counts: the
    /// animation is attached to no timeline at all).
    pub fn is_progress_based(&self) -> bool {
        !matches!(self, Self::Auto)
    }

    /// The value as `getComputedStyle()` serializes it (defaults left out).
    pub fn css_text(&self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::None => "none".into(),
            Self::Named(n) => n.clone(),
            Self::Scroll { scroller, axis } => {
                let mut parts = Vec::new();
                if *scroller != ScrollerRef::Nearest {
                    parts.push(scroller.as_css());
                }
                if *axis != ScrollAxis::Block {
                    parts.push(axis_css(*axis));
                }
                format!("scroll({})", parts.join(" "))
            }
            Self::View { axis, inset } => {
                let mut parts: Vec<String> = Vec::new();
                if *axis != ScrollAxis::Block {
                    parts.push(axis_css(*axis).to_string());
                }
                if *inset != ViewTimelineInset::default() {
                    parts.push(inset_css(inset));
                }
                format!("view({})", parts.join(" "))
            }
            // Script timelines have no CSS form; this text only keys the snapshot.
            Self::Source { node, axis } => format!("source({node} {})", axis_css(*axis)),
            Self::Subject { node, axis, inset } => format!("subject({node} {} {})", axis_css(*axis), inset_css(inset)),
        }
    }

    /// A stable key for the timeline, for the snapshot's maps.
    pub fn key(&self) -> String {
        self.css_text()
    }
}

// ---------------------------------------------------------------------------------------
// animation-range
// ---------------------------------------------------------------------------------------

/// One edge of an animation's attachment range (`animation-range-start` / `-end`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RangeEdge {
    /// `normal`: the start (or end) of the timeline.
    #[default]
    Normal,
    /// `[<timeline-range-name>] <length-percentage>`: an offset into a named range of a
    /// view timeline, or into the whole timeline when no name is given.
    Offset(Option<AnimationRangeName>, CssLength),
}

impl RangeEdge {
    /// Parses `normal | <length-percentage> | <timeline-range-name> <length-percentage>?`.
    /// A range name alone means `0%` of it for a start edge and `100%` for an end edge.
    pub fn parse(text: &str, is_end: bool) -> Option<Self> {
        let toks = split_tokens(text.trim());
        Self::parse_tokens(&toks, is_end)
    }

    fn parse_tokens(toks: &[String], is_end: bool) -> Option<Self> {
        match toks {
            [one] => {
                if one.eq_ignore_ascii_case("normal") {
                    return Some(Self::Normal);
                }
                if let Some(name) = AnimationRangeName::parse(one) {
                    let pct = if is_end { 100.0 } else { 0.0 };
                    return Some(Self::Offset(Some(name), CssLength::percent(pct)));
                }
                parse_length_percentage(one).map(|l| Self::Offset(None, l))
            }
            [name, len] => {
                let name = AnimationRangeName::parse(name)?;
                Some(Self::Offset(Some(name), parse_length_percentage(len)?))
            }
            _ => None,
        }
    }

    /// The edge as CSS text; a named range at its default offset serializes as the name.
    pub fn css_text(&self, is_end: bool) -> String {
        match self {
            Self::Normal => "normal".into(),
            Self::Offset(None, l) => length_css(*l),
            Self::Offset(Some(name), l) => {
                let default = if is_end { 100.0 } else { 0.0 };
                if l.unit == CssLengthUnit::Percent && l.value == default {
                    name.as_css().to_string()
                } else {
                    format!("{} {}", name.as_css(), length_css(*l))
                }
            }
        }
    }
}

/// The end edge the `animation-range` shorthand implies when only a start is given: the
/// same named range at `100%`, or `normal`.
fn implied_end(start: &RangeEdge) -> RangeEdge {
    match start {
        RangeEdge::Offset(Some(name), _) => RangeEdge::Offset(Some(*name), CssLength::percent(100.0)),
        _ => RangeEdge::Normal,
    }
}

/// Parses one item of the `animation-range` shorthand:
/// `<'animation-range-start'> <'animation-range-end'>?`.
pub fn parse_range_item(text: &str) -> Option<(RangeEdge, RangeEdge)> {
    let toks = split_tokens(text.trim());
    if toks.is_empty() || toks.len() > 4 {
        return None;
    }
    // The start takes one or two tokens; try the longest start that leaves a valid end,
    // except that a lone name followed by a length is that name's offset.
    for k in (1..=toks.len().min(2)).rev() {
        let Some(start) = RangeEdge::parse_tokens(&toks[..k], false) else { continue };
        if k == toks.len() {
            return Some((start, implied_end(&start)));
        }
        if let Some(end) = RangeEdge::parse_tokens(&toks[k..], true) {
            return Some((start, end));
        }
    }
    None
}

/// The `animation-range` shorthand item as CSS text (the end left out when implied).
pub fn range_item_css(start: &RangeEdge, end: &RangeEdge) -> String {
    let s = start.css_text(false);
    if *end == implied_end(start) {
        s
    } else {
        format!("{s} {}", end.css_text(true))
    }
}

// ---------------------------------------------------------------------------------------
// scroll-timeline / view-timeline / timeline-scope
// ---------------------------------------------------------------------------------------

/// `timeline-scope` (Scroll-driven Animations 1 §4.1).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum TimelineScope {
    #[default]
    None,
    /// `all`: every name a descendant declares.
    All,
    Names(Vec<String>),
}

impl TimelineScope {
    pub fn covers(&self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Names(n) => n.iter().any(|x| x == name),
        }
    }

    pub fn css_text(&self) -> String {
        match self {
            Self::None => "none".into(),
            Self::All => "all".into(),
            Self::Names(n) => n.join(", "),
        }
    }
}

/// The timelines an element declares, and the names it hoists (not inherited).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TimelineDecls {
    /// `scroll-timeline-name`; an empty string is `none`.
    pub scroll_names: Vec<String>,
    pub scroll_axes: Vec<ScrollAxis>,
    /// `view-timeline-name`; an empty string is `none`.
    pub view_names: Vec<String>,
    pub view_axes: Vec<ScrollAxis>,
    pub view_insets: Vec<ViewTimelineInset>,
    pub scope: TimelineScope,
}

/// A timeline an element declares, as found by name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeclaredTimeline {
    /// The element is the scroller.
    Scroll(ScrollAxis),
    /// The element is the subject.
    View(ScrollAxis, ViewTimelineInset),
}

fn pick<T: Clone>(list: &[T], i: usize, default: T) -> T {
    if list.is_empty() { default } else { list[i % list.len()].clone() }
}

impl TimelineDecls {
    /// The named scroll timelines, with their axes.
    pub fn scroll_timelines(&self) -> Vec<(&str, ScrollAxis)> {
        self.scroll_names
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.is_empty())
            .map(|(i, n)| (n.as_str(), pick(&self.scroll_axes, i, ScrollAxis::Block)))
            .collect()
    }

    /// The named view timelines, with their axes and insets.
    pub fn view_timelines(&self) -> Vec<(&str, ScrollAxis, ViewTimelineInset)> {
        self.view_names
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.is_empty())
            .map(|(i, n)| {
                (n.as_str(), pick(&self.view_axes, i, ScrollAxis::Block), pick(&self.view_insets, i, ViewTimelineInset::default()))
            })
            .collect()
    }

    /// The timeline this element declares under `name`. Within one element a name later
    /// in its list wins, and a scroll timeline wins over a view timeline (§4.1).
    pub fn declares(&self, name: &str) -> Option<DeclaredTimeline> {
        if let Some((_, axis)) = self.scroll_timelines().into_iter().rev().find(|(n, _)| *n == name) {
            return Some(DeclaredTimeline::Scroll(axis));
        }
        self.view_timelines()
            .into_iter()
            .rev()
            .find(|(n, _, _)| *n == name)
            .map(|(_, axis, inset)| DeclaredTimeline::View(axis, inset))
    }

    pub fn is_empty(&self) -> bool {
        self.scroll_names.iter().all(String::is_empty)
            && self.view_names.iter().all(String::is_empty)
            && self.scope == TimelineScope::None
    }
}

fn parse_name_list(text: &str) -> Option<Vec<String>> {
    let items = split_list(text);
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let w = item.trim();
        if w.eq_ignore_ascii_case("none") {
            out.push(String::new());
        } else if is_dashed_ident(w) {
            out.push(w.to_string());
        } else {
            return None;
        }
    }
    // `none` alone is the initial value: no names.
    if out.len() == 1 && out[0].is_empty() {
        out.clear();
    }
    Some(out)
}

fn parse_axis_list(text: &str) -> Option<Vec<ScrollAxis>> {
    split_list(text).iter().map(|i| ScrollAxis::parse(i.trim())).collect()
}

fn parse_inset(text: &str) -> Option<ViewTimelineInset> {
    let toks = split_tokens(text.trim());
    if toks.is_empty() || toks.len() > 2 {
        return None;
    }
    let one = |t: &str| -> Option<ViewInsetValue> {
        if t.eq_ignore_ascii_case("auto") {
            Some(ViewInsetValue::Auto)
        } else {
            parse_length_percentage(t).map(ViewInsetValue::Length)
        }
    };
    let start = one(&toks[0])?;
    let end = if toks.len() == 2 { one(&toks[1])? } else { start };
    Some(ViewTimelineInset { start, end })
}

fn parse_inset_list(text: &str) -> Option<Vec<ViewTimelineInset>> {
    split_list(text).iter().map(|i| parse_inset(i)).collect()
}

/// One item of the `scroll-timeline` shorthand: `<name> <axis>?`.
fn parse_scroll_item(item: &str) -> Option<(String, ScrollAxis)> {
    let toks = split_tokens(item.trim());
    let name = match toks.first()?.as_str() {
        n if n.eq_ignore_ascii_case("none") => String::new(),
        n if is_dashed_ident(n) => n.to_string(),
        _ => return None,
    };
    match toks.len() {
        1 => Some((name, ScrollAxis::Block)),
        2 => Some((name, ScrollAxis::parse(&toks[1])?)),
        _ => None,
    }
}

/// One item of the `view-timeline` shorthand: `<name> [<axis> || <inset>]?`.
fn parse_view_item(item: &str) -> Option<(String, ScrollAxis, ViewTimelineInset)> {
    let toks = split_tokens(item.trim());
    let name = match toks.first()?.as_str() {
        n if n.eq_ignore_ascii_case("none") => String::new(),
        n if is_dashed_ident(n) => n.to_string(),
        _ => return None,
    };
    let mut axis = None;
    let mut inset_toks: Vec<&str> = Vec::new();
    let mut axis_after_inset = false;
    for t in &toks[1..] {
        if let Some(a) = ScrollAxis::parse(t) {
            if axis.is_some() || (!inset_toks.is_empty() && axis_after_inset) {
                return None;
            }
            axis = Some(a);
            axis_after_inset = !inset_toks.is_empty();
            continue;
        }
        // The inset values sit together, before or after the axis.
        if axis.is_some() && !inset_toks.is_empty() && !axis_after_inset {
            return None;
        }
        inset_toks.push(t);
    }
    let inset = if inset_toks.is_empty() { ViewTimelineInset::default() } else { parse_inset(&inset_toks.join(" "))? };
    Some((name, axis.unwrap_or_default(), inset))
}

fn parse_scope(text: &str) -> Option<TimelineScope> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("none") {
        return Some(TimelineScope::None);
    }
    if t.eq_ignore_ascii_case("all") {
        return Some(TimelineScope::All);
    }
    let names: Option<Vec<String>> =
        split_list(t).iter().map(|i| is_dashed_ident(i.trim()).then(|| i.trim().to_string())).collect();
    names.filter(|n| !n.is_empty()).map(TimelineScope::Names)
}

/// The timeline properties an element can declare.
pub fn is_timeline_property(name: &str) -> bool {
    matches!(
        name,
        "scroll-timeline"
            | "scroll-timeline-name"
            | "scroll-timeline-axis"
            | "view-timeline"
            | "view-timeline-name"
            | "view-timeline-axis"
            | "view-timeline-inset"
            | "timeline-scope"
    )
}

/// Applies a `scroll-timeline*`, `view-timeline*` or `timeline-scope` declaration (its
/// value as text). An invalid value leaves the element's values as they were.
pub fn apply_timeline_decl(computed: &mut ComputedValues, parent: Option<&ComputedValues>, name: &str, text: &str) {
    let text = text.trim();
    let low = text.to_ascii_lowercase();
    let wide = matches!(low.as_str(), "inherit" | "initial" | "unset" | "revert" | "revert-layer");
    if wide {
        let src = if low == "inherit" { parent.and_then(|p| p.timelines.as_deref()).cloned().unwrap_or_default() } else { TimelineDecls::default() };
        let d = Arc::make_mut(computed.timelines.get_or_insert_with(Default::default));
        match name {
            "scroll-timeline" => {
                d.scroll_names = src.scroll_names;
                d.scroll_axes = src.scroll_axes;
            }
            "scroll-timeline-name" => d.scroll_names = src.scroll_names,
            "scroll-timeline-axis" => d.scroll_axes = src.scroll_axes,
            "view-timeline" => {
                d.view_names = src.view_names;
                d.view_axes = src.view_axes;
                d.view_insets = src.view_insets;
            }
            "view-timeline-name" => d.view_names = src.view_names,
            "view-timeline-axis" => d.view_axes = src.view_axes,
            "view-timeline-inset" => d.view_insets = src.view_insets,
            "timeline-scope" => d.scope = src.scope,
            _ => {}
        }
        finish(computed);
        return;
    }
    match name {
        "scroll-timeline-name" => {
            if let Some(v) = parse_name_list(text) {
                decls(computed).scroll_names = v;
            }
        }
        "scroll-timeline-axis" => {
            if let Some(v) = parse_axis_list(text) {
                decls(computed).scroll_axes = v;
            }
        }
        "scroll-timeline" => {
            let items: Option<Vec<_>> = split_list(text).iter().map(|i| parse_scroll_item(i)).collect();
            if let Some(items) = items {
                let d = decls(computed);
                let none = items.len() == 1 && items[0].0.is_empty();
                d.scroll_names = if none { Vec::new() } else { items.iter().map(|i| i.0.clone()).collect() };
                d.scroll_axes = if none { Vec::new() } else { items.iter().map(|i| i.1).collect() };
            }
        }
        "view-timeline-name" => {
            if let Some(v) = parse_name_list(text) {
                decls(computed).view_names = v;
            }
        }
        "view-timeline-axis" => {
            if let Some(v) = parse_axis_list(text) {
                decls(computed).view_axes = v;
            }
        }
        "view-timeline-inset" => {
            if let Some(v) = parse_inset_list(text) {
                decls(computed).view_insets = v;
            }
        }
        "view-timeline" => {
            let items: Option<Vec<_>> = split_list(text).iter().map(|i| parse_view_item(i)).collect();
            if let Some(items) = items {
                let d = decls(computed);
                let none = items.len() == 1 && items[0].0.is_empty();
                d.view_names = if none { Vec::new() } else { items.iter().map(|i| i.0.clone()).collect() };
                d.view_axes = if none { Vec::new() } else { items.iter().map(|i| i.1).collect() };
                d.view_insets = if none { Vec::new() } else { items.iter().map(|i| i.2).collect() };
            }
        }
        "timeline-scope" => {
            if let Some(v) = parse_scope(text) {
                decls(computed).scope = v;
            }
        }
        _ => {}
    }
    finish(computed);
}

fn decls(computed: &mut ComputedValues) -> &mut TimelineDecls {
    Arc::make_mut(computed.timelines.get_or_insert_with(Default::default))
}

/// Drops an all-initial declaration set, so elements without timelines carry nothing.
fn finish(computed: &mut ComputedValues) {
    if computed.timelines.as_ref().is_some_and(|d| *d.as_ref() == TimelineDecls::default()) {
        computed.timelines = None;
    }
}

fn list_css<T>(items: &[T], f: impl Fn(&T) -> String, initial: &str) -> String {
    if items.is_empty() {
        return initial.to_string();
    }
    items.iter().map(f).collect::<Vec<_>>().join(", ")
}

/// `getComputedStyle()` text for the timeline and `animation-timeline` / `animation-range`
/// properties, or `None` for any other property.
pub fn computed_css(cv: &ComputedValues, prop: &str) -> Option<String> {
    let d = cv.timelines.as_deref().cloned().unwrap_or_default();
    let name_css = |n: &String| if n.is_empty() { "none".to_string() } else { n.clone() };
    let anim = cv.animation.as_deref();
    let count = anim.map_or(1, |a| a.names.len().max(1));
    Some(match prop {
        "scroll-timeline-name" => list_css(&d.scroll_names, name_css, "none"),
        "scroll-timeline-axis" => {
            let n = d.scroll_names.len().max(1);
            (0..n).map(|i| axis_css(pick(&d.scroll_axes, i, ScrollAxis::Block)).to_string()).collect::<Vec<_>>().join(", ")
        }
        "scroll-timeline" => {
            if d.scroll_names.is_empty() {
                return Some("none".into());
            }
            d.scroll_names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let axis = pick(&d.scroll_axes, i, ScrollAxis::Block);
                    if axis == ScrollAxis::Block { name_css(n) } else { format!("{} {}", name_css(n), axis_css(axis)) }
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        "view-timeline-name" => list_css(&d.view_names, name_css, "none"),
        "view-timeline-axis" => {
            let n = d.view_names.len().max(1);
            (0..n).map(|i| axis_css(pick(&d.view_axes, i, ScrollAxis::Block)).to_string()).collect::<Vec<_>>().join(", ")
        }
        "view-timeline-inset" => {
            let n = d.view_names.len().max(1);
            (0..n).map(|i| inset_css(&pick(&d.view_insets, i, ViewTimelineInset::default()))).collect::<Vec<_>>().join(", ")
        }
        "view-timeline" => {
            if d.view_names.is_empty() {
                return Some("none".into());
            }
            d.view_names
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let mut s = name_css(n);
                    let axis = pick(&d.view_axes, i, ScrollAxis::Block);
                    if axis != ScrollAxis::Block {
                        s.push(' ');
                        s.push_str(axis_css(axis));
                    }
                    let inset = pick(&d.view_insets, i, ViewTimelineInset::default());
                    if inset != ViewTimelineInset::default() {
                        s.push(' ');
                        s.push_str(&inset_css(&inset));
                    }
                    s
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        "timeline-scope" => d.scope.css_text(),
        "animation-timeline" => (0..count)
            .map(|i| anim.map_or(TimelineRef::Auto, |a| pick(&a.timelines, i, TimelineRef::Auto)).css_text())
            .collect::<Vec<_>>()
            .join(", "),
        "animation-range-start" => (0..count)
            .map(|i| anim.map_or(RangeEdge::Normal, |a| pick(&a.range_starts, i, RangeEdge::Normal)).css_text(false))
            .collect::<Vec<_>>()
            .join(", "),
        "animation-range-end" => (0..count)
            .map(|i| anim.map_or(RangeEdge::Normal, |a| pick(&a.range_ends, i, RangeEdge::Normal)).css_text(true))
            .collect::<Vec<_>>()
            .join(", "),
        "animation-range" => (0..count)
            .map(|i| {
                let s = anim.map_or(RangeEdge::Normal, |a| pick(&a.range_starts, i, RangeEdge::Normal));
                let e = anim.map_or(RangeEdge::Normal, |a| pick(&a.range_ends, i, RangeEdge::Normal));
                range_item_css(&s, &e)
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------
// Timeline sources and positions
// ---------------------------------------------------------------------------------------

/// What a timeline reads, as the engine measured it after layout.
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineSource {
    /// No usable scroller or subject: the timeline is inactive and the animation has no
    /// effect.
    Inactive,
    /// A scroll progress timeline over `scroller`'s scroll range on `axis`.
    Scroll { scroller: ScrollerMetrics, axis: ScrollAxis },
    /// A view progress timeline of `subject` in `scroller`.
    View { scroller: ScrollerMetrics, subject: ViewSubjectMetrics, axis: ScrollAxis, inset: ViewTimelineInset },
}

/// Where a scroll position is in a timeline and in one animation's attachment range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelinePosition {
    /// The timeline's progress, `0..=1`.
    pub timeline_progress: f64,
    /// The position in the animation's attachment range: 0 at its start, 1 at its end
    /// (below 0 before it, above 1 after it).
    pub range_progress: f64,
    /// The attachment range's start and end as fractions of the timeline.
    pub range_start: f64,
    pub range_end: f64,
    /// The timeline is at its start or end (the scroller cannot move further that way).
    pub at_start: bool,
    pub at_end: bool,
}

const EPS: f64 = 1e-6;

impl TimelineSource {
    /// The timeline's position for an animation attached over `[start, end]`. `None`
    /// when the timeline is inactive. `font_size` resolves `em` in range offsets and
    /// insets.
    pub fn position(&self, start: RangeEdge, end: RangeEdge, font_size: f64, viewport: ViewportMetrics) -> Option<TimelinePosition> {
        let calc = TimelineProgressCalculator::new();
        match self {
            Self::Inactive => None,
            Self::Scroll { scroller, axis } => {
                if !scroller.has_scroll_range(*axis) {
                    return None;
                }
                let (offset, max, _) = scroller.axis_metrics(*axis);
                let offset = offset.clamp(0.0, max);
                let edge = |e: RangeEdge, normal: f64| match e {
                    RangeEdge::Normal => normal,
                    // Named ranges are view timeline ranges; on a scroll timeline each
                    // covers the whole scroll range.
                    RangeEdge::Offset(_, l) => l.resolve_px_without_container(viewport, font_size, max),
                };
                let s = edge(start, 0.0);
                let e = edge(end, max);
                Some(TimelinePosition {
                    timeline_progress: offset / max,
                    range_progress: range_fraction(offset, s, e),
                    range_start: s / max,
                    range_end: e / max,
                    at_start: offset <= EPS,
                    at_end: offset >= max - 1e-3,
                })
            }
            Self::View { scroller, subject, axis, inset } => {
                if !scroller.has_scroll_range(*axis) {
                    return None;
                }
                let vt = ViewTimeline::anonymous(*axis, *inset);
                let mut subject = *subject;
                subject.font_size = font_size;
                let (offset, max, _) = scroller.axis_metrics(*axis);
                let offset = offset.clamp(0.0, max);
                let bounds = |name: AnimationRangeName| calc.view_named_range_bounds(&vt, scroller, &subject, name, viewport);
                let (c0, c1) = bounds(AnimationRangeName::Cover);
                let span = c1 - c0;
                if span.abs() <= EPS {
                    return None;
                }
                let edge = |e: RangeEdge, normal: f64| match e {
                    RangeEdge::Normal => normal,
                    RangeEdge::Offset(name, l) => {
                        let (r0, r1) = bounds(name.unwrap_or(AnimationRangeName::Cover));
                        r0 + l.resolve_px_without_container(viewport, font_size, r1 - r0)
                    }
                };
                let s = edge(start, c0);
                let e = edge(end, c1);
                let raw = (offset - c0) / span;
                Some(TimelinePosition {
                    timeline_progress: raw.clamp(0.0, 1.0),
                    range_progress: range_fraction(offset, s, e),
                    range_start: (s - c0) / span,
                    range_end: (e - c0) / span,
                    at_start: raw <= EPS,
                    at_end: raw >= 1.0 - EPS,
                })
            }
        }
    }
}

/// How far `offset` is through `[start, end]`. An empty range is a step at its start.
fn range_fraction(offset: f64, start: f64, end: f64) -> f64 {
    let span = end - start;
    if span.abs() <= EPS {
        return if offset < start { -1.0 } else { 2.0 };
    }
    (offset - start) / span
}

/// The length a progress-based animation's timing is converted into (100%).
pub const PROGRESS_DURATION: f64 = 100.0;

/// Web Animations 2: on a progress-based timeline an animation's timing is
/// converted to proportions of the timeline. `auto` duration fills the attachment range
/// (divided among the iterations, delays ignored); a time-based duration and delays are
/// scaled so that together they fill it.
pub fn progress_timing(spec: &AnimationSpec) -> AnimationSpec {
    let mut out = spec.clone();
    let iters = spec.iterations.max(0.0);
    if spec.duration_auto {
        out.delay_ms = 0.0;
        out.end_delay_ms = 0.0;
        out.duration_ms = if iters.is_finite() && iters > 0.0 { PROGRESS_DURATION / iters } else { 0.0 };
        return out;
    }
    let active = if spec.duration_ms <= 0.0 || iters == 0.0 { 0.0 } else { spec.duration_ms * iters };
    let total = spec.delay_ms.max(0.0) + active + spec.end_delay_ms.max(0.0);
    if !total.is_finite() || total <= 0.0 {
        out.delay_ms = 0.0;
        out.end_delay_ms = 0.0;
        out.duration_ms = if iters.is_finite() && iters > 0.0 && spec.duration_ms > 0.0 { PROGRESS_DURATION / iters } else { 0.0 };
        return out;
    }
    let k = PROGRESS_DURATION / total;
    out.delay_ms = spec.delay_ms.max(0.0) * k;
    out.end_delay_ms = spec.end_delay_ms.max(0.0) * k;
    out.duration_ms = spec.duration_ms * k;
    out
}

/// The local time (in [`PROGRESS_DURATION`] units) of an animation at `pos`.
pub fn progress_local(pos: &TimelinePosition) -> f64 {
    pos.range_progress * PROGRESS_DURATION
}

/// Samples a progress-based animation (its timing already converted with
/// [`progress_timing`]). At the end of a timeline the end of the active interval counts as
/// active (Web Animations 2: "at progress timeline boundary"), so scrolling all the way
/// down shows the last keyframe even without `fill: forwards`.
pub fn sample_progress(spec: &AnimationSpec, pos: &TimelinePosition) -> Option<crate::animation::Sample> {
    let local = progress_local(pos);
    if let Some(s) = crate::animation::sample(spec, local) {
        return Some(s);
    }
    let end = crate::animation::end_time(spec);
    let at_boundary = (pos.at_end && (local - end).abs() <= 1e-6) || (pos.at_start && local.abs() <= 1e-6);
    if !at_boundary {
        return None;
    }
    let mut filled = spec.clone();
    filled.fill = match spec.fill {
        FillMode::None if local > 0.0 => FillMode::Forwards,
        FillMode::None => FillMode::Backwards,
        FillMode::Backwards if local > 0.0 => FillMode::Both,
        FillMode::Forwards if local <= 0.0 => FillMode::Both,
        f => f,
    };
    crate::animation::sample(&filled, local)
}

/// Whether a progress-based animation at `pos` is in its before (1), active (2) or after
/// (3) phase, for its events.
pub fn progress_phase(spec: &AnimationSpec, pos: &TimelinePosition) -> u8 {
    let t = progress_local(pos) - spec.delay_ms;
    let active = (spec.duration_ms * spec.iterations).max(0.0);
    if t < 0.0 {
        1
    } else if t < active || (pos.at_end && (t - active).abs() <= 1e-6) {
        2
    } else {
        3
    }
}

// ---------------------------------------------------------------------------------------
// The snapshot a style pass reads
// ---------------------------------------------------------------------------------------

/// What the engine measured for each timeline a style pass used, and what the next pass
/// asks for.
#[derive(Debug, Default)]
pub struct TimelineSnapshot {
    entries: HashMap<(AnimTarget, String), (TimelineRef, TimelineSource)>,
    viewport: ViewportMetrics,
    requests: Mutex<HashMap<(AnimTarget, String), TimelineRef>>,
}

impl Clone for TimelineSnapshot {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            viewport: self.viewport,
            requests: Mutex::new(self.requests.lock().map(|r| r.clone()).unwrap_or_default()),
        }
    }
}

impl TimelineSnapshot {
    /// An empty snapshot for a viewport of `width` x `height` CSS px with a root font
    /// size of `root_font_size`.
    pub fn new(width: f64, height: f64, root_font_size: f64) -> Self {
        let mut viewport = ViewportMetrics::new(width, height);
        viewport.root_font_size = root_font_size;
        Self { entries: HashMap::new(), viewport, requests: Mutex::new(HashMap::new()) }
    }

    pub fn viewport(&self) -> ViewportMetrics {
        self.viewport
    }

    /// Records what `timeline` of the box `target` reads.
    pub fn insert(&mut self, target: AnimTarget, timeline: &TimelineRef, source: TimelineSource) {
        self.entries.insert((target, timeline.key()), (timeline.clone(), source));
    }

    /// The source of `timeline` for `target`, and notes that a style pass used it.
    pub fn lookup(&self, target: AnimTarget, timeline: &TimelineRef) -> Option<&TimelineSource> {
        let key = (target, timeline.key());
        if let Ok(mut r) = self.requests.lock() {
            r.entry(key.clone()).or_insert_with(|| timeline.clone());
        }
        self.entries.get(&key).map(|(_, s)| s)
    }

    /// The timelines style passes asked for since the last call, in a stable order.
    pub fn take_requests(&self) -> Vec<(AnimTarget, TimelineRef)> {
        let mut out: Vec<(AnimTarget, TimelineRef)> = self
            .requests
            .lock()
            .map(|mut r| std::mem::take(&mut *r).into_iter().map(|((t, _), tl)| (t, tl)).collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.key().cmp(&b.1.key())));
        out
    }

    /// The timelines this snapshot measured.
    pub fn measured(&self) -> Vec<(AnimTarget, TimelineRef)> {
        let mut out: Vec<(AnimTarget, TimelineRef)> = self.entries.iter().map(|((t, _), (tl, _))| (*t, tl.clone())).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.key().cmp(&b.1.key())));
        out
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether `other` measured the same timelines at the same positions (to a hundredth
    /// of a pixel), so restyling with it would change nothing.
    pub fn same_as(&self, other: &TimelineSnapshot) -> bool {
        self.entries.len() == other.entries.len()
            && self.viewport == other.viewport
            && self.entries.iter().all(|(k, (_, a))| other.entries.get(k).is_some_and(|(_, b)| same_source(a, b)))
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.01
}

fn same_metrics(a: &ScrollerMetrics, b: &ScrollerMetrics) -> bool {
    a.scroller_id == b.scroller_id
        && close(a.scroll_left, b.scroll_left)
        && close(a.scroll_top, b.scroll_top)
        && close(a.scroll_width, b.scroll_width)
        && close(a.scroll_height, b.scroll_height)
        && close(a.client_width, b.client_width)
        && close(a.client_height, b.client_height)
        && a.is_scroll_container == b.is_scroll_container
        && close(a.scroll_padding_start, b.scroll_padding_start)
        && close(a.scroll_padding_end, b.scroll_padding_end)
}

fn same_rect(a: &LayoutRect, b: &LayoutRect) -> bool {
    close(a.x, b.x) && close(a.y, b.y) && close(a.width, b.width) && close(a.height, b.height)
}

fn same_source(a: &TimelineSource, b: &TimelineSource) -> bool {
    match (a, b) {
        (TimelineSource::Inactive, TimelineSource::Inactive) => true,
        (TimelineSource::Scroll { scroller: s1, axis: a1 }, TimelineSource::Scroll { scroller: s2, axis: a2 }) => {
            a1 == a2 && same_metrics(s1, s2)
        }
        (
            TimelineSource::View { scroller: s1, subject: j1, axis: a1, inset: i1 },
            TimelineSource::View { scroller: s2, subject: j2, axis: a2, inset: i2 },
        ) => a1 == a2 && i1 == i2 && same_metrics(s1, s2) && same_rect(&j1.subject_rect_in_content, &j2.subject_rect_in_content),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------
// Which element a timeline belongs to
// ---------------------------------------------------------------------------------------

/// What the timeline lookup needs to know about the element tree: the parent of an
/// element, its element children, and the timelines it declares.
pub trait TimelineTree {
    type Node: Copy + Eq + std::hash::Hash;
    fn parent(&self, node: Self::Node) -> Option<Self::Node>;
    fn children(&self, node: Self::Node) -> Vec<Self::Node>;
    fn decls(&self, node: Self::Node) -> Option<&TimelineDecls>;
}

/// The element that declares the named timeline `name` as seen from `from`, and what it
/// declares (Scroll-driven Animations 1 §4.1): the nearest of `from` and its ancestors
/// that declares the name, unless an ancestor nearer than it hoists the name with
/// `timeline-scope`. A hoisted name refers to the one descendant of the scoping element
/// that declares it; with none, or more than one, the timeline is inactive (`None`).
pub fn resolve_named_timeline<T: TimelineTree>(tree: &T, from: T::Node, name: &str) -> Option<(T::Node, DeclaredTimeline)> {
    let mut cur = Some(from);
    while let Some(node) = cur {
        if let Some(d) = tree.decls(node) {
            if let Some(found) = d.declares(name) {
                return Some((node, found));
            }
            if d.scope.covers(name) {
                return scoped_descendant(tree, node, name);
            }
        }
        cur = tree.parent(node);
    }
    None
}

/// The single descendant of `scope_root` declaring `name`, skipping subtrees that hoist
/// the same name for themselves.
fn scoped_descendant<T: TimelineTree>(tree: &T, scope_root: T::Node, name: &str) -> Option<(T::Node, DeclaredTimeline)> {
    let mut found: Option<(T::Node, DeclaredTimeline)> = None;
    let mut stack = tree.children(scope_root);
    stack.reverse();
    while let Some(n) = stack.pop() {
        let d = tree.decls(n);
        if let Some(decl) = d.and_then(|d| d.declares(name)) {
            if found.is_some() {
                return None;
            }
            found = Some((n, decl));
        }
        if d.is_some_and(|d| d.scope.covers(name)) {
            continue;
        }
        let mut kids = tree.children(n);
        kids.reverse();
        stack.extend(kids);
    }
    found
}

/// Builds the metrics of an element scroller from its scroll offset, its scrollable
/// overflow size and its scrollport size.
pub fn element_scroller(
    id: u64,
    (scroll_left, scroll_top): (f64, f64),
    (scroll_width, scroll_height): (f64, f64),
    (client_width, client_height): (f64, f64),
) -> ScrollerMetrics {
    let mut m = ScrollerMetrics::new(crate::top_layer_ui::ElementId(id), scroll_width, scroll_height, client_width, client_height);
    m.scroll_left = scroll_left;
    m.scroll_top = scroll_top;
    m
}

/// A view timeline subject at `rect` in its scroller's content coordinates (its border
/// box relative to the scroller's scroll origin, as if it were not scrolled).
pub fn view_subject(subject_id: u64, scroller_id: u64, rect: LayoutRect) -> ViewSubjectMetrics {
    ViewSubjectMetrics::new(crate::top_layer_ui::ElementId(subject_id), crate::top_layer_ui::ElementId(scroller_id), rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::AnimationDirection;

    fn scroll_source(top: f64, max: f64) -> TimelineSource {
        TimelineSource::Scroll { scroller: element_scroller(1, (0.0, top), (100.0, 100.0 + max), (100.0, 100.0)), axis: ScrollAxis::Block }
    }

    #[test]
    fn timeline_ref_parsing_and_serialization() {
        assert_eq!(TimelineRef::parse("auto"), Some(TimelineRef::Auto));
        assert_eq!(TimelineRef::parse("NONE"), Some(TimelineRef::None));
        assert_eq!(TimelineRef::parse("--Page"), Some(TimelineRef::Named("--Page".into())));
        assert_eq!(TimelineRef::parse("page"), None);
        assert_eq!(TimelineRef::parse("scroll()").unwrap().css_text(), "scroll()");
        assert_eq!(TimelineRef::parse("scroll(block nearest)").unwrap().css_text(), "scroll()");
        assert_eq!(TimelineRef::parse("scroll(x root)").unwrap().css_text(), "scroll(root x)");
        assert_eq!(TimelineRef::parse("scroll(self inline)").unwrap().css_text(), "scroll(self inline)");
        assert!(TimelineRef::parse("scroll(root root)").is_none());
        assert!(TimelineRef::parse("scroll(10px)").is_none());
        assert_eq!(TimelineRef::parse("view()").unwrap().css_text(), "view()");
        assert_eq!(TimelineRef::parse("view(x 10px)").unwrap().css_text(), "view(x 10px)");
        assert_eq!(TimelineRef::parse("view(10px 20% inline)").unwrap().css_text(), "view(inline 10px 20%)");
        assert_eq!(TimelineRef::parse("view(auto)").unwrap().css_text(), "view()");
        assert_eq!(TimelineRef::parse("view(auto 5px)").unwrap().css_text(), "view(auto 5px)");
        assert!(TimelineRef::parse("view(1px 2px 3px)").is_none());
        assert!(TimelineRef::parse("view(x y)").is_none());
        assert!(!TimelineRef::Auto.is_progress_based() && TimelineRef::None.is_progress_based());
    }

    #[test]
    fn range_edges_and_shorthand() {
        assert_eq!(RangeEdge::parse("normal", false), Some(RangeEdge::Normal));
        assert_eq!(RangeEdge::parse("entry", false), Some(RangeEdge::Offset(Some(AnimationRangeName::Entry), CssLength::percent(0.0))));
        assert_eq!(RangeEdge::parse("exit", true), Some(RangeEdge::Offset(Some(AnimationRangeName::Exit), CssLength::percent(100.0))));
        assert_eq!(RangeEdge::parse("contain 20px", true), Some(RangeEdge::Offset(Some(AnimationRangeName::Contain), CssLength::px(20.0))));
        assert_eq!(RangeEdge::parse("30%", true), Some(RangeEdge::Offset(None, CssLength::percent(30.0))));
        assert!(RangeEdge::parse("20px entry", false).is_none());
        assert!(RangeEdge::parse("sideways", false).is_none());
        assert_eq!(RangeEdge::parse("entry", false).unwrap().css_text(false), "entry");
        assert_eq!(RangeEdge::parse("entry 100%", false).unwrap().css_text(false), "entry 100%");
        assert_eq!(RangeEdge::parse("exit", true).unwrap().css_text(true), "exit");

        let (s, e) = parse_range_item("entry").unwrap();
        assert_eq!(range_item_css(&s, &e), "entry");
        assert_eq!(e, RangeEdge::Offset(Some(AnimationRangeName::Entry), CssLength::percent(100.0)));
        let (s, e) = parse_range_item("entry 10% exit 90%").unwrap();
        assert_eq!(range_item_css(&s, &e), "entry 10% exit 90%");
        let (s, e) = parse_range_item("10% 90%").unwrap();
        assert_eq!((s, e), (RangeEdge::Offset(None, CssLength::percent(10.0)), RangeEdge::Offset(None, CssLength::percent(90.0))));
        let (s, e) = parse_range_item("20px").unwrap();
        assert_eq!(e, RangeEdge::Normal);
        assert_eq!(range_item_css(&s, &e), "20px");
        let (s, e) = parse_range_item("entry exit").unwrap();
        assert_eq!(range_item_css(&s, &e), "entry exit");
        let (s, e) = parse_range_item("contain 10% contain").unwrap();
        assert_eq!(range_item_css(&s, &e), "contain 10%");
        let (_, e) = parse_range_item("cover 25% 75%").unwrap();
        assert_eq!(e, RangeEdge::Offset(None, CssLength::percent(75.0)));
        assert_eq!(parse_range_item("normal").map(|(s, e)| range_item_css(&s, &e)).as_deref(), Some("normal"));
        assert_eq!(parse_range_item("normal 50%").map(|(s, e)| range_item_css(&s, &e)).as_deref(), Some("normal 50%"));
        // `<start> <end>`: "entry 1px" then a bare length end.
        let (s2, e2) = parse_range_item("entry 1px 2px").unwrap();
        assert_eq!(s2, RangeEdge::Offset(Some(AnimationRangeName::Entry), CssLength::px(1.0)));
        assert_eq!(e2, RangeEdge::Offset(None, CssLength::px(2.0)));
        assert!(parse_range_item("entry 1px 2px 3px").is_none());
        assert!(parse_range_item("entry bogus").is_none());
        assert!(parse_range_item("").is_none());
    }

    #[test]
    fn declarations_and_lookup_rules() {
        let mut cv = ComputedValues::default();
        apply_timeline_decl(&mut cv, None, "scroll-timeline", "--a x, --b");
        apply_timeline_decl(&mut cv, None, "view-timeline", "--b inline 10px, --c 5px block");
        let d = cv.timelines.as_deref().unwrap();
        assert_eq!(d.declares("--a"), Some(DeclaredTimeline::Scroll(ScrollAxis::X)));
        // The scroll timeline wins over the view timeline of the same name.
        assert_eq!(d.declares("--b"), Some(DeclaredTimeline::Scroll(ScrollAxis::Block)));
        assert_eq!(d.declares("--c"), Some(DeclaredTimeline::View(ScrollAxis::Block, ViewTimelineInset::px(5.0, 5.0))));
        assert_eq!(computed_css(&cv, "scroll-timeline").unwrap(), "--a x, --b");
        assert_eq!(computed_css(&cv, "view-timeline").unwrap(), "--b inline 10px, --c 5px");
        assert_eq!(computed_css(&cv, "view-timeline-inset").unwrap(), "10px, 5px");
        // Invalid values change nothing.
        apply_timeline_decl(&mut cv, None, "scroll-timeline-name", "plain");
        assert_eq!(computed_css(&cv, "scroll-timeline-name").unwrap(), "--a, --b");
        apply_timeline_decl(&mut cv, None, "view-timeline", "--x 1px 2px 3px");
        assert_eq!(computed_css(&cv, "view-timeline-name").unwrap(), "--b, --c");
        apply_timeline_decl(&mut cv, None, "timeline-scope", "--a, --z");
        assert_eq!(computed_css(&cv, "timeline-scope").unwrap(), "--a, --z");
        apply_timeline_decl(&mut cv, None, "scroll-timeline", "none");
        apply_timeline_decl(&mut cv, None, "view-timeline", "initial");
        apply_timeline_decl(&mut cv, None, "timeline-scope", "none");
        assert!(cv.timelines.is_none(), "all initial again: nothing kept");
        assert_eq!(computed_css(&cv, "scroll-timeline").unwrap(), "none");
        assert_eq!(computed_css(&cv, "view-timeline-axis").unwrap(), "block");
    }

    struct Tree {
        parents: Vec<Option<usize>>,
        decls: Vec<Option<TimelineDecls>>,
    }

    impl TimelineTree for Tree {
        type Node = usize;
        fn parent(&self, n: usize) -> Option<usize> {
            self.parents[n]
        }
        fn children(&self, n: usize) -> Vec<usize> {
            (0..self.parents.len()).filter(|c| self.parents[*c] == Some(n)).collect()
        }
        fn decls(&self, n: usize) -> Option<&TimelineDecls> {
            self.decls[n].as_ref()
        }
    }

    fn scroll_decl(name: &str) -> Option<TimelineDecls> {
        Some(TimelineDecls { scroll_names: vec![name.into()], ..Default::default() })
    }

    #[test]
    fn named_lookup_walks_ancestors_and_scopes() {
        // 0 root (scope --t) -> 1 (declares --t), 2 (animated); 2 -> 3 (declares --t) -> 4
        let mut t = Tree { parents: vec![None, Some(0), Some(0), Some(2), Some(3)], decls: vec![None; 5] };
        t.decls[0] = Some(TimelineDecls { scope: TimelineScope::Names(vec!["--t".into()]), ..Default::default() });
        t.decls[1] = scroll_decl("--t");
        // A sibling's timeline is reachable through the scope.
        assert_eq!(resolve_named_timeline(&t, 2, "--t").map(|r| r.0), Some(1));
        t.decls[3] = scroll_decl("--t");
        // An ancestor's own declaration is nearer than the scope.
        assert_eq!(resolve_named_timeline(&t, 4, "--t").map(|r| r.0), Some(3));
        // Two declarations under the scope: ambiguous, inactive.
        assert_eq!(resolve_named_timeline(&t, 2, "--t"), None);
        // Unknown names are inactive.
        assert_eq!(resolve_named_timeline(&t, 4, "--nope"), None);
        // Without the scope only ancestors count.
        t.decls[0] = None;
        t.decls[3] = None;
        assert_eq!(resolve_named_timeline(&t, 2, "--t"), None);
    }

    #[test]
    fn scroll_positions_and_ranges() {
        let vp = ViewportMetrics::new(800.0, 600.0);
        let src = scroll_source(50.0, 200.0);
        let p = src.position(RangeEdge::Normal, RangeEdge::Normal, 16.0, vp).unwrap();
        assert!((p.timeline_progress - 0.25).abs() < 1e-9 && (p.range_progress - 0.25).abs() < 1e-9);
        let p = src
            .position(RangeEdge::Offset(None, CssLength::px(100.0)), RangeEdge::Offset(None, CssLength::percent(100.0)), 16.0, vp)
            .unwrap();
        assert!(p.range_progress < 0.0, "before the range");
        let p = scroll_source(200.0, 200.0).position(RangeEdge::Normal, RangeEdge::Normal, 16.0, vp).unwrap();
        assert!(p.at_end && (p.range_progress - 1.0).abs() < 1e-9);
        // No scroll range: inactive.
        assert!(scroll_source(0.0, 0.0).position(RangeEdge::Normal, RangeEdge::Normal, 16.0, vp).is_none());
        assert!(TimelineSource::Inactive.position(RangeEdge::Normal, RangeEdge::Normal, 16.0, vp).is_none());
    }

    #[test]
    fn view_positions_follow_the_named_ranges() {
        // A 100px scrollport over 1000px of content; the subject is 50px tall at 400px.
        let vp = ViewportMetrics::new(800.0, 600.0);
        let src = |top: f64| TimelineSource::View {
            scroller: element_scroller(1, (0.0, top), (100.0, 1000.0), (100.0, 100.0)),
            subject: view_subject(2, 1, LayoutRect { x: 0.0, y: 400.0, width: 100.0, height: 50.0 }),
            axis: ScrollAxis::Block,
            inset: ViewTimelineInset::default(),
        };
        // cover: from 300 (subject top at scrollport bottom) to 450 (subject bottom at top).
        let p = src(375.0).position(RangeEdge::Normal, RangeEdge::Normal, 16.0, vp).unwrap();
        assert!((p.timeline_progress - 0.5).abs() < 1e-9);
        let entry = |pct| RangeEdge::Offset(Some(AnimationRangeName::Entry), CssLength::percent(pct));
        // entry: 300..350
        let p = src(325.0).position(entry(0.0), entry(100.0), 16.0, vp).unwrap();
        assert!((p.range_progress - 0.5).abs() < 1e-9, "{p:?}");
        let p = src(360.0).position(entry(0.0), entry(100.0), 16.0, vp).unwrap();
        assert!(p.range_progress > 1.0);
        // contain: 350..400 for a subject smaller than the scrollport.
        let contain = |pct| RangeEdge::Offset(Some(AnimationRangeName::Contain), CssLength::percent(pct));
        let p = src(375.0).position(contain(0.0), contain(100.0), 16.0, vp).unwrap();
        assert!((p.range_progress - 0.5).abs() < 1e-9);
        assert!((p.range_start - 1.0 / 3.0).abs() < 1e-9 && (p.range_end - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn timing_conversion_fills_the_range() {
        let base = AnimationSpec {
            name: "a".into(),
            duration_ms: 1000.0,
            delay_ms: 0.0,
            easing: crate::animation::Easing::Linear,
            iterations: 1.0,
            direction: AnimationDirection::Normal,
            fill: FillMode::None,
            paused: false,
            end_delay_ms: 0.0,
            duration_auto: false,
            timeline: TimelineRef::parse("scroll()").unwrap(),
            range_start: RangeEdge::Normal,
            range_end: RangeEdge::Normal,
        };
        let p = progress_timing(&base);
        assert_eq!((p.duration_ms, p.delay_ms), (100.0, 0.0));
        let mut d = base.clone();
        d.delay_ms = 1000.0;
        let p = progress_timing(&d);
        assert_eq!((p.duration_ms, p.delay_ms), (50.0, 50.0));
        let mut a = base.clone();
        a.duration_auto = true;
        a.iterations = 4.0;
        a.delay_ms = 3000.0;
        let p = progress_timing(&a);
        assert_eq!((p.duration_ms, p.delay_ms), (25.0, 0.0));
        let mut z = base.clone();
        z.duration_ms = 0.0;
        assert_eq!(progress_timing(&z).duration_ms, 0.0);

        let pos = |rp: f64, at_end: bool| TimelinePosition {
            timeline_progress: rp.clamp(0.0, 1.0),
            range_progress: rp,
            range_start: 0.0,
            range_end: 1.0,
            at_start: rp <= 0.0,
            at_end,
        };
        let p = progress_timing(&base);
        assert!((sample_progress(&p, &pos(0.3, false)).unwrap().progress - 0.3).abs() < 1e-9);
        // The end of the timeline shows the last frame even with `fill: none`.
        assert_eq!(sample_progress(&p, &pos(1.0, true)).unwrap().progress, 1.0);
        // The end of a range in the middle of the timeline does not.
        assert!(sample_progress(&p, &pos(1.0, false)).is_none());
        assert_eq!(progress_phase(&p, &pos(1.0, true)), 2);
        assert_eq!(progress_phase(&p, &pos(1.0, false)), 3);
        assert_eq!(progress_phase(&p, &pos(-0.1, false)), 1);
    }

    #[test]
    fn snapshot_records_requests_and_compares() {
        let mut a = TimelineSnapshot::new(800.0, 600.0, 16.0);
        let tl = TimelineRef::parse("scroll()").unwrap();
        assert!(a.lookup((3, 0), &tl).is_none());
        assert_eq!(a.take_requests(), vec![((3, 0), tl.clone())]);
        assert!(a.take_requests().is_empty());
        a.insert((3, 0), &tl, scroll_source(10.0, 100.0));
        let mut b = TimelineSnapshot::new(800.0, 600.0, 16.0);
        b.insert((3, 0), &tl, scroll_source(10.001, 100.0));
        assert!(a.same_as(&b));
        b.insert((3, 0), &tl, scroll_source(11.0, 100.0));
        assert!(!a.same_as(&b));
        assert!(a.lookup((3, 0), &tl).is_some());
        assert_eq!(a.measured().len(), 1);
    }
}
