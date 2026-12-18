//! `Intl.RelativeTimeFormat` formatting (ECMA-402 PartitionRelativeTimePattern) on CLDR data.
//!
//! The patterns come from `NUMBER_DATA` (`r:<width>:<unit>` rows generated from
//! cldr-dates-full); the number inside a pattern is formatted by the CLDR number engine, so it
//! gets the locale's grouping, numbering system and digits, and its plural category picks the
//! pattern.

use super::decimal::NumValue;
use super::number::{self, FormatPart, NumberFormatOptions};
use super::plural;

/// The relative-time units ECMA-402 accepts, in singular form.
pub const UNITS: [&str; 8] = ["second", "minute", "hour", "day", "week", "month", "quarter", "year"];

/// A part of a formatted relative time. Number parts carry the `unit` they count.
#[derive(Clone, Debug, PartialEq)]
pub struct RelativePart {
    pub kind: &'static str,
    pub value: String,
    pub unit: Option<&'static str>,
}

/// `ToString(value)` for the integers the `numeric: "auto"` phrases are keyed by.
fn phrase_key(value: f64) -> Option<String> {
    if value.fract() != 0.0 || value.abs() > 1e15 {
        return None;
    }
    Some(format!("{}", value as i64))
}

/// The singular unit for `unit` (`days` and `day` both give `day`), or `None` when invalid.
pub fn singular_unit(unit: &str) -> Option<&'static str> {
    let u = unit.strip_suffix('s').filter(|u| !u.is_empty()).unwrap_or(unit);
    UNITS.iter().copied().find(|x| *x == u)
}

/// Formats `value` `unit`s from now. `opts` is the formatter's number format (decimal,
/// at most 3 fraction digits), `width` the `style` (`long`, `short`, `narrow`) and `auto`
/// whether `numeric` is `"auto"`. `tag` is the locale whose plural rules pick the pattern.
/// Returns `None` for a non-finite value or an unknown unit.
pub fn format_relative_parts(
    opts: &NumberFormatOptions,
    tag: &str,
    value: f64,
    unit: &str,
    width: &str,
    auto: bool,
) -> Option<Vec<RelativePart>> {
    if !value.is_finite() {
        return None;
    }
    let unit = singular_unit(unit)?;
    let data = opts.data;
    let rel = data
        .relative(width, unit)
        .or_else(|| data.relative("long", unit))
        .or_else(|| number_data_en().relative(width, unit))?;
    if auto
        && let Some(key) = phrase_key(value)
        && let Some(text) = rel.phrase(&key)
    {
        return Some(vec![RelativePart { kind: "literal", value: text.to_string(), unit: None }]);
    }
    let past = value < 0.0 || (value == 0.0 && value.is_sign_negative());
    let abs = if past { -value } else { value };
    let num = NumValue::from_f64(abs);
    let ops = number::plural_operands(opts, &num);
    let category = plural::select(tag, false, &ops);
    let pattern = rel.pattern(past, category)?;
    let fv: Vec<FormatPart> = number::format_value_parts(opts, &num);
    let mut out = Vec::new();
    let push_literal = |out: &mut Vec<RelativePart>, s: &str| {
        if s.is_empty() {
            return;
        }
        if let Some(last) = out.last_mut()
            && last.kind == "literal"
        {
            last.value.push_str(s);
            return;
        }
        out.push(RelativePart { kind: "literal", value: s.to_string(), unit: None });
    };
    match pattern.split_once("{0}") {
        Some((before, after)) => {
            push_literal(&mut out, before);
            for p in fv {
                out.push(RelativePart { kind: p.kind, value: p.value, unit: Some(unit) });
            }
            push_literal(&mut out, after);
        }
        None => push_literal(&mut out, pattern),
    }
    Some(out)
}

fn number_data_en() -> &'static super::number_data::NumberLocale {
    super::number_data::for_locale("en")
}

/// The formatted string of [`format_relative_parts`].
pub fn format_relative(
    opts: &NumberFormatOptions,
    tag: &str,
    value: f64,
    unit: &str,
    width: &str,
    auto: bool,
) -> Option<String> {
    let parts = format_relative_parts(opts, tag, value, unit, width, auto)?;
    Some(parts.into_iter().map(|p| p.value).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(tag: &str) -> NumberFormatOptions {
        let mut o = NumberFormatOptions::default_for_locale(tag);
        o.max_frac_digits = 3;
        o
    }

    fn fmt(tag: &str, v: f64, unit: &str, width: &str, auto: bool) -> String {
        format_relative(&opts(tag), tag, v, unit, width, auto).unwrap()
    }

    #[test]
    fn english_patterns() {
        assert_eq!(fmt("en", 1.0, "day", "long", false), "in 1 day");
        assert_eq!(fmt("en", -2.0, "days", "long", false), "2 days ago");
        assert_eq!(fmt("en", 1000.0, "second", "long", false), "in 1,000 seconds");
        assert_eq!(fmt("en", -0.0, "hour", "long", false), "0 hours ago");
        assert_eq!(fmt("en", 1.5, "year", "long", false), "in 1.5 years");
    }

    #[test]
    fn numeric_auto_phrases() {
        assert_eq!(fmt("en", -1.0, "day", "long", true), "yesterday");
        assert_eq!(fmt("en", 0.0, "day", "long", true), "today");
        assert_eq!(fmt("en", 1.0, "week", "long", true), "next week");
        assert_eq!(fmt("en", 5.0, "day", "long", true), "in 5 days");
        assert_eq!(fmt("en", -0.0, "second", "long", true), "now");
    }

    #[test]
    fn other_locales() {
        assert_eq!(fmt("pl", 1000.0, "second", "long", false), "za 1000 sekund");
        assert_eq!(fmt("pl", 2.0, "day", "long", false), "za 2 dni");
        assert_eq!(fmt("de", -3.0, "month", "long", false), "vor 3 Monaten");
    }

    #[test]
    fn parts_carry_unit() {
        let parts = format_relative_parts(&opts("en"), "en", 1000.0, "seconds", "long", false).unwrap();
        let kinds: Vec<_> = parts.iter().map(|p| (p.kind, p.value.as_str(), p.unit)).collect();
        assert_eq!(
            kinds,
            vec![
                ("literal", "in ", None),
                ("integer", "1", Some("second")),
                ("group", ",", Some("second")),
                ("integer", "000", Some("second")),
                ("literal", " seconds", None),
            ]
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(format_relative(&opts("en"), "en", f64::NAN, "day", "long", false).is_none());
        assert!(format_relative(&opts("en"), "en", 1.0, "fortnight", "long", false).is_none());
    }
}
