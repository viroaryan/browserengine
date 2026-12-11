//! Number <-> string conversions exactly as ECMAScript specifies them.

/// Format an exact safe integer into `out` without allocation.
#[inline]
fn write_safe_int(x: f64, out: &mut String) -> bool {
    if !x.is_finite() || x.fract() != 0.0 || x.abs() > 9_007_199_254_740_991.0 {
        return false;
    }
    if x == 0.0 {
        out.push('0');
        return true;
    }
    let mut n = x as i64;
    if n < 0 {
        out.push('-');
        n = -n;
    }
    let mut v = n as u64;
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    // SAFETY/INVARIANT: `buf[i..]` only contains ASCII digits `b'0'..=b'9'`.
    if let Ok(s) = std::str::from_utf8(&buf[i..]) {
        out.push_str(s);
    }
    true
}

/// Appends `Number::toString(x)` (radix 10) directly to `out`.
#[inline]
pub fn write_number_to_string(x: f64, out: &mut String) {
    if !write_safe_int(x, out) {
        out.push_str(&number_to_string(x));
    }
}

/// `Number::toString(x)` (radix 10): the shortest digits that round-trip, laid out
/// with the spec's rules for when to use exponent notation.
pub fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let mut int_out = String::new();
    if write_safe_int(x, &mut int_out) {
        return int_out;
    }
    if x < 0.0 {
        return format!("-{}", number_to_string(-x));
    }
    // Rust's `{:e}` prints the shortest round-tripping digits: "d.ddde±n".
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let e: i32 = exp.parse().unwrap_or(0);
    let k = digits.len() as i32;
    let n = e + 1; // value = 0.digits × 10^n
    if k <= n && n <= 21 {
        let mut s = digits;
        s.extend(std::iter::repeat_n('0', (n - k) as usize));
        s
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{}", "0".repeat((-n) as usize), digits)
    } else {
        let sign = if n > 0 { '+' } else { '-' };
        let exp = (n - 1).abs();
        if k == 1 {
            format!("{digits}e{sign}{exp}")
        } else {
            format!("{}.{}e{sign}{exp}", &digits[..1], &digits[1..])
        }
    }
}

/// `Number.prototype.toString(radix)` for radix 2..=36.
pub fn number_to_string_radix(x: f64, radix: u32) -> String {
    if radix == 10 || !x.is_finite() {
        return number_to_string(x);
    }
    let neg = x < 0.0;
    let mut v = x.abs();
    let mut int = v.trunc();
    v -= int;
    let mut int_digits = Vec::new();
    if int == 0.0 {
        int_digits.push('0');
    }
    while int >= 1.0 {
        let d = (int % radix as f64) as u32;
        int_digits.push(std::char::from_digit(d, radix).unwrap_or('0'));
        int = (int / radix as f64).trunc();
    }
    int_digits.reverse();
    let mut s: String = int_digits.into_iter().collect();
    if v > 0.0 {
        s.push('.');
        let mut count = 0;
        while v > 0.0 && count < 52 {
            v *= radix as f64;
            let d = v.trunc() as u32;
            s.push(std::char::from_digit(d, radix).unwrap_or('0'));
            v -= d as f64;
            count += 1;
        }
    }
    if neg { format!("-{s}") } else { s }
}

pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}'
            | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// `StringToNumber`: the numeric-literal grammar used by `Number("...")` and `+"..."`.
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_whitespace);
    if t.is_empty() {
        return 0.0;
    }
    let radix = match t.get(..2) {
        Some("0x" | "0X") => Some(16),
        Some("0o" | "0O") => Some(8),
        Some("0b" | "0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let body = &t[2..];
        if body.is_empty() {
            return f64::NAN;
        }
        if !body.chars().all(|c| c.is_digit(radix)) {
            return f64::NAN;
        }
        return parse_pow2_digits(body, radix.trailing_zeros());
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // Only digits, one dot, an exponent and signs; Rust would also accept "inf"/"nan".
    let ok = t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        && t.bytes().any(|b| b.is_ascii_digit());
    if !ok {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `ToInt32`.
pub fn to_int32(x: f64) -> i32 {
    to_uint32(x) as i32
}

/// `ToUint32`.
pub fn to_uint32(x: f64) -> u32 {
    if !x.is_finite() || x == 0.0 {
        return 0;
    }
    let m = x.trunc().rem_euclid(4294967296.0);
    m as u32
}

/// `ToIntegerOrInfinity`.
pub fn to_integer_or_infinity(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x.trunc() + 0.0 }
}

/// A canonical array index ("0", "17"; not "01" or "4294967295").
pub fn array_index(key: &str) -> Option<usize> {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 10 || (b.len() > 1 && b[0] == b'0') || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let v: u64 = key.parse().ok()?;
    (v < 4294967295).then_some(v as usize)
}

/// `CanonicalNumericIndexString` (§7.1.21): the number a property key names when the key
/// is exactly how that number prints ("-0" counts too). "1.5", "-1", "NaN" and
/// "Infinity" are canonical; "01", "1e3" and "+1" are not.
pub fn canonical_numeric_index(key: &str) -> Option<f64> {
    let first = *key.as_bytes().first()?;
    if !(first.is_ascii_digit() || first == b'-' || first == b'I' || first == b'N') {
        return None;
    }
    if let Some(i) = array_index(key) {
        return Some(i as f64);
    }
    if key == "-0" {
        return Some(-0.0);
    }
    let n = string_to_number(key);
    (number_to_string(n) == key).then_some(n)
}

/// `parseFloat`: the longest prefix that is a decimal literal.
pub fn parse_float(s: &str) -> f64 {
    let t = s.trim_start_matches(is_js_whitespace);
    for (prefix, v) in [("Infinity", f64::INFINITY), ("+Infinity", f64::INFINITY), ("-Infinity", f64::NEG_INFINITY)] {
        if t.starts_with(prefix) {
            return v;
        }
    }
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut any = i > digits_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let f = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        any |= i > f;
    }
    if !any {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let e = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > e {
            i = j;
        }
    }
    t[..i].parse().unwrap_or(f64::NAN)
}

/// `parseInt(string, radix)`.
pub fn parse_int(s: &str, radix: i32) -> f64 {
    let mut t = s.trim_start_matches(is_js_whitespace);
    let mut sign = 1.0;
    if let Some(r) = t.strip_prefix('-') {
        sign = -1.0;
        t = r;
    } else if let Some(r) = t.strip_prefix('+') {
        t = r;
    }
    let mut radix = radix;
    let mut strip = true;
    if radix != 0 {
        if !(2..=36).contains(&radix) {
            return f64::NAN;
        }
        if radix != 16 {
            strip = false;
        }
    } else {
        radix = 10;
    }
    if strip && (t.starts_with("0x") || t.starts_with("0X")) {
        t = &t[2..];
        radix = 16;
    }
    let end = t.find(|c: char| c.to_digit(radix as u32).is_none()).unwrap_or(t.len());
    let digits = &t[..end];
    if digits.is_empty() {
        return f64::NAN;
    }
    // §19.2.5 step 16: radix 10 and the power-of-two radixes must give the correctly rounded
    // value even past 2^53 ("18446462598732840000" is not 18446462598732839000).
    let v = match radix {
        10 => digits.parse().unwrap_or(f64::NAN),
        2 | 4 | 8 | 16 | 32 => parse_pow2_digits(digits, (radix as u32).trailing_zeros()),
        _ => digits.chars().fold(0.0f64, |v, c| v * radix as f64 + c.to_digit(radix as u32).unwrap_or(0) as f64),
    };
    sign * v
}

/// The value of `digits` in radix `2^bits_per`, rounded to the nearest double (ties to even).
pub fn parse_pow2_digits(digits: &str, bits_per: u32) -> f64 {
    let (mut m, mut nbits, mut exp, mut sticky) = (0u64, 0u32, 0i32, false);
    for c in digits.chars() {
        let d = c.to_digit(1 << bits_per).unwrap_or(0) as u64;
        for b in (0..bits_per).rev() {
            let bit = (d >> b) & 1;
            if nbits == 0 && bit == 0 {
                continue;
            }
            if nbits < 64 {
                m = (m << 1) | bit;
                nbits += 1;
            } else {
                exp = exp.saturating_add(1);
                sticky |= bit == 1;
            }
        }
    }
    let scale = |q: u64, e: i32| -> f64 {
        let mut v = q as f64;
        let mut e = e;
        while e > 0 && v.is_finite() {
            let step = e.min(1000);
            v *= 2f64.powi(step);
            e -= step;
        }
        v
    };
    if nbits <= 53 {
        return scale(m, exp);
    }
    let shift = nbits - 53;
    let keep = m >> shift;
    let rem = m & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    let q = if rem > half || (rem == half && (sticky || keep & 1 == 1)) { keep + 1 } else { keep };
    scale(q, exp.saturating_add(shift as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_javascript() {
        let cases = [
            (1.0, "1"), (-1.5, "-1.5"), (0.1 + 0.2, "0.30000000000000004"), (1e21, "1e+21"),
            (1e20, "100000000000000000000"), (1e-7, "1e-7"), (0.000001, "0.000001"),
            (123456789.0, "123456789"), (1.5e300, "1.5e+300"), (f64::NAN, "NaN"), (-0.0, "0"),
            (5e-324, "5e-324"), (2.5, "2.5"), (100.0, "100"),
        ];
        for (x, s) in cases {
            assert_eq!(number_to_string(x), s, "{x}");
        }
        assert_eq!(number_to_string_radix(255.0, 16), "ff");
        assert_eq!(number_to_string_radix(-10.0, 2), "-1010");
    }

    #[test]
    fn strings_parse_like_javascript() {
        assert_eq!(string_to_number("  42  "), 42.0);
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("0x1F"), 31.0);
        assert!(string_to_number("inf").is_nan());
        assert!(string_to_number("1_000").is_nan());
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(parse_int("  -42px", 0), -42.0);
        assert_eq!(parse_int("0x1A", 0), 26.0);
        assert_eq!(parse_int("18446462598732840000", 10), 18446462598732840000.0);
        assert_eq!(parse_int("123456789012345678901234567890", 10), 1.2345678901234568e29);
        assert_eq!(parse_int("1fffffffffffff1", 16), 144115188075855860.0);
        assert_eq!(parse_int("20000000000001", 16), 9007199254740992.0);
        assert_eq!(parse_int("20000000000003", 16), 9007199254740996.0);
        assert_eq!(parse_int("200000000000011", 16), 144115188075855900.0);
        assert_eq!(parse_int("0000ff", 16), 255.0);
        assert_eq!(parse_float("2.5abc"), 2.5);
        assert_eq!(to_int32(4294967297.0), 1);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(array_index("0"), Some(0));
        assert_eq!(array_index("01"), None);
    }
}

/// Rounds `v` to an integer, ties to even.
fn round_half_even(v: f64) -> f64 {
    let f = v.floor();
    let d = v - f;
    if d > 0.5 || (d == 0.5 && f % 2.0 != 0.0) { f + 1.0 } else { f }
}

/// IEEE 754 binary16 bits for `x`, rounded to nearest with ties to even, straight from
/// the double (going through f32 first would round twice).
pub fn f64_to_f16_bits(x: f64) -> u16 {
    let sign: u16 = if x.is_sign_negative() { 0x8000 } else { 0 };
    if x.is_nan() {
        return 0x7e00;
    }
    let a = x.abs();
    // 65520 is halfway between the largest finite half (65504) and 2^16; ties go to the
    // even neighbour, which is infinity.
    if a >= 65520.0 {
        return sign | 0x7c00;
    }
    if a < 6.103515625e-5 {
        // Subnormal (or zero): a multiple of 2^-24. 1024 rounds up to the smallest normal,
        // whose bits are exactly 0x0400.
        let r = round_half_even(a * 16_777_216.0) as u16;
        return sign | r;
    }
    let mut e = ((a.to_bits() >> 52) & 0x7ff) as i32 - 1023;
    let mut r = round_half_even(a / 2f64.powi(e) * 1024.0);
    if r >= 2048.0 {
        r = 1024.0;
        e += 1;
    }
    if e > 15 {
        return sign | 0x7c00;
    }
    sign | (((e + 15) as u16) << 10) | (r as u16 - 1024)
}

/// The double that binary16 bits `h` stand for.
pub fn f16_bits_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let frac = (h & 0x3ff) as f64;
    match exp {
        0 => sign * frac * 2f64.powi(-24),
        31 if frac == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        _ => sign * (1024.0 + frac) * 2f64.powi(exp - 25),
    }
}

/// `Math.f16round`.
pub fn f16_round(x: f64) -> f64 {
    f16_bits_to_f64(f64_to_f16_bits(x))
}

#[cfg(test)]
mod f16_tests {
    use super::*;

    #[test]
    fn f16_round_trip_and_rounding() {
        assert_eq!(f64_to_f16_bits(1.0), 0x3c00);
        assert_eq!(f64_to_f16_bits(-2.0), 0xc000);
        assert_eq!(f64_to_f16_bits(65504.0), 0x7bff);
        assert_eq!(f64_to_f16_bits(65519.99), 0x7bff);
        assert_eq!(f64_to_f16_bits(65520.0), 0x7c00);
        assert_eq!(f64_to_f16_bits(5.960464477539063e-8), 0x0001);
        assert_eq!(f64_to_f16_bits(2.9802322387695312e-8), 0x0000); // tie, rounds to even 0
        assert_eq!(f64_to_f16_bits(-0.0), 0x8000);
        assert_eq!(f16_round(1.337), 1.3369140625);
        // 1 + 2^-11 is a tie between 1 and 1 + 2^-10: even is 1. A hair above must go up,
        // which a trip through f32 would get wrong for 1 + 2^-11 + 2^-40.
        assert_eq!(f16_round(1.0 + 2f64.powi(-11)), 1.0);
        assert_eq!(f16_round(1.0 + 2f64.powi(-11) + 2f64.powi(-40)), 1.0 + 2f64.powi(-10));
        for h in 0..=0xffffu16 {
            let v = f16_bits_to_f64(h);
            if !v.is_nan() {
                assert_eq!(f64_to_f16_bits(v), h, "bits {h:#06x}");
            }
        }
    }
}
