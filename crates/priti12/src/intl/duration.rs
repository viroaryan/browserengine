//! `Intl.DurationFormat` (ECMA-402 §15) formatting.
//!
//! The constructor's option reading lives in `intl.js`; this module holds the resolved
//! options, ToDurationRecord's validity check and PartitionDurationFormatPattern. Each unit is
//! formatted by the CLDR number engine (as a `unit` style number, or a plain number for the
//! `numeric` and `2-digit` styles), and the units are joined with the locale's CLDR unit list
//! patterns. Digital time units are joined with the separator of the locale's `h:mm`
//! duration pattern.

use super::decimal::{NumValue, RoundingMode};
use super::list::{self, ListType};
use super::number::{self, FormatPart, NumberFormatOptions, NumberStyle, SignDisplay, UseGrouping};
use super::number_data;
use crate::temporal::math::Duration;

/// The duration units, largest first.
pub const UNITS: [&str; 10] =
    ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];

const SINGULAR: [&str; 10] =
    ["year", "month", "week", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];

/// The style and display of one unit after GetDurationUnitOptions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitOptions {
    /// `long`, `short`, `narrow`, `numeric`, `2-digit` or `fractional`.
    pub style: String,
    /// `display: "always"` (otherwise `"auto"`).
    pub always: bool,
}

/// The resolved options of a DurationFormat.
#[derive(Clone, Debug)]
pub struct DurationFormatOptions {
    pub tag: String,
    pub numbering_system: String,
    /// `long`, `short`, `narrow` or `digital`.
    pub style: String,
    pub units: Vec<UnitOptions>,
    pub fractional_digits: Option<u32>,
}

/// An error from option resolution or a duration record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationError {
    /// A RangeError with this message.
    Range(&'static str),
}

impl DurationFormatOptions {
    /// GetDurationUnitOptions for every unit, from the `style` option and each unit's
    /// requested style and display (`None` when the option is absent). Matches the steps of
    /// the constructor, minus the reads themselves.
    pub fn resolve(
        tag: &str,
        numbering_system: &str,
        style: &str,
        requested: &[(Option<&str>, Option<&str>); 10],
        fractional_digits: Option<u32>,
    ) -> Result<Self, DurationError> {
        let mut units = Vec::with_capacity(10);
        let mut prev = String::new();
        for (i, (req_style, req_display)) in requested.iter().enumerate() {
            let u = unit_options(i, *req_style, *req_display, style, &prev, two_digit_hours(tag))?;
            if (4..=8).contains(&i) {
                prev = u.style.clone();
            }
            units.push(u);
        }
        Ok(Self {
            tag: tag.to_string(),
            numbering_system: numbering_system.to_string(),
            style: style.to_string(),
            units,
            fractional_digits,
        })
    }
}

/// GetDurationUnitOptions for unit `i` (an index into [`UNITS`]).
pub fn unit_options(
    i: usize,
    requested_style: Option<&str>,
    requested_display: Option<&str>,
    base_style: &str,
    prev_style: &str,
    two_digit_hours: bool,
) -> Result<UnitOptions, DurationError> {
    let unit = UNITS[i];
    let time_unit = matches!(unit, "hours" | "minutes" | "seconds");
    let sub_second = i >= 7;
    let mut display_default_always = true;
    let mut style = match requested_style {
        Some(s) => s.to_string(),
        None => {
            if base_style == "digital" {
                if !time_unit {
                    display_default_always = false;
                }
                if i < 4 { "short".into() } else { "numeric".into() }
            } else if matches!(prev_style, "fractional" | "numeric" | "2-digit") {
                if !matches!(unit, "minutes" | "seconds") {
                    display_default_always = false;
                }
                "numeric".into()
            } else {
                display_default_always = false;
                base_style.to_string()
            }
        }
    };
    if style == "numeric" && sub_second {
        style = "fractional".into();
        display_default_always = false;
    }
    let always = match requested_display {
        Some("always") => true,
        Some(_) => false,
        None => display_default_always,
    };
    if always && style == "fractional" {
        return Err(DurationError::Range("fractional units cannot be displayed always"));
    }
    if prev_style == "fractional" && style != "fractional" {
        return Err(DurationError::Range("a unit after a fractional unit must be fractional"));
    }
    if matches!(prev_style, "numeric" | "2-digit") {
        if !matches!(style.as_str(), "fractional" | "numeric" | "2-digit") {
            return Err(DurationError::Range("a unit after a numeric unit must be numeric"));
        }
        if matches!(unit, "minutes" | "seconds") {
            style = "2-digit".into();
        }
    }
    if unit == "hours" && two_digit_hours && style == "numeric" {
        style = "2-digit".into();
    }
    Ok(UnitOptions { style, always })
}

/// Whether the locale writes digital hours with two digits (`hh:mm`).
pub fn two_digit_hours(tag: &str) -> bool {
    number_data::for_locale(tag).duration_hm().starts_with("hh")
}

/// The separator of digital durations: the numbering system's CLDR `timeSeparator` (`:` in
/// most locales, `.` in Danish and Finnish).
pub fn time_separator(tag: &str, numbering_system: &str) -> String {
    number_data::for_locale(tag).symbols(numbering_system).time_separator.to_string()
}

/// IsValidDuration (Temporal) on ten values, after ToIntegerIfIntegral.
pub fn is_valid(values: &[f64; 10]) -> bool {
    Duration { f: *values }.is_valid()
}

/// ComputeFractionalDigits: seconds, milliseconds or microseconds (`exponent` 9, 6, 3) plus
/// every smaller unit, as an exact decimal string.
fn fractional_value(values: &[f64; 10], exponent: u32) -> String {
    // Valid durations keep every time unit far below 2^128 nanoseconds.
    let from = match exponent {
        9 => 6,
        6 => 7,
        _ => 8,
    };
    let mut ns: i128 = 0;
    for (i, &v) in values.iter().enumerate().skip(from) {
        let scale = 10i128.pow(3 * (9 - i as u32));
        ns += (v as i128) * scale;
    }
    let e = 10i128.pow(exponent);
    let neg = ns < 0;
    let abs = ns.unsigned_abs();
    let q = abs / e as u128;
    let r = abs % e as u128;
    let mut s = String::new();
    if neg {
        s.push('-');
    }
    s.push_str(&q.to_string());
    if r != 0 {
        let frac = format!("{:0width$}", r, width = exponent as usize);
        s.push('.');
        s.push_str(frac.trim_end_matches('0'));
    }
    s
}

/// One part of a formatted duration. Number parts carry their (singular) `unit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationPart {
    pub kind: &'static str,
    pub value: String,
    pub unit: Option<&'static str>,
}

/// PartitionDurationFormatPattern.
pub fn format_duration_parts(o: &DurationFormatOptions, values: &[f64; 10]) -> Vec<DurationPart> {
    let separator = time_separator(&o.tag, &o.numbering_system);
    let mut groups: Vec<Vec<DurationPart>> = Vec::new();
    let mut need_separator = false;
    let mut display_negative_sign = true;
    let negative = values.iter().any(|v| *v < 0.0);
    for i in 0..10 {
        let unit = &o.units[i];
        let style = unit.style.as_str();
        if style == "fractional" {
            // Folded into the unit before it.
            break;
        }
        let mut value = NumValue::from_f64(values[i]);
        let mut is_zero = values[i] == 0.0;
        let mut nf = NumberFormatOptions::default_for_locale(&o.tag);
        nf.numbering_system = o.numbering_system.clone();
        let mut done = false;
        if (6..=8).contains(&i) && o.units.get(i + 1).is_some_and(|n| n.style == "fractional") {
            let digits = fractional_value(values, 9 - 3 * (i as u32 - 6));
            is_zero = digits.trim_start_matches('-').trim_start_matches('0').trim_start_matches('.').is_empty();
            value = NumValue::parse(&digits);
            nf.max_frac_digits = o.fractional_digits.unwrap_or(9);
            nf.min_frac_digits = o.fractional_digits.unwrap_or(0);
            nf.rounding_mode = RoundingMode::Trunc;
            done = true;
        }
        // Zero numeric minutes still show between hours and displayed seconds.
        let mut display_required = false;
        if i == 5 && need_separator {
            display_required = o.units[6].always || values[6..].iter().any(|v| *v != 0.0);
        }
        if !is_zero || unit.always || display_required {
            if display_negative_sign {
                display_negative_sign = false;
                if is_zero && negative {
                    value = NumValue::from_f64(-0.0);
                }
            } else {
                nf.sign_display = SignDisplay::Never;
            }
            if style == "2-digit" {
                nf.min_int_digits = 2;
            }
            let numeric = matches!(style, "numeric" | "2-digit");
            if numeric {
                nf.use_grouping = UseGrouping::False;
            } else {
                nf.style = NumberStyle::Unit;
                nf.unit = Some(SINGULAR[i].to_string());
                nf.unit_display = style.to_string();
            }
            let parts: Vec<FormatPart> = number::format_value_parts(&nf, &value);
            let unit_name = Some(SINGULAR[i]);
            let mapped = parts.into_iter().map(|p| DurationPart { kind: p.kind, value: p.value, unit: unit_name });
            if need_separator {
                let last = groups.last_mut().expect("a numeric group precedes the separator");
                last.push(DurationPart { kind: "literal", value: separator.clone(), unit: None });
                last.extend(mapped);
            } else {
                groups.push(mapped.collect());
                if numeric {
                    need_separator = true;
                }
            }
        }
        if done {
            break;
        }
    }
    let list_style = if o.style == "digital" { "short" } else { o.style.as_str() };
    let strings: Vec<String> = groups.iter().map(|g| g.iter().map(|p| p.value.as_str()).collect()).collect();
    let mut groups = groups.into_iter();
    let mut out = Vec::new();
    for part in list::format_list_parts(&o.tag, ListType::Unit, list_style, &strings) {
        if part.kind == "element" {
            out.extend(groups.next().unwrap_or_default());
        } else {
            out.push(DurationPart { kind: part.kind, value: part.value, unit: None });
        }
    }
    out
}

/// The formatted string of [`format_duration_parts`].
pub fn format_duration(o: &DurationFormatOptions, values: &[f64; 10]) -> String {
    format_duration_parts(o, values).into_iter().map(|p| p.value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(tag: &str, style: &str, requested: &[(usize, &str)]) -> DurationFormatOptions {
        let mut req: [(Option<&str>, Option<&str>); 10] = [(None, None); 10];
        for (i, s) in requested {
            req[*i].0 = Some(s);
        }
        DurationFormatOptions::resolve(tag, "latn", style, &req, None).unwrap()
    }

    fn d(values: [f64; 10]) -> [f64; 10] {
        values
    }

    const SAMPLE: [f64; 10] = [1.0, 2.0, 3.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];

    #[test]
    fn resolves_unit_options_like_the_spec() {
        let o = opts("en", "digital", &[]);
        let styles: Vec<_> = o.units.iter().map(|u| (u.style.as_str(), u.always)).collect();
        assert_eq!(
            styles,
            vec![
                ("short", false),
                ("short", false),
                ("short", false),
                ("short", false),
                ("numeric", true),
                ("2-digit", true),
                ("2-digit", true),
                ("fractional", false),
                ("fractional", false),
                ("fractional", false),
            ]
        );
        let o = opts("en", "short", &[]);
        assert!(o.units.iter().all(|u| u.style == "short" && !u.always));
        let mut req: [(Option<&str>, Option<&str>); 10] = [(None, None); 10];
        req[4].0 = Some("numeric");
        req[5].0 = Some("long");
        assert!(DurationFormatOptions::resolve("en", "latn", "short", &req, None).is_err());
        let mut req: [(Option<&str>, Option<&str>); 10] = [(None, None); 10];
        req[7] = (Some("numeric"), Some("always"));
        assert!(DurationFormatOptions::resolve("en", "latn", "short", &req, None).is_err());
    }

    #[test]
    fn styles_in_english() {
        assert_eq!(
            format_duration(&opts("en", "long", &[]), &SAMPLE),
            "1 year, 2 months, 3 weeks, 3 days, 4 hours, 5 minutes, 6 seconds, 7 milliseconds, 8 microseconds, 9 nanoseconds"
        );
        assert_eq!(
            format_duration(&opts("en", "short", &[]), &SAMPLE),
            "1 yr, 2 mths, 3 wks, 3 days, 4 hr, 5 min, 6 sec, 7 ms, 8 μs, 9 ns"
        );
        assert_eq!(format_duration(&opts("en", "narrow", &[]), &SAMPLE), "1y 2m 3w 3d 4h 5m 6s 7ms 8μs 9ns");
        assert_eq!(format_duration(&opts("en", "digital", &[]), &SAMPLE), "1 yr, 2 mths, 3 wks, 3 days, 4:05:06.007008009");
    }

    #[test]
    fn short_and_digital_with_milliseconds() {
        let mut v = [0.0; 10];
        v[4] = 1.0;
        v[5] = 30.0;
        v[6] = 45.0;
        v[7] = 250.0;
        assert_eq!(format_duration(&opts("en-US", "short", &[]), &v), "1 hr, 30 min, 45 sec, 250 ms");
        assert_eq!(format_duration(&opts("en-US", "digital", &[]), &v), "1:30:45.25");
    }

    #[test]
    fn digital_details() {
        let digital = opts("en", "digital", &[]);
        let mut v = [0.0; 10];
        v[4] = 1234.0;
        v[5] = 1234567.0;
        v[6] = 12345678.0;
        assert_eq!(format_duration(&digital, &v), "1234:1234567:12345678");
        let mut v = [0.0; 10];
        v[4] = 1.0;
        v[6] = 2.0;
        assert_eq!(format_duration(&digital, &v), "1:00:02");
        assert_eq!(format_duration(&digital, &[0.0; 10]), "0:00:00");
        let mut fd = digital.clone();
        fd.fractional_digits = Some(2);
        let mut v = [0.0; 10];
        v[6] = 1.0;
        v[7] = 999.0;
        assert_eq!(format_duration(&fd, &v), "0:00:01.99");
    }

    #[test]
    fn negative_durations_sign_only_the_first_unit() {
        let neg = d([0.0, 0.0, 0.0, -1.0, -2.0, -3.0, -4.0, 0.0, 0.0, 0.0]);
        assert_eq!(format_duration(&opts("en", "long", &[]), &neg), "-1 day, 2 hours, 3 minutes, 4 seconds");
        assert_eq!(format_duration(&opts("en", "digital", &[]), &neg), "-1 day, 2:03:04");
        let lead_zero = d([0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(format_duration(&opts("en", "digital", &[]), &lead_zero), "-0:01:00");
    }

    #[test]
    fn exact_fractions() {
        let mut v = [0.0; 10];
        v[6] = 9007199254740991.0;
        v[9] = 1.0;
        assert_eq!(fractional_value(&v, 9), "9007199254740991.000000001");
        let mut v = [0.0; 10];
        v[7] = -500.0;
        assert_eq!(fractional_value(&v, 9), "-0.5");
    }

    #[test]
    fn other_locales() {
        let mut v = [0.0; 10];
        v[4] = 1.0;
        v[5] = 30.0;
        assert_eq!(format_duration(&opts("de", "long", &[]), &v), "1 Stunde, 30 Minuten");
        assert_eq!(time_separator("da", "latn"), ".");
        assert_eq!(time_separator("sr", "latn"), ":");
        assert_eq!(format_duration(&opts("da", "digital", &[]), &v), "1.30.00");
    }

    #[test]
    fn validity() {
        assert!(is_valid(&SAMPLE));
        let mut mixed = SAMPLE;
        mixed[0] = -1.0;
        assert!(!is_valid(&mixed));
        let mut big = [0.0; 10];
        big[0] = 4294967296.0;
        assert!(!is_valid(&big));
    }
}
