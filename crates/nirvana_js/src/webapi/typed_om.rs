//! Natives behind the CSS Typed OM style values (`dom/typed_om_style_prelude.js`):
//! transform lists are parsed into components and turned into matrices by the
//! Typed OM model in `nirvana_css::typed_om_houdini`.
//!
//! * `__typedOmTransform("parse", text)`: the components of a `<transform-list>`, each
//!   an array whose first item names the function (see [`describe`]), or `null` when the
//!   text is not a transform list.
//! * `__typedOmTransform("matrix", text)`: the 16 column-major entries of the matrix
//!   that the transform list `text` stands for, or `null` when it holds a length that
//!   needs layout (`em`, `%`, ...) to resolve.

use nirvana_css::typed_om_houdini::{CssTransformComponent, CssTransformValue, ResolutionContext};
use priti12::{Value, Vm};

use crate::host::{arg_str, global_set, host_fn, js_str};

/// One item of a parsed component: a CSS text, a number or a flag.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Num(f64),
    Flag(bool),
    Absent,
}

/// The components of a transform list, or `None` when `text` is not one.
pub fn parse_transform(text: &str) -> Option<Vec<Vec<Part>>> {
    let value = CssTransformValue::parse(text).ok()?;
    Some(value.components.iter().map(describe).collect())
}

/// `[kind, ...]` for one component. Numeric operands are CSS text (`"50%"`,
/// `"calc(1px + 2em)"`) for script to parse with `CSSNumericValue.parse`.
fn describe(c: &CssTransformComponent) -> Vec<Part> {
    let t = |v: &nirvana_css::typed_om_houdini::CssNumericValue| Part::Text(v.to_css_string());
    let kind = |s: &str| Part::Text(s.to_string());
    match c {
        CssTransformComponent::Translate { x, y, z } => {
            vec![kind("translate"), t(x), t(y), z.as_ref().map_or(Part::Absent, t)]
        }
        CssTransformComponent::Rotate { x, y, z, angle, is_2d } => {
            vec![kind("rotate"), Part::Num(*x), Part::Num(*y), Part::Num(*z), t(angle), Part::Flag(*is_2d)]
        }
        CssTransformComponent::Scale { x, y, z } => {
            vec![kind("scale"), Part::Num(*x), Part::Num(*y), z.map_or(Part::Absent, Part::Num)]
        }
        CssTransformComponent::Skew { ax, ay } => vec![kind("skew"), t(ax), t(ay)],
        CssTransformComponent::SkewX { ax } => vec![kind("skewX"), t(ax)],
        CssTransformComponent::SkewY { ay } => vec![kind("skewY"), t(ay)],
        CssTransformComponent::Perspective { length } => vec![kind("perspective"), t(length)],
        CssTransformComponent::Matrix { matrix, is_2d } => {
            let mut out = vec![kind("matrix"), Part::Flag(*is_2d)];
            out.extend(matrix.m.iter().map(|v| Part::Num(*v)));
            out
        }
    }
}

/// The column-major matrix of a transform list whose lengths are all absolute.
pub fn transform_matrix(text: &str) -> Option<[f64; 16]> {
    let value = CssTransformValue::parse(text).ok()?;
    if !value.is_computationally_independent() {
        return None;
    }
    // Percentages have no basis outside layout, so they fail to resolve too.
    let m = value.to_matrix(&ResolutionContext::default()).ok()?;
    m.m.iter().all(|v| v.is_finite()).then_some(m.m)
}

/// A color keyword or hex color as sRGB channels 0-255 and alpha 0-1.
pub fn srgb_color(text: &str) -> Option<[f64; 4]> {
    let t = text.trim();
    if t.is_empty() || t.contains('(') {
        return None;
    }
    let c = nirvana_css::typed_om_houdini::Color5Evaluator::evaluate_str(t).ok()?;
    let [r, g, b, a] = c.to_srgb_u8();
    Some([f64::from(r), f64::from(g), f64::from(b), f64::from(a) / 255.0])
}

/// Whether `name` is a shorthand property, which Typed OM reifies as a plain
/// `CSSStyleValue`.
pub fn is_shorthand(name: &str) -> bool {
    use nirvana_css::cssom::properties::{Property, canonical_name, lookup};
    canonical_name(name).is_some_and(|c| matches!(lookup(&c), Some(Property::Shorthand(_) | Property::All)))
}

fn part_value(p: &Part) -> Value {
    match p {
        Part::Text(s) => js_str(s),
        Part::Num(n) => Value::Number(*n),
        Part::Flag(b) => Value::Bool(*b),
        Part::Absent => Value::Null,
    }
}

/// Installs `__typedOmTransform` (taken and deleted by the style-value prelude).
pub fn install(vm: &mut Vm) {
    let f = host_fn(vm, "__typedOmTransform", 2, |vm, _this, args, _| {
        let op = arg_str(vm, args, 0)?;
        let mut text = arg_str(vm, args, 1)?;
        text.truncate(text.floor_char_boundary(64 * 1024));
        Ok(match op.as_str() {
            "parse" => match parse_transform(&text) {
                Some(components) => {
                    let mut list = Vec::with_capacity(components.len());
                    for c in &components {
                        let items: Vec<Value> = c.iter().map(part_value).collect();
                        list.push(vm.new_array(items));
                    }
                    vm.new_array(list)
                }
                None => Value::Null,
            },
            "color" => match srgb_color(&text) {
                Some(c) => vm.new_array(c.iter().map(|v| Value::Number(*v)).collect()),
                None => Value::Null,
            },
            "shorthand" => Value::Bool(is_shorthand(&text)),
            "matrix" => match transform_matrix(&text) {
                Some(m) => vm.new_array(m.iter().map(|v| Value::Number(*v)).collect()),
                None => Value::Null,
            },
            _ => Value::Null,
        })
    });
    global_set(vm, "__typedOmTransform", Value::Object(f));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_kind_of_component() {
        let c = parse_transform("translate(50%, 1px) rotate(45deg) scale(2) skewX(10deg) perspective(5px)").unwrap();
        assert_eq!(c.len(), 5);
        assert_eq!(c[0][0], Part::Text("translate".into()));
        assert_eq!(c[0][1], Part::Text("50%".into()));
        assert_eq!(c[0][3], Part::Absent);
        assert_eq!(c[1][0], Part::Text("rotate".into()));
        assert_eq!(c[1][5], Part::Flag(true));
        assert_eq!(c[2][0], Part::Text("scale".into()));
        assert_eq!(c[2][1], Part::Num(2.0));
        assert!(parse_transform("not a transform").is_none());
        assert!(parse_transform("").is_none());
    }

    #[test]
    fn matrix_of_absolute_lengths() {
        let m = transform_matrix("translate(10px, 20px)").unwrap();
        assert_eq!((m[12], m[13]), (10.0, 20.0));
        let r = transform_matrix("rotate(90deg)").unwrap();
        assert!((r[0]).abs() < 1e-9 && (r[1] - 1.0).abs() < 1e-9);
        // Relative lengths need layout.
        assert!(transform_matrix("translate(1em, 0px)").is_none());
        assert!(transform_matrix("translate(50%, 0px)").is_none());
    }

    #[test]
    fn colors_and_shorthands() {
        assert_eq!(srgb_color("blue"), Some([0.0, 0.0, 255.0, 1.0]));
        assert_eq!(srgb_color("#00bfff"), Some([0.0, 191.0, 255.0, 1.0]));
        assert_eq!(srgb_color("transparent").map(|c| c[3]), Some(0.0));
        assert!(srgb_color("abcdef").is_none());
        assert!(srgb_color("rgb(1, 2, 3)").is_none());
        assert!(is_shorthand("margin"));
        assert!(is_shorthand("all"));
        assert!(!is_shorthand("margin-top"));
    }
}
