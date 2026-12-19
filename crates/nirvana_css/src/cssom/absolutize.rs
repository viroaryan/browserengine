//! Computed values of numbers in a declared value (CSS Values 4 §6, "computed value"):
//! lengths become `px`, times `s`, angles `deg`, frequencies `Hz` and resolutions
//! `dppx`, and a `calc()` whose terms then share one unit folds to that unit.
//!
//! `getComputedStyle()` uses this for properties the style engine does not model, so
//! `3.14cm` reads back as `118.677165px` and `calc(1em + 2px)` as `18px`, as in other
//! browsers. Viewport and container units are left as written, since they need the
//! layout this text-level pass does not have.

use super::syntax::{Cv, Tok, format_number, parse_components, serialize_cvs};
use crate::typed_om_houdini::CssNumericValue;

/// Font metrics the font-relative units resolve against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontMetrics {
    /// The element's computed `font-size` in px.
    pub em: f64,
    /// The root element's computed `font-size` in px.
    pub rem: f64,
}

impl Default for FontMetrics {
    fn default() -> Self {
        Self { em: 16.0, rem: 16.0 }
    }
}

/// `text` with every absolute or font-relative number converted to its computed unit.
pub fn absolutize(text: &str, fm: FontMetrics) -> String {
    let cvs = parse_components(text);
    let out: Vec<Cv> = cvs.iter().map(|c| convert(c, fm)).collect();
    serialize_cvs(&out)
}

/// The computed unit and value of one dimension, when it has a fixed conversion.
fn computed(value: f64, unit: &str, fm: FontMetrics) -> Option<(f64, &'static str)> {
    let u = unit.to_ascii_lowercase();
    let px = |k: f64| Some((value * k, "px"));
    match u.as_str() {
        "px" => px(1.0),
        "cm" => px(96.0 / 2.54),
        "mm" => px(96.0 / 25.4),
        "q" => px(96.0 / 101.6),
        "in" => px(96.0),
        "pt" => px(96.0 / 72.0),
        "pc" => px(16.0),
        "em" => px(fm.em),
        "rem" => px(fm.rem),
        // Without the font's own metrics, CSS Values 4 §6.1.1 fallbacks: 0.5em for ex
        // and ch, 1em for ic, and a 0.7em cap height.
        "ex" | "ch" => px(fm.em * 0.5),
        "rex" | "rch" => px(fm.rem * 0.5),
        "ic" => px(fm.em),
        "ric" => px(fm.rem),
        "cap" => px(fm.em * 0.7),
        "rcap" => px(fm.rem * 0.7),
        "s" => Some((value, "s")),
        "ms" => Some((value / 1000.0, "s")),
        "deg" => Some((value, "deg")),
        "rad" => Some((value.to_degrees(), "deg")),
        "grad" => Some((value * 0.9, "deg")),
        "turn" => Some((value * 360.0, "deg")),
        "hz" => Some((value, "Hz")),
        "khz" => Some((value * 1000.0, "Hz")),
        "dppx" | "x" => Some((value, "dppx")),
        "dpi" => Some((value / 96.0, "dppx")),
        "dpcm" => Some((value * 2.54 / 96.0, "dppx")),
        _ => None,
    }
}

fn convert(cv: &Cv, fm: FontMetrics) -> Cv {
    match cv {
        Cv::Token(Tok::Dimension { value, kind, unit, signed }) => match computed(*value, unit, fm) {
            Some((v, u)) => Cv::Token(Tok::Dimension { value: v, kind: *kind, unit: u.to_string(), signed: *signed }),
            None => cv.clone(),
        },
        Cv::Function { name, args } => {
            let args: Vec<Cv> = args.iter().map(|c| convert(c, fm)).collect();
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "calc" | "min" | "max" | "clamp")
                && let Some(folded) = fold_math(&lower, &args)
            {
                return folded;
            }
            Cv::Function { name: name.clone(), args }
        }
        Cv::Block { open, body } => Cv::Block { open: *open, body: body.iter().map(|c| convert(c, fm)).collect() },
        _ => cv.clone(),
    }
}

/// A math function whose terms share one unit, folded to that single value.
fn fold_math(name: &str, args: &[Cv]) -> Option<Cv> {
    let text = format!("{name}({})", serialize_cvs(args));
    let value = CssNumericValue::parse(&text).ok()?.simplify();
    let CssNumericValue::Unit(u) = value else { return None };
    let unit = u.unit.css_suffix();
    let num = format_number(u.value);
    let folded = parse_components(&format!("{num}{unit}"));
    match folded.as_slice() {
        [single] => Some(single.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(t: &str) -> String {
        absolutize(t, FontMetrics { em: 10.0, rem: 16.0 })
    }

    #[test]
    fn units_become_computed_units() {
        assert_eq!(abs("1in"), "96px");
        assert_eq!(abs("2em"), "20px");
        assert_eq!(abs("1rem 3px"), "16px 3px");
        assert_eq!(abs("250ms"), "0.25s");
        assert_eq!(abs("0.5turn"), "180deg");
        assert_eq!(abs("96dpi"), "1dppx");
        assert_eq!(abs("50%"), "50%");
        assert_eq!(abs("10vw"), "10vw");
        assert_eq!(abs("auto"), "auto");
    }

    #[test]
    fn calc_folds_when_one_unit_remains() {
        assert_eq!(abs("calc(1em + 2px)"), "12px");
        assert_eq!(abs("calc(0px + 0em)"), "0px");
        assert_eq!(abs("calc(10% + 5%)"), "15%");
        assert_eq!(abs("calc(10% + 5px)"), "calc(10% + 5px)");
        assert_eq!(abs("calc(-3.14em)"), "-31.4px");
        assert_eq!(abs("min(1em, 30px)"), "10px");
    }
}
