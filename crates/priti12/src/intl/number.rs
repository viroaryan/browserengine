//! Full ECMA-402 `Intl.NumberFormat` implementation (decimal, currency, percent, unit,
//! compact, scientific/engineering, Indian `3,2,2` grouping, script digits, and `formatToParts`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::cldr::{
    GroupingStyle, LocaleData, ParsedLocale, currency_digits, currency_symbol, resolve_locale,
    transliterate_digits,
};
use super::decimal::{Decimal, DigitOptions, NumValue, RoundingMode, RoundingType, format_digits};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumberStyle {
    Decimal,
    Currency,
    Percent,
    Unit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CurrencyDisplay {
    Symbol,
    NarrowSymbol,
    Code,
    Name,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notation {
    Standard,
    Scientific,
    Engineering,
    CompactShort,
    CompactLong,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SignDisplay {
    Auto,
    Never,
    Always,
    ExceptZero,
    Negative,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UseGrouping {
    Always,
    Auto,
    Min2,
    False,
}

#[derive(Clone, Debug)]
pub struct NumberFormatOptions {
    pub locale: &'static LocaleData,
    pub resolved_tag: String,
    pub numbering_system: String,
    pub style: NumberStyle,
    pub currency: Option<String>,
    pub currency_display: CurrencyDisplay,
    pub unit: Option<String>,
    pub unit_display: String,
    pub notation: Notation,
    pub sign_display: SignDisplay,
    pub use_grouping: UseGrouping,
    pub min_int_digits: u32,
    pub min_frac_digits: u32,
    pub max_frac_digits: u32,
    pub min_sig_digits: Option<u32>,
    pub max_sig_digits: Option<u32>,
    /// `[[RoundingType]]`; `None` picks significant digits when they are set.
    pub rounding_type: Option<RoundingType>,
    pub rounding_mode: RoundingMode,
    pub rounding_increment: u32,
    /// `trailingZeroDisplay: "stripIfInteger"`.
    pub strip_if_integer: bool,
}

/// One typed token emitted by `Intl.NumberFormat.prototype.formatToParts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatPart {
    pub kind: &'static str,
    pub value: String,
}

impl NumberFormatOptions {
    pub fn default_for_locale(tag: &str) -> Self {
        let locale = resolve_locale(tag);
        let nu = ParsedLocale::parse(tag)
            .ok()
            .and_then(|p| p.numbering_system)
            .unwrap_or_else(|| locale.default_numbering.to_string());
        Self {
            locale,
            resolved_tag: locale.tag.to_string(),
            numbering_system: nu,
            style: NumberStyle::Decimal,
            currency: None,
            currency_display: CurrencyDisplay::Symbol,
            unit: None,
            unit_display: "short".into(),
            notation: Notation::Standard,
            sign_display: SignDisplay::Auto,
            use_grouping: UseGrouping::Auto,
            min_int_digits: 1,
            min_frac_digits: 0,
            max_frac_digits: 3,
            min_sig_digits: None,
            max_sig_digits: None,
            rounding_type: None,
            rounding_mode: RoundingMode::HalfExpand,
            rounding_increment: 1,
            strip_if_integer: false,
        }
    }

    /// The digit options for the exact decimal rounder.
    pub fn digit_options(&self) -> DigitOptions {
        let rounding_type = self.rounding_type.unwrap_or(if self.max_sig_digits.is_some() || self.min_sig_digits.is_some() {
            RoundingType::SignificantDigits
        } else {
            RoundingType::FractionDigits
        });
        DigitOptions {
            min_int: self.min_int_digits.max(1),
            min_frac: self.min_frac_digits,
            max_frac: self.max_frac_digits.max(self.min_frac_digits),
            min_sig: self.min_sig_digits.unwrap_or(1).max(1),
            max_sig: self.max_sig_digits.unwrap_or(21).max(self.min_sig_digits.unwrap_or(1)),
            rounding_type,
            mode: self.rounding_mode,
            increment: self.rounding_increment.max(1),
            strip_if_integer: self.strip_if_integer,
        }
    }

    pub fn apply_style_defaults(&mut self, has_min_frac: bool, has_max_frac: bool) {
        match self.style {
            NumberStyle::Currency => {
                let c = self.currency.as_deref().unwrap_or(self.locale.default_currency);
                let d = currency_digits(c);
                if !has_min_frac {
                    self.min_frac_digits = d;
                }
                if !has_max_frac {
                    self.max_frac_digits = d.max(self.min_frac_digits);
                }
            }
            NumberStyle::Percent => {
                if !has_min_frac {
                    self.min_frac_digits = 0;
                }
                if !has_max_frac {
                    self.max_frac_digits = self.min_frac_digits;
                }
            }
            NumberStyle::Decimal | NumberStyle::Unit => {
                if matches!(self.notation, Notation::CompactShort | Notation::CompactLong)
                    && !has_min_frac
                    && !has_max_frac
                {
                    self.min_frac_digits = 0;
                    self.max_frac_digits = 1;
                }
            }
        }
        if self.max_frac_digits < self.min_frac_digits {
            self.max_frac_digits = self.min_frac_digits;
        }
    }
}

/// Formats `value` into typed ECMA-402 [`FormatPart`] tokens.
pub fn format_number_parts(opts: &NumberFormatOptions, raw: f64) -> Vec<FormatPart> {
    format_value_parts(opts, &NumValue::from_f64(raw))
}

impl NumValue {
    pub fn from_f64(x: f64) -> Self {
        if x.is_nan() {
            NumValue::NaN
        } else if x.is_infinite() {
            NumValue::Infinite { negative: x < 0.0 }
        } else {
            NumValue::Finite { negative: x.is_sign_negative(), mag: Decimal::from_f64(x) }
        }
    }

    /// A numeric string (StringNumericLiteral) or BigInt digits, kept exact. Strings that are
    /// not plain decimals (hex, binary, octal) go through their Number value.
    pub fn parse(s: &str) -> Self {
        let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        if t.is_empty() {
            return NumValue::Finite { negative: false, mag: Decimal::zero() };
        }
        let (negative, body) = match t.as_bytes()[0] {
            b'-' => (true, &t[1..]),
            b'+' => (false, &t[1..]),
            _ => (false, t),
        };
        if body == "Infinity" {
            return NumValue::Infinite { negative };
        }
        if let Some(mag) = Decimal::parse_unsigned(body) {
            return NumValue::Finite { negative, mag };
        }
        let radix = match body.get(..2) {
            Some("0x" | "0X") if t.len() == body.len() => 16,
            Some("0o" | "0O") if t.len() == body.len() => 8,
            Some("0b" | "0B") if t.len() == body.len() => 2,
            _ => return NumValue::NaN,
        };
        let mut v = 0f64;
        for ch in body[2..].chars() {
            match ch.to_digit(radix) {
                Some(d) => v = v * radix as f64 + d as f64,
                None => return NumValue::NaN,
            }
        }
        if body.len() == 2 { NumValue::NaN } else { NumValue::from_f64(v) }
    }
}

/// The digits of a finite value after notation scaling and rounding.
struct NumberDigits {
    rounded: Decimal,
    int_str: String,
    frac_str: String,
    exponent: Option<i32>,
    compact_suffix: Option<&'static str>,
}

fn scale_and_round(opts: &NumberFormatOptions, x: &Decimal, negative: bool) -> NumberDigits {
    let digits = opts.digit_options();
    match opts.notation {
        Notation::Standard => {
            let (rounded, int_str, frac_str) = format_digits(x, &digits, negative);
            NumberDigits { rounded, int_str, frac_str, exponent: None, compact_suffix: None }
        }
        Notation::Scientific | Notation::Engineering => {
            let step = if opts.notation == Notation::Engineering { 3 } else { 1 };
            let mut e = x.magnitude().map(|m| m.div_euclid(step) * step).unwrap_or(0);
            loop {
                let (rounded, int_str, frac_str) = format_digits(&x.shift(-e), &digits, negative);
                if rounded.magnitude().is_some_and(|m| m >= step) {
                    e += step;
                    continue;
                }
                return NumberDigits { rounded, int_str, frac_str, exponent: Some(e), compact_suffix: None };
            }
        }
        Notation::CompactShort | Notation::CompactLong => {
            let is_long = opts.notation == Notation::CompactLong;
            let scales = opts.locale.compact_scales;
            // Scales are listed largest first; pick the largest not above |x|, and step up
            // when rounding carries the value to the next scale (999 950 -> "1M").
            let pick = |v: &Decimal| scales.iter().position(|(t, _, _)| v.cmp_mag(&Decimal::from_f64(*t)).is_ge());
            let mut idx = pick(x);
            loop {
                let (k, suffix) = match idx {
                    Some(i) => (scales[i].0.log10().round() as i32, Some(if is_long { scales[i].2 } else { scales[i].1 })),
                    None => (0, None),
                };
                let (rounded, int_str, frac_str) = format_digits(&x.shift(-k), &digits, negative);
                let back = rounded.shift(k);
                let bigger = pick(&back);
                if bigger.is_some() && bigger != idx && bigger.unwrap_or(usize::MAX) < idx.unwrap_or(usize::MAX) {
                    idx = bigger;
                    continue;
                }
                return NumberDigits { rounded, int_str, frac_str, exponent: None, compact_suffix: suffix };
            }
        }
    }
}

/// Formats a NaN, infinite or exact decimal value into typed parts.
pub fn format_value_parts(opts: &NumberFormatOptions, value: &NumValue) -> Vec<FormatPart> {
    let mut parts = Vec::new();
    let loc = opts.locale;
    let nu = &opts.numbering_system;

    let (negative, digits) = match value {
        NumValue::NaN => {
            parts.push(FormatPart { kind: "nan", value: "NaN".into() });
            return parts;
        }
        NumValue::Infinite { negative } => (*negative, None),
        NumValue::Finite { negative, mag } => {
            let x = if opts.style == NumberStyle::Percent { mag.shift(2) } else { mag.clone() };
            (*negative, Some(scale_and_round(opts, &x, *negative)))
        }
    };
    let is_zero = digits.as_ref().is_some_and(|d| d.rounded.is_zero());
    let show_minus = match opts.sign_display {
        SignDisplay::Never => false,
        SignDisplay::Negative | SignDisplay::ExceptZero => negative && !is_zero,
        SignDisplay::Auto | SignDisplay::Always => negative,
    };
    let show_plus = match opts.sign_display {
        SignDisplay::Always => !negative,
        SignDisplay::ExceptZero => !negative && !is_zero,
        _ => false,
    };

    if show_minus {
        parts.push(FormatPart { kind: "minusSign", value: loc.minus_sign.into() });
    } else if show_plus {
        parts.push(FormatPart { kind: "plusSign", value: "+".into() });
    }

    // Prefix currency if locale puts currency before digits.
    let curr_label = if opts.style == NumberStyle::Currency {
        let code = opts.currency.as_deref().unwrap_or(loc.default_currency);
        let is_local_currency = code.eq_ignore_ascii_case(loc.default_currency);
        let sym = match opts.currency_display {
            CurrencyDisplay::Symbol => {
                let s = currency_symbol(code, is_local_currency);
                if s.is_empty() { code.to_string() } else { s.to_string() }
            }
            CurrencyDisplay::NarrowSymbol => {
                let s = currency_symbol(code, true);
                if s.is_empty() { code.to_string() } else { s.to_string() }
            }
            CurrencyDisplay::Code | CurrencyDisplay::Name => code.to_ascii_uppercase(),
        };
        Some(sym)
    } else {
        None
    };

    if let Some(ref sym) = curr_label
        && loc.currency_prefix
    {
        parts.push(FormatPart { kind: "currency", value: sym.clone() });
        if loc.currency_space {
            parts.push(FormatPart { kind: "literal", value: "\u{00A0}".into() });
        }
    }

    let mut is_one = false;
    match &digits {
        None => parts.push(FormatPart { kind: "infinity", value: "∞".into() }),
        Some(d) => {
            is_one = d.rounded == Decimal { digits: vec![1], point: 1 } && d.frac_str.is_empty();
            let int_str = &d.int_str;
            let should_group = match opts.use_grouping {
                UseGrouping::False => false,
                UseGrouping::Always => int_str.len() > 3,
                UseGrouping::Auto => {
                    !matches!(opts.notation, Notation::Scientific | Notation::Engineering) && int_str.len() > 3
                }
                UseGrouping::Min2 => int_str.len() >= 5,
            };
            if should_group {
                emit_grouped_integer(int_str, loc.grouping, loc.group_sep, nu, &mut parts);
            } else {
                parts.push(FormatPart { kind: "integer", value: transliterate_digits(int_str, nu) });
            }
            if !d.frac_str.is_empty() {
                parts.push(FormatPart { kind: "decimal", value: loc.decimal_sep.into() });
                parts.push(FormatPart { kind: "fraction", value: transliterate_digits(&d.frac_str, nu) });
            }
            if let Some(exp) = d.exponent {
                parts.push(FormatPart { kind: "exponentSeparator", value: "E".into() });
                if exp < 0 {
                    parts.push(FormatPart { kind: "exponentMinusSign", value: loc.minus_sign.into() });
                }
                parts.push(FormatPart { kind: "exponentInteger", value: transliterate_digits(&exp.abs().to_string(), nu) });
            }
            if let Some(suf) = d.compact_suffix {
                parts.push(FormatPart { kind: "compact", value: suf.into() });
            }
        }
    }

    if let Some(ref sym) = curr_label
        && !loc.currency_prefix
    {
        if loc.currency_space {
            parts.push(FormatPart { kind: "literal", value: "\u{00A0}".into() });
        }
        parts.push(FormatPart { kind: "currency", value: sym.clone() });
    }

    if opts.style == NumberStyle::Percent {
        parts.push(FormatPart { kind: "percentSign", value: loc.percent_sign.into() });
    }

    if opts.style == NumberStyle::Unit
        && let Some(ref u) = opts.unit
    {
        let label = format_unit_label(u, &opts.unit_display, is_one);
        if !label.is_empty() {
            if !label.starts_with('°') && opts.unit_display != "narrow" {
                parts.push(FormatPart { kind: "literal", value: " ".into() });
            }
            parts.push(FormatPart { kind: "unit", value: label });
        }
    }

    parts
}

pub fn format_value(opts: &NumberFormatOptions, value: &NumValue) -> String {
    format_value_parts(opts, value).into_iter().map(|p| p.value).collect()
}

pub fn format_number(opts: &NumberFormatOptions, raw: f64) -> String {
    let parts = format_number_parts(opts, raw);
    let mut out = String::new();
    for p in parts {
        out.push_str(&p.value);
    }
    out
}

/// Inserts Western (`3,3,3`) or Indian (`3,2,2` lakh/crore) group separators.
fn emit_grouped_integer(
    digits: &str,
    style: GroupingStyle,
    sep: &str,
    nu: &str,
    out: &mut Vec<FormatPart>,
) {
    let len = digits.len();
    if len <= 3 {
        out.push(FormatPart { kind: "integer", value: transliterate_digits(digits, nu) });
        return;
    }

    // Collect chunk boundaries from right to left.
    let mut chunks: Vec<&str> = Vec::new();
    match style {
        GroupingStyle::Indian => {
            let mut end = len;
            // Rightmost 3 digits (hundreds)
            chunks.push(&digits[end - 3..end]);
            end -= 3;
            // Then pairs of 2 digits (thousands, lakhs, crores, ...)
            while end > 2 {
                chunks.push(&digits[end - 2..end]);
                end -= 2;
            }
            if end > 0 {
                chunks.push(&digits[..end]);
            }
        }
        GroupingStyle::Western | GroupingStyle::EastAsian => {
            let mut end = len;
            while end > 3 {
                chunks.push(&digits[end - 3..end]);
                end -= 3;
            }
            if end > 0 {
                chunks.push(&digits[..end]);
            }
        }
    }
    chunks.reverse();

    for (i, ch) in chunks.iter().enumerate() {
        if i > 0 {
            out.push(FormatPart { kind: "group", value: sep.into() });
        }
        out.push(FormatPart { kind: "integer", value: transliterate_digits(ch, nu) });
    }
}

fn format_unit_label(unit: &str, display: &str, singular: bool) -> String {
    let long = display == "long";
    let res = match unit {
        "kilometer" => if long { if singular { "kilometer" } else { "kilometers" } } else { "km" },
        "meter" => if long { if singular { "meter" } else { "meters" } } else { "m" },
        "centimeter" => if long { if singular { "centimeter" } else { "centimeters" } } else { "cm" },
        "millimeter" => if long { if singular { "millimeter" } else { "millimeters" } } else { "mm" },
        "mile" => if long { if singular { "mile" } else { "miles" } } else { "mi" },
        "kilogram" => if long { if singular { "kilogram" } else { "kilograms" } } else { "kg" },
        "gram" => if long { if singular { "gram" } else { "grams" } } else { "g" },
        "liter" => if long { if singular { "liter" } else { "liters" } } else { "L" },
        "celsius" => if long { "degrees Celsius" } else { "°C" },
        "fahrenheit" => if long { "degrees Fahrenheit" } else { "°F" },
        "percent" => "%",
        "byte" => if long { if singular { "byte" } else { "bytes" } } else { "B" },
        "kilobyte" => if long { if singular { "kilobyte" } else { "kilobytes" } } else { "kB" },
        "megabyte" => if long { if singular { "megabyte" } else { "megabytes" } } else { "MB" },
        "gigabyte" => if long { if singular { "gigabyte" } else { "gigabytes" } } else { "GB" },
        "terabyte" => if long { if singular { "terabyte" } else { "terabytes" } } else { "TB" },
        "second" => if long { if singular { "second" } else { "seconds" } } else { "sec" },
        "minute" => if long { if singular { "minute" } else { "minutes" } } else { "min" },
        "hour" => if long { if singular { "hour" } else { "hours" } } else { "hr" },
        "day" => if long { if singular { "day" } else { "days" } } else { "day" },
        other => other,
    };
    res.to_string()
}
