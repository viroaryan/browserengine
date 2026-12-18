//! Full ECMA-402 `Intl.NumberFormat` implementation (decimal, currency, percent, unit,
//! compact, scientific/engineering, Indian `3,2,2` grouping, script digits, and `formatToParts`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::cldr::{LocaleData, ParsedLocale, currency_digits, currency_symbol, resolve_locale, transliterate_digits};
use super::number_data::{self, AffixToken, Forms, NumberLocale, Pattern, Symbols};
use super::plural::{self, Operands};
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
    /// CLDR number data (symbols, patterns, names) for the locale.
    pub data: &'static NumberLocale,
    /// The locale the plural rules come from.
    pub data_tag: String,
    pub resolved_tag: String,
    pub numbering_system: String,
    pub style: NumberStyle,
    pub currency: Option<String>,
    pub currency_display: CurrencyDisplay,
    /// `currencySign: "accounting"`.
    pub accounting: bool,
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
            .unwrap_or_else(|| super::locale_id::default_numbering_system(tag).to_string());
        Self {
            locale,
            data: number_data::for_locale(tag),
            data_tag: tag.to_string(),
            resolved_tag: locale.tag.to_string(),
            numbering_system: nu,
            style: NumberStyle::Decimal,
            currency: None,
            currency_display: CurrencyDisplay::Symbol,
            accounting: false,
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
    /// The compact power of ten the digits were divided by, and the patterns for it.
    compact: Option<(i32, Forms)>,
}

/// Which compact table a format uses: short or long decimal, or short currency.
fn compact_kind(opts: &NumberFormatOptions) -> &'static str {
    match opts.notation {
        Notation::CompactLong => "dl",
        _ if opts.style == NumberStyle::Currency && opts.currency_display != CurrencyDisplay::Name => "cs",
        _ => "ds",
    }
}

fn scale_and_round(opts: &NumberFormatOptions, x: &Decimal, negative: bool) -> NumberDigits {
    let digits = opts.digit_options();
    match opts.notation {
        Notation::Standard => {
            let (rounded, int_str, frac_str) = format_digits(x, &digits, negative);
            NumberDigits { rounded, int_str, frac_str, exponent: None, compact: None }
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
                return NumberDigits { rounded, int_str, frac_str, exponent: Some(e), compact: None };
            }
        }
        Notation::CompactShort | Notation::CompactLong => {
            let table = opts.data.compact(&opts.numbering_system, compact_kind(opts));
            // The largest magnitude the locale has a pattern for that is not above |x|.
            let pick = |mag: Option<i32>| mag.and_then(|m| table.iter().rposition(|(e, _)| (*e as i32) <= m));
            let mut idx = pick(x.magnitude());
            loop {
                let entry = idx.and_then(|i| {
                    let (e, forms) = table[i];
                    let cp = number_data::parse_compact(forms.get("other")?)?;
                    Some((e as i32 - (cp.zeros as i32 - 1), forms))
                });
                let k = entry.map_or(0, |(k, _)| k);
                let (rounded, int_str, frac_str) = format_digits(&x.shift(-k), &digits, negative);
                // Rounding can carry into the next pattern (999 950 -> "1M", not "1000K").
                let next = pick(rounded.shift(k).magnitude());
                if next.is_some() && next.map(|n| n as i64) > idx.map(|i| i as i64) {
                    idx = next;
                    continue;
                }
                return NumberDigits { rounded, int_str, frac_str, exponent: None, compact: entry };
            }
        }
    }
}

/// A formatted number split the way ICU layers it, so that `formatRange` can collapse the
/// pieces both ends share: the unit or currency-name pattern (outer), the number pattern's
/// affixes with the sign, currency symbol, percent sign or compact suffix (middle), and the
/// digits themselves.
struct Rendered {
    outer_pre: Vec<FormatPart>,
    middle_pre: Vec<FormatPart>,
    number: Vec<FormatPart>,
    middle_suf: Vec<FormatPart>,
    outer_suf: Vec<FormatPart>,
    /// What the outer pattern is for, ignoring plural forms (`u:meter`, `c:USD`).
    outer_key: Option<String>,
    /// The plural category the outer pattern was chosen for.
    category: &'static str,
    /// Code points in the exponent (scientific and engineering notation).
    inner_len: usize,
}

impl Rendered {
    fn into_parts(self) -> Vec<FormatPart> {
        let mut out = self.outer_pre;
        out.extend(self.middle_pre);
        out.extend(self.number);
        out.extend(self.middle_suf);
        out.extend(self.outer_suf);
        out
    }
}

fn part(kind: &'static str, value: &str) -> FormatPart {
    FormatPart { kind, value: value.to_string() }
}

fn char_len(parts: &[FormatPart]) -> usize {
    parts.iter().map(|p| p.value.chars().count()).sum()
}

fn text_of(parts: &[FormatPart]) -> String {
    parts.iter().map(|p| p.value.as_str()).collect()
}

/// Splits pattern text into leading and trailing whitespace (`literal`) and its core (`kind`).
fn push_trimmed(out: &mut Vec<FormatPart>, text: &str, kind: &'static str) {
    if text.is_empty() {
        return;
    }
    let core = text.trim_matches(char::is_whitespace);
    if core.is_empty() {
        out.push(part("literal", text));
        return;
    }
    let lead = &text[..text.len() - text.trim_start_matches(char::is_whitespace).len()];
    let trail = &text[text.trim_end_matches(char::is_whitespace).len()..];
    if !lead.is_empty() {
        out.push(part("literal", lead));
    }
    out.push(part(kind, core));
    if !trail.is_empty() {
        out.push(part("literal", trail));
    }
}

/// Integer digits with the pattern's grouping (`#,##,##0` is 3 then 2) when the value has
/// at least `primary + min_grouping` digits.
fn push_integer(out: &mut Vec<FormatPart>, digits: &str, grouping: Option<(usize, usize, usize)>, sep: &str, nu: &str) {
    let len = digits.len();
    let Some((primary, secondary, _)) = grouping.filter(|(p, _, m)| *p > 0 && len >= p + m) else {
        out.push(part("integer", &transliterate_digits(digits, nu)));
        return;
    };
    let secondary = if secondary == 0 { primary } else { secondary };
    let mut chunks = Vec::new();
    let mut end = len;
    chunks.push(&digits[end - primary..end]);
    end -= primary;
    while end > secondary {
        chunks.push(&digits[end - secondary..end]);
        end -= secondary;
    }
    if end > 0 {
        chunks.push(&digits[..end]);
    }
    for (i, chunk) in chunks.iter().rev().enumerate() {
        if i > 0 {
            out.push(part("group", sep));
        }
        out.push(part("integer", &transliterate_digits(chunk, nu)));
    }
}

/// The label of the currency for `currencyDisplay` symbol, narrowSymbol or code.
fn currency_label(opts: &NumberFormatOptions) -> String {
    let code = opts.currency.as_deref().unwrap_or(opts.locale.default_currency).to_ascii_uppercase();
    let symbols = opts.data.currency_symbols(&code);
    match (opts.currency_display, symbols) {
        (CurrencyDisplay::Symbol, Some((s, _))) => s.to_string(),
        (CurrencyDisplay::NarrowSymbol, Some((_, n))) => n.to_string(),
        (CurrencyDisplay::NarrowSymbol, None) => {
            let s = currency_symbol(&code, true);
            if s.is_empty() || s.chars().all(|c| c.is_ascii_alphabetic()) { code } else { s.to_string() }
        }
        _ => code,
    }
}

/// Applies the sign to a pattern's affixes the way ICU does: an explicit negative subpattern
/// is used as written; "+" replaces its minus sign, or is put in front when it has none
/// (accounting parentheses); a pattern without one gets the sign in front.
fn signed_affixes(pattern: &Pattern, sign: i8) -> (Vec<AffixToken>, Vec<AffixToken>) {
    let (pp, ps) = (pattern.pos_prefix.clone(), pattern.pos_suffix.clone());
    let front = |tok: AffixToken| {
        let mut v = vec![tok];
        v.extend(pp.iter().cloned());
        (v, ps.clone())
    };
    match (sign, &pattern.negative) {
        (0, _) => (pp, ps),
        (s, Some((np, ns))) if s < 0 => (np.clone(), ns.clone()),
        (s, None) if s < 0 => front(AffixToken::Minus),
        (_, Some((np, ns))) if np.contains(&AffixToken::Minus) || ns.contains(&AffixToken::Minus) => {
            let swap = |v: &Vec<AffixToken>| {
                v.iter().map(|t| if *t == AffixToken::Minus { AffixToken::Plus } else { t.clone() }).collect::<Vec<_>>()
            };
            (swap(np), swap(ns))
        }
        _ => front(AffixToken::Plus),
    }
}

fn tokens_to_parts(tokens: &[AffixToken], sym: &Symbols, currency: &str, literal_kind: &'static str, out: &mut Vec<FormatPart>) {
    for t in tokens {
        match t {
            AffixToken::Literal(s) if literal_kind == "literal" => out.push(part("literal", s)),
            AffixToken::Literal(s) => push_trimmed(out, s, literal_kind),
            AffixToken::Currency if !currency.is_empty() => out.push(part("currency", currency)),
            AffixToken::Currency => {}
            AffixToken::Minus => out.push(part("minusSign", sym.minus)),
            AffixToken::Plus => out.push(part("plusSign", sym.plus)),
            AffixToken::Percent => out.push(part("percentSign", sym.percent)),
            AffixToken::PerMille => out.push(part("percentSign", sym.per_mille)),
        }
    }
}

/// Whether a currency symbol's character next to the digits calls for the currency space
/// (CLDR currencySpacing: `[[:^S:]&[:^Z:]]` beside a digit).
fn needs_currency_space(edge: Option<char>) -> bool {
    edge.is_some_and(|c| !number_data::is_symbol_char(c) && !c.is_whitespace())
}

/// The outer pattern (unit or currency name) for `category`, with `{0}` for the number.
fn outer_pattern(opts: &NumberFormatOptions, category: &str) -> Option<(String, String)> {
    let data = opts.data;
    match opts.style {
        NumberStyle::Currency if opts.currency_display == CurrencyDisplay::Name => {
            let code = opts.currency.as_deref().unwrap_or(opts.locale.default_currency).to_ascii_uppercase();
            let name = data.currency_names(&code).and_then(|f| f.get(category)).unwrap_or(&code).to_string();
            let pat = data.currency_unit_pattern(&opts.numbering_system).get(category).unwrap_or("{0} {1}");
            Some((pat.replace("{1}", &format!("\u{1}{name}\u{2}")), format!("c:{code}")))
        }
        NumberStyle::Unit => {
            let unit = opts.unit.as_deref()?;
            let width = match opts.unit_display.as_str() {
                "long" => "long",
                "narrow" => "narrow",
                _ => "short",
            };
            Some((unit_pattern(data, width, unit, category), format!("u:{unit}")))
        }
        _ => None,
    }
}

/// A unit's pattern, including `X-per-Y` compounds: CLDR's own compound when it has one,
/// else Y's "per" pattern around X, else the locale's `{0}/{1}` with Y's singular name.
fn unit_pattern(data: &NumberLocale, width: &str, unit: &str, category: &str) -> String {
    let simple = |u: &str| data.unit(width, u).and_then(|f| f.get(category)).map(str::to_string);
    if let Some(p) = simple(unit) {
        return p;
    }
    if let Some((x, y)) = unit.split_once("-per-") {
        let xp = simple(x).unwrap_or_else(|| format!("{{0}} {x}"));
        if let Some(per) = data.unit(width, y).and_then(|f| f.get("per")) {
            return per.replace("{0}", &xp);
        }
        let y_name = data
            .unit(width, y)
            .and_then(|f| f.get("one"))
            .map(|p| p.replace("{0}", "").trim().to_string())
            .unwrap_or_else(|| y.to_string());
        return data.per_pattern(width).replace("{0}", &xp).replace("{1}", &y_name);
    }
    format!("{{0}} {unit}")
}

/// Splits an outer pattern into the parts before and after `{0}`. Text between `\u{1}` and
/// `\u{2}` is a currency name; other text is unit text (trimmed of spaces) or literal.
fn outer_parts(pattern: &str, unit: bool) -> (Vec<FormatPart>, Vec<FormatPart>) {
    let (before, after) = pattern.split_once("{0}").unwrap_or((pattern, ""));
    let conv = |text: &str| {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(i) = rest.find('\u{1}') {
            let lit = &rest[..i];
            if !lit.is_empty() {
                out.push(part("literal", lit));
            }
            let body = &rest[i + 1..];
            let end = body.find('\u{2}').unwrap_or(body.len());
            out.push(part("currency", &body[..end]));
            rest = body.get(end + 1..).unwrap_or("");
        }
        if unit {
            push_trimmed(&mut out, rest, "unit");
        } else if !rest.is_empty() {
            out.push(part("literal", rest));
        }
        out
    };
    (conv(before), conv(after))
}

fn render(opts: &NumberFormatOptions, value: &NumValue, approximately: bool) -> Rendered {
    let nu = opts.numbering_system.as_str();
    let data = opts.data;
    let sym = data.symbols(nu);

    let (negative, digits) = match value {
        NumValue::NaN => (false, None),
        NumValue::Infinite { negative } => (*negative, None),
        NumValue::Finite { negative, mag } => {
            let x = if opts.style == NumberStyle::Percent { mag.shift(2) } else { mag.clone() };
            (*negative, Some(scale_and_round(opts, &x, *negative)))
        }
    };
    let is_nan = matches!(value, NumValue::NaN);
    let is_zero = digits.as_ref().is_some_and(|d| d.rounded.is_zero());
    let sign: i8 = match opts.sign_display {
        SignDisplay::Never => 0,
        SignDisplay::Auto => -i8::from(negative),
        SignDisplay::Always => if negative { -1 } else { 1 },
        SignDisplay::ExceptZero if is_nan || is_zero => 0,
        SignDisplay::ExceptZero => if negative { -1 } else { 1 },
        SignDisplay::Negative => -i8::from(negative && !is_zero),
    };

    // Plural categories: of the shown digits for compact patterns, and of the whole value
    // for unit and currency names.
    let tag = opts.data_tag.as_str();
    let (compact_cat, category) = match &digits {
        Some(d) => {
            let shown = Operands::from_parts(&d.int_str, &d.frac_str, 0);
            let k = d.compact.map_or(0, |(k, _)| k.max(0) as u32);
            let whole = if k > 0 { Operands::from_parts(&d.int_str, &d.frac_str, k) } else { shown.clone() };
            (plural::select(tag, false, &shown), plural::select(tag, false, &whole))
        }
        None => ("other", "other"),
    };

    // The number pattern (middle modifier).
    let compact = digits.as_ref().and_then(|d| d.compact).and_then(|(_, f)| number_data::parse_compact(f.get(compact_cat)?));
    let currency = if opts.style == NumberStyle::Currency && opts.currency_display != CurrencyDisplay::Name {
        currency_label(opts)
    } else {
        String::new()
    };
    let style_kind = match opts.style {
        NumberStyle::Percent => "percent",
        NumberStyle::Currency if opts.currency_display != CurrencyDisplay::Name => {
            let base = if opts.accounting { "accounting" } else { "currency" };
            let std = number_data::pattern_cached(data.pattern(nu, base));
            // An alphabetic symbol next to the digits uses the locale's alpha pattern.
            let edge = if std.pos_prefix.contains(&AffixToken::Currency) { currency.chars().last() } else { currency.chars().next() };
            if edge.is_some_and(char::is_alphabetic) {
                if opts.accounting { "accountingAlpha" } else { "currencyAlpha" }
            } else {
                base
            }
        }
        _ => "decimal",
    };
    let pattern = number_data::pattern_cached(data.pattern(nu, style_kind));
    let (pre_tokens, suf_tokens, literal_kind) = match &compact {
        Some(cp) => {
            let p = Pattern {
                pos_prefix: cp.prefix.clone(),
                pos_suffix: cp.suffix.clone(),
                negative: None,
                primary_group: pattern.primary_group,
                secondary_group: pattern.secondary_group,
            };
            let (a, b) = signed_affixes(&p, sign);
            let (mut a, mut b) = (a, b);
            if opts.style == NumberStyle::Percent {
                // Percent has no compact patterns of its own: keep the percent pattern's sign.
                b.extend(pattern.pos_suffix.iter().filter(|t| **t == AffixToken::Percent).cloned());
                if pattern.pos_prefix.contains(&AffixToken::Percent) {
                    a.insert(0, AffixToken::Percent);
                }
            }
            (a, b, "compact")
        }
        None => {
            let (a, b) = signed_affixes(pattern, sign);
            (a, b, "literal")
        }
    };

    // The digits.
    let mut number = Vec::new();
    let mut inner_len = 0;
    match &digits {
        None if is_nan => number.push(part("nan", sym.nan)),
        None => number.push(part("infinity", sym.infinity)),
        Some(d) => {
            let scientific = matches!(opts.notation, Notation::Scientific | Notation::Engineering);
            let min_grouping = match opts.use_grouping {
                UseGrouping::False => None,
                _ if scientific => None,
                UseGrouping::Always => Some(1),
                UseGrouping::Auto => Some(data.minimum_grouping_digits as usize),
                UseGrouping::Min2 => Some(2),
            };
            let grouping = min_grouping.map(|m| (pattern.primary_group, pattern.secondary_group, m));
            push_integer(&mut number, &d.int_str, grouping, sym.group, nu);
            if !d.frac_str.is_empty() {
                number.push(part("decimal", sym.decimal));
                number.push(part("fraction", &transliterate_digits(&d.frac_str, nu)));
            }
            if let Some(exp) = d.exponent {
                let start = number.len();
                number.push(part("exponentSeparator", sym.exponential));
                if exp < 0 {
                    number.push(part("exponentMinusSign", sym.minus));
                }
                number.push(part("exponentInteger", &transliterate_digits(&exp.unsigned_abs().to_string(), nu)));
                inner_len = char_len(&number[start..]);
            }
        }
    }

    let mut middle_pre = Vec::new();
    let mut middle_suf = Vec::new();
    tokens_to_parts(&pre_tokens, &sym, &currency, literal_kind, &mut middle_pre);
    tokens_to_parts(&suf_tokens, &sym, &currency, literal_kind, &mut middle_suf);

    // CLDR currency spacing between a symbol and the digits.
    let space = data.currency_space(nu);
    let first_digit = number.first().and_then(|p| p.value.chars().next()).is_some_and(char::is_numeric);
    let last_digit = number.last().and_then(|p| p.value.chars().last()).is_some_and(char::is_numeric);
    if first_digit
        && middle_pre.last().is_some_and(|p| p.kind == "currency" && needs_currency_space(p.value.chars().last()))
    {
        middle_pre.push(part("literal", space));
    }
    if last_digit
        && middle_suf.first().is_some_and(|p| p.kind == "currency" && needs_currency_space(p.value.chars().next()))
    {
        middle_suf.insert(0, part("literal", space));
    }

    if approximately {
        let approx = part("approximatelySign", sym.approximately);
        let is_sign = |p: &FormatPart| p.kind == "minusSign" || p.kind == "plusSign";
        if let Some(i) = middle_pre.iter().position(is_sign) {
            middle_pre.insert(i, approx);
        } else if let Some(i) = middle_suf.iter().position(is_sign) {
            middle_suf.insert(i, approx);
        } else {
            middle_pre.insert(0, approx);
        }
    }

    let (outer_pre, outer_suf, outer_key) = match outer_pattern(opts, category) {
        Some((pat, key)) => {
            // A pattern without `{0}` (Arabic dual "ساعتان", "two hours") names the amount
            // itself, so the number and its sign are not shown (as ICU does).
            if !pat.contains("{0}") {
                middle_pre.clear();
                number.clear();
                middle_suf.clear();
            }
            let (a, b) = outer_parts(&pat, opts.style == NumberStyle::Unit);
            (a, b, Some(key))
        }
        None => (Vec::new(), Vec::new(), None),
    };
    Rendered { outer_pre, middle_pre, number, middle_suf, outer_suf, outer_key, category, inner_len }
}

/// The plural operands of `value` rounded with the options' digit settings, with the
/// compact or scientific exponent as operand `e` (PluralRules with `notation`).
pub fn plural_operands(opts: &NumberFormatOptions, value: &NumValue) -> Operands {
    match value {
        NumValue::Finite { mag, .. } => {
            let d = scale_and_round(opts, mag, false);
            let e = d.compact.map(|(k, _)| k).or(d.exponent).unwrap_or(0).max(0) as u32;
            Operands::from_parts(&d.int_str, &d.frac_str, e)
        }
        _ => Operands::from_f64(f64::NAN),
    }
}

/// Formats a NaN, infinite or exact decimal value into typed parts.
pub fn format_value_parts(opts: &NumberFormatOptions, value: &NumValue) -> Vec<FormatPart> {
    render(opts, value, false).into_parts()
}

pub fn format_value(opts: &NumberFormatOptions, value: &NumValue) -> String {
    text_of(&format_value_parts(opts, value))
}

pub fn format_number(opts: &NumberFormatOptions, raw: f64) -> String {
    format_value(opts, &NumValue::from_f64(raw))
}

/// One part of `formatRangeToParts`: its type, text and `source`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangePart {
    pub kind: &'static str,
    pub value: String,
    pub source: &'static str,
}

/// `FormatNumericRangeToParts` with ICU's AUTO collapse: shared unit or currency-name text
/// is written once (in the plural form CLDR's plural ranges give), the number pattern's
/// affixes are shared when identical and longer than one code point (`3–5 €`, but `$3 – $5`),
/// and spaces go around the range separator whenever an affix is repeated. Equal values
/// are formatted once with the approximately sign.
pub fn format_range_parts(opts: &NumberFormatOptions, x: &NumValue, y: &NumValue) -> Vec<RangePart> {
    let a = render(opts, x, false);
    let b = render(opts, y, false);
    let with = |parts: Vec<FormatPart>, source: &'static str| {
        parts.into_iter().map(move |p| RangePart { kind: p.kind, value: p.value, source })
    };
    let same_value = text_of(&a.number) == text_of(&b.number)
        && text_of(&a.middle_pre) == text_of(&b.middle_pre)
        && text_of(&a.middle_suf) == text_of(&b.middle_suf);
    if same_value {
        return with(render(opts, x, true).into_parts(), "shared").collect();
    }

    let collapse_outer = a.outer_key == b.outer_key;
    let a_middle = text_of(&a.middle_pre) + &text_of(&a.middle_suf);
    let collapse_middle = collapse_outer
        && a_middle == text_of(&b.middle_pre) + &text_of(&b.middle_suf)
        && a_middle.chars().count() > 1;
    let repeat = a.inner_len > 0
        || (!collapse_middle && !a_middle.is_empty())
        || (!collapse_outer && char_len(&a.outer_pre) + char_len(&a.outer_suf) > 0);

    let range = opts.data.misc(&opts.numbering_system, "range");
    let (r_pre, rest) = range.split_once("{0}").unwrap_or(("", range));
    let (mut r_mid, r_suf) = rest.split_once("{1}").map_or((rest.to_string(), ""), |(m, s)| (m.to_string(), s));
    if repeat {
        if !r_mid.starts_with(char::is_whitespace) {
            r_mid.insert(0, ' ');
        }
        if !r_mid.ends_with(char::is_whitespace) {
            r_mid.push(' ');
        }
    }

    let mut out: Vec<RangePart> = Vec::new();
    let lit = |s: &str| RangePart { kind: "literal", value: s.to_string(), source: "shared" };
    let (outer_pre, outer_suf) = if collapse_outer && a.outer_key.is_some() {
        let cat = plural::select_range(&opts.data_tag, a.category, b.category);
        match outer_pattern(opts, cat) {
            Some((pat, _)) => outer_parts(&pat, opts.style == NumberStyle::Unit),
            None => (a.outer_pre.clone(), a.outer_suf.clone()),
        }
    } else {
        (Vec::new(), Vec::new())
    };
    out.extend(with(outer_pre, "shared"));
    if collapse_middle {
        out.extend(with(a.middle_pre.clone(), "shared"));
    }
    if !r_pre.is_empty() {
        out.push(lit(r_pre));
    }
    let side = |r: Rendered, source: &'static str, out: &mut Vec<RangePart>| {
        if !collapse_outer {
            out.extend(with(r.outer_pre, source));
        }
        if !collapse_middle {
            out.extend(with(r.middle_pre, source));
        }
        out.extend(with(r.number, source));
        if !collapse_middle {
            out.extend(with(r.middle_suf, source));
        }
        if !collapse_outer {
            out.extend(with(r.outer_suf, source));
        }
    };
    let a_suf = a.middle_suf.clone();
    side(a, "startRange", &mut out);
    out.push(lit(&r_mid));
    side(b, "endRange", &mut out);
    if !r_suf.is_empty() {
        out.push(lit(r_suf));
    }
    if collapse_middle {
        out.extend(with(a_suf, "shared"));
    }
    out.extend(with(outer_suf, "shared"));
    // Neighbouring literals of the same source read as one part.
    let mut merged: Vec<RangePart> = Vec::with_capacity(out.len());
    for p in out {
        if let Some(last) = merged.last_mut()
            && last.kind == "literal"
            && p.kind == "literal"
            && last.source == p.source
        {
            last.value.push_str(&p.value);
            continue;
        }
        merged.push(p);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(tag: &str) -> NumberFormatOptions {
        NumberFormatOptions::default_for_locale(tag)
    }

    fn fmt(o: &NumberFormatOptions, x: f64) -> String {
        format_value(o, &NumValue::from_f64(x))
    }

    fn currency(tag: &str, code: &str) -> NumberFormatOptions {
        let mut o = opts(tag);
        o.style = NumberStyle::Currency;
        o.currency = Some(code.into());
        o.min_frac_digits = currency_digits(code);
        o.max_frac_digits = currency_digits(code);
        o
    }

    fn range(o: &NumberFormatOptions, x: f64, y: f64) -> String {
        format_range_parts(o, &NumValue::from_f64(x), &NumValue::from_f64(y)).into_iter().map(|p| p.value).collect()
    }

    #[test]
    fn grouping_follows_the_pattern_and_minimum_grouping_digits() {
        assert_eq!(fmt(&opts("en"), 1234567.891), "1,234,567.891");
        assert_eq!(fmt(&opts("en-IN"), 1234567.0), "12,34,567");
        assert_eq!(fmt(&opts("pl"), 1000.0), "1000");
        assert_eq!(fmt(&opts("pl"), 10000.0), "10\u{a0}000");
        let mut always = opts("pl");
        always.use_grouping = UseGrouping::Always;
        assert_eq!(fmt(&always, 1000.0), "1\u{a0}000");
        let mut off = opts("en");
        off.use_grouping = UseGrouping::False;
        assert_eq!(fmt(&off, 1234567.0), "1234567");
    }

    #[test]
    fn compact_notation_uses_locale_patterns() {
        let mut de = opts("de");
        de.notation = Notation::CompactShort;
        de.max_frac_digits = 0;
        assert_eq!(fmt(&de, 987654321.0), "988\u{a0}Mio.");
        let mut en = opts("en");
        en.notation = Notation::CompactShort;
        en.max_frac_digits = 0;
        assert_eq!(fmt(&en, 1234.0), "1K");
        assert_eq!(fmt(&en, 999999.0), "1M");
    }

    #[test]
    fn currency_signs_and_accounting() {
        let mut acc = currency("en", "USD");
        acc.accounting = true;
        assert_eq!(fmt(&acc, -987.0), "($987.00)");
        assert_eq!(fmt(&currency("en", "USD"), -987.0), "-$987.00");
        assert_eq!(fmt(&currency("ja", "JPY"), 1234.0), "￥1,234");
        let mut always = opts("en");
        always.sign_display = SignDisplay::Always;
        assert_eq!(fmt(&always, f64::NAN), "+NaN");
        assert_eq!(fmt(&always, 0.0), "+0");
        let mut except = opts("en");
        except.sign_display = SignDisplay::ExceptZero;
        except.max_frac_digits = 0;
        assert_eq!(fmt(&except, 0.4), "0");
    }

    #[test]
    fn units_and_currency_names() {
        let mut o = opts("en");
        o.style = NumberStyle::Unit;
        o.unit = Some("kilometer-per-hour".into());
        assert_eq!(fmt(&o, 50.0), "50 km/h");
        let mut name = currency("en", "EUR");
        name.currency_display = CurrencyDisplay::Name;
        assert_eq!(fmt(&name, 2.0), "2.00 euros");
    }

    #[test]
    fn ranges_collapse_like_icu() {
        let mut usd = currency("en", "USD");
        usd.min_frac_digits = 0;
        usd.max_frac_digits = 0;
        assert_eq!(range(&usd, 3.0, 5.0), "$3 – $5");
        let mut eur = currency("de", "EUR");
        eur.min_frac_digits = 0;
        eur.max_frac_digits = 0;
        assert_eq!(range(&eur, 3.0, 5.0), "3–5\u{a0}€");
        let mut pt = currency("pt-PT", "EUR");
        pt.min_frac_digits = 0;
        pt.max_frac_digits = 0;
        assert_eq!(range(&pt, 3.0, 5.0), "3 - 5\u{a0}€");
        let mut en = opts("en");
        en.max_frac_digits = 0;
        assert_eq!(range(&en, 3.0, 3.0), "~3");
    }
}
