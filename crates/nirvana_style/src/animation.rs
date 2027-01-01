//! CSS Animations 1 (`@keyframes`, `animation-*`) and CSS Transitions 1 (`transition-*`).
//!
//! The style system samples animations while it computes styles: after an element's
//! declarations are cascaded, each running animation writes its value for the current
//! time on top (above normal declarations, below `!important` ones, CSS Cascade 5 §6.1),
//! so inherited animated values (a `color` animation) reach the element's children too.
//!
//! Time comes from a [`Timeline`] the engine owns and advances; it remembers when each
//! animation of each element started, so restyling the page keeps animations going
//! instead of restarting them. Without a timeline (plain `compute_styles`) every
//! animation is sampled at its start, which still applies negative delays and
//! `animation-fill-mode`.

use crate::effects::TransformOp;
use crate::values::{ComputedValues, Length};
use nirvana_core::color::Rgba;
use nirvana_css::ast::{Declaration, KeyframesRule, StyleSheet};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------
// Timing functions
// ---------------------------------------------------------------------------------------

/// Where a `steps()` function jumps (CSS Easing 1 §2.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// An easing function (CSS Easing 1).
#[derive(Debug, Clone, PartialEq)]
pub enum Easing {
    Linear,
    CubicBezier(f64, f64, f64, f64),
    Steps(u32, StepPosition),
    /// `linear(0, 0.25 75%, 1)`: points `(input, output)` with inputs filled in.
    Points(Vec<(f64, f64)>),
}

impl Default for Easing {
    fn default() -> Self {
        Easing::ease()
    }
}

impl Easing {
    pub fn ease() -> Self {
        Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)
    }

    /// Parses one `<easing-function>`; `None` when it is not valid.
    pub fn parse(text: &str) -> Option<Easing> {
        let t = text.trim().to_ascii_lowercase();
        Some(match t.as_str() {
            "linear" => Easing::Linear,
            "ease" => Easing::ease(),
            "ease-in" => Easing::CubicBezier(0.42, 0.0, 1.0, 1.0),
            "ease-out" => Easing::CubicBezier(0.0, 0.0, 0.58, 1.0),
            "ease-in-out" => Easing::CubicBezier(0.42, 0.0, 0.58, 1.0),
            "step-start" => Easing::Steps(1, StepPosition::JumpStart),
            "step-end" => Easing::Steps(1, StepPosition::JumpEnd),
            _ => {
                let (name, args) = t.split_once('(')?;
                let args = args.strip_suffix(')')?;
                let parts: Vec<&str> = args.split(',').map(str::trim).collect();
                match name.trim() {
                    "cubic-bezier" => {
                        let n: Vec<f64> = parts.iter().map(|p| p.parse::<f64>()).collect::<Result<_, _>>().ok()?;
                        if n.len() != 4 || !(0.0..=1.0).contains(&n[0]) || !(0.0..=1.0).contains(&n[2]) {
                            return None;
                        }
                        Easing::CubicBezier(n[0], n[1], n[2], n[3])
                    }
                    "steps" => {
                        let count: f64 = parts.first()?.parse().ok()?;
                        if count.fract() != 0.0 {
                            return None;
                        }
                        let pos = match parts.get(1).copied() {
                            None | Some("end") | Some("jump-end") => StepPosition::JumpEnd,
                            Some("start") | Some("jump-start") => StepPosition::JumpStart,
                            Some("jump-none") => StepPosition::JumpNone,
                            Some("jump-both") => StepPosition::JumpBoth,
                            _ => return None,
                        };
                        if parts.len() > 2 {
                            return None;
                        }
                        let min = if pos == StepPosition::JumpNone { 2.0 } else { 1.0 };
                        if count < min {
                            return None;
                        }
                        Easing::Steps(count.min(10_000.0) as u32, pos)
                    }
                    "linear" => parse_linear_points(&parts)?,
                    _ => return None,
                }
            }
        })
    }

    /// The output progress for input progress `x`. `before` is the step "before flag"
    /// (the animation is in its before phase), which matters only for `steps()`.
    pub fn apply(&self, x: f64, before: bool) -> f64 {
        match self {
            Easing::Linear => x,
            Easing::CubicBezier(x1, y1, x2, y2) => cubic_bezier(*x1, *y1, *x2, *y2, x),
            Easing::Steps(n, pos) => {
                let n = *n as f64;
                let mut step = (x * n).floor();
                if matches!(pos, StepPosition::JumpStart | StepPosition::JumpBoth) {
                    step += 1.0;
                }
                if before && (x * n).fract() == 0.0 {
                    step -= 1.0;
                }
                if x >= 0.0 && step < 0.0 {
                    step = 0.0;
                }
                let jumps = match pos {
                    StepPosition::JumpStart | StepPosition::JumpEnd => n,
                    StepPosition::JumpNone => n - 1.0,
                    StepPosition::JumpBoth => n + 1.0,
                };
                if x <= 1.0 && step > jumps {
                    step = jumps;
                }
                step / jumps
            }
            Easing::Points(points) => {
                if points.is_empty() {
                    return x;
                }
                // Extrapolate from the first or last two points outside [first, last].
                let idx = points.iter().rposition(|p| p.0 <= x).unwrap_or(0).min(points.len().saturating_sub(2));
                let (a, b) = (points[idx], points[(idx + 1).min(points.len() - 1)]);
                if (b.0 - a.0).abs() < 1e-12 {
                    return if x < a.0 { a.1 } else { b.1 };
                }
                a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0)
            }
        }
    }
}

fn parse_linear_points(parts: &[&str]) -> Option<Easing> {
    let mut pts: Vec<(Option<f64>, f64)> = Vec::new();
    for p in parts {
        let words: Vec<&str> = p.split_whitespace().collect();
        let out: f64 = words.first()?.parse().ok()?;
        let pct = |w: &str| w.strip_suffix('%').and_then(|v| v.parse::<f64>().ok()).map(|v| v / 100.0);
        match words.len() {
            1 => pts.push((None, out)),
            2 => pts.push((Some(pct(words[1])?), out)),
            3 => {
                pts.push((Some(pct(words[1])?), out));
                pts.push((Some(pct(words[2])?), out));
            }
            _ => return None,
        }
    }
    if pts.len() < 2 {
        return None;
    }
    // CSS Easing 2 §3.1: the first input defaults to 0, the last to 1, inputs never
    // decrease, and runs of missing inputs are spread evenly.
    if pts[0].0.is_none() {
        pts[0].0 = Some(0.0);
    }
    let last = pts.len() - 1;
    if pts[last].0.is_none() {
        pts[last].0 = Some(1.0);
    }
    let mut max = f64::MIN;
    for p in pts.iter_mut() {
        if let Some(v) = p.0 {
            let v = v.max(max);
            p.0 = Some(v);
            max = v;
        }
    }
    let mut i = 0;
    while i < pts.len() {
        if pts[i].0.is_none() {
            let start = i - 1;
            let mut end = i;
            while pts[end].0.is_none() {
                end += 1;
            }
            let (a, b) = (pts[start].0.unwrap_or(0.0), pts[end].0.unwrap_or(1.0));
            let span = (end - start) as f64;
            for (k, p) in pts.iter_mut().enumerate().take(end).skip(i) {
                p.0 = Some(a + (b - a) * (k - start) as f64 / span);
            }
            i = end;
        }
        i += 1;
    }
    Some(Easing::Points(pts.into_iter().map(|(x, y)| (x.unwrap_or(0.0), y)).collect()))
}

fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    // Outside [0, 1] the curve continues along its end tangents (CSS Easing 1 §2.2).
    if x <= 0.0 {
        let slope = if x1 > 0.0 { y1 / x1 } else if y1 == 0.0 && x2 > 0.0 { y2 / x2 } else { 0.0 };
        return slope * x;
    }
    if x >= 1.0 {
        let slope = if x2 < 1.0 { (y2 - 1.0) / (x2 - 1.0) } else if y2 == 1.0 && x1 < 1.0 { (y1 - 1.0) / (x1 - 1.0) } else { 0.0 };
        return 1.0 + slope * (x - 1.0);
    }
    let bx = |t: f64| 3.0 * (1.0 - t) * (1.0 - t) * t * x1 + 3.0 * (1.0 - t) * t * t * x2 + t * t * t;
    let by = |t: f64| 3.0 * (1.0 - t) * (1.0 - t) * t * y1 + 3.0 * (1.0 - t) * t * t * y2 + t * t * t;
    let dx = |t: f64| 3.0 * (1.0 - t) * (1.0 - t) * x1 + 6.0 * (1.0 - t) * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2);
    // Newton's method, then bisection when the slope is too flat.
    let mut t = x;
    for _ in 0..8 {
        let err = bx(t) - x;
        if err.abs() < 1e-7 {
            return by(t);
        }
        let d = dx(t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= err / d;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    t = x;
    for _ in 0..60 {
        let v = bx(t);
        if (v - x).abs() < 1e-7 {
            break;
        }
        if v < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    by(t)
}

// ---------------------------------------------------------------------------------------
// animation-* properties
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AnimationDirection {
    #[default]
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum FillMode {
    #[default]
    None,
    Forwards,
    Backwards,
    Both,
}

/// The `animation-*` longhands of an element, each a comma-separated list (CSS
/// Animations 1 §4). `animation-name` decides how many animations there are; the other
/// lists repeat to that length.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnimationList {
    pub names: Vec<String>,
    pub durations_ms: Vec<f64>,
    pub delays_ms: Vec<f64>,
    pub easings: Vec<Easing>,
    pub iterations: Vec<f64>,
    pub directions: Vec<AnimationDirection>,
    pub fills: Vec<FillMode>,
    pub paused: Vec<bool>,
    /// Whether each `animation-duration` is `auto` (CSS Animations 2): 0s on the document
    /// timeline, the whole attachment range on a scroll-driven one. An empty list is the
    /// initial value, `auto`.
    pub duration_auto: Vec<bool>,
    /// `animation-timeline` (CSS Animations 2, Scroll-driven Animations 1).
    pub timelines: Vec<crate::scroll_timeline::TimelineRef>,
    /// `animation-range-start` / `animation-range-end`.
    pub range_starts: Vec<crate::scroll_timeline::RangeEdge>,
    pub range_ends: Vec<crate::scroll_timeline::RangeEdge>,
}

/// One animation of an element, with every value resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationSpec {
    pub name: String,
    pub duration_ms: f64,
    pub delay_ms: f64,
    pub easing: Easing,
    pub iterations: f64,
    pub direction: AnimationDirection,
    pub fill: FillMode,
    pub paused: bool,
    /// Web Animations' `endDelay`: time after the active interval before it ends.
    pub end_delay_ms: f64,
    /// `animation-duration: auto` (`duration_ms` is then 0).
    pub duration_auto: bool,
    /// The timeline the animation is attached to.
    pub timeline: crate::scroll_timeline::TimelineRef,
    /// Its attachment range on a progress-based timeline.
    pub range_start: crate::scroll_timeline::RangeEdge,
    pub range_end: crate::scroll_timeline::RangeEdge,
}

impl AnimationSpec {
    /// An animation named `name` with every other value initial.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            duration_ms: 0.0,
            delay_ms: 0.0,
            easing: Easing::ease(),
            iterations: 1.0,
            direction: AnimationDirection::Normal,
            fill: FillMode::None,
            paused: false,
            end_delay_ms: 0.0,
            duration_auto: true,
            timeline: crate::scroll_timeline::TimelineRef::Auto,
            range_start: crate::scroll_timeline::RangeEdge::Normal,
            range_end: crate::scroll_timeline::RangeEdge::Normal,
        }
    }
}

fn pick<T: Clone>(list: &[T], i: usize, default: T) -> T {
    if list.is_empty() { default } else { list[i % list.len()].clone() }
}

impl AnimationList {
    /// The element's animations, in order (later ones win where they set the same
    /// property). `none` (an empty name) takes a slot but runs nothing.
    pub fn specs(&self) -> Vec<AnimationSpec> {
        (0..self.names.len())
            .map(|i| AnimationSpec {
                name: self.names[i].clone(),
                duration_ms: pick(&self.durations_ms, i, 0.0),
                delay_ms: pick(&self.delays_ms, i, 0.0),
                easing: pick(&self.easings, i, Easing::ease()),
                iterations: pick(&self.iterations, i, 1.0),
                direction: pick(&self.directions, i, AnimationDirection::Normal),
                fill: pick(&self.fills, i, FillMode::None),
                paused: pick(&self.paused, i, false),
                end_delay_ms: 0.0,
                duration_auto: self.durations_ms.is_empty() || pick(&self.duration_auto, i, false),
                timeline: pick(&self.timelines, i, crate::scroll_timeline::TimelineRef::Auto),
                range_start: pick(&self.range_starts, i, crate::scroll_timeline::RangeEdge::Normal),
                range_end: pick(&self.range_ends, i, crate::scroll_timeline::RangeEdge::Normal),
            })
            .collect()
    }
}

/// Splits on commas that are not inside parentheses.
pub(crate) fn split_commas(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur.trim().to_string());
    out
}

/// Splits on spaces that are not inside parentheses.
fn split_words(text: &str) -> Vec<String> {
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

/// A `<time>` the tokenizer turned into `<n>ms`; a bare `0` is allowed too.
pub(crate) fn parse_time_ms(word: &str) -> Option<f64> {
    let w = word.trim();
    if let Some(v) = w.strip_suffix("ms") {
        return v.parse::<f64>().ok().filter(|v| v.is_finite());
    }
    (w == "0").then_some(0.0)
}

fn parse_iterations(word: &str) -> Option<f64> {
    if word.eq_ignore_ascii_case("infinite") {
        return Some(f64::INFINITY);
    }
    word.parse::<f64>().ok().filter(|v| *v >= 0.0 && v.is_finite())
}

fn parse_direction(word: &str) -> Option<AnimationDirection> {
    Some(match word {
        "normal" => AnimationDirection::Normal,
        "reverse" => AnimationDirection::Reverse,
        "alternate" => AnimationDirection::Alternate,
        "alternate-reverse" => AnimationDirection::AlternateReverse,
        _ => return None,
    })
}

fn parse_fill(word: &str) -> Option<FillMode> {
    Some(match word {
        "none" => FillMode::None,
        "forwards" => FillMode::Forwards,
        "backwards" => FillMode::Backwards,
        "both" => FillMode::Both,
        _ => return None,
    })
}

fn parse_play_state(word: &str) -> Option<bool> {
    match word {
        "running" => Some(false),
        "paused" => Some(true),
        _ => None,
    }
}

/// Reads a `<keyframes-name>` or `none`: `Some("")` for `none`, `None` when invalid
/// (an empty string, or a reserved word used as an identifier).
fn parse_name(word: &str) -> Option<String> {
    let n = word.trim();
    let quoted = n.len() >= 2 && (n.starts_with('"') && n.ends_with('"') || n.starts_with('\'') && n.ends_with('\''));
    if quoted {
        let inner = &n[1..n.len() - 1];
        return (!inner.is_empty()).then(|| inner.to_string());
    }
    let low = n.to_ascii_lowercase();
    match low.as_str() {
        "none" => Some(String::new()),
        "" | "default" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule" => None,
        _ => Some(n.to_string()),
    }
}

/// Parses one item of the `animation` shorthand into its parts (CSS Animations 1 §4.9).
fn parse_animation_item(item: &str) -> Option<AnimationSpec> {
    let mut spec = AnimationSpec::named("");
    let (mut dur, mut del, mut ease, mut iter, mut dir, mut fill, mut play, mut name) =
        (false, false, false, false, false, false, false, false);
    for word in split_words(item) {
        let low = word.to_ascii_lowercase();
        // CSS Animations 2: `auto` is the duration's initial value, and may be written.
        if !dur && low == "auto" {
            dur = true;
            continue;
        }
        if let Some(ms) = parse_time_ms(&low) {
            if !dur {
                spec.duration_ms = ms.max(0.0);
                spec.duration_auto = false;
                dur = true;
            } else if !del {
                spec.delay_ms = ms;
                del = true;
            } else {
                return None;
            }
            continue;
        }
        if !ease && let Some(e) = Easing::parse(&low) {
            spec.easing = e;
            ease = true;
            continue;
        }
        if !iter && let Some(n) = parse_iterations(&low) {
            spec.iterations = n;
            iter = true;
            continue;
        }
        if !dir && let Some(d) = parse_direction(&low) {
            spec.direction = d;
            dir = true;
            continue;
        }
        if !fill && low != "none" && let Some(f) = parse_fill(&low) {
            spec.fill = f;
            fill = true;
            continue;
        }
        if !play && let Some(p) = parse_play_state(&low) {
            spec.paused = p;
            play = true;
            continue;
        }
        if !name {
            spec.name = parse_name(&word)?;
            name = true;
            continue;
        }
        // `none` a second time is the fill mode.
        if !fill && low == "none" {
            fill = true;
            continue;
        }
        return None;
    }
    Some(spec)
}

/// Applies an `animation` or `animation-*` declaration (its value as text).
pub(crate) fn apply_animation_decl(computed: &mut ComputedValues, parent: Option<&ComputedValues>, name: &str, text: &str) {
    let text = text.trim();
    let low = text.to_ascii_lowercase();
    if low == "inherit" {
        let from = parent.and_then(|p| p.animation.clone());
        if name == "animation" {
            computed.animation = from;
            return;
        }
        let src = from.as_deref().cloned().unwrap_or_default();
        let list = Arc::make_mut(computed.animation.get_or_insert_with(Default::default));
        match name {
            "animation-name" => list.names = src.names,
            "animation-duration" => {
                list.durations_ms = src.durations_ms;
                list.duration_auto = src.duration_auto;
            }
            "animation-timeline" => list.timelines = src.timelines,
            "animation-range" => {
                list.range_starts = src.range_starts;
                list.range_ends = src.range_ends;
            }
            "animation-range-start" => list.range_starts = src.range_starts,
            "animation-range-end" => list.range_ends = src.range_ends,
            "animation-delay" => list.delays_ms = src.delays_ms,
            "animation-timing-function" => list.easings = src.easings,
            "animation-iteration-count" => list.iterations = src.iterations,
            "animation-direction" => list.directions = src.directions,
            "animation-fill-mode" => list.fills = src.fills,
            "animation-play-state" => list.paused = src.paused,
            _ => {}
        }
        return;
    }
    if matches!(low.as_str(), "initial" | "unset" | "revert" | "revert-layer") {
        if name == "animation" {
            computed.animation = None;
        } else if let Some(list) = computed.animation.as_mut() {
            let l = Arc::make_mut(list);
            match name {
                "animation-name" => l.names.clear(),
                "animation-duration" => {
                    l.durations_ms.clear();
                    l.duration_auto.clear();
                }
                "animation-timeline" => l.timelines.clear(),
                "animation-range" => {
                    l.range_starts.clear();
                    l.range_ends.clear();
                }
                "animation-range-start" => l.range_starts.clear(),
                "animation-range-end" => l.range_ends.clear(),
                "animation-delay" => l.delays_ms.clear(),
                "animation-timing-function" => l.easings.clear(),
                "animation-iteration-count" => l.iterations.clear(),
                "animation-direction" => l.directions.clear(),
                "animation-fill-mode" => l.fills.clear(),
                "animation-play-state" => l.paused.clear(),
                _ => {}
            }
        }
        return;
    }
    let items = split_commas(text);
    if name == "animation" {
        let mut specs = Vec::with_capacity(items.len());
        for item in &items {
            match parse_animation_item(item) {
                Some(s) => specs.push(s),
                None => return,
            }
        }
        let list = AnimationList {
            names: specs.iter().map(|s| s.name.clone()).collect(),
            durations_ms: specs.iter().map(|s| s.duration_ms).collect(),
            delays_ms: specs.iter().map(|s| s.delay_ms).collect(),
            easings: specs.iter().map(|s| s.easing.clone()).collect(),
            iterations: specs.iter().map(|s| s.iterations).collect(),
            directions: specs.iter().map(|s| s.direction).collect(),
            fills: specs.iter().map(|s| s.fill).collect(),
            paused: specs.iter().map(|s| s.paused).collect(),
            duration_auto: specs.iter().map(|s| s.duration_auto).collect(),
            // The shorthand resets `animation-timeline` and `animation-range` (CSS
            // Animations 2 §4) without being able to set them.
            timelines: Vec::new(),
            range_starts: Vec::new(),
            range_ends: Vec::new(),
        };
        computed.animation = Some(Arc::new(list));
        return;
    }
    fn all<T>(items: &[String], f: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
        items.iter().map(|i| f(&i.to_ascii_lowercase())).collect()
    }
    let list = Arc::make_mut(computed.animation.get_or_insert_with(Default::default));
    match name {
        "animation-name" => {
            if let Some(names) = items.iter().map(|i| parse_name(i)).collect::<Option<Vec<_>>>() {
                list.names = names;
            }
        }
        "animation-duration" => {
            let parsed: Option<Vec<(f64, bool)>> = items
                .iter()
                .map(|i| {
                    let w = i.to_ascii_lowercase();
                    if w == "auto" { Some((0.0, true)) } else { parse_time_ms(&w).filter(|v| *v >= 0.0).map(|v| (v, false)) }
                })
                .collect();
            if let Some(v) = parsed {
                list.durations_ms = v.iter().map(|p| p.0).collect();
                list.duration_auto = v.iter().map(|p| p.1).collect();
            }
        }
        "animation-timeline" => {
            if let Some(v) = items.iter().map(|i| crate::scroll_timeline::TimelineRef::parse(i)).collect::<Option<Vec<_>>>() {
                list.timelines = v;
            }
        }
        "animation-range" => {
            if let Some(v) = items.iter().map(|i| crate::scroll_timeline::parse_range_item(i)).collect::<Option<Vec<_>>>() {
                list.range_starts = v.iter().map(|p| p.0).collect();
                list.range_ends = v.iter().map(|p| p.1).collect();
            }
        }
        "animation-range-start" => {
            if let Some(v) = items.iter().map(|i| crate::scroll_timeline::RangeEdge::parse(i, false)).collect::<Option<Vec<_>>>() {
                list.range_starts = v;
            }
        }
        "animation-range-end" => {
            if let Some(v) = items.iter().map(|i| crate::scroll_timeline::RangeEdge::parse(i, true)).collect::<Option<Vec<_>>>() {
                list.range_ends = v;
            }
        }
        "animation-delay" => {
            if let Some(v) = all(&items, parse_time_ms) {
                list.delays_ms = v;
            }
        }
        "animation-timing-function" => {
            if let Some(v) = all(&items, Easing::parse) {
                list.easings = v;
            }
        }
        "animation-iteration-count" => {
            if let Some(v) = all(&items, parse_iterations) {
                list.iterations = v;
            }
        }
        "animation-direction" => {
            if let Some(v) = all(&items, parse_direction) {
                list.directions = v;
            }
        }
        "animation-fill-mode" => {
            if let Some(v) = all(&items, parse_fill) {
                list.fills = v;
            }
        }
        "animation-play-state" => {
            if let Some(v) = all(&items, parse_play_state) {
                list.paused = v;
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------
// transition-* properties
// ---------------------------------------------------------------------------------------

/// Which stylesheets (by index, rule count and content hash) the `@keyframes` map was built from, and the map.
pub type KeyframesCache = (Vec<(usize, usize, u64)>, Arc<HashMap<String, Arc<KeyframesRule>>>);

/// The `transition-*` longhands of an element (CSS Transitions 1 §2).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransitionList {
    /// Property names; `all` covers every animatable property, `none` none.
    pub properties: Vec<String>,
    pub durations_ms: Vec<f64>,
    pub delays_ms: Vec<f64>,
    pub easings: Vec<Easing>,
}

impl TransitionList {
    /// The duration, delay and easing that apply to `property`, when a transition with a
    /// positive combined duration covers it (the last matching entry wins).
    pub fn for_property(&self, property: &str) -> Option<(f64, f64, Easing)> {
        let mut found = None;
        for (i, p) in self.properties.iter().enumerate() {
            let covers = p == "all" || p == property || shorthand_covers(p, property);
            if covers {
                let d = pick(&self.durations_ms, i, 0.0);
                let delay = pick(&self.delays_ms, i, 0.0);
                found = Some((d, delay, pick(&self.easings, i, Easing::ease())));
            }
        }
        found.filter(|(d, delay, _)| d + delay > 0.0 && *d > 0.0)
    }
}

fn shorthand_covers(shorthand: &str, longhand: &str) -> bool {
    match shorthand {
        "margin" | "padding" => longhand.starts_with(&format!("{shorthand}-")),
        "inset" => matches!(longhand, "top" | "right" | "bottom" | "left"),
        "background" => longhand == "background-color",
        "border-color" => longhand.starts_with("border-") && longhand.ends_with("-color"),
        "border" => longhand.starts_with("border-"),
        "border-width" => longhand.starts_with("border-") && longhand.ends_with("-width"),
        _ => false,
    }
}

fn parse_transition_item(item: &str) -> Option<(String, f64, f64, Easing)> {
    let (mut prop, mut dur, mut del, mut ease) = (None, None, None, None);
    for word in split_words(item) {
        let low = word.to_ascii_lowercase();
        if let Some(ms) = parse_time_ms(&low) {
            if dur.is_none() {
                dur = Some(ms.max(0.0));
            } else if del.is_none() {
                del = Some(ms);
            } else {
                return None;
            }
        } else if ease.is_none() && let Some(e) = Easing::parse(&low) {
            ease = Some(e);
        } else if matches!(low.as_str(), "normal" | "allow-discrete") {
            // transition-behavior
        } else if prop.is_none() {
            prop = Some(low);
        } else {
            return None;
        }
    }
    Some((prop.unwrap_or_else(|| "all".into()), dur.unwrap_or(0.0), del.unwrap_or(0.0), ease.unwrap_or_else(Easing::ease)))
}

/// Applies a `transition` or `transition-*` declaration (its value as text).
pub(crate) fn apply_transition_decl(computed: &mut ComputedValues, parent: Option<&ComputedValues>, name: &str, text: &str) {
    let text = text.trim();
    let low = text.to_ascii_lowercase();
    if low == "inherit" {
        let from = parent.and_then(|p| p.transition.clone());
        if name == "transition" {
            computed.transition = from;
            return;
        }
        let src = from.as_deref().cloned().unwrap_or_default();
        let list = Arc::make_mut(computed.transition.get_or_insert_with(Default::default));
        match name {
            "transition-property" => list.properties = src.properties,
            "transition-duration" => list.durations_ms = src.durations_ms,
            "transition-delay" => list.delays_ms = src.delays_ms,
            "transition-timing-function" => list.easings = src.easings,
            _ => {}
        }
        return;
    }
    if matches!(low.as_str(), "initial" | "unset" | "revert" | "revert-layer") {
        if name == "transition" {
            computed.transition = None;
        }
        return;
    }
    let items = split_commas(text);
    if name == "transition" {
        let mut list = TransitionList::default();
        for item in &items {
            let Some((p, d, delay, e)) = parse_transition_item(item) else { return };
            list.properties.push(p);
            list.durations_ms.push(d);
            list.delays_ms.push(delay);
            list.easings.push(e);
        }
        computed.transition = Some(Arc::new(list));
        return;
    }
    let list = Arc::make_mut(computed.transition.get_or_insert_with(Default::default));
    match name {
        "transition-property" => {
            list.properties = items.iter().map(|i| i.to_ascii_lowercase()).collect();
        }
        "transition-duration" => {
            if let Some(v) = items.iter().map(|w| parse_time_ms(w).filter(|v| *v >= 0.0)).collect::<Option<Vec<_>>>() {
                list.durations_ms = v;
            }
        }
        "transition-delay" => {
            if let Some(v) = items.iter().map(|w| parse_time_ms(w)).collect::<Option<Vec<_>>>() {
                list.delays_ms = v;
            }
        }
        "transition-timing-function" => {
            if let Some(v) = items.iter().map(|w| Easing::parse(w)).collect::<Option<Vec<_>>>() {
                list.easings = v;
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------
// Animated values
// ---------------------------------------------------------------------------------------

/// A property value in a form that can be interpolated.
#[derive(Debug, Clone, PartialEq)]
pub enum AnimValue {
    Num(f32),
    Len(Length),
    Color(Rgba),
    Ops(Vec<TransformOp>),
    /// A `filter` / `backdrop-filter` list.
    Filters(Vec<crate::effects::FilterOp>),
}

/// The properties animations and transitions interpolate. Any other property in a
/// keyframe changes discretely, half-way through each interval.
pub const INTERPOLATED_PROPERTIES: &[&str] = &[
    "opacity", "transform", "translate", "rotate", "scale", "color", "background-color",
    "outline-color", "border-top-color", "border-right-color", "border-bottom-color",
    "border-left-color", "border-color", "width", "height", "min-width", "min-height",
    "max-width", "max-height", "top", "right", "bottom", "left", "margin-top", "margin-right",
    "margin-bottom", "margin-left", "padding-top", "padding-right", "padding-bottom",
    "padding-left", "font-size", "letter-spacing", "border-radius", "gap", "row-gap",
    "column-gap", "border-top-width", "border-right-width", "border-bottom-width",
    "border-left-width", "outline-width", "outline-offset", "flex-grow", "flex-shrink",
    "z-index", "line-height", "filter", "backdrop-filter",
];

fn transform_ops_of(cv: &ComputedValues) -> Vec<TransformOp> {
    if !cv.transform_ops.is_empty() {
        return cv.transform_ops.clone();
    }
    let t = cv.transform;
    let mut ops = Vec::new();
    if !t.is_identity() {
        ops.push(TransformOp::Translate(Length::Px(t.tx), Length::Px(t.ty), 0.0));
        if (t.scale_x - 1.0).abs() > 1e-4 || (t.scale_y - 1.0).abs() > 1e-4 {
            ops.push(TransformOp::Scale(t.scale_x, t.scale_y, 1.0));
        }
    }
    ops
}

fn border_side(name: &str) -> Option<usize> {
    if name.starts_with("border-top") {
        Some(0)
    } else if name.starts_with("border-right") {
        Some(1)
    } else if name.starts_with("border-bottom") {
        Some(2)
    } else if name.starts_with("border-left") {
        Some(3)
    } else {
        None
    }
}

/// The value of a filter function that leaves the image as it is, used to fill in the
/// shorter list (Filter Effects 1 §11).
fn filter_identity(f: &crate::effects::FilterOp) -> Option<crate::effects::FilterOp> {
    use crate::effects::FilterOp as F;
    Some(match f {
        F::Blur(_) => F::Blur(0.0),
        F::Brightness(_) => F::Brightness(1.0),
        F::Contrast(_) => F::Contrast(1.0),
        F::Grayscale(_) => F::Grayscale(0.0),
        F::Sepia(_) => F::Sepia(0.0),
        F::Saturate(_) => F::Saturate(1.0),
        F::HueRotate(_) => F::HueRotate(0.0),
        F::Invert(_) => F::Invert(0.0),
        F::Opacity(_) => F::Opacity(1.0),
        F::DropShadow { .. } => F::DropShadow { x: 0.0, y: 0.0, blur: 0.0, color: Rgba { r: 0, g: 0, b: 0, a: 0 } },
        F::Url(_) | F::Svg(_) => return None,
    })
}

/// Interpolates two filter lists function by function (Filter Effects 1 §11): the
/// shorter list is padded with identity functions; lists whose functions differ, or
/// that use `url()`, do not interpolate (they change discretely).
fn lerp_filters(a: &[crate::effects::FilterOp], b: &[crate::effects::FilterOp], t: f32) -> Option<Vec<crate::effects::FilterOp>> {
    use crate::effects::FilterOp as F;
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (x, y) = match (a.get(i), b.get(i)) {
            (Some(x), Some(y)) => (x.clone(), y.clone()),
            (Some(x), None) => (x.clone(), filter_identity(x)?),
            (None, Some(y)) => (filter_identity(y)?, y.clone()),
            (None, None) => unreachable!(),
        };
        out.push(match (x, y) {
            (F::Blur(p), F::Blur(q)) => F::Blur(lerp(p, q, t).max(0.0)),
            (F::Brightness(p), F::Brightness(q)) => F::Brightness(lerp(p, q, t).max(0.0)),
            (F::Contrast(p), F::Contrast(q)) => F::Contrast(lerp(p, q, t).max(0.0)),
            (F::Grayscale(p), F::Grayscale(q)) => F::Grayscale(lerp(p, q, t).clamp(0.0, 1.0)),
            (F::Sepia(p), F::Sepia(q)) => F::Sepia(lerp(p, q, t).clamp(0.0, 1.0)),
            (F::Saturate(p), F::Saturate(q)) => F::Saturate(lerp(p, q, t).max(0.0)),
            (F::HueRotate(p), F::HueRotate(q)) => F::HueRotate(lerp(p, q, t)),
            (F::Invert(p), F::Invert(q)) => F::Invert(lerp(p, q, t).clamp(0.0, 1.0)),
            (F::Opacity(p), F::Opacity(q)) => F::Opacity(lerp(p, q, t).clamp(0.0, 1.0)),
            (F::DropShadow { x: x0, y: y0, blur: b0, color: c0 }, F::DropShadow { x: x1, y: y1, blur: b1, color: c1 }) => {
                F::DropShadow {
                    x: lerp(x0, x1, t),
                    y: lerp(y0, y1, t),
                    blur: lerp(b0, b1, t).max(0.0),
                    color: lerp_color(c0, c1, t.clamp(0.0, 1.0)),
                }
            }
            _ => return None,
        });
    }
    Some(out)
}

/// Reads `property` from computed values, when it is one that interpolates.
pub fn extract(property: &str, cv: &ComputedValues) -> Option<AnimValue> {
    use AnimValue::*;
    Some(match property {
        "opacity" => Num(cv.opacity),
        "transform" => Ops(transform_ops_of(cv)),
        "translate" => Ops(cv.indiv_translate.clone()),
        "rotate" => Ops(cv.indiv_rotate.clone()),
        "scale" => Ops(cv.indiv_scale.clone()),
        "color" => Color(cv.color),
        "background-color" => Color(cv.background_color),
        "outline-color" => Color(cv.outline_color.unwrap_or(cv.color)),
        "border-color" => Color(cv.border_colors[0].unwrap_or(cv.color)),
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            Color(cv.border_colors[border_side(property)?].unwrap_or(cv.color))
        }
        "width" => Len(cv.width),
        "height" => Len(cv.height),
        "min-width" => Len(cv.min_width),
        "min-height" => Len(cv.min_height),
        "max-width" => Len(cv.max_width),
        "max-height" => Len(cv.max_height),
        "top" => Len(cv.top),
        "right" => Len(cv.right),
        "bottom" => Len(cv.bottom),
        "left" => Len(cv.left),
        "margin-top" => Len(cv.margin_top),
        "margin-right" => Len(cv.margin_right),
        "margin-bottom" => Len(cv.margin_bottom),
        "margin-left" => Len(cv.margin_left),
        "padding-top" => Len(cv.padding_top),
        "padding-right" => Len(cv.padding_right),
        "padding-bottom" => Len(cv.padding_bottom),
        "padding-left" => Len(cv.padding_left),
        "font-size" => Num(cv.font_size),
        "letter-spacing" => Num(cv.letter_spacing),
        "border-radius"
            if cv.corner_radii.iter().all(|&(x, y)| x == cv.corner_radii[0].0 && y == x && x.pct == 0.0) =>
        {
            Num(cv.corner_radii[0].0.px)
        }
        "gap" => Num(cv.gap),
        "row-gap" => Num(cv.row_gap),
        "column-gap" => Num(cv.column_gap),
        "border-top-width" => Num(cv.border_top_width),
        "border-right-width" => Num(cv.border_right_width),
        "border-bottom-width" => Num(cv.border_bottom_width),
        "border-left-width" => Num(cv.border_left_width),
        "outline-width" => Num(cv.outline_width),
        "outline-offset" => Num(cv.outline_offset),
        "flex-grow" => Num(cv.flex_grow),
        "flex-shrink" => Num(cv.flex_shrink),
        "z-index" => Num(cv.z_index? as f32),
        "filter" => Filters(cv.filters.clone()),
        "backdrop-filter" => Filters(cv.backdrop_filters.clone()),
        "line-height" if cv.line_height_factor.is_none() => Num(cv.line_height),
        _ => return None,
    })
}

/// Writes an interpolated value back.
pub fn write(property: &str, cv: &mut ComputedValues, v: AnimValue) {
    use AnimValue::*;
    match (property, v) {
        ("opacity", Num(n)) => cv.opacity = n.clamp(0.0, 1.0),
        ("filter", Filters(f)) => {
            cv.blur_radius = 0.0;
            cv.filters = f;
        }
        ("backdrop-filter", Filters(f)) => {
            cv.backdrop_blur_radius = f
                .iter()
                .map(|o| if let crate::effects::FilterOp::Blur(r) = o { *r } else { 0.0 })
                .sum();
            cv.backdrop_filters = f;
        }
        ("transform", Ops(ops)) => {
            cv.transform = Default::default();
            cv.transform_ops = ops;
            // An animated slide-in from `translateX(-100%)` must stay drawn.
            cv.transform_offscreen = false;
            cv.offscreen_hidden = false;
        }
        ("translate", Ops(ops)) => cv.indiv_translate = ops,
        ("rotate", Ops(ops)) => cv.indiv_rotate = ops,
        ("scale", Ops(ops)) => cv.indiv_scale = ops,
        ("color", Color(c)) => cv.color = c,
        ("background-color", Color(c)) => cv.background_color = c,
        ("outline-color", Color(c)) => cv.outline_color = Some(c),
        ("border-color", Color(c)) => cv.border_colors = [Some(c); 4],
        (p, Color(c)) if p.starts_with("border-") => {
            if let Some(side) = border_side(p) {
                cv.border_colors[side] = Some(c);
            }
        }
        ("width", Len(l)) => cv.width = l,
        ("height", Len(l)) => cv.height = l,
        ("min-width", Len(l)) => cv.min_width = l,
        ("min-height", Len(l)) => cv.min_height = l,
        ("max-width", Len(l)) => cv.max_width = l,
        ("max-height", Len(l)) => cv.max_height = l,
        ("top", Len(l)) => cv.top = l,
        ("right", Len(l)) => cv.right = l,
        ("bottom", Len(l)) => cv.bottom = l,
        ("left", Len(l)) => cv.left = l,
        ("margin-top", Len(l)) => cv.margin_top = l,
        ("margin-right", Len(l)) => cv.margin_right = l,
        ("margin-bottom", Len(l)) => cv.margin_bottom = l,
        ("margin-left", Len(l)) => cv.margin_left = l,
        ("padding-top", Len(l)) => cv.padding_top = l,
        ("padding-right", Len(l)) => cv.padding_right = l,
        ("padding-bottom", Len(l)) => cv.padding_bottom = l,
        ("padding-left", Len(l)) => cv.padding_left = l,
        ("font-size", Num(n)) => {
            cv.font_size = n.max(0.0);
            cv.keyword_font_size = None;
            if let Some(f) = cv.line_height_factor {
                cv.line_height = f * cv.font_size;
            }
        }
        ("letter-spacing", Num(n)) => cv.letter_spacing = n,
        ("border-radius", Num(n)) => cv.set_uniform_radius(crate::values::RadiusLen::px(n.max(0.0))),
        ("gap", Num(n)) => {
            cv.gap = n.max(0.0);
            cv.row_gap = cv.gap;
            cv.column_gap = cv.gap;
        }
        ("row-gap", Num(n)) => cv.row_gap = n.max(0.0),
        ("column-gap", Num(n)) => cv.column_gap = n.max(0.0),
        ("border-top-width", Num(n)) => cv.border_top_width = n.max(0.0),
        ("border-right-width", Num(n)) => cv.border_right_width = n.max(0.0),
        ("border-bottom-width", Num(n)) => cv.border_bottom_width = n.max(0.0),
        ("border-left-width", Num(n)) => cv.border_left_width = n.max(0.0),
        ("outline-width", Num(n)) => cv.outline_width = n.max(0.0),
        ("outline-offset", Num(n)) => cv.outline_offset = n,
        ("flex-grow", Num(n)) => cv.flex_grow = n.max(0.0),
        ("flex-shrink", Num(n)) => {
            cv.flex_shrink = n.max(0.0);
            cv.flex_shrink_zero = n <= 0.001;
        }
        ("z-index", Num(n)) => cv.z_index = Some(n.round() as i32),
        ("line-height", Num(n)) => cv.line_height = n.max(0.0),
        _ => {}
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_len(a: &Length, b: &Length, t: f32) -> Option<Length> {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Some(Length::Px(lerp(*x, *y, t))),
        (Length::Percent(x), Length::Percent(y)) => Some(Length::Percent(lerp(*x, *y, t))),
        _ => None,
    }
}

fn lerp_color(a: Rgba, b: Rgba, t: f32) -> Rgba {
    // Premultiplied interpolation, so a fade from transparent does not pass through black.
    let (aa, ba) = (a.a as f32 / 255.0, b.a as f32 / 255.0);
    let alpha = lerp(aa, ba, t).clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| {
        if alpha <= 0.0 {
            return 0u8;
        }
        let v = lerp(x as f32 * aa, y as f32 * ba, t) / alpha;
        v.round().clamp(0.0, 255.0) as u8
    };
    Rgba { r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: (alpha * 255.0).round() as u8 }
}

fn identity_like(op: &TransformOp) -> TransformOp {
    match op {
        TransformOp::Translate(..) => TransformOp::Translate(Length::Px(0.0), Length::Px(0.0), 0.0),
        TransformOp::Scale(..) => TransformOp::Scale(1.0, 1.0, 1.0),
        TransformOp::Rotate(x, y, z, _) => TransformOp::Rotate(*x, *y, *z, 0.0),
        TransformOp::Skew(..) => TransformOp::Skew(0.0, 0.0),
        TransformOp::Matrix(_) => TransformOp::Matrix(crate::effects::compose(&[], 0.0, 0.0)),
        TransformOp::Perspective(_) => TransformOp::Perspective(f32::INFINITY),
    }
}

fn lerp_op(a: &TransformOp, b: &TransformOp, t: f32) -> Option<TransformOp> {
    use TransformOp::*;
    Some(match (a, b) {
        (Translate(ax, ay, az), Translate(bx, by, bz)) => {
            let zero = |l: &Length, other: &Length| match (l, other) {
                (Length::Px(v), Length::Percent(_)) if *v == 0.0 => Length::Percent(0.0),
                _ => *l,
            };
            let (ax, bx) = (zero(ax, bx), zero(bx, ax));
            let (ay, by) = (zero(ay, by), zero(by, ay));
            Translate(lerp_len(&ax, &bx, t)?, lerp_len(&ay, &by, t)?, lerp(*az, *bz, t))
        }
        (Scale(ax, ay, az), Scale(bx, by, bz)) => Scale(lerp(*ax, *bx, t), lerp(*ay, *by, t), lerp(*az, *bz, t)),
        (Rotate(ax, ay, az, aa), Rotate(bx, by, bz, ba)) => {
            let same_axis = (ax - bx).abs() < 1e-4 && (ay - by).abs() < 1e-4 && (az - bz).abs() < 1e-4;
            if same_axis {
                Rotate(*ax, *ay, *az, lerp(*aa, *ba, t))
            } else if aa.abs() < 1e-6 {
                Rotate(*bx, *by, *bz, lerp(0.0, *ba, t))
            } else if ba.abs() < 1e-6 {
                Rotate(*ax, *ay, *az, lerp(*aa, 0.0, t))
            } else {
                return None;
            }
        }
        (Skew(ax, ay), Skew(bx, by)) => Skew(lerp(*ax, *bx, t), lerp(*ay, *by, t)),
        (Perspective(a), Perspective(b)) => {
            // Interpolate 1/d so `none` (infinite) blends smoothly.
            let inv = lerp(1.0 / a.max(1e-3), 1.0 / b.max(1e-3), t);
            Perspective(if inv <= 1e-9 { f32::INFINITY } else { 1.0 / inv })
        }
        (Matrix(m), Matrix(n)) => {
            let mut out = *m;
            for i in 0..16 {
                out[i] = lerp(m[i], n[i], t);
            }
            Matrix(out)
        }
        _ => return None,
    })
}

fn has_percent(ops: &[TransformOp]) -> bool {
    ops.iter().any(|o| matches!(o, TransformOp::Translate(x, y, _) if !matches!(x, Length::Px(_)) || !matches!(y, Length::Px(_))))
}

fn lerp_ops(a: &[TransformOp], b: &[TransformOp], t: f32) -> Option<Vec<TransformOp>> {
    // `none` animates as the identity of the other list's shape (CSS Transforms 1 §9).
    let a_owned: Vec<TransformOp>;
    let b_owned: Vec<TransformOp>;
    let (a, b) = if a.is_empty() && !b.is_empty() {
        a_owned = b.iter().map(identity_like).collect();
        (&a_owned[..], b)
    } else if b.is_empty() && !a.is_empty() {
        b_owned = a.iter().map(identity_like).collect();
        (a, &b_owned[..])
    } else {
        (a, b)
    };
    if a.len() == b.len() {
        let pairwise: Option<Vec<TransformOp>> = a.iter().zip(b).map(|(x, y)| lerp_op(x, y, t)).collect();
        if pairwise.is_some() {
            return pairwise;
        }
    }
    // Lists of different shapes: interpolate the matrices (only without percentages,
    // which need the box size).
    if has_percent(a) || has_percent(b) {
        return None;
    }
    let ma = crate::effects::compose(a, 0.0, 0.0);
    let mb = crate::effects::compose(b, 0.0, 0.0);
    lerp_op(&TransformOp::Matrix(ma), &TransformOp::Matrix(mb), t).map(|m| vec![m])
}

/// Interpolates two values of one property; `None` when they cannot be blended (the
/// property then changes discretely).
pub fn interpolate(a: &AnimValue, b: &AnimValue, t: f32) -> Option<AnimValue> {
    use AnimValue::*;
    Some(match (a, b) {
        (Num(x), Num(y)) => Num(lerp(*x, *y, t)),
        (Len(x), Len(y)) => Len(lerp_len(x, y, t)?),
        (Color(x), Color(y)) => Color(lerp_color(*x, *y, t.clamp(0.0, 1.0))),
        (Ops(x), Ops(y)) => Ops(lerp_ops(x, y, t)?),
        (Filters(x), Filters(y)) => Filters(lerp_filters(x, y, t)?),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------------------

/// Which box of an element an animation runs on (the element itself or a pseudo).
pub type AnimTarget = (u32, u8);

/// An animation's time (Web Animations 1 §4.4): its current time is `base_local` at
/// timeline time `base_time`, moving at `rate` unless held (paused, or a script set it
/// while paused).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Clock {
    pub base_time: f64,
    pub base_local: f64,
    pub held: bool,
    pub rate: f64,
}

impl Clock {
    pub(crate) fn new(now: f64) -> Self {
        Self { base_time: now, base_local: 0.0, held: false, rate: 1.0 }
    }

    /// The current time at timeline time `now`. A style pass can sample a little before
    /// the time a script last changed the clock; it then sees that change's time.
    pub(crate) fn local(&self, now: f64) -> f64 {
        if self.held { self.base_local } else { self.base_local + (now.max(self.base_time) - self.base_time) * self.rate }
    }

    /// Like [`Clock::local`], but an animation that played to its end stays there (the
    /// "update the finished state" step), unless a script put it past the end itself.
    pub(crate) fn local_clamped(&self, now: f64, end: f64) -> f64 {
        let l = self.local(now);
        if self.held {
            return l;
        }
        if self.rate > 0.0 && l > end && self.base_local <= end {
            end
        } else if self.rate < 0.0 && l < 0.0 && self.base_local >= 0.0 {
            0.0
        } else {
            l
        }
    }

    pub(crate) fn hold(&mut self, now: f64) {
        self.base_local = self.local(now);
        self.base_time = now;
        self.held = true;
    }

    pub(crate) fn resume(&mut self, now: f64) {
        self.base_time = now;
        self.held = false;
    }

    pub(crate) fn seek(&mut self, now: f64, t: f64) {
        self.base_local = t;
        self.base_time = now;
    }

    pub(crate) fn set_rate(&mut self, now: f64, rate: f64) {
        self.base_local = self.local(now);
        self.base_time = now;
        self.rate = rate;
    }

    /// The timeline time at which the current time was 0, when it is moving.
    pub(crate) fn start_time(&self) -> Option<f64> {
        if self.held || self.rate == 0.0 { None } else { Some(self.base_time - self.base_local / self.rate) }
    }

    pub(crate) fn set_start_time(&mut self, now: f64, start: f64) {
        self.held = false;
        self.base_time = now;
        self.base_local = (now - start) * self.rate;
    }
}

/// What a script changed about an animation's timing with `effect.updateTiming()`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TimingOverride {
    pub duration_ms: Option<f64>,
    pub delay_ms: Option<f64>,
    pub end_delay_ms: Option<f64>,
    pub iterations: Option<f64>,
    pub direction: Option<AnimationDirection>,
    pub fill: Option<FillMode>,
    pub easing: Option<Easing>,
}

impl TimingOverride {
    pub(crate) fn apply(&self, spec: &mut AnimationSpec) {
        if let Some(v) = self.duration_ms { spec.duration_ms = v; }
        if let Some(v) = self.delay_ms { spec.delay_ms = v; }
        if let Some(v) = self.end_delay_ms { spec.end_delay_ms = v; }
        if let Some(v) = self.iterations { spec.iterations = v; }
        if let Some(v) = self.direction { spec.direction = v; }
        if let Some(v) = self.fill { spec.fill = v; }
        if let Some(v) = &self.easing { spec.easing = v.clone(); }
    }
}

/// The script-visible state of a CSS animation, a transition or a script animation.
#[derive(Debug, Clone)]
pub(crate) struct Control {
    pub clock: Clock,
    /// `pause()` / `play()` from script; cleared when `animation-play-state` changes.
    pub play_override: Option<bool>,
    pub cancelled: bool,
    pub timing: TimingOverride,
    /// Whether the `finish` notification for the current run went out.
    pub finish_sent: bool,
}

impl Control {
    pub(crate) fn new(now: f64) -> Self {
        Self { clock: Clock::new(now), play_override: None, cancelled: false, timing: TimingOverride::default(), finish_sent: false }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Record {
    pub ctl: Control,
    /// The last `animation-play-state` seen, so a change of it overrides a script's.
    pub css_paused: bool,
    pub seen: u64,
    /// The phase (0 not sampled yet, 1 before, 2 active, 3 after) and iteration at the
    /// last sample, for the animation events.
    pub phase: u8,
    pub iteration: f64,
    /// The timing the style last gave it, for `effect.getTiming()`.
    pub spec: AnimationSpec,
    /// On a scroll-driven timeline: the position it was last sampled at, which a paused
    /// animation keeps showing.
    pub progress: Option<crate::scroll_timeline::TimelinePosition>,
}

#[derive(Debug, Clone)]
pub(crate) struct TransitionRecord {
    pub from: AnimValue,
    pub to: AnimValue,
    pub ctl: Control,
    pub duration_ms: f64,
    pub delay_ms: f64,
    pub easing: Easing,
    /// Start order, for `document.getAnimations()`.
    pub seq: u64,
    /// Whether `transitionstart` went out (it waits for the delay to pass).
    pub started: bool,
}

/// An animation a script made with `element.animate()` (Web Animations 1 §6.6).
#[derive(Debug, Clone)]
pub(crate) struct ScriptAnimation {
    pub id: u64,
    pub target: AnimTarget,
    pub rule: Arc<KeyframesRule>,
    pub spec: AnimationSpec,
    pub ctl: Control,
    /// On a scroll or view timeline: where it was last sampled (a paused one stays there).
    pub progress: Option<crate::scroll_timeline::TimelinePosition>,
}

/// One element's transitions: the last value of each property its `transition-property`
/// covers (the "before-change style" of CSS Transitions 1 §3), and those running.
#[derive(Debug, Default)]
pub(crate) struct ElementTransitions {
    pub seen: u64,
    pub last: HashMap<&'static str, AnimValue>,
    pub running: HashMap<&'static str, TransitionRecord>,
}

#[derive(Debug, Default)]
pub(crate) struct TimelineState {
    pub animations: HashMap<(AnimTarget, usize, String), Record>,
    pub transitions: HashMap<AnimTarget, ElementTransitions>,
    pub script: Vec<ScriptAnimation>,
    pub next_id: u64,
    /// The timeline's time now, as the engine last set it (scripts read and change
    /// animations at this time).
    pub clock_ms: f64,
    /// A script changed an animation, so the page needs a new style pass.
    pub dirty: bool,
    pub generation: u64,
    pub running: bool,
    pub events: Vec<AnimationEvent>,
    /// The page's `@keyframes` by name, with a fingerprint of the sheets they came from,
    /// so each frame does not rebuild them.
    pub keyframes_cache: Option<KeyframesCache>,
}

/// An event an animation or transition fired, for the page's scripts.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationEvent {
    pub target: AnimTarget,
    /// `animationstart`, `animationiteration`, `animationend`, `transitionstart`, `transitionend`.
    pub kind: &'static str,
    /// The animation name, or the transitioned property.
    pub name: String,
    pub elapsed_s: f64,
}

/// The document timeline: when each running animation and transition started.
#[derive(Debug, Clone, Default)]
pub struct Timeline {
    pub(crate) state: Arc<Mutex<TimelineState>>,
}

impl Timeline {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets every animation and transition (a new document).
    pub fn reset(&self) {
        if let Ok(mut s) = self.state.lock() {
            *s = TimelineState::default();
        }
    }

    /// Whether the last style pass had an animation or transition that still changes
    /// with time, so the page needs new frames.
    pub fn is_running(&self) -> bool {
        self.state.lock().map(|s| s.running).unwrap_or(false)
    }

    /// Sets the timeline's current time (once per frame, before scripts run).
    pub fn set_clock(&self, now_ms: f64) {
        if let Ok(mut s) = self.state.lock() {
            s.clock_ms = now_ms;
        }
    }

    /// Whether a script changed an animation since the last call.
    pub fn take_dirty(&self) -> bool {
        self.state.lock().map(|mut s| std::mem::take(&mut s.dirty)).unwrap_or(false)
    }

    /// Takes the events fired since the last call.
    pub fn take_events(&self) -> Vec<AnimationEvent> {
        self.state.lock().map(|mut s| std::mem::take(&mut s.events)).unwrap_or_default()
    }
}

/// What a style pass needs to sample animations: the keyframes of the page, the time
/// and the timeline (none for a one-off style pass).
#[derive(Clone)]
pub struct AnimationFrame {
    keyframes: Arc<HashMap<String, Arc<KeyframesRule>>>,
    /// The boxes script animations (`element.animate()`) run on.
    script_targets: Arc<std::collections::HashSet<AnimTarget>>,
    now_ms: f64,
    timeline: Option<Timeline>,
    generation: u64,
    /// What the engine measured of the scroll and view timelines (Scroll-driven
    /// Animations 1). Without it every progress-based animation is inactive.
    scroll: Option<Arc<crate::scroll_timeline::TimelineSnapshot>>,
}

impl AnimationFrame {
    /// Gives the pass the scroll and view timelines measured after the last layout.
    pub fn with_scroll_timelines(mut self, snapshot: Option<Arc<crate::scroll_timeline::TimelineSnapshot>>) -> Self {
        self.scroll = snapshot;
        self
    }

    /// The scroll timeline snapshot this pass reads, whose requests say what the next
    /// measurement has to cover.
    pub fn scroll_timelines(&self) -> Option<&Arc<crate::scroll_timeline::TimelineSnapshot>> {
        self.scroll.as_ref()
    }

    /// Collects the `@keyframes` of `sheets` (a later rule with the same name wins).
    pub fn new(sheets: &[&StyleSheet], now_ms: f64, timeline: Option<&Timeline>) -> Self {
        let fingerprint: Vec<(usize, usize, u64)> = sheets
            .iter()
            .map(|sh| {
                let mut h = 0xcbf2_9ce4_8422_2325u64;
                for rule in &sh.keyframes {
                    for b in rule.name.bytes() {
                        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
                    }
                    h = (h ^ rule.keyframes.len() as u64).wrapping_mul(0x100_0000_01b3);
                }
                (sh.keyframes.as_ptr() as usize, sh.keyframes.len(), h)
            })
            .collect();
        let build = || {
            let mut keyframes = HashMap::new();
            for sheet in sheets {
                for rule in &sheet.keyframes {
                    keyframes.insert(rule.name.clone(), Arc::new(rule.clone()));
                }
            }
            Arc::new(keyframes)
        };
        let mut script_targets = std::collections::HashSet::new();
        let (keyframes, generation) = match timeline.and_then(|t| t.state.lock().ok()) {
            Some(mut s) => {
                s.generation += 1;
                s.running = false;
                script_targets.extend(s.script.iter().filter(|a| !a.ctl.cancelled).map(|a| a.target));
                let keyframes = match &s.keyframes_cache {
                    Some((fp, map)) if *fp == fingerprint => map.clone(),
                    _ => {
                        let map = build();
                        s.keyframes_cache = Some((fingerprint, map.clone()));
                        map
                    }
                };
                (keyframes, s.generation)
            }
            None => (build(), 0),
        };
        Self { keyframes, script_targets: Arc::new(script_targets), now_ms, timeline: timeline.cloned(), generation, scroll: None }
    }

    /// Drops what no element used in this pass: animations whose element went away or
    /// changed `animation-name` restart when they come back.
    pub fn finish(&self) {
        if let Some(t) = &self.timeline
            && let Ok(mut s) = t.state.lock()
        {
            let g = self.generation;
            s.animations.retain(|_, r| r.seen == g);
            s.transitions.retain(|_, r| r.seen == g);
            // Script animations outlive their element's style (it may be re-inserted),
            // but one that is over and holds no value goes, and so does a cancelled one.
            let now = self.now_ms;
            let mut events = Vec::new();
            let mut running = false;
            for a in s.script.iter_mut() {
                let end = end_time(&a.spec);
                let local = a.ctl.clock.local_clamped(now, end);
                // A scroll-driven animation never finishes by the clock.
                if a.ctl.cancelled || a.spec.timeline.is_progress_based() {
                    continue;
                }
                if finished_at(&a.ctl.clock, local, end) {
                    if !a.ctl.finish_sent {
                        a.ctl.finish_sent = true;
                        events.push(AnimationEvent { target: a.target, kind: "__finish", name: format!("s{}", a.id), elapsed_s: local / 1000.0 });
                    }
                } else if end.is_finite() && !a.ctl.clock.held && a.ctl.clock.rate != 0.0 {
                    // Keep frames coming until it finishes, even when its element is not
                    // styled (removed from the page), so its `finished` promise resolves.
                    running = true;
                }
            }
            if running {
                s.running = true;
            }
            s.events.extend(events);
            let keep = |a: &ScriptAnimation| {
                if a.ctl.cancelled {
                    return false;
                }
                if a.spec.timeline.is_progress_based() {
                    return true;
                }
                let end = end_time(&a.spec);
                let over = finished_at(&a.ctl.clock, a.ctl.clock.local_clamped(now, end), end) && a.ctl.finish_sent;
                !over || matches!(a.spec.fill, FillMode::Forwards | FillMode::Both)
            };
            s.script.retain(keep);
            if s.script.len() > 2000 {
                let extra = s.script.len() - 2000;
                s.script.drain(..extra);
            }
        }
    }
}

thread_local! {
    static FRAME: RefCell<Option<AnimationFrame>> = const { RefCell::new(None) };
}

/// Makes `frame` the one style computation on this thread samples, until dropped.
pub struct FrameGuard {
    prev: Option<AnimationFrame>,
}

impl FrameGuard {
    pub fn enter(frame: Option<AnimationFrame>) -> Self {
        let prev = FRAME.with(|f| f.replace(frame));
        Self { prev }
    }
}

impl Drop for FrameGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        FRAME.with(|f| *f.borrow_mut() = prev);
    }
}

/// Whether the element box `target` has anything to animate in this thread's frame
/// beyond its own `animation` / `transition` values (a script animation).
pub fn has_script_animation(target: AnimTarget) -> bool {
    FRAME.with(|f| f.borrow().as_ref().is_some_and(|fr| !fr.script_targets.is_empty() && fr.script_targets.contains(&target)))
}

/// The frame this thread's style computation samples.
pub fn current_frame() -> Option<AnimationFrame> {
    FRAME.with(|f| f.borrow().clone())
}

/// The progress of one animation at a time: which iteration, how far through it (after
/// `animation-direction`), and whether it is in its before phase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub progress: f64,
    pub before: bool,
}

/// CSS Animations 1 / Web Animations 1 §4.8: the directed progress of `spec` at
/// `local_ms` after it started; `None` when it has no effect then.
pub fn sample(spec: &AnimationSpec, local_ms: f64) -> Option<Sample> {
    let t = local_ms - spec.delay_ms;
    let dur = spec.duration_ms.max(0.0);
    let iters = spec.iterations.max(0.0);
    let active = if dur == 0.0 || iters == 0.0 { 0.0 } else { dur * iters };
    let (overall, before) = if t < 0.0 {
        if !matches!(spec.fill, FillMode::Backwards | FillMode::Both) {
            return None;
        }
        (0.0, true)
    } else if t >= active {
        if !matches!(spec.fill, FillMode::Forwards | FillMode::Both) {
            return None;
        }
        (iters, false)
    } else {
        (t / dur, false)
    };
    let (iteration, mut p) = if overall.is_infinite() {
        (0.0, 0.0)
    } else if !before && t >= active && iters > 0.0 && overall.fract() == 0.0 {
        (overall - 1.0, 1.0)
    } else {
        (overall.floor(), overall.fract())
    };
    let odd = (iteration as i64) % 2 == 1;
    p = match spec.direction {
        AnimationDirection::Normal => p,
        AnimationDirection::Reverse => 1.0 - p,
        AnimationDirection::Alternate => if odd { 1.0 - p } else { p },
        AnimationDirection::AlternateReverse => if odd { p } else { 1.0 - p },
    };
    Some(Sample { progress: p, before })
}

/// Everything an element's animation pass needs from the cascade: how to apply a
/// declaration to a copy of the element's values (with its `var()`s), and which
/// properties an `!important` declaration holds.
pub(crate) struct ElementCascade<'a> {
    pub apply: &'a dyn Fn(&mut ComputedValues, &Declaration),
    pub important: &'a dyn Fn(&str) -> bool,
}

struct PropFrame<'k> {
    offset: f64,
    decl: Option<&'k Declaration>,
    easing: Option<Easing>,
}

/// Runs the element's animations and transitions at the frame's time, writing their
/// values into `computed` (which holds the cascaded values).
pub(crate) fn animate_element(target: AnimTarget, computed: &mut ComputedValues, cascade: &ElementCascade<'_>) {
    let Some(frame) = current_frame() else { return };
    let (has_transitions, has_script) = frame.timeline.as_ref().map_or((false, false), |t| element_state(t, target));
    if computed.transition.is_some() || has_transitions {
        run_transitions(&frame, target, computed, cascade);
    }
    if let Some(list) = computed.animation.clone() {
        run_css_animations(&frame, target, &list, computed, cascade);
    }
    if has_script {
        run_script_animations(&frame, target, computed, cascade);
    }
}

/// When `spec`'s active interval ends, after its start delay.
pub(crate) fn end_time(spec: &AnimationSpec) -> f64 {
    let active = if spec.duration_ms <= 0.0 || spec.iterations <= 0.0 { 0.0 } else { spec.duration_ms * spec.iterations };
    (spec.delay_ms + active + spec.end_delay_ms).max(0.0)
}

/// Web Animations 1 §5.4.5 side effects: while an animation of `opacity`, `transform` or
/// `filter` is current or in effect, its element is a stacking context, so the frame it
/// turns those on does not reorder the page.
fn stacking_side_effect(rule: &KeyframesRule, computed: &mut ComputedValues) {
    let hit = rule.keyframes.iter().any(|k| {
        k.declarations.iter().any(|d| matches!(d.name.as_str(), "opacity" | "transform" | "translate" | "rotate" | "scale" | "filter" | "backdrop-filter"))
    });
    if hit {
        computed.isolation_isolate = true;
    }
}

/// Whether an animation is "current" (Web Animations 1 §4.5.3): in its before phase
/// playing forwards, active, or after it playing backwards.
fn is_current(spec: &AnimationSpec, local: f64, rate: f64) -> bool {
    let t = local - spec.delay_ms;
    let active = if spec.duration_ms <= 0.0 || spec.iterations <= 0.0 { 0.0 } else { spec.duration_ms * spec.iterations };
    if t < 0.0 { rate >= 0.0 } else if t < active || active.is_infinite() { true } else { rate < 0.0 }
}

/// Whether an animation at current time `local` has played to its end (or, played
/// backwards, to its start).
pub(crate) fn finished_at(clock: &Clock, local: f64, end: f64) -> bool {
    if clock.rate > 0.0 { local >= end } else if clock.rate < 0.0 { local <= 0.0 } else { false }
}

fn element_state(t: &Timeline, target: AnimTarget) -> (bool, bool) {
    t.state
        .lock()
        .map(|s| (s.transitions.contains_key(&target), s.script.iter().any(|a| a.target == target)))
        .unwrap_or((false, false))
}

fn run_script_animations(frame: &AnimationFrame, target: AnimTarget, computed: &mut ComputedValues, cascade: &ElementCascade<'_>) {
    let Some(timeline) = &frame.timeline else { return };
    let mut progress_work: Vec<(Arc<KeyframesRule>, AnimationSpec, crate::scroll_timeline::TimelinePosition)> = Vec::new();
    let work: Vec<(Arc<KeyframesRule>, AnimationSpec, f64, f64)> = {
        let Ok(mut s) = timeline.state.lock() else { return };
        let now = frame.now_ms;
        let mut running = false;
        let mut events = Vec::new();
        let mut out = Vec::new();
        for a in s.script.iter_mut().filter(|a| a.target == target && !a.ctl.cancelled) {
            if a.spec.timeline.is_progress_based() {
                // Scroll-driven: sampled at the measured scroll position, converted to
                // the proportions of the timeline (a paused one keeps its position).
                let measured = frame.scroll.as_ref().and_then(|snap| {
                    let source = snap.lookup(target, &a.spec.timeline)?;
                    source.position(a.spec.range_start, a.spec.range_end, computed.font_size as f64, snap.viewport())
                });
                if !(a.ctl.clock.held && a.progress.is_some()) {
                    a.progress = measured;
                }
                if let Some(pos) = a.progress {
                    let pspec = crate::scroll_timeline::progress_timing(&a.spec);
                    progress_work.push((a.rule.clone(), pspec, pos));
                }
                continue;
            }
            let end = end_time(&a.spec);
            let local = a.ctl.clock.local_clamped(now, end);
            let done = finished_at(&a.ctl.clock, local, end);
            if done && !a.ctl.finish_sent {
                a.ctl.finish_sent = true;
                events.push(AnimationEvent { target, kind: "__finish", name: format!("s{}", a.id), elapsed_s: local / 1000.0 });
            }
            if !done && !a.ctl.clock.held && a.ctl.clock.rate != 0.0 {
                running = true;
            }
            out.push((a.rule.clone(), a.spec.clone(), local, a.ctl.clock.rate));
        }
        if running {
            s.running = true;
        }
        s.events.extend(events);
        out
    };
    for (rule, mut spec, local, rate) in work {
        if is_current(&spec, local, rate) {
            stacking_side_effect(&rule, computed);
        }
        if let Some(mut smp) = sample(&spec, local) {
            stacking_side_effect(&rule, computed);
            // Web Animations 1 §4.9: the effect's easing shapes the whole iteration; each
            // keyframe's own easing (linear unless given) shapes its interval.
            smp.progress = spec.easing.apply(smp.progress, smp.before);
            spec.easing = Easing::Linear;
            apply_keyframes(&rule, &spec, smp, computed, cascade);
        }
    }
    for (rule, mut spec, pos) in progress_work {
        if let Some(mut smp) = crate::scroll_timeline::sample_progress(&spec, &pos) {
            stacking_side_effect(&rule, computed);
            smp.progress = spec.easing.apply(smp.progress, smp.before);
            spec.easing = Easing::Linear;
            apply_keyframes(&rule, &spec, smp, computed, cascade);
        }
    }
}

fn run_css_animations(
    frame: &AnimationFrame,
    target: AnimTarget,
    list: &AnimationList,
    computed: &mut ComputedValues,
    cascade: &ElementCascade<'_>,
) {
    let mut state = frame.timeline.as_ref().and_then(|t| t.state.lock().ok());
    for (index, mut spec) in list.specs().into_iter().enumerate() {
        if spec.name.is_empty() {
            continue;
        }
        let Some(rule) = frame.keyframes.get(&spec.name).cloned() else { continue };
        if spec.timeline.is_progress_based() {
            run_progress_animation(frame, state.as_deref_mut(), target, index, spec, &rule, computed, cascade);
            continue;
        }
        // When did it start, and how much time has passed for it?
        let local = if let Some(s) = state.as_mut() {
            let pass_gen = frame.generation;
            let key = (target, index, spec.name.clone());
            let now = frame.now_ms;
            let rec = s.animations.entry(key).or_insert_with(|| Record {
                ctl: Control::new(now),
                css_paused: spec.paused,
                seen: pass_gen,
                phase: 0,
                iteration: 0.0,
                spec: spec.clone(),
                progress: None,
            });
            rec.seen = pass_gen;
            if rec.css_paused != spec.paused {
                rec.css_paused = spec.paused;
                rec.ctl.play_override = None;
            }
            rec.ctl.timing.apply(&mut spec);
            rec.spec = spec.clone();
            if rec.ctl.cancelled {
                continue;
            }
            let paused = rec.ctl.play_override.unwrap_or(spec.paused);
            if paused && !rec.ctl.clock.held {
                rec.ctl.clock.hold(now);
            } else if !paused && rec.ctl.clock.held {
                rec.ctl.clock.resume(now);
            }
            let active_end = end_time(&spec);
            let local = rec.ctl.clock.local_clamped(now, active_end);
            let active_ms = (spec.duration_ms * spec.iterations).max(0.0);
            let t = local - spec.delay_ms;
            let phase = if t < 0.0 { 1 } else if t < active_ms || active_ms.is_infinite() { 2 } else { 3 };
            let iteration = if phase == 2 && spec.duration_ms > 0.0 { (t / spec.duration_ms).floor() } else { rec.iteration };
            let (prev_phase, prev_iter) = (rec.phase, rec.iteration);
            rec.phase = phase;
            rec.iteration = iteration;
            let done = finished_at(&rec.ctl.clock, local, active_end);
            let finish_note = done && !rec.ctl.finish_sent;
            rec.ctl.finish_sent = done;
            if !rec.ctl.clock.held && rec.ctl.clock.rate != 0.0 && !done {
                s.running = true;
            }
            if finish_note {
                s.events.push(AnimationEvent { target, kind: "__finish", name: css_id(target, index, &spec.name), elapsed_s: local / 1000.0 });
            }
            // CSS Animations 1 §4.2: the events a change of phase fires.
            let (start, end, iter) = match (prev_phase, phase) {
                (0 | 1, 2) | (3, 2) => (true, false, false),
                (0 | 1, 3) | (3, 1) => (true, true, false),
                (2, 3) | (2, 1) => (false, true, false),
                (2, 2) => (false, false, iteration != prev_iter),
                _ => (false, false, false),
            };
            let mut push = |kind: &'static str, elapsed_ms: f64| {
                s.events.push(AnimationEvent { target, kind, name: spec.name.clone(), elapsed_s: elapsed_ms / 1000.0 });
            };
            if start {
                push("animationstart", (-spec.delay_ms).max(0.0));
            }
            if iter {
                push("animationiteration", iteration * spec.duration_ms);
            }
            if end {
                push("animationend", active_ms);
            }
            local
        } else {
            0.0
        };
        if is_current(&spec, local, 1.0) {
            stacking_side_effect(&rule, computed);
        }
        let Some(sample) = sample(&spec, local) else { continue };
        stacking_side_effect(&rule, computed);
        apply_keyframes(&rule, &spec, sample, computed, cascade);
    }
}

/// One animation attached to a scroll or view timeline (Scroll-driven Animations 1):
/// its time is the scroll position, so it is sampled from the measured snapshot instead
/// of the clock, keeps no frames coming, and has no effect while its timeline is inactive.
#[allow(clippy::too_many_arguments)]
fn run_progress_animation(
    frame: &AnimationFrame,
    state: Option<&mut TimelineState>,
    target: AnimTarget,
    index: usize,
    mut spec: AnimationSpec,
    rule: &KeyframesRule,
    computed: &mut ComputedValues,
    cascade: &ElementCascade<'_>,
) {
    use crate::scroll_timeline::{progress_phase, progress_timing, sample_progress};
    let measured = frame.scroll.as_ref().and_then(|snap| {
        let source = snap.lookup(target, &spec.timeline)?;
        source.position(spec.range_start, spec.range_end, computed.font_size as f64, snap.viewport())
    });
    let mut pos = measured;
    if let Some(s) = state {
        let pass_gen = frame.generation;
        let key = (target, index, spec.name.clone());
        let now = frame.now_ms;
        let rec = s.animations.entry(key).or_insert_with(|| Record {
            ctl: Control::new(now),
            css_paused: spec.paused,
            seen: pass_gen,
            phase: 0,
            iteration: 0.0,
            spec: spec.clone(),
            progress: None,
        });
        rec.seen = pass_gen;
        if rec.css_paused != spec.paused {
            rec.css_paused = spec.paused;
            rec.ctl.play_override = None;
        }
        rec.ctl.timing.apply(&mut spec);
        rec.spec = spec.clone();
        if rec.ctl.cancelled {
            return;
        }
        let paused = rec.ctl.play_override.unwrap_or(spec.paused);
        if paused && rec.progress.is_some() {
            pos = rec.progress;
        } else {
            rec.progress = measured;
        }
        let pspec = progress_timing(&spec);
        let phase = pos.map_or(0, |p| progress_phase(&pspec, &p));
        let iteration = match pos {
            Some(p) if phase == 2 && pspec.duration_ms > 0.0 => {
                ((crate::scroll_timeline::progress_local(&p) - pspec.delay_ms) / pspec.duration_ms).floor().min(pspec.iterations - 1.0).max(0.0)
            }
            _ => rec.iteration,
        };
        let (prev_phase, prev_iter) = (rec.phase, rec.iteration);
        rec.phase = phase;
        rec.iteration = iteration;
        let (start, end, iter) = match (prev_phase, phase) {
            (0 | 1, 2) | (3, 2) => (true, false, false),
            (0 | 1, 3) | (3, 1) => (true, true, false),
            (2, 3) | (2, 1) => (false, true, false),
            (2, 2) => (false, false, iteration != prev_iter),
            _ => (false, false, false),
        };
        // Elapsed time on a progress-based timeline is reported as the animation's own
        // time, converted back from the proportion of its range.
        let to_ms = |p: f64| if pspec.duration_ms > 0.0 && spec.duration_ms > 0.0 { p * spec.duration_ms / pspec.duration_ms } else { 0.0 };
        let mut push = |kind: &'static str, elapsed_ms: f64| {
            s.events.push(AnimationEvent { target, kind, name: spec.name.clone(), elapsed_s: elapsed_ms / 1000.0 });
        };
        if start {
            push("animationstart", 0.0);
        }
        if iter {
            push("animationiteration", to_ms(iteration * pspec.duration_ms));
        }
        if end {
            push("animationend", to_ms(pspec.duration_ms * pspec.iterations));
        }
    }
    let Some(pos) = pos else { return };
    let pspec = progress_timing(&spec);
    let Some(sample) = sample_progress(&pspec, &pos) else { return };
    stacking_side_effect(rule, computed);
    apply_keyframes(rule, &pspec, sample, computed, cascade);
}

fn apply_keyframes(
    rule: &KeyframesRule,
    spec: &AnimationSpec,
    sample: Sample,
    computed: &mut ComputedValues,
    cascade: &ElementCascade<'_>,
) {
    // The properties the keyframes set, each with its keyframes in offset order.
    let mut props: Vec<(String, Vec<PropFrame<'_>>)> = Vec::new();
    let mut order: Vec<usize> = (0..rule.keyframes.len()).collect();
    order.sort_by(|a, b| rule.keyframes[*a].offset.total_cmp(&rule.keyframes[*b].offset));
    for &ki in &order {
        let kf = &rule.keyframes[ki];
        let easing = kf
            .declarations
            .iter()
            .rev()
            .find(|d| d.name == "animation-timing-function")
            .and_then(|d| Easing::parse(&decl_text(d)));
        for d in &kf.declarations {
            if d.name.starts_with("animation") || d.name.starts_with("transition") || matches!(d.name.as_str(), "content" | "position" | "float") {
                continue;
            }
            if (cascade.important)(&d.name) {
                continue;
            }
            let entry = match props.iter_mut().position(|(n, _)| *n == d.name) {
                Some(i) => &mut props[i].1,
                None => {
                    let idx = props.len();
                    props.push((d.name.clone(), Vec::new()));
                    &mut props[idx].1
                }
            };
            let off = kf.offset as f64;
            match entry.iter_mut().find(|f| (f.offset - off).abs() < 1e-9) {
                // Several keyframes with one offset: the later declaration wins.
                Some(f) => {
                    f.decl = Some(d);
                    if easing.is_some() {
                        f.easing = easing.clone();
                    }
                }
                None => entry.push(PropFrame { offset: off, decl: Some(d), easing: easing.clone() }),
            }
        }
    }
    let base = computed.clone();
    for (prop, mut frames) in props {
        // An effect in effect makes the element act as though `will-change` named the
        // property it animates (Web Animations 1 §5.7).
        let (stacking, backdrop_root) = crate::compute::will_change_flags(&prop);
        computed.will_change_stacking |= stacking;
        computed.will_change_backdrop_root |= backdrop_root;
        // Implicit `from` / `to` keyframes hold the element's own value.
        if frames.first().is_none_or(|f| f.offset > 0.0) {
            frames.insert(0, PropFrame { offset: 0.0, decl: None, easing: None });
        }
        if frames.last().is_none_or(|f| f.offset < 1.0) {
            frames.push(PropFrame { offset: 1.0, decl: None, easing: None });
        }
        let p = sample.progress;
        let mut i = frames.iter().rposition(|f| f.offset <= p).unwrap_or(0);
        if i + 1 >= frames.len() {
            i = frames.len().saturating_sub(2);
        }
        let (a, b) = (&frames[i], &frames[(i + 1).min(frames.len() - 1)]);
        let span = b.offset - a.offset;
        let local = if span > 0.0 { (p - a.offset) / span } else { 1.0 };
        let easing = a.easing.clone().unwrap_or_else(|| spec.easing.clone());
        let eased = easing.apply(local, sample.before) as f32;
        let value_of = |f: &PropFrame<'_>| -> ComputedValues {
            match f.decl {
                Some(d) => {
                    let mut scratch = base.clone();
                    (cascade.apply)(&mut scratch, d);
                    scratch
                }
                None => base.clone(),
            }
        };
        let (from_cv, to_cv) = (value_of(a), value_of(b));
        let blended = match (extract(&prop, &from_cv), extract(&prop, &to_cv)) {
            (Some(x), Some(y)) => interpolate(&x, &y, eased),
            _ => None,
        };
        match blended {
            Some(v) => write(&prop, computed, v),
            None => {
                // Discrete: the earlier value until half-way, then the later one. `display`
                // shows the visible value for the whole interval when the other end is
                // `none` (CSS Display 4 §2.8), so content animates in and out.
                let chosen = if prop == "display" && eased > 0.0 && eased < 1.0 {
                    let none = crate::values::Display::None;
                    match (from_cv.display == none, to_cv.display == none) {
                        (true, false) => b,
                        (false, true) => a,
                        _ if eased < 0.5 => a,
                        _ => b,
                    }
                } else if eased < 0.5 {
                    a
                } else {
                    b
                };
                match chosen.decl {
                    Some(d) => (cascade.apply)(computed, d),
                    None => {
                        if let Some(v) = extract(&prop, &base) {
                            write(&prop, computed, v);
                        }
                    }
                }
            }
        }
    }
}

/// The script id of a CSS animation.
pub(crate) fn css_id(target: AnimTarget, index: usize, name: &str) -> String {
    format!("c{}.{}.{}.{}", target.0, target.1, index, name)
}

/// The interpolated properties `list` covers.
fn covered_properties(list: &TransitionList) -> Vec<&'static str> {
    if list.properties.iter().any(|p| p == "all") {
        return INTERPOLATED_PROPERTIES.iter().copied().filter(|p| *p != "border-color").collect();
    }
    INTERPOLATED_PROPERTIES
        .iter()
        .copied()
        .filter(|p| *p != "border-color" && list.properties.iter().any(|q| q == p || shorthand_covers(q, p)))
        .collect()
}

/// `transitioncancel` for a transition that stopped before its end (CSS Transitions 2
/// §6.1): its value changed again, its property stopped transitioning, or the element
/// stopped transitioning anything. A transition a script cancelled already said so.
fn cancel_event(target: AnimTarget, prop: &str, rec: &TransitionRecord, now: f64) -> Option<AnimationEvent> {
    if rec.ctl.cancelled {
        return None;
    }
    let elapsed = (rec.ctl.clock.local(now) - rec.delay_ms).clamp(0.0, rec.duration_ms);
    if elapsed >= rec.duration_ms {
        return None;
    }
    Some(AnimationEvent { target, kind: "transitioncancel", name: prop.to_string(), elapsed_s: elapsed / 1000.0 })
}

fn progress_of(rec: &TransitionRecord, now: f64) -> Option<AnimValue> {
    let local = rec.ctl.clock.local(now) - rec.delay_ms;
    if local < 0.0 {
        return Some(rec.from.clone());
    }
    let t = (local / rec.duration_ms).min(1.0);
    interpolate(&rec.from, &rec.to, rec.easing.apply(t, false) as f32)
}

/// CSS Transitions 1 §3: when a property the element's `transition-property` covers
/// changes value between style passes, animate from the old value to the new one.
fn run_transitions(frame: &AnimationFrame, target: AnimTarget, computed: &mut ComputedValues, cascade: &ElementCascade<'_>) {
    let Some(timeline) = &frame.timeline else { return };
    let Ok(mut s) = timeline.state.lock() else { return };
    let pass_gen = frame.generation;
    let now = frame.now_ms;
    let Some(list) = computed.transition.clone() else {
        // The element no longer transitions anything.
        if let Some(el) = s.transitions.remove(&target) {
            let gone: Vec<AnimationEvent> = el.running.iter().filter_map(|(p, rec)| cancel_event(target, p, rec, now)).collect();
            s.events.extend(gone);
        }
        return;
    };
    let props = covered_properties(&list);
    let mut events: Vec<AnimationEvent> = Vec::new();
    let mut running = false;
    let mut seq_counter = s.next_id;
    let el = s.transitions.entry(target).or_default();
    el.seen = pass_gen;
    el.last.retain(|p, _| props.contains(p));
    for (p, rec) in el.running.iter().filter(|(p, _)| !props.contains(p)) {
        events.extend(cancel_event(target, p, rec, now));
    }
    el.running.retain(|p, _| props.contains(p));
    for prop in props {
        let Some((duration, delay, easing)) = list.for_property(prop) else {
            el.last.remove(prop);
            if let Some(rec) = el.running.remove(prop) {
                events.extend(cancel_event(target, prop, &rec, now));
            }
            continue;
        };
        // `!important` declarations sit above transitions in the cascade.
        if (cascade.important)(prop) {
            if let Some(rec) = el.running.remove(prop) {
                events.extend(cancel_event(target, prop, &rec, now));
            }
            continue;
        }
        let Some(target_value) = extract(prop, computed) else { continue };
        let previous = el.last.insert(prop, target_value.clone());
        // A transition already running toward this value keeps going.
        if let Some(rec) = el.running.get_mut(prop)
            && rec.to == target_value
        {
            if rec.ctl.cancelled {
                continue;
            }
            let local = rec.ctl.clock.local(now);
            // CSS Transitions 2 §6.1: `transitionstart` once the delay has passed.
            if !rec.started && local >= rec.delay_ms {
                rec.started = true;
                events.push(AnimationEvent { target, kind: "transitionstart", name: prop.to_string(), elapsed_s: 0.0 });
            }
            if (rec.ctl.clock.rate >= 0.0 && local - rec.delay_ms >= rec.duration_ms) || (rec.ctl.clock.rate < 0.0 && local <= 0.0) {
                events.push(AnimationEvent { target, kind: "transitionend", name: prop.to_string(), elapsed_s: rec.duration_ms / 1000.0 });
                events.push(AnimationEvent { target, kind: "__finish", name: format!("t{}.{}.{}", target.0, target.1, prop), elapsed_s: 0.0 });
                el.running.remove(prop);
                continue;
            }
            if !rec.ctl.clock.held && rec.ctl.clock.rate != 0.0 {
                running = true;
            }
            if let Some(v) = progress_of(rec, now) {
                write(prop, computed, v);
            }
            continue;
        }
        let Some(prev) = previous else { continue };
        if prev == target_value {
            continue;
        }
        // The value changed: start from what is on screen (the interrupted transition's
        // current value when one was running).
        let from = el.running.get(prop).and_then(|rec| progress_of(rec, now)).unwrap_or(prev);
        // A transition that was still running toward the old value ends here.
        if let Some(rec) = el.running.remove(prop) {
            events.extend(cancel_event(target, prop, &rec, now));
        }
        if interpolate(&from, &target_value, 0.5).is_none() {
            continue;
        }
        let seq = s_next_seq(&mut seq_counter);
        // A negative delay starts the transition part-way through, already started.
        let started = delay <= 0.0;
        let rec = TransitionRecord { from, to: target_value, ctl: Control::new(now), duration_ms: duration, delay_ms: delay, easing, seq, started };
        if let Some(v) = progress_of(&rec, now) {
            write(prop, computed, v);
        }
        el.running.insert(prop, rec);
        // CSS Transitions 2 §6.1: `transitionrun` when it is created, `transitionstart`
        // when its delay ends (now, with no delay).
        let skipped_s = (-delay).max(0.0) / 1000.0;
        events.push(AnimationEvent { target, kind: "transitionrun", name: prop.to_string(), elapsed_s: skipped_s });
        if started {
            events.push(AnimationEvent { target, kind: "transitionstart", name: prop.to_string(), elapsed_s: skipped_s });
        }
        running = true;
    }
    if el.last.is_empty() && el.running.is_empty() {
        s.transitions.remove(&target);
    }
    s.next_id = seq_counter;
    if running {
        s.running = true;
    }
    s.events.extend(events);
}

fn s_next_seq(counter: &mut u64) -> u64 {
    *counter += 1;
    *counter
}

/// A declaration's value as CSS text (keywords and numbers), for re-parsing.
pub(crate) fn decl_text(d: &Declaration) -> String {
    use nirvana_css::ast::PropertyValue as V;
    match &d.value {
        V::Keyword(k) => k.clone(),
        V::Number(n) => format!("{n}"),
        V::Px(p) => format!("{p}px"),
        V::Percent(p) => format!("{p}%"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_curves() {
        let ease = Easing::ease();
        assert!((ease.apply(0.5, false) - 0.8024).abs() < 1e-3);
        assert_eq!(Easing::Linear.apply(0.3, false), 0.3);
        let s = Easing::parse("steps(4, end)").unwrap();
        assert_eq!(s.apply(0.3, false), 0.25);
        let s = Easing::parse("steps(4, start)").unwrap();
        assert_eq!(s.apply(0.3, false), 0.5);
        let s = Easing::parse("step-end").unwrap();
        assert_eq!(s.apply(0.99, false), 0.0);
        assert_eq!(s.apply(1.0, false), 1.0);
        let s = Easing::parse("steps(2, jump-none)").unwrap();
        assert_eq!(s.apply(0.6, false), 1.0);
        assert!(Easing::parse("steps(0)").is_none());
        assert!(Easing::parse("cubic-bezier(2, 0, 1, 1)").is_none());
        let l = Easing::parse("linear(0, 0.25 75%, 1)").unwrap();
        assert!((l.apply(0.75, false) - 0.25).abs() < 1e-9);
        assert!((l.apply(0.375, false) - 0.125).abs() < 1e-9);
        let b = Easing::parse("cubic-bezier(0, 0, 1, 1)").unwrap();
        assert!((b.apply(0.42, false) - 0.42).abs() < 1e-4);
    }

    #[test]
    fn shorthand_parsing() {
        let s = parse_animation_item("spin 1000ms linear infinite").unwrap();
        assert_eq!((s.name.as_str(), s.duration_ms, s.iterations, s.easing.clone()), ("spin", 1000.0, f64::INFINITY, Easing::Linear));
        let s = parse_animation_item("2 fade 300ms -100ms both reverse paused").unwrap();
        assert_eq!((s.iterations, s.name.as_str(), s.duration_ms, s.delay_ms), (2.0, "fade", 300.0, -100.0));
        assert_eq!((s.fill, s.direction, s.paused), (FillMode::Both, AnimationDirection::Reverse, true));
        let s = parse_animation_item("none 100000000ms -25000000ms linear forwards").unwrap();
        assert_eq!((s.name.as_str(), s.fill), ("", FillMode::Forwards));
        assert_eq!(parse_animation_item("'none' 1ms").unwrap().name, "none");
        assert!(parse_animation_item("default 1ms").is_none());
        assert!(parse_animation_item("a 1ms 2ms 3ms").is_none());
    }

    #[test]
    fn sampling_phases() {
        let spec = |fill, dir, iters| AnimationSpec {
            name: "a".into(),
            duration_ms: 1000.0,
            delay_ms: 500.0,
            easing: Easing::Linear,
            iterations: iters,
            direction: dir,
            fill,
            paused: false,
            end_delay_ms: 0.0,
            duration_auto: false,
            timeline: crate::scroll_timeline::TimelineRef::Auto,
            range_start: crate::scroll_timeline::RangeEdge::Normal,
            range_end: crate::scroll_timeline::RangeEdge::Normal,
        };
        assert!(sample(&spec(FillMode::None, AnimationDirection::Normal, 1.0), 0.0).is_none());
        assert_eq!(sample(&spec(FillMode::Backwards, AnimationDirection::Normal, 1.0), 0.0).unwrap().progress, 0.0);
        assert_eq!(sample(&spec(FillMode::None, AnimationDirection::Normal, 1.0), 750.0).unwrap().progress, 0.25);
        assert!(sample(&spec(FillMode::None, AnimationDirection::Normal, 1.0), 1600.0).is_none());
        assert_eq!(sample(&spec(FillMode::Forwards, AnimationDirection::Normal, 1.0), 9000.0).unwrap().progress, 1.0);
        assert_eq!(sample(&spec(FillMode::Forwards, AnimationDirection::Normal, 1.5), 9000.0).unwrap().progress, 0.5);
        // Alternate: the second iteration runs backwards.
        assert_eq!(sample(&spec(FillMode::None, AnimationDirection::Alternate, 3.0), 1750.0).unwrap().progress, 0.75);
        assert_eq!(sample(&spec(FillMode::Forwards, AnimationDirection::Alternate, 2.0), 9000.0).unwrap().progress, 0.0);
        assert_eq!(sample(&spec(FillMode::None, AnimationDirection::Reverse, 1.0), 750.0).unwrap().progress, 0.75);
    }

    #[test]
    fn value_interpolation() {
        let c = interpolate(&AnimValue::Color(Rgba { r: 255, g: 0, b: 0, a: 255 }), &AnimValue::Color(Rgba { r: 0, g: 0, b: 255, a: 0 }), 0.5).unwrap();
        // Premultiplied: half-transparent pure red, not purple.
        assert_eq!(c, AnimValue::Color(Rgba { r: 255, g: 0, b: 0, a: 128 }));
        let ops = interpolate(
            &AnimValue::Ops(vec![]),
            &AnimValue::Ops(vec![TransformOp::Rotate(0.0, 0.0, 1.0, std::f32::consts::PI)]),
            0.5,
        )
        .unwrap();
        assert_eq!(ops, AnimValue::Ops(vec![TransformOp::Rotate(0.0, 0.0, 1.0, std::f32::consts::FRAC_PI_2)]));
        assert!(interpolate(&AnimValue::Len(Length::Px(1.0)), &AnimValue::Len(Length::Percent(1.0)), 0.5).is_none());
        assert_eq!(interpolate(&AnimValue::Len(Length::Px(10.0)), &AnimValue::Len(Length::Px(20.0)), 0.25), Some(AnimValue::Len(Length::Px(12.5))));
    }
}
