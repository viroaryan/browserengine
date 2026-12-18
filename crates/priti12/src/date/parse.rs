//! `Date.parse` and `new Date(string)`.
//!
//! Strings in the ECMAScript Date Time String Format (§21.4.1.32, a profile of ISO 8601)
//! are parsed exactly: a date-only form is UTC, a date-time without an offset is local
//! time. Anything else goes to a lenient parser in the spirit of what browsers accept,
//! so that the strings real pages hand to `new Date` work: the output of `toString` and
//! `toUTCString`, RFC 2822 (`Tue, 1 Jan 2019 10:00:00 +0530`), `Jan 2, 2020 10:30 PM`,
//! `2020/01/02`, `1/2/2020`, `02 January 2020`, `2020-01-02 10:00:00`, and so on.

use super::time::{MS_PER_MINUTE, from_fields, time_clip, utc};
use crate::temporal::tz::TimeZone;

/// Parses a date string into a time value (NaN when it is not a date).
pub fn parse(s: &str, tz: &TimeZone) -> f64 {
    let s = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    match parse_iso(s, tz) {
        Iso::Value(t) => t,
        Iso::Invalid => f64::NAN,
        Iso::Legacy => parse_legacy(s, tz),
    }
}

enum Iso {
    Value(f64),
    /// ISO-shaped but out of range or malformed in a way no other format can rescue.
    Invalid,
    /// Not ISO-shaped: left to the legacy formats.
    Legacy,
}

struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    /// Exactly `n` ASCII digits.
    fn digits(&mut self, n: usize) -> Option<i64> {
        let end = self.i + n;
        if end > self.b.len() || !self.b[self.i..end].iter().all(u8::is_ascii_digit) {
            return None;
        }
        let v = self.b[self.i..end].iter().fold(0i64, |a, d| a * 10 + i64::from(d - b'0'));
        self.i = end;
        Some(v)
    }
    fn done(&self) -> bool {
        self.i == self.b.len()
    }
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 => {
            if super::time::is_leap_year(y) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn parse_iso(s: &str, tz: &TimeZone) -> Iso {
    let mut c = Cursor { b: s.as_bytes(), i: 0 };
    let year = match c.peek() {
        Some(sign @ (b'+' | b'-')) => {
            c.i += 1;
            let Some(y) = c.digits(6) else { return Iso::Invalid };
            if sign == b'-' && y == 0 {
                return Iso::Invalid;
            }
            if sign == b'-' { -y } else { y }
        }
        _ => match c.digits(4) {
            Some(y) => y,
            None => return Iso::Legacy,
        },
    };
    // From here on a mismatch means "some other format", unless the year was extended.
    let extended = s.starts_with(['+', '-']);
    let fail = if extended { Iso::Invalid } else { Iso::Legacy };
    let (mut month, mut day) = (1, 1);
    if c.eat(b'-') {
        let Some(m) = c.digits(2) else { return fail };
        month = m;
        if c.eat(b'-') {
            let Some(d) = c.digits(2) else { return fail };
            day = d;
        }
    }
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return fail;
    }
    let date_only = c.done();
    let (mut h, mut mi, mut sec, mut ms) = (0, 0, 0, 0);
    let mut offset_min: Option<i64> = None;
    if !date_only {
        if !(c.eat(b'T') || c.eat(b't')) {
            return fail;
        }
        let (Some(hh), true, Some(mm)) = (c.digits(2), c.eat(b':'), None::<i64>.or_else(|| c.digits(2))) else { return fail };
        h = hh;
        mi = mm;
        if c.eat(b':') {
            let Some(ss) = c.digits(2) else { return fail };
            sec = ss;
            if c.eat(b'.') || c.eat(b',') {
                let st = c.i;
                let mut frac = 0i64;
                while let Some(d) = c.peek().filter(u8::is_ascii_digit) {
                    if c.i - st < 3 {
                        frac = frac * 10 + i64::from(d - b'0');
                    }
                    c.i += 1;
                }
                let n = c.i - st;
                if n == 0 {
                    return fail;
                }
                for _ in n..3 {
                    frac *= 10;
                }
                ms = frac;
            }
        }
        match c.peek() {
            Some(b'Z' | b'z') => {
                c.i += 1;
                offset_min = Some(0);
            }
            Some(sign @ (b'+' | b'-')) => {
                c.i += 1;
                let (Some(oh), true, Some(om)) = (c.digits(2), c.eat(b':'), None::<i64>.or_else(|| c.digits(2))) else { return fail };
                if oh > 23 || om > 59 {
                    return fail;
                }
                let m = oh * 60 + om;
                offset_min = Some(if sign == b'-' { -m } else { m });
            }
            _ => {}
        }
        if !c.done() {
            return fail;
        }
        if mi > 59 || sec > 59 || h > 24 || (h == 24 && (mi, sec, ms) != (0, 0, 0)) {
            return fail;
        }
    }
    let local = from_fields([year as f64, (month - 1) as f64, day as f64, h as f64, mi as f64, sec as f64, ms as f64]);
    let t = match (date_only, offset_min) {
        (true, _) => local,
        (false, Some(off)) => local - off as f64 * MS_PER_MINUTE,
        (false, None) => utc(tz, local),
    };
    Iso::Value(time_clip(t))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok<'a> {
    /// Value and digit count.
    Num(i64, usize),
    Word(&'a str),
    Sym(u8),
}

fn tokenize(s: &str) -> Option<Vec<Tok<'_>>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() || c == b'\xa0' {
            i += 1;
        } else if c == b'(' {
            // A comment, possibly nested: `(Coordinated Universal Time)`.
            let mut depth = 0usize;
            while i < b.len() {
                match b[i] {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        } else if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let digits = &s[st..i];
            if digits.len() > 15 {
                return None;
            }
            out.push(Tok::Num(digits.parse().ok()?, digits.len()));
        } else if c.is_ascii_alphabetic() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'.' && i > st && i + 1 < b.len() && b[i + 1].is_ascii_alphabetic()) {
                i += 1;
            }
            out.push(Tok::Word(&s[st..i]));
        } else if c == b'-' && (i == 0 || b[i - 1].is_ascii_whitespace()) && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            // A minus written apart from what precedes it: a negative year or an offset.
            out.push(Tok::Sym(b'_'));
            i += 1;
        } else if c.is_ascii() {
            out.push(Tok::Sym(c));
            i += 1;
        } else {
            // Non-ASCII text (a localized month name, say) is not understood.
            return None;
        }
    }
    Some(out)
}

const MONTH_NAMES: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
const DAY_NAMES: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

/// A month or weekday name, matched on its first three letters or more.
fn name_index(word: &str, names: &[&str]) -> Option<usize> {
    if word.len() < 3 {
        return None;
    }
    let w = word.trim_end_matches('.').to_ascii_lowercase();
    names.iter().position(|n| n.starts_with(w.as_str()))
}

/// UTC offsets (minutes) of zone abbreviations that pages commonly write.
fn zone_abbreviation(word: &str) -> Option<i64> {
    Some(match word.to_ascii_lowercase().as_str() {
        "z" | "ut" | "utc" | "gmt" => 0,
        "est" => -300,
        "edt" => -240,
        "cst" => -360,
        "cdt" => -300,
        "mst" => -420,
        "mdt" => -360,
        "pst" => -480,
        "pdt" => -420,
        _ => return None,
    })
}

#[derive(Default)]
struct Legacy {
    /// Numbers that make up the date, with their digit counts and whether they had a sign.
    nums: Vec<(i64, usize, bool)>,
    named_month: Option<i64>,
    time: Option<[i64; 4]>,
    pm: Option<bool>,
    offset_min: Option<i64>,
    /// A zone word (`GMT`) was seen, so a following sign starts an offset.
    zone_word: bool,
}

fn parse_legacy(s: &str, tz: &TimeZone) -> f64 {
    legacy(s, tz).unwrap_or(f64::NAN)
}

fn legacy(s: &str, tz: &TimeZone) -> Option<f64> {
    let toks = tokenize(s)?;
    let mut st = Legacy::default();
    let mut seen_number = false;
    let mut i = 0;
    while i < toks.len() {
        match toks[i] {
            Tok::Num(n, digits) => {
                seen_number = true;
                let next = toks.get(i + 1).copied();
                if next == Some(Tok::Sym(b':')) && st.time.is_none() {
                    // h:mm[:ss[.mmm]]
                    let mut t = [n, 0, 0, 0];
                    let mut k = i + 1;
                    for (slot, sep) in [(1, b':'), (2, b':'), (3, b'.')] {
                        if toks.get(k) == Some(&Tok::Sym(sep))
                            && let Some(Tok::Num(v, d)) = toks.get(k + 1).copied()
                        {
                            t[slot] = if slot == 3 {
                                // Fractions of a second: keep three digits.
                                let mut v = v;
                                let mut d = d;
                                while d > 3 {
                                    v /= 10;
                                    d -= 1;
                                }
                                while d < 3 {
                                    v *= 10;
                                    d += 1;
                                }
                                v
                            } else {
                                v
                            };
                            k += 2;
                        } else {
                            break;
                        }
                    }
                    st.time = Some(t);
                    i = k;
                    continue;
                }
                if let Some(Tok::Word(w)) = next
                    && matches!(w.to_ascii_lowercase().as_str(), "am" | "pm" | "a.m" | "p.m")
                    && st.time.is_none()
                {
                    // `10am`
                    st.time = Some([n, 0, 0, 0]);
                    i += 1;
                    continue;
                }
                if digits > 9 {
                    return None;
                }
                st.nums.push((n, digits, false));
                if st.nums.len() > 3 {
                    return None;
                }
                // An ordinal suffix: `1st`, `22nd`.
                if let Some(Tok::Word(w)) = next
                    && matches!(w.to_ascii_lowercase().as_str(), "st" | "nd" | "rd" | "th")
                {
                    i += 1;
                }
                i += 1;
            }
            Tok::Sym(sign @ (b'+' | b'-' | b'_')) if (st.time.is_some() || st.zone_word) && st.offset_min.unwrap_or(0) == 0 => {
                // A UTC offset: +0530, +05:30, -5.
                let Some(Tok::Num(n, digits)) = toks.get(i + 1).copied() else {
                    i += 1;
                    continue;
                };
                let (h, m, used) = if digits >= 3 {
                    (n / 100, n % 100, 2)
                } else if toks.get(i + 2) == Some(&Tok::Sym(b':'))
                    && let Some(Tok::Num(m, _)) = toks.get(i + 3).copied()
                {
                    (n, m, 4)
                } else {
                    (n, 0, 2)
                };
                if h > 24 || m > 59 {
                    return None;
                }
                let off = h * 60 + m;
                let base = st.offset_min.unwrap_or(0);
                st.offset_min = Some(base + if sign == b'+' { off } else { -off });
                st.zone_word = false;
                i += used;
            }
            Tok::Sym(b'_') => {
                // A negative year written after a word: `Jan 01 -0001`.
                if let Some(Tok::Num(n, d)) = toks.get(i + 1).copied()
                    && d >= 4
                {
                    st.nums.push((-n, d, true));
                    seen_number = true;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            Tok::Sym(_) => i += 1,
            Tok::Word(w) => {
                let lw = w.to_ascii_lowercase();
                if let Some(m) = name_index(w, &MONTH_NAMES) {
                    if st.named_month.is_some() {
                        return None;
                    }
                    st.named_month = Some(m as i64);
                } else if name_index(w, &DAY_NAMES).is_some() {
                    // Weekday names carry no information.
                } else if matches!(lw.as_str(), "am" | "a.m") {
                    st.pm = Some(false);
                } else if matches!(lw.as_str(), "pm" | "p.m") {
                    st.pm = Some(true);
                } else if let Some(off) = zone_abbreviation(w) {
                    st.offset_min = Some(off);
                    st.zone_word = true;
                } else if lw == "t" && seen_number {
                    // The ISO date/time separator in a not-quite-ISO string.
                } else if seen_number {
                    return None;
                }
                i += 1;
            }
        }
    }
    finish(st, tz)
}

fn two_digit_year(y: i64, digits: usize) -> i64 {
    if digits <= 2 && (0..100).contains(&y) {
        if y < 50 { 2000 + y } else { 1900 + y }
    } else {
        y
    }
}

fn finish(st: Legacy, tz: &TimeZone) -> Option<f64> {
    let year_like = |&(v, d, signed): &(i64, usize, bool)| signed || d >= 3 || v > 31;
    let (year, month, day) = match (st.named_month, st.nums.as_slice()) {
        (_, []) => return None,
        (Some(m), [a]) => {
            if year_like(a) {
                (a.0, m, 1)
            } else {
                (2001, m, a.0)
            }
        }
        (Some(m), [a, b]) => {
            if year_like(a) {
                (a.0, m, b.0)
            } else {
                (two_digit_year(b.0, b.1), m, a.0)
            }
        }
        (Some(_), _) => return None,
        (None, [a]) => {
            if year_like(a) {
                (a.0, 0, 1)
            } else {
                (2001, a.0 - 1, 1)
            }
        }
        (None, [a, b]) => {
            if year_like(a) {
                (a.0, b.0 - 1, 1)
            } else {
                (2001, a.0 - 1, b.0)
            }
        }
        (None, [a, b, c]) => {
            if year_like(a) {
                (a.0, b.0 - 1, c.0)
            } else {
                (two_digit_year(c.0, c.1), a.0 - 1, b.0)
            }
        }
        (None, _) => return None,
    };
    if !(0..12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let [mut h, mi, sec, ms] = st.time.unwrap_or([0, 0, 0, 0]);
    if let Some(pm) = st.pm {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = match (pm, h) {
            (false, 12) => 0,
            (true, 12) => 12,
            (true, h) => h + 12,
            (false, h) => h,
        };
    }
    if h > 24 || mi > 59 || sec > 59 || (h == 24 && (mi, sec, ms) != (0, 0, 0)) {
        return None;
    }
    let local = from_fields([year as f64, month as f64, day as f64, h as f64, mi as f64, sec as f64, ms as f64]);
    let t = match st.offset_min {
        Some(off) => local - off as f64 * MS_PER_MINUTE,
        None => utc(tz, local),
    };
    let t = time_clip(t);
    (!t.is_nan()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> f64 {
        parse(s, &TimeZone::utc())
    }
    fn ist(s: &str) -> f64 {
        parse(s, &TimeZone::Offset(330))
    }

    #[test]
    fn iso_forms() {
        assert_eq!(p("1970"), 0.0);
        assert_eq!(p("1970-01"), 0.0);
        assert_eq!(p("1970-01-01"), 0.0);
        assert_eq!(p("1970-01-01T00:00Z"), 0.0);
        assert_eq!(p("1970-01-01T00:00:00.5Z"), 500.0);
        assert_eq!(p("1970-01-01T00:00:00.123456Z"), 123.0);
        assert_eq!(p("1970-01-01T05:30:00+05:30"), 0.0);
        assert_eq!(p("+002000-01-01T00:00:00Z"), 946_684_800_000.0);
        assert_eq!(p("-000001-01-01T00:00:00Z"), -62_198_755_200_000.0);
        assert_eq!(p("1970-01-01T24:00:00Z"), 86_400_000.0);
        assert!(p("-000000-01-01T00:00:00Z").is_nan());
        assert!(p("1970-01-01T24:00:01Z").is_nan());
        assert!(p("1970-13-01").is_nan());
        assert!(p("+275760-09-13T00:00:00.001Z").is_nan());
        assert_eq!(p("+275760-09-13T00:00:00.000Z"), 8.64e15);
        // Date-only is UTC; date-time without an offset is local.
        assert_eq!(ist("1970-01-01"), 0.0);
        assert_eq!(ist("1970-01-01T05:30"), 0.0);
    }

    #[test]
    fn string_forms_round_trip() {
        assert_eq!(p("Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)"), 0.0);
        assert_eq!(p("Thu, 01 Jan 1970 00:00:00 GMT"), 0.0);
        assert_eq!(p("Thu Jan 01 1970 05:30:00 GMT+0530 (India Standard Time)"), 0.0);
        assert_eq!(p("Fri Jan 01 -0001 00:00:00 GMT+0000"), -62_198_755_200_000.0);
        assert_eq!(p("Thu Jan 01 1970"), 0.0);
    }

    #[test]
    fn page_formats() {
        let jan2 = 1_577_923_200_000.0; // 2020-01-02T00:00:00Z
        assert_eq!(p("Jan 2, 2020"), jan2);
        assert_eq!(p("January 2, 2020"), jan2);
        assert_eq!(p("2 January 2020"), jan2);
        assert_eq!(p("2020/01/02"), jan2);
        assert_eq!(p("1/2/2020"), jan2);
        assert_eq!(p("01/02/20"), jan2);
        assert_eq!(p("2020-01-02 00:00:00"), jan2);
        assert_eq!(p("Thursday, January 2nd 2020"), jan2);
        assert_eq!(p("Jan 2, 2020 10:30 PM"), jan2 + 22.5 * 3_600_000.0);
        assert_eq!(p("Jan 2, 2020 12:00 AM"), jan2);
        assert_eq!(p("Jan 2 2020 10pm"), jan2 + 22.0 * 3_600_000.0);
        assert_eq!(p("Thu, 2 Jan 2020 10:00:00 -0500"), jan2 + 15.0 * 3_600_000.0);
        assert_eq!(p("Jan 2 2020 10:00:00 EST"), jan2 + 15.0 * 3_600_000.0);
        assert_eq!(p("2020-01-02T10:00:00+0530"), jan2 + 4.5 * 3_600_000.0);
        assert_eq!(ist("2020-01-02 05:30"), jan2);
    }

    #[test]
    fn rejects_junk() {
        for s in ["", "hello", "Jan", "13/45/2020", "2020-01-02 25:00", "1 2 3 4", "Jan 2 2020 13pm", "Jan Feb 2020"] {
            assert!(p(s).is_nan(), "{s:?} should be NaN");
        }
    }
}
