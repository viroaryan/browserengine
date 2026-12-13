//! Full ECMA-402 `Intl.NumberFormat` implementation (decimal, currency, percent, unit,
//! compact, scientific/engineering, Indian `3,2,2` grouping, script digits, and `formatToParts`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::cldr::{
    GroupingStyle, LocaleData, ParsedLocale, currency_digits, currency_symbol, resolve_locale,
    transliterate_digits,
};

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
    let mut parts = Vec::new();
    let loc = opts.locale;
    let nu = &opts.numbering_system;

    if raw.is_nan() {
        parts.push(FormatPart { kind: "nan", value: "NaN".into() });
        return parts;
    }

    let is_neg = raw.is_sign_negative();
    let is_zero = raw == 0.0;
    let show_minus = match opts.sign_display {
        SignDisplay::Never => false,
        SignDisplay::Negative => is_neg && !is_zero,
        SignDisplay::Auto | SignDisplay::Always | SignDisplay::ExceptZero => is_neg,
    };
    let show_plus = match opts.sign_display {
        SignDisplay::Always => !is_neg,
        SignDisplay::ExceptZero => !is_neg && !is_zero,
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

    if raw.is_infinite() {
        parts.push(FormatPart { kind: "infinity", value: "∞".into() });
    } else {
        let mut mag = raw.abs();
        if opts.style == NumberStyle::Percent {
            mag *= 100.0;
        }

        // Compact & Scientific notation scaling.
        let mut compact_suffix: Option<&'static str> = None;
        let mut exponent: Option<i32> = None;
        match opts.notation {
            Notation::CompactShort | Notation::CompactLong => {
                let is_long = opts.notation == Notation::CompactLong;
                for &(thresh, short_s, long_s) in loc.compact_scales {
                    if mag >= thresh {
                        mag /= thresh;
                        compact_suffix = Some(if is_long { long_s } else { short_s });
                        break;
                    }
                }
            }
            Notation::Scientific | Notation::Engineering => {
                if mag != 0.0 {
                    let mut exp = mag.log10().floor() as i32;
                    if opts.notation == Notation::Engineering {
                        exp = exp.div_euclid(3) * 3;
                    }
                    mag /= 10f64.powi(exp);
                    exponent = Some(exp);
                } else {
                    exponent = Some(0);
                }
            }
            Notation::Standard => {}
        }

        let (int_str, frac_str) = format_mantissa(
            mag,
            opts.min_int_digits,
            opts.min_frac_digits,
            opts.max_frac_digits,
            opts.min_sig_digits,
            opts.max_sig_digits,
        );

        let should_group = match opts.use_grouping {
            UseGrouping::False => false,
            UseGrouping::Always => int_str.len() > 3,
            UseGrouping::Auto => {
                !matches!(opts.notation, Notation::Scientific | Notation::Engineering)
                    && int_str.len() > 3
            }
            UseGrouping::Min2 => int_str.len() >= 5,
        };

        if should_group {
            emit_grouped_integer(&int_str, loc.grouping, loc.group_sep, nu, &mut parts);
        } else {
            parts.push(FormatPart { kind: "integer", value: transliterate_digits(&int_str, nu) });
        }

        if !frac_str.is_empty() {
            parts.push(FormatPart { kind: "decimal", value: loc.decimal_sep.into() });
            parts.push(FormatPart { kind: "fraction", value: transliterate_digits(&frac_str, nu) });
        }

        if let Some(exp) = exponent {
            parts.push(FormatPart { kind: "exponentSeparator", value: "E".into() });
            if exp < 0 {
                parts.push(FormatPart { kind: "exponentMinusSign", value: loc.minus_sign.into() });
            }
            parts.push(FormatPart {
                kind: "exponentInteger",
                value: transliterate_digits(&exp.abs().to_string(), nu),
            });
        }

        if let Some(suf) = compact_suffix {
            parts.push(FormatPart { kind: "compact", value: suf.into() });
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
        let label = format_unit_label(u, &opts.unit_display, raw.abs() == 1.0);
        if !label.is_empty() {
            if !label.starts_with('°') && opts.unit_display != "narrow" {
                parts.push(FormatPart { kind: "literal", value: " ".into() });
            }
            parts.push(FormatPart { kind: "unit", value: label });
        }
    }

    parts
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

fn format_mantissa(
    mag: f64,
    min_int: u32,
    min_frac: u32,
    max_frac: u32,
    min_sig: Option<u32>,
    max_sig: Option<u32>,
) -> (String, String) {
    let (mut int_part, mut frac_part) = if let Some(max_s) = max_sig {
        let sig = max_s.clamp(1, 21) as usize;
        if mag == 0.0 {
            let z = min_sig.unwrap_or(1).saturating_sub(1) as usize;
            ("0".to_string(), "0".repeat(z))
        } else {
            let exp = mag.log10().floor() as i32;
            let frac_digits = (sig as i32 - 1 - exp).max(0) as usize;
            let s = format!("{mag:.frac_digits$}");
            split_decimal(&s)
        }
    } else {
        let prec = max_frac.min(20) as usize;
        let s = format!("{mag:.prec$}");
        split_decimal(&s)
    };

    // Trim trailing zeros down to `min_frac` (or `min_sig`).
    let min_f = if let Some(ms) = min_sig {
        let int_sig = if int_part == "0" { 0 } else { int_part.len() };
        (ms as usize).saturating_sub(int_sig)
    } else {
        min_frac as usize
    };
    while frac_part.len() > min_f && frac_part.ends_with('0') {
        frac_part.pop();
    }
    while int_part.len() < min_int as usize {
        int_part.insert(0, '0');
    }
    (int_part, frac_part)
}

fn split_decimal(s: &str) -> (String, String) {
    match s.split_once('.') {
        Some((a, b)) => (a.to_string(), b.to_string()),
        None => (s.to_string(), String::new()),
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
