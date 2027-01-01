//! The script side of the animation timeline (Web Animations 1): what
//! `document.getAnimations()`, `element.animate()` and an `Animation` object's
//! `currentTime`, `pause()`, `play()`, `finish()`, `cancel()`, `playbackRate` and
//! `effect.updateTiming()` read and change.
//!
//! The JS engine talks to the timeline through one host call with string arguments
//! ([`Timeline::script_call`]), so the two crates share no types. Animations are named
//! by a stable id: `c<node>.<pseudo>.<index>.<name>` for a CSS animation,
//! `t<node>.<pseudo>.<property>` for a CSS transition, `s<n>` for a script animation.

use crate::animation::{
    end_time, finished_at, AnimTarget, AnimationDirection, AnimationSpec, Control, Easing, FillMode, ScriptAnimation,
    StepPosition, Timeline, TimelineState, TimingOverride,
};
use nirvana_css::ast::{Keyframe, KeyframesRule};
use std::fmt::Write as _;
use std::sync::Arc;

impl Easing {
    /// The easing as CSS text, for `effect.getTiming().easing`.
    pub fn css_text(&self) -> String {
        match self {
            Easing::Linear => "linear".into(),
            Easing::CubicBezier(a, b, c, d) => match (*a, *b, *c, *d) {
                (0.25, 0.1, 0.25, 1.0) => "ease".into(),
                (0.42, 0.0, 1.0, 1.0) => "ease-in".into(),
                (0.0, 0.0, 0.58, 1.0) => "ease-out".into(),
                (0.42, 0.0, 0.58, 1.0) => "ease-in-out".into(),
                _ => format!("cubic-bezier({a}, {b}, {c}, {d})"),
            },
            Easing::Steps(n, pos) => {
                let p = match pos {
                    StepPosition::JumpStart => "jump-start",
                    StepPosition::JumpEnd => return format!("steps({n})"),
                    StepPosition::JumpNone => "jump-none",
                    StepPosition::JumpBoth => "jump-both",
                };
                format!("steps({n}, {p})")
            }
            Easing::Points(points) => {
                let parts: Vec<String> = points.iter().map(|(x, y)| format!("{y} {}%", x * 100.0)).collect();
                format!("linear({})", parts.join(", "))
            }
        }
    }
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A number as JSON (`null` for NaN; infinities as a large finite stand-in the script
/// side turns back into `Infinity`).
fn json_num(out: &mut String, v: f64) {
    if v.is_nan() {
        out.push_str("null");
    } else if v.is_infinite() {
        out.push_str(if v > 0.0 { "1e308" } else { "-1e308" });
    } else {
        let _ = write!(out, "{v}");
    }
}

fn fill_text(f: FillMode) -> &'static str {
    match f {
        FillMode::None => "none",
        FillMode::Forwards => "forwards",
        FillMode::Backwards => "backwards",
        FillMode::Both => "both",
    }
}

fn direction_text(d: AnimationDirection) -> &'static str {
    match d {
        AnimationDirection::Normal => "normal",
        AnimationDirection::Reverse => "reverse",
        AnimationDirection::Alternate => "alternate",
        AnimationDirection::AlternateReverse => "alternate-reverse",
    }
}

fn parse_num(v: &str) -> Option<f64> {
    match v.trim() {
        "Infinity" | "infinite" => Some(f64::INFINITY),
        t => t.parse::<f64>().ok().filter(|n| !n.is_nan()),
    }
}

/// `duration=1000;delay=0;iterations=Infinity;fill=both;direction=alternate;easing=ease-in`
fn parse_timing(text: &str) -> TimingOverride {
    let mut t = TimingOverride::default();
    for part in text.split(';') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "duration" => t.duration_ms = parse_num(v).filter(|n| *n >= 0.0).or(if v == "auto" { Some(0.0) } else { None }),
            "delay" => t.delay_ms = parse_num(v).filter(|n| n.is_finite()),
            "endDelay" => t.end_delay_ms = parse_num(v).filter(|n| n.is_finite()),
            "iterations" => t.iterations = parse_num(v).filter(|n| *n >= 0.0),
            "fill" => {
                t.fill = match v {
                    "none" | "auto" => Some(FillMode::None),
                    "forwards" => Some(FillMode::Forwards),
                    "backwards" => Some(FillMode::Backwards),
                    "both" => Some(FillMode::Both),
                    _ => None,
                }
            }
            "direction" => {
                t.direction = match v {
                    "normal" => Some(AnimationDirection::Normal),
                    "reverse" => Some(AnimationDirection::Reverse),
                    "alternate" => Some(AnimationDirection::Alternate),
                    "alternate-reverse" => Some(AnimationDirection::AlternateReverse),
                    _ => None,
                }
            }
            "easing" => t.easing = Easing::parse(v),
            _ => {}
        }
    }
    t
}

fn merge_timing(into: &mut TimingOverride, from: TimingOverride) {
    if from.duration_ms.is_some() { into.duration_ms = from.duration_ms; }
    if from.delay_ms.is_some() { into.delay_ms = from.delay_ms; }
    if from.end_delay_ms.is_some() { into.end_delay_ms = from.end_delay_ms; }
    if from.iterations.is_some() { into.iterations = from.iterations; }
    if from.direction.is_some() { into.direction = from.direction; }
    if from.fill.is_some() { into.fill = from.fill; }
    if from.easing.is_some() { into.easing = from.easing; }
}

/// One animation of the timeline, found by its id.
enum Found<'a> {
    Css(&'a mut Control, AnimationSpec, Option<crate::scroll_timeline::TimelinePosition>),
    Transition(&'a mut Control, AnimationSpec),
    Script(&'a mut ScriptAnimation),
}

fn find<'a>(s: &'a mut TimelineState, id: &str) -> Option<Found<'a>> {
    let (kind, rest) = id.split_at(id.char_indices().nth(1).map_or(id.len(), |(i, _)| i));
    match kind {
        "c" => {
            let mut it = rest.splitn(4, '.');
            let node: u32 = it.next()?.parse().ok()?;
            let pseudo: u8 = it.next()?.parse().ok()?;
            let index: usize = it.next()?.parse().ok()?;
            let name = it.next()?.to_string();
            let rec = s.animations.get_mut(&((node, pseudo), index, name))?;
            let spec = rec.spec.clone();
            Some(Found::Css(&mut rec.ctl, spec, rec.progress))
        }
        "t" => {
            let mut it = rest.splitn(3, '.');
            let node: u32 = it.next()?.parse().ok()?;
            let pseudo: u8 = it.next()?.parse().ok()?;
            let prop = it.next()?;
            let el = s.transitions.get_mut(&(node, pseudo))?;
            let rec = el.running.iter_mut().find(|(p, _)| **p == prop).map(|(_, r)| r)?;
            let spec = transition_spec(prop, rec.duration_ms, rec.delay_ms, &rec.easing);
            Some(Found::Transition(&mut rec.ctl, spec))
        }
        "s" => {
            let n: u64 = rest.parse().ok()?;
            s.script.iter_mut().find(|a| a.id == n).map(Found::Script)
        }
        _ => None,
    }
}

fn transition_spec(prop: &str, duration: f64, delay: f64, easing: &Easing) -> AnimationSpec {
    AnimationSpec {
        name: prop.to_string(),
        duration_ms: duration,
        delay_ms: delay,
        easing: easing.clone(),
        iterations: 1.0,
        direction: AnimationDirection::Normal,
        fill: FillMode::Backwards,
        paused: false,
        end_delay_ms: 0.0,
        duration_auto: false,
        timeline: crate::scroll_timeline::TimelineRef::Auto,
        range_start: crate::scroll_timeline::RangeEdge::Normal,
        range_end: crate::scroll_timeline::RangeEdge::Normal,
    }
}

fn play_state(ctl: &Control, spec: &AnimationSpec, now: f64) -> &'static str {
    if ctl.cancelled {
        return "idle";
    }
    if ctl.clock.held {
        return "paused";
    }
    let end = end_time(spec);
    if finished_at(&ctl.clock, ctl.clock.local_clamped(now, end), end) { "finished" } else { "running" }
}

/// Whether the animation is "relevant" (Web Animations 1 §4.5.4): not cancelled, and
/// either not finished yet or still filling its value.
fn relevant(ctl: &Control, spec: &AnimationSpec, now: f64) -> bool {
    if ctl.cancelled {
        return false;
    }
    // A scroll-driven animation stays while it is attached: scrolling back brings it back.
    if spec.timeline.is_progress_based() {
        return true;
    }
    let end = end_time(spec);
    let local = ctl.clock.local_clamped(now, end);
    if !finished_at(&ctl.clock, local, end) || ctl.clock.held {
        return true;
    }
    matches!(spec.fill, FillMode::Forwards | FillMode::Both)
}

/// [`describe`] for an animation on a scroll or view timeline (Web Animations 2 §4.4):
/// its times are percentages of the timeline (`"percent":true`), its current time is
/// where the scroll position is in its attachment range, and it is unresolved (`null`)
/// while the timeline is inactive.
fn describe_progress(out: &mut String, ctl: &Control, spec: &AnimationSpec, pos: Option<crate::scroll_timeline::TimelinePosition>) {
    use crate::scroll_timeline::{progress_local, progress_timing, sample_progress};
    let pspec = progress_timing(spec);
    let end = end_time(&pspec);
    let state = if ctl.cancelled {
        "idle"
    } else if ctl.clock.held {
        "paused"
    } else if pos.is_some_and(|p| ctl.clock.rate > 0.0 && progress_local(&p) >= end && !p.at_end) {
        "finished"
    } else {
        "running"
    };
    out.push_str("{\"exists\":true,\"percent\":true,\"playState\":\"");
    out.push_str(state);
    out.push_str("\",\"currentTime\":");
    match pos {
        Some(p) if state != "idle" => json_num(out, progress_local(&p)),
        _ => out.push_str("null"),
    }
    out.push_str(",\"startTime\":");
    if state == "idle" || pos.is_none() { out.push_str("null") } else { out.push('0') }
    out.push_str(",\"rate\":");
    json_num(out, ctl.clock.rate);
    out.push_str(",\"duration\":");
    json_num(out, pspec.duration_ms);
    out.push_str(",\"delay\":");
    json_num(out, pspec.delay_ms);
    out.push_str(",\"iterations\":");
    json_num(out, pspec.iterations);
    out.push_str(",\"endTime\":");
    json_num(out, end);
    let _ = write!(out, ",\"fill\":\"{}\",\"direction\":\"{}\",\"easing\":", fill_text(spec.fill), direction_text(spec.direction));
    json_str(out, &spec.easing.css_text());
    out.push_str(",\"timeline\":");
    json_str(out, &spec.timeline.css_text());
    out.push_str(",\"rangeStart\":");
    json_str(out, &spec.range_start.css_text(false));
    out.push_str(",\"rangeEnd\":");
    json_str(out, &spec.range_end.css_text(true));
    let sampled = if state == "idle" { None } else { pos.and_then(|p| sample_progress(&pspec, &p).map(|s| (s, p))) };
    out.push_str(",\"progress\":");
    match sampled {
        Some((smp, _)) => json_num(out, smp.progress),
        None => out.push_str("null"),
    }
    out.push_str(",\"currentIteration\":");
    match sampled {
        Some((_, p)) if pspec.duration_ms > 0.0 => {
            let t = (progress_local(&p) - pspec.delay_ms).max(0.0);
            json_num(out, (t / pspec.duration_ms).floor().min((pspec.iterations - 1.0).max(0.0)));
        }
        Some(_) => out.push('0'),
        None => out.push_str("null"),
    }
    out.push('}');
}

fn describe(out: &mut String, ctl: &Control, spec: &AnimationSpec, now: f64) {
    let end = end_time(spec);
    let state = play_state(ctl, spec, now);
    out.push_str("{\"exists\":true,\"playState\":\"");
    out.push_str(state);
    out.push_str("\",\"currentTime\":");
    let local = ctl.clock.local_clamped(now, end);
    if state == "idle" { out.push_str("null") } else { json_num(out, local) }
    out.push_str(",\"startTime\":");
    match ctl.clock.start_time() {
        Some(t) if state != "idle" => json_num(out, t),
        _ => out.push_str("null"),
    }
    out.push_str(",\"rate\":");
    json_num(out, ctl.clock.rate);
    out.push_str(",\"duration\":");
    json_num(out, spec.duration_ms);
    out.push_str(",\"delay\":");
    json_num(out, spec.delay_ms);
    out.push_str(",\"iterations\":");
    json_num(out, spec.iterations);
    out.push_str(",\"endTime\":");
    json_num(out, end);
    let _ = write!(out, ",\"fill\":\"{}\",\"direction\":\"{}\",\"easing\":", fill_text(spec.fill), direction_text(spec.direction));
    json_str(out, &spec.easing.css_text());
    // The computed timing at this time (Web Animations 1 §4.8).
    out.push_str(",\"progress\":");
    let sampled = if state == "idle" { None } else { crate::animation::sample(spec, local) };
    match sampled {
        Some(smp) => json_num(out, smp.progress),
        None => out.push_str("null"),
    }
    out.push_str(",\"currentIteration\":");
    if sampled.is_some() && spec.duration_ms > 0.0 {
        let t = (local - spec.delay_ms).max(0.0);
        let it = (t / spec.duration_ms).floor().min((spec.iterations - 1.0).max(0.0));
        json_num(out, it);
    } else if sampled.is_some() {
        out.push('0');
    } else {
        out.push_str("null");
    }
    out.push('}');
}

fn control_op(ctl: &mut Control, spec: &AnimationSpec, now: f64, field: &str, value: &str) {
    let end = end_time(spec);
    match field {
        "currentTime" => {
            if let Some(t) = parse_num(value).filter(|t| t.is_finite()) {
                if ctl.cancelled {
                    // Seeking an idle animation gives it a hold time: it shows, paused.
                    ctl.cancelled = false;
                    ctl.clock.held = true;
                }
                ctl.clock.seek(now, t);
                ctl.finish_sent = finished_at(&ctl.clock, t, end) && ctl.finish_sent;
            }
        }
        "startTime" => {
            if let Some(t) = parse_num(value).filter(|t| t.is_finite()) {
                ctl.cancelled = false;
                ctl.play_override = Some(false);
                ctl.clock.set_start_time(now, t);
                ctl.finish_sent = false;
            }
        }
        "rate" => {
            if let Some(r) = parse_num(value).filter(|r| r.is_finite()) {
                ctl.clock.set_rate(now, r);
                ctl.finish_sent = false;
            }
        }
        "pause" => {
            ctl.play_override = Some(true);
            if ctl.cancelled {
                ctl.cancelled = false;
                ctl.clock.seek(now, if ctl.clock.rate < 0.0 && end.is_finite() { end } else { 0.0 });
            }
            if !ctl.clock.held {
                ctl.clock.hold(now);
            }
        }
        "play" => {
            ctl.play_override = Some(false);
            let local = ctl.clock.local_clamped(now, end);
            let rate = ctl.clock.rate;
            if ctl.cancelled {
                ctl.cancelled = false;
                ctl.clock.held = false;
                ctl.clock.seek(now, if rate < 0.0 && end.is_finite() { end } else { 0.0 });
            } else if rate > 0.0 && (local >= end || local < 0.0) {
                ctl.clock.seek(now, 0.0);
            } else if rate < 0.0 && (local <= 0.0 || local > end) && end.is_finite() {
                ctl.clock.seek(now, end);
            }
            if ctl.clock.held {
                ctl.clock.resume(now);
            }
            ctl.finish_sent = false;
        }
        "finish" => {
            let rate = ctl.clock.rate;
            if rate == 0.0 || (rate > 0.0 && !end.is_finite()) {
                return;
            }
            ctl.cancelled = false;
            ctl.play_override = Some(false);
            ctl.clock.held = false;
            ctl.clock.seek(now, if rate > 0.0 { end } else { 0.0 });
        }
        "reverse" => {
            let local = ctl.clock.local_clamped(now, end);
            ctl.clock.set_rate(now, -ctl.clock.rate);
            ctl.clock.seek(now, local);
            control_op(ctl, spec, now, "play", "");
        }
        "cancel" => {
            ctl.cancelled = true;
            ctl.finish_sent = false;
        }
        "timing" => merge_timing(&mut ctl.timing, parse_timing(value)),
        _ => {}
    }
}

impl Timeline {
    /// One script request (see the module docs). Returns JSON, an id or nothing.
    ///
    /// - `clock` → the timeline's current time.
    /// - `list [node]` → the relevant animations (of one element and its pseudos, or all)
    ///   as `[{id, kind, name, target, pseudo}]`, in composite order.
    /// - `get id` → the animation's state and timing, or `{"exists":false}`.
    /// - `set id field value` → changes it (`currentTime`, `startTime`, `rate`, `pause`,
    ///   `play`, `finish`, `reverse`, `cancel`, `timing`).
    /// - `create node pseudo frames timing` → a new script animation's id. `frames` is
    ///   keyframes separated by U+0001, each `offset U+0002 declarations`.
    pub fn script_call(&self, op: &str, args: &[String]) -> String {
        let Ok(mut s) = self.state.lock() else { return String::new() };
        let now = s.clock_ms;
        let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
        match op {
            "clock" => {
                let mut out = String::new();
                json_num(&mut out, now);
                out
            }
            "list" => {
                let only: Option<u32> = arg(0).parse().ok();
                list(&s, only, now)
            }
            "get" => {
                let mut out = String::new();
                match find(&mut s, arg(0)) {
                    Some(Found::Css(ctl, spec, pos)) if spec.timeline.is_progress_based() => describe_progress(&mut out, ctl, &spec, pos),
                    Some(Found::Css(ctl, spec, _)) | Some(Found::Transition(ctl, spec)) => describe(&mut out, ctl, &spec, now),
                    Some(Found::Script(a)) if a.spec.timeline.is_progress_based() => {
                        let spec = a.spec.clone();
                        describe_progress(&mut out, &a.ctl, &spec, a.progress)
                    }
                    Some(Found::Script(a)) => {
                        let spec = a.spec.clone();
                        describe(&mut out, &a.ctl, &spec, now)
                    }
                    None => out.push_str("{\"exists\":false}"),
                }
                out
            }
            "set" => {
                let (field, value) = (arg(1), arg(2));
                let changed = match find(&mut s, arg(0)) {
                    Some(Found::Css(ctl, spec, _)) => {
                        control_op(ctl, &spec, now, field, value);
                        true
                    }
                    Some(Found::Transition(ctl, spec)) => {
                        if field != "timing" {
                            control_op(ctl, &spec, now, field, value);
                        }
                        true
                    }
                    Some(Found::Script(a)) => {
                        if field == "timing" {
                            parse_timing(value).apply(&mut a.spec);
                            a.ctl.finish_sent = false;
                        } else {
                            let spec = a.spec.clone();
                            control_op(&mut a.ctl, &spec, now, field, value);
                        }
                        true
                    }
                    None => false,
                };
                if changed {
                    s.dirty = true;
                    "ok".into()
                } else {
                    String::new()
                }
            }
            // `animation.timeline = …`, `animation.rangeStart = …` on a script animation:
            // `timeline <id> <kind> <node> <axis> <inset>` / `range <id> <start> <end>`.
            "timeline" | "range" => {
                let Some(Found::Script(a)) = find(&mut s, arg(0)) else { return String::new() };
                if op == "timeline" {
                    let Some(tl) = crate::scroll_timeline::TimelineRef::from_script(arg(1), arg(2), arg(3), arg(4)) else { return String::new() };
                    a.spec.timeline = tl;
                    a.progress = None;
                } else {
                    if let Some(r) = crate::scroll_timeline::RangeEdge::parse(arg(1), false) {
                        a.spec.range_start = r;
                    }
                    if let Some(r) = crate::scroll_timeline::RangeEdge::parse(arg(2), true) {
                        a.spec.range_end = r;
                    }
                }
                a.ctl.finish_sent = false;
                s.dirty = true;
                "ok".into()
            }
            "create" => {
                let Ok(node) = arg(0).parse::<u32>() else { return String::new() };
                let pseudo: u8 = arg(1).parse().unwrap_or(0);
                let rule = parse_frames(arg(2));
                let mut spec = AnimationSpec {
                    name: String::new(),
                    duration_ms: 0.0,
                    delay_ms: 0.0,
                    easing: Easing::Linear,
                    iterations: 1.0,
                    direction: AnimationDirection::Normal,
                    fill: FillMode::None,
                    paused: false,
                    end_delay_ms: 0.0,
                    duration_auto: false,
                    timeline: crate::scroll_timeline::TimelineRef::Auto,
                    range_start: crate::scroll_timeline::RangeEdge::Normal,
                    range_end: crate::scroll_timeline::RangeEdge::Normal,
                };
                parse_timing(arg(3)).apply(&mut spec);
                // Web Animations 2: `timeline`, `rangeStart` and `rangeEnd` of
                // `element.animate()` / `new Animation(effect, timeline)`.
                if let Some(tl) = crate::scroll_timeline::TimelineRef::from_script(arg(5), arg(6), arg(7), arg(8)) {
                    spec.timeline = tl;
                }
                spec.duration_auto = !arg(3).split(';').any(|p| p.trim().strip_prefix("duration=").is_some_and(|v| v.trim() != "auto"));
                if let Some(r) = crate::scroll_timeline::RangeEdge::parse(arg(9), false).filter(|_| !arg(9).trim().is_empty()) {
                    spec.range_start = r;
                }
                if let Some(r) = crate::scroll_timeline::RangeEdge::parse(arg(10), true).filter(|_| !arg(10).trim().is_empty()) {
                    spec.range_end = r;
                }
                s.next_id += 1;
                let id = s.next_id;
                spec.name = format!("s{id}");
                let mut ctl = Control::new(now);
                if arg(4) == "paused" {
                    ctl.clock.held = true;
                }
                s.script.push(ScriptAnimation { id, target: (node, pseudo), rule: Arc::new(rule), spec, ctl, progress: None });
                s.dirty = true;
                format!("s{id}")
            }
            _ => String::new(),
        }
    }
}

fn parse_frames(text: &str) -> KeyframesRule {
    let mut keyframes = Vec::new();
    for frame in text.split('\u{1}') {
        let Some((offset, css)) = frame.split_once('\u{2}') else { continue };
        let Some(offset) = parse_num(offset).filter(|o| o.is_finite()) else { continue };
        let declarations = nirvana_css::parser::parse_inline_declarations(css);
        keyframes.push(Keyframe { offset: offset.clamp(0.0, 1.0) as f32, declarations });
    }
    KeyframesRule { name: String::new(), keyframes }
}

fn list(s: &TimelineState, only: Option<u32>, now: f64) -> String {
    struct Item<'a> {
        id: String,
        kind: &'static str,
        name: &'a str,
        target: AnimTarget,
        order: (u8, u64, u32, u8, usize),
    }
    let wanted = |t: AnimTarget| only.is_none_or(|n| n == t.0);
    let mut items: Vec<Item<'_>> = Vec::new();
    for (target, el) in &s.transitions {
        if !wanted(*target) {
            continue;
        }
        for (prop, rec) in &el.running {
            if rec.ctl.cancelled {
                continue;
            }
            let spec = transition_spec(prop, rec.duration_ms, rec.delay_ms, &rec.easing);
            if !relevant(&rec.ctl, &spec, now) {
                continue;
            }
            items.push(Item {
                id: format!("t{}.{}.{}", target.0, target.1, prop),
                kind: "transition",
                name: prop,
                target: *target,
                order: (0, rec.seq, target.0, target.1, 0),
            });
        }
    }
    for ((target, index, name), rec) in &s.animations {
        if !wanted(*target) || !relevant(&rec.ctl, &rec.spec, now) {
            continue;
        }
        items.push(Item {
            id: crate::animation::css_id(*target, *index, name),
            kind: "css",
            name,
            target: *target,
            order: (1, 0, target.0, target.1, *index),
        });
    }
    for a in &s.script {
        if !wanted(a.target) || !relevant(&a.ctl, &a.spec, now) {
            continue;
        }
        items.push(Item { id: format!("s{}", a.id), kind: "script", name: "", target: a.target, order: (2, a.id, 0, 0, 0) });
    }
    items.sort_by_key(|a| a.order);
    let mut out = String::from("[");
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        json_str(&mut out, &it.id);
        let _ = write!(out, ",\"kind\":\"{}\",\"name\":", it.kind);
        json_str(&mut out, it.name);
        let _ = write!(out, ",\"target\":{},\"pseudo\":{}}}", it.target.0, it.target.1);
    }
    out.push(']');
    out
}

/// A time as `getComputedStyle` writes it: seconds, shortest form (`0.15s`, `1s`).
fn seconds_css(ms: f64) -> String {
    let s = ms / 1000.0;
    let mut t = format!("{s:.4}");
    while t.contains('.') && (t.ends_with('0') || t.ends_with('.')) {
        t.pop();
    }
    if t == "-0" {
        t = "0".into();
    }
    format!("{t}s")
}

/// The `i`th entry of a computed list, repeating the list as CSS does when it is shorter
/// than the property list it pairs with; `fallback` is the initial value.
fn nth<T: Clone>(list: &[T], i: usize, fallback: T) -> T {
    if list.is_empty() { fallback } else { list[i % list.len()].clone() }
}

/// `getComputedStyle()` values of the `transition-*` and `animation-*` properties
/// (CSS Transitions 1 §2, CSS Animations 1 §3), from the computed lists. `None` for any
/// other property. Pages read these to time their own code, for example Vue's
/// `<Transition>` waits for `transition-duration` plus `transition-delay`.
pub fn timing_css(cv: &crate::values::ComputedValues, prop: &str) -> Option<String> {
    let join = |v: Vec<String>| v.join(", ");
    if let Some(rest) = prop.strip_prefix("transition") {
        let t = cv.transition.as_deref();
        let props: Vec<String> = t.map(|t| t.properties.clone()).filter(|p| !p.is_empty()).unwrap_or_else(|| vec!["all".into()]);
        let durs = t.map(|t| t.durations_ms.clone()).unwrap_or_default();
        let delays = t.map(|t| t.delays_ms.clone()).unwrap_or_default();
        let easings = t.map(|t| t.easings.clone()).unwrap_or_default();
        let n = props.len();
        let own = |list_len: usize| list_len.max(1);
        return Some(match rest {
            "-property" => join(props),
            "-duration" => join((0..own(durs.len())).map(|i| seconds_css(nth(&durs, i, 0.0))).collect()),
            "-delay" => join((0..own(delays.len())).map(|i| seconds_css(nth(&delays, i, 0.0))).collect()),
            "-timing-function" => join((0..own(easings.len())).map(|i| nth(&easings, i, Easing::ease()).css_text()).collect()),
            "-behavior" => join((0..n).map(|_| "normal".to_string()).collect()),
            "" => join(
                (0..n)
                    .map(|i| {
                        format!(
                            "{} {} {} {}",
                            props[i],
                            seconds_css(nth(&durs, i, 0.0)),
                            nth(&easings, i, Easing::ease()).css_text(),
                            seconds_css(nth(&delays, i, 0.0))
                        )
                    })
                    .collect(),
            ),
            _ => return None,
        });
    }
    let rest = prop.strip_prefix("animation")?;
    let a = cv.animation.as_deref();
    let names: Vec<String> = a.map(|a| a.names.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| vec!["none".into()]);
    let n = names.len();
    let list = |f: &dyn Fn(usize) -> String| join((0..n).map(f).collect());
    let dur = |i: usize| match a {
        Some(a) if nth(&a.duration_auto, i, false) && a.durations_ms.is_empty() => "auto".to_string(),
        Some(a) => seconds_css(nth(&a.durations_ms, i, 0.0)),
        None => "0s".to_string(),
    };
    let delay = |i: usize| seconds_css(a.map_or(0.0, |a| nth(&a.delays_ms, i, 0.0)));
    let easing = |i: usize| a.map_or_else(Easing::ease, |a| nth(&a.easings, i, Easing::ease())).css_text();
    let count = |i: usize| {
        let c = a.map_or(1.0, |a| nth(&a.iterations, i, 1.0));
        if c.is_infinite() { "infinite".to_string() } else { format!("{c}") }
    };
    let direction = |i: usize| {
        match a.map_or(AnimationDirection::Normal, |a| nth(&a.directions, i, AnimationDirection::Normal)) {
            AnimationDirection::Normal => "normal",
            AnimationDirection::Reverse => "reverse",
            AnimationDirection::Alternate => "alternate",
            AnimationDirection::AlternateReverse => "alternate-reverse",
        }
        .to_string()
    };
    let fill = |i: usize| {
        match a.map_or(FillMode::None, |a| nth(&a.fills, i, FillMode::None)) {
            FillMode::None => "none",
            FillMode::Forwards => "forwards",
            FillMode::Backwards => "backwards",
            FillMode::Both => "both",
        }
        .to_string()
    };
    let state = |i: usize| if a.is_some_and(|a| nth(&a.paused, i, false)) { "paused" } else { "running" }.to_string();
    Some(match rest {
        "-name" => join(names),
        "-duration" => list(&dur),
        "-delay" => list(&delay),
        "-timing-function" => list(&easing),
        "-iteration-count" => list(&count),
        "-direction" => list(&direction),
        "-fill-mode" => list(&fill),
        "-play-state" => list(&state),
        "" => list(&|i: usize| {
            format!("{} {} {} {} {} {} {} {}", dur(i), easing(i), delay(i), count(i), direction(i), fill(i), state(i), names[i])
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_controls() {
        let t = Timeline::new();
        t.set_clock(100.0);
        let id = t.script_call(
            "create",
            &["5".into(), "0".into(), "0\u{2}opacity: 0\u{1}1\u{2}opacity: 1".into(), "duration=1000".into()],
        );
        assert_eq!(id, "s1");
        t.set_clock(600.0);
        let st = t.script_call("get", std::slice::from_ref(&id));
        assert!(st.contains("\"currentTime\":500"), "{st}");
        assert!(st.contains("\"playState\":\"running\""), "{st}");
        t.script_call("set", &[id.clone(), "pause".into(), String::new()]);
        t.set_clock(900.0);
        assert!(t.script_call("get", std::slice::from_ref(&id)).contains("\"currentTime\":500"));
        t.script_call("set", &[id.clone(), "currentTime".into(), "250".into()]);
        let st = t.script_call("get", std::slice::from_ref(&id));
        assert!(st.contains("\"currentTime\":250") && st.contains("\"paused\""), "{st}");
        t.script_call("set", &[id.clone(), "play".into(), String::new()]);
        t.set_clock(2000.0);
        let st = t.script_call("get", std::slice::from_ref(&id));
        assert!(st.contains("\"finished\"") && st.contains("\"currentTime\":1000"), "{st}");
        assert_eq!(t.script_call("list", &[String::new()]), "[]", "a finished animation without fill is not listed");
        t.script_call("set", &[id.clone(), "timing".into(), "fill=forwards".into()]);
        assert!(t.script_call("list", &["5".into()]).contains("\"s1\""));
        assert_eq!(t.script_call("list", &["6".into()]), "[]");
    }

    #[test]
    fn timing_text() {
        let tm = parse_timing("duration=250;iterations=Infinity;fill=both;easing=steps(2, jump-none);direction=alternate");
        assert_eq!(tm.duration_ms, Some(250.0));
        assert_eq!(tm.iterations, Some(f64::INFINITY));
        assert_eq!(tm.fill, Some(FillMode::Both));
        assert_eq!(tm.easing.as_ref().map(Easing::css_text).as_deref(), Some("steps(2, jump-none)"));
        assert_eq!(Easing::ease().css_text(), "ease");
    }
}
