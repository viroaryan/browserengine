//! Exact decimal arithmetic for `Intl.NumberFormat` (ECMA-402 §15.5).
//!
//! Numbers are formatted from their decimal digits, never through `f64` printing, so the
//! rounding the spec describes is applied exactly: every `roundingMode`, `roundingIncrement`,
//! the significant/fraction digit limits and `roundingPriority`. Values come from a Number
//! (its shortest round-trip digits, as ICU uses), a BigInt or a numeric string, which keeps
//! full precision (`"1.0000000000000000000001"` and 30-digit BigInts format exactly).

use std::cmp::Ordering;

/// A non-negative decimal: `0.d1 d2 ... dn × 10^point`. `digits` has no leading or trailing
/// zeros; an empty `digits` is zero.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Decimal {
    pub digits: Vec<u8>,
    pub point: i32,
}

/// A value to format: NaN, an infinity, or a finite decimal with its sign.
#[derive(Clone, Debug, PartialEq)]
pub enum NumValue {
    NaN,
    Infinite { negative: bool },
    Finite { negative: bool, mag: Decimal },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl RoundingMode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "ceil" => Self::Ceil,
            "floor" => Self::Floor,
            "expand" => Self::Expand,
            "trunc" => Self::Trunc,
            "halfCeil" => Self::HalfCeil,
            "halfFloor" => Self::HalfFloor,
            "halfExpand" => Self::HalfExpand,
            "halfTrunc" => Self::HalfTrunc,
            "halfEven" => Self::HalfEven,
            _ => return None,
        })
    }
}

/// How digits are limited: ECMA-402's `[[RoundingType]]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundingType {
    FractionDigits,
    SignificantDigits,
    MorePrecision,
    LessPrecision,
}

/// The digit options of a formatter (`SetNumberFormatDigitOptions`).
#[derive(Clone, Copy, Debug)]
pub struct DigitOptions {
    pub min_int: u32,
    pub min_frac: u32,
    pub max_frac: u32,
    pub min_sig: u32,
    pub max_sig: u32,
    pub rounding_type: RoundingType,
    pub mode: RoundingMode,
    pub increment: u32,
    pub strip_if_integer: bool,
}

impl Default for DigitOptions {
    fn default() -> Self {
        DigitOptions {
            min_int: 1,
            min_frac: 0,
            max_frac: 3,
            min_sig: 1,
            max_sig: 21,
            rounding_type: RoundingType::FractionDigits,
            mode: RoundingMode::HalfExpand,
            increment: 1,
            strip_if_integer: false,
        }
    }
}

impl Decimal {
    pub fn zero() -> Self {
        Decimal::default()
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    fn normalized(mut digits: Vec<u8>, mut point: i32) -> Self {
        let lead = digits.iter().take_while(|d| **d == 0).count();
        digits.drain(..lead);
        point -= lead as i32;
        while digits.last() == Some(&0) {
            digits.pop();
        }
        if digits.is_empty() {
            point = 0;
        }
        Decimal { digits, point }
    }

    /// The shortest decimal that round-trips to `x` (sign dropped).
    pub fn from_f64(x: f64) -> Self {
        if x == 0.0 || !x.is_finite() {
            return Decimal::zero();
        }
        let s = format!("{:e}", x.abs());
        let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp: i32 = exp.parse().unwrap_or(0);
        let digits: Vec<u8> = mant.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        Decimal::normalized(digits, exp + 1)
    }

    /// Parses an unsigned decimal literal: digits, optional fraction and exponent.
    pub fn parse_unsigned(s: &str) -> Option<Self> {
        let (mant, exp) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], Some(&s[i + 1..])),
            None => (s, None),
        };
        let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
        if int.is_empty() && frac.is_empty() {
            return None;
        }
        if !int.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let exp: i64 = match exp {
            None => 0,
            Some(e) => {
                let (neg, body) = match e.as_bytes().first() {
                    Some(b'+') => (false, &e[1..]),
                    Some(b'-') => (true, &e[1..]),
                    _ => (false, e),
                };
                if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                // Exponents past this many digits only make the value 0 or unformattably large.
                let v: i64 = body.get(..body.len().min(12))?.parse().ok()?;
                if neg { -v } else { v }
            }
        };
        let mut digits: Vec<u8> = int.bytes().map(|b| b - b'0').collect();
        digits.extend(frac.bytes().map(|b| b - b'0'));
        let point = (int.len() as i64 + exp).clamp(-1_000_000, 1_000_000) as i32;
        Some(Decimal::normalized(digits, point))
    }

    /// Whether the value is a whole number.
    pub fn is_integer(&self) -> bool {
        self.digits.len() as i32 <= self.point || self.is_zero()
    }

    /// `self × 10^n`.
    pub fn shift(&self, n: i32) -> Self {
        if self.is_zero() {
            return self.clone();
        }
        Decimal { digits: self.digits.clone(), point: self.point + n }
    }

    /// The exponent of the leading digit (`floor(log10(x))`); `None` for zero.
    pub fn magnitude(&self) -> Option<i32> {
        (!self.is_zero()).then_some(self.point - 1)
    }

    pub fn cmp_mag(&self, other: &Decimal) -> Ordering {
        match (self.is_zero(), other.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        self.point.cmp(&other.point).then_with(|| self.digits.cmp(&other.digits))
    }

    /// Rounds to a multiple of `increment × 10^-frac` (keeping `frac` digits after the point),
    /// with `mode`. `negative` is the sign of the value (it matters for ceil and floor).
    pub fn round_to(&self, frac: i32, increment: u32, mode: RoundingMode, negative: bool) -> Decimal {
        if self.is_zero() {
            return Decimal::zero();
        }
        let keep = self.point as i64 + frac as i64;
        if keep >= self.digits.len() as i64 && increment == 1 {
            return self.clone();
        }
        // K: the kept digits as an integer (in units of 10^-frac); r: the rest.
        let (k_digits, rest): (Vec<u8>, &[u8]) = if keep <= 0 {
            (Vec::new(), &self.digits[..])
        } else if keep as usize >= self.digits.len() {
            let mut k = self.digits.clone();
            k.resize(keep as usize, 0);
            (k, &[])
        } else {
            (self.digits[..keep as usize].to_vec(), &self.digits[keep as usize..])
        };
        // When keep < 0 the value is below a tenth of a rounding unit, so under one half.
        let rest_half = if keep < 0 { Ordering::Less } else { half_cmp(rest) };
        let rest_zero = rest.iter().all(|d| *d == 0);
        let inc = increment.max(1) as u64;
        let m = mod_small(&k_digits, inc);
        // Compare (m + 0.rest) with inc / 2.
        let a = 2 * m as i64 - inc as i64;
        let vs_half = if a > 0 {
            Ordering::Greater
        } else if a == 0 {
            if rest_zero { Ordering::Equal } else { Ordering::Greater }
        } else if a == -1 {
            if keep < 0 { Ordering::Less } else { rest_half }
        } else {
            Ordering::Less
        };
        let exact = m == 0 && rest_zero;
        let lower = sub_small(&k_digits, m);
        let up = if exact {
            false
        } else {
            match mode {
                RoundingMode::Ceil => !negative,
                RoundingMode::Floor => negative,
                RoundingMode::Expand => true,
                RoundingMode::Trunc => false,
                _ => match vs_half {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => match mode {
                        RoundingMode::HalfCeil => !negative,
                        RoundingMode::HalfFloor => negative,
                        RoundingMode::HalfExpand => true,
                        RoundingMode::HalfTrunc => false,
                        _ => mod_small(&lower, 2 * inc) >= inc,
                    },
                },
            }
        };
        let result = if up { add_small(&lower, inc) } else { lower };
        let len = result.len() as i32;
        Decimal::normalized(result, len - frac)
    }

    /// The digits before and after the point, with at least `min_frac` fraction digits.
    pub fn to_strings(&self, min_frac: usize) -> (String, String) {
        let mut int = String::new();
        let mut frac = String::new();
        if self.point > 0 {
            for i in 0..self.point as usize {
                int.push((b'0' + self.digits.get(i).copied().unwrap_or(0)) as char);
            }
        } else {
            int.push('0');
        }
        if (self.digits.len() as i32) > self.point {
            for _ in self.point..0 {
                frac.push('0');
            }
            for d in &self.digits[self.point.max(0) as usize..] {
                frac.push((b'0' + d) as char);
            }
        }
        while frac.len() < min_frac {
            frac.push('0');
        }
        (int, frac)
    }
}

/// Compares `0.digits` with one half.
fn half_cmp(digits: &[u8]) -> Ordering {
    match digits.first() {
        None => Ordering::Less,
        Some(d) if *d > 5 => Ordering::Greater,
        Some(d) if *d < 5 => Ordering::Less,
        Some(_) => {
            if digits[1..].iter().any(|d| *d != 0) {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
    }
}

fn mod_small(digits: &[u8], m: u64) -> u64 {
    let mut r = 0u64;
    for d in digits {
        r = (r * 10 + *d as u64) % m;
    }
    r
}

fn sub_small(digits: &[u8], v: u64) -> Vec<u8> {
    let mut out = digits.to_vec();
    let mut borrow = v;
    for d in out.iter_mut().rev() {
        if borrow == 0 {
            break;
        }
        let take = (borrow % 10) as i64;
        borrow /= 10;
        let mut x = *d as i64 - take;
        if x < 0 {
            x += 10;
            borrow += 1;
        }
        *d = x as u8;
    }
    out
}

fn add_small(digits: &[u8], v: u64) -> Vec<u8> {
    let mut out = digits.to_vec();
    let mut carry = v;
    for d in out.iter_mut().rev() {
        if carry == 0 {
            break;
        }
        let x = *d as u64 + carry % 10;
        carry /= 10;
        *d = (x % 10) as u8;
        carry += x / 10;
    }
    let mut prefix = Vec::new();
    while carry > 0 {
        prefix.push((carry % 10) as u8);
        carry /= 10;
    }
    prefix.reverse();
    prefix.extend(out);
    prefix
}

/// The result of rounding a value for display: its digits and how many fraction digits to show.
#[derive(Clone, Debug)]
pub struct Rounded {
    pub value: Decimal,
    pub min_frac: usize,
}

fn round_fraction(x: &Decimal, o: &DigitOptions, negative: bool) -> (Rounded, i32) {
    let v = x.round_to(o.max_frac as i32, o.increment, o.mode, negative);
    (Rounded { value: v, min_frac: o.min_frac as usize }, -(o.max_frac as i32))
}

fn round_significant(x: &Decimal, o: &DigitOptions, negative: bool) -> (Rounded, i32) {
    if x.is_zero() {
        let mf = o.min_sig.saturating_sub(1) as usize;
        return (Rounded { value: Decimal::zero(), min_frac: mf }, 1 - o.max_sig as i32);
    }
    let e = x.point - 1;
    let frac = o.max_sig as i32 - 1 - e;
    let v = x.round_to(frac, 1, o.mode, negative);
    // Minimum significant digits: count from the (possibly carried) leading digit.
    let e2 = v.magnitude().unwrap_or(e);
    let min_frac = (o.min_sig as i32 - 1 - e2).max(0) as usize;
    (Rounded { value: v, min_frac }, e - o.max_sig as i32 + 1)
}

/// FormatNumericToString's rounding step: applies the digit options to `x`.
pub fn round_value(x: &Decimal, o: &DigitOptions, negative: bool) -> Rounded {
    let mut r = match o.rounding_type {
        RoundingType::FractionDigits => round_fraction(x, o, negative).0,
        RoundingType::SignificantDigits => round_significant(x, o, negative).0,
        RoundingType::MorePrecision | RoundingType::LessPrecision => {
            let (s, sm) = round_significant(x, o, negative);
            let (f, fm) = round_fraction(x, o, negative);
            let pick_s = if o.rounding_type == RoundingType::MorePrecision { sm <= fm } else { sm > fm };
            if pick_s { s } else { f }
        }
    };
    if o.strip_if_integer && r.value.is_integer() {
        r.min_frac = 0;
    }
    r
}

/// The integer and fraction digit strings for `x` under the digit options, with
/// `minimumIntegerDigits` applied.
pub fn format_digits(x: &Decimal, o: &DigitOptions, negative: bool) -> (Decimal, String, String) {
    let r = round_value(x, o, negative);
    let (mut int, frac) = r.value.to_strings(r.min_frac);
    while int.len() < o.min_int as usize {
        int.insert(0, '0');
    }
    (r.value, int, frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::parse_unsigned(s).unwrap()
    }
    fn fmt(x: &str, o: &DigitOptions, neg: bool) -> String {
        let (_, i, f) = format_digits(&d(x), o, neg);
        if f.is_empty() { i } else { format!("{i}.{f}") }
    }

    #[test]
    fn parsing_and_shortest_doubles() {
        assert_eq!(d("1250000"), Decimal { digits: vec![1, 2, 5], point: 7 });
        assert_eq!(d("0.00120"), Decimal { digits: vec![1, 2], point: -2 });
        assert_eq!(d("1.5e3"), Decimal { digits: vec![1, 5], point: 4 });
        assert_eq!(Decimal::from_f64(1.005), d("1.005"));
        assert_eq!(Decimal::from_f64(0.1), d("0.1"));
        assert!(Decimal::parse_unsigned("1x").is_none());
        assert!(Decimal::parse_unsigned(".").is_none());
    }

    #[test]
    fn half_expand_fraction_and_significant() {
        let mut o = DigitOptions { max_frac: 2, ..Default::default() };
        assert_eq!(fmt("1.005", &o, false), "1.01");
        assert_eq!(fmt("2.5", &DigitOptions { max_frac: 0, ..o }, false), "3");
        assert_eq!(fmt("0.999", &o, false), "1");
        o.min_frac = 2;
        assert_eq!(fmt("7", &o, false), "7.00");
        let s = DigitOptions { rounding_type: RoundingType::SignificantDigits, min_sig: 1, max_sig: 2, ..Default::default() };
        assert_eq!(fmt("12.5", &s, false), "13");
        assert_eq!(fmt("99.5", &s, false), "100");
        assert_eq!(fmt("0.0001234", &s, false), "0.00012");
        let s3 = DigitOptions { rounding_type: RoundingType::SignificantDigits, min_sig: 3, max_sig: 3, ..Default::default() };
        assert_eq!(fmt("1", &s3, false), "1.00");
        assert_eq!(fmt("0", &s3, false), "0.00");
    }

    #[test]
    fn rounding_modes() {
        let o = |m| DigitOptions { max_frac: 0, mode: m, ..Default::default() };
        let cases: &[(RoundingMode, [&str; 4])] = &[
            (RoundingMode::Ceil, ["2", "2", "-1", "-1"]),
            (RoundingMode::Floor, ["1", "1", "-2", "-2"]),
            (RoundingMode::Expand, ["2", "2", "-2", "-2"]),
            (RoundingMode::Trunc, ["1", "1", "-1", "-1"]),
            (RoundingMode::HalfCeil, ["1", "2", "-1", "-2"]),
            (RoundingMode::HalfFloor, ["1", "1", "-1", "-2"]),
            (RoundingMode::HalfExpand, ["1", "2", "-1", "-2"]),
            (RoundingMode::HalfTrunc, ["1", "1", "-1", "-2"]),
            (RoundingMode::HalfEven, ["1", "2", "-1", "-2"]),
        ];
        for (mode, want) in cases {
            // 1.1, 1.5, -1.1, -1.6 (HalfFloor/-1.5 checked separately below)
            let got = [
                fmt("1.1", &o(*mode), false),
                fmt("1.5", &o(*mode), false),
                format!("-{}", fmt("1.1", &o(*mode), true)),
                format!("-{}", fmt("1.6", &o(*mode), true)),
            ];
            assert_eq!(&got, want, "{mode:?}");
        }
        assert_eq!(fmt("2.5", &o(RoundingMode::HalfEven), false), "2");
        assert_eq!(fmt("3.5", &o(RoundingMode::HalfEven), false), "4");
        assert_eq!(fmt("1.5", &o(RoundingMode::HalfFloor), true), "2");
        assert_eq!(fmt("1.5", &o(RoundingMode::HalfCeil), true), "1");
    }

    #[test]
    fn increments_and_priority() {
        let o = DigitOptions { min_frac: 2, max_frac: 2, increment: 5, ..Default::default() };
        assert_eq!(fmt("1.23", &o, false), "1.25");
        assert_eq!(fmt("1.22", &o, false), "1.20");
        assert_eq!(fmt("1.225", &o, false), "1.25");
        let o25 = DigitOptions { min_frac: 2, max_frac: 2, increment: 25, ..Default::default() };
        assert_eq!(fmt("1.37", &o25, false), "1.25");
        assert_eq!(fmt("1.38", &o25, false), "1.50");
        let o100 = DigitOptions { min_frac: 0, max_frac: 0, increment: 100, ..Default::default() };
        assert_eq!(fmt("149", &o100, false), "100");
        assert_eq!(fmt("150", &o100, false), "200");
        let more = DigitOptions {
            rounding_type: RoundingType::MorePrecision,
            min_frac: 0,
            max_frac: 0,
            min_sig: 1,
            max_sig: 2,
            ..Default::default()
        };
        assert_eq!(fmt("1.23", &more, false), "1.2");
        assert_eq!(fmt("123", &more, false), "123");
        let less = DigitOptions { rounding_type: RoundingType::LessPrecision, ..more };
        assert_eq!(fmt("1.23", &less, false), "1");
        assert_eq!(fmt("123", &less, false), "120");
        let strip = DigitOptions { min_frac: 2, max_frac: 2, strip_if_integer: true, ..Default::default() };
        assert_eq!(fmt("4.001", &strip, false), "4");
        assert_eq!(fmt("4.1", &strip, false), "4.10");
    }

    #[test]
    fn exact_big_values() {
        let o = DigitOptions { max_frac: 25, ..Default::default() };
        assert_eq!(fmt("1.0000000000000000000001", &o, false), "1.0000000000000000000001");
        let big = DigitOptions::default();
        assert_eq!(fmt("123456789012345678901234567890", &big, false), "123456789012345678901234567890");
    }
}
