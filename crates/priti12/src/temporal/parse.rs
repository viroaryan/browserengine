//! Parser for the ISO 8601 / RFC 9557 strings Temporal accepts (Temporal §13.33,
//! "ISO 8601 grammar"): dates, times, date-times with UTC offsets, time-zone and
//! calendar annotations, year-months, month-days, instants, durations and time-zone
//! identifiers.
//!
//! Each `parse_*` function returns `None` for text that is not a valid production;
//! callers turn that into a `RangeError`.

use super::iso::{IsoDate, Time, days_in_month};

/// A UTC offset written in a date-time string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffsetPart {
    /// The `Z` designator.
    Z,
    /// A numeric offset in nanoseconds; `sub_minute` when seconds were written.
    Num { ns: i64, sub_minute: bool },
}

/// The result of parsing any date/time production.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub year: Option<i64>,
    pub month: u8,
    pub day: Option<u8>,
    pub time: Option<Time>,
    pub offset: Option<OffsetPart>,
    /// The time-zone annotation's identifier, as written.
    pub tz: Option<String>,
    /// The first `u-ca` annotation's value, as written.
    pub calendar: Option<String>,
}

impl Parsed {
    pub fn date(&self) -> Option<IsoDate> {
        Some(IsoDate::new(self.year?, self.month, self.day?))
    }
}

struct Cur<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn new(s: &'a str) -> Self {
        Cur { s: s.as_bytes(), i: 0 }
    }
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn peek_at(&self, k: usize) -> Option<u8> {
        self.s.get(self.i + k).copied()
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn eat_any(&mut self, cs: &[u8]) -> Option<u8> {
        let c = self.peek()?;
        if cs.contains(&c) {
            self.i += 1;
            Some(c)
        } else {
            None
        }
    }
    fn done(&self) -> bool {
        self.i >= self.s.len()
    }
    /// Exactly `n` ASCII digits as a number.
    fn digits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..n {
            let c = self.peek_at(k)?;
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + u32::from(c - b'0');
        }
        self.i += n;
        Some(v)
    }
    fn is_digit_at(&self, k: usize) -> bool {
        self.peek_at(k).is_some_and(|c| c.is_ascii_digit())
    }
}

// ---------------------------------------------------------------------------
// Shared pieces

fn year(c: &mut Cur) -> Option<i64> {
    match c.peek()? {
        b'+' | b'-' => {
            let neg = c.peek() == Some(b'-');
            c.i += 1;
            let v = i64::from(c.digits(6)?);
            if neg && v == 0 {
                return None; // -000000 is not a year
            }
            Some(if neg { -v } else { v })
        }
        _ => c.digits(4).map(i64::from),
    }
}

fn month(c: &mut Cur) -> Option<u8> {
    let save = c.i;
    let m = c.digits(2)?;
    if (1..=12).contains(&m) {
        Some(m as u8)
    } else {
        c.i = save;
        None
    }
}

fn day(c: &mut Cur) -> Option<u8> {
    let save = c.i;
    let d = c.digits(2)?;
    if (1..=31).contains(&d) {
        Some(d as u8)
    } else {
        c.i = save;
        None
    }
}

/// Date: `YYYY-MM-DD` or `YYYYMMDD` (with an expanded year allowed in both).
fn date(c: &mut Cur) -> Option<(i64, u8, u8)> {
    let save = c.i;
    let r = (|| {
        let y = year(c)?;
        let ext = c.eat(b'-');
        let m = month(c)?;
        if ext != c.eat(b'-') {
            return None;
        }
        let d = day(c)?;
        if d > days_in_month(y, m) {
            return None;
        }
        Some((y, m, d))
    })();
    if r.is_none() {
        c.i = save;
    }
    r
}

/// A fraction: `.` or `,` and 1 to 9 digits, as nanoseconds of the unit `scale_ns`
/// (the digits padded to 9 places when `scale_ns` is one second).
fn fraction(c: &mut Cur) -> Option<Option<(u64, usize)>> {
    if !matches!(c.peek(), Some(b'.' | b',')) {
        return Some(None);
    }
    c.i += 1;
    let mut v = 0u64;
    let mut n = 0;
    while c.is_digit_at(0) {
        if n == 9 {
            return None;
        }
        v = v * 10 + u64::from(c.peek()? - b'0');
        n += 1;
        c.i += 1;
    }
    if n == 0 {
        return None;
    }
    Some(Some((v, n)))
}

/// Digits of a fraction expanded to nanoseconds (9 places).
fn frac_ns(f: (u64, usize)) -> u64 {
    f.0 * 10u64.pow((9 - f.1) as u32)
}

fn hour(c: &mut Cur) -> Option<u8> {
    let save = c.i;
    let h = c.digits(2)?;
    if h <= 23 {
        Some(h as u8)
    } else {
        c.i = save;
        None
    }
}

fn minute_second(c: &mut Cur) -> Option<u8> {
    let save = c.i;
    let m = c.digits(2)?;
    if m <= 59 {
        Some(m as u8)
    } else {
        c.i = save;
        None
    }
}

/// TimeSpec: `HH`, `HH:MM`, `HH:MM:SS(.fff)`, or the same without colons. Seconds may
/// be 60 (a leap second), which reads as 59.
fn time(c: &mut Cur) -> Option<Time> {
    let save = c.i;
    let r = (|| {
        let h = hour(c)?;
        let mut t = Time { hour: h, ..Time::MIDNIGHT };
        let ext = c.peek() == Some(b':');
        let before_min = c.i;
        if ext {
            c.i += 1;
        }
        let Some(m) = minute_second(c) else {
            c.i = before_min;
            return Some(t);
        };
        t.minute = m;
        let before_sec = c.i;
        if ext && !c.eat(b':') {
            return Some(t);
        }
        if !ext && c.peek() == Some(b':') {
            return None;
        }
        let sec = match c.digits(2) {
            Some(s) if s <= 60 => s,
            _ => {
                c.i = before_sec;
                return Some(t);
            }
        };
        t.second = if sec == 60 { 59 } else { sec as u8 };
        if let Some(f) = fraction(c)? {
            let ns = frac_ns(f);
            t.millisecond = (ns / 1_000_000) as u16;
            t.microsecond = (ns / 1000 % 1000) as u16;
            t.nanosecond = (ns % 1000) as u16;
        }
        Some(t)
    })();
    if r.is_none() {
        c.i = save;
    }
    r
}

/// UTCOffset: `±HH`, `±HH:MM`, `±HHMM`, and with sub-minute precision `±HH:MM:SS(.f)`
/// / `±HHMMSS(.f)`. Returns (nanoseconds, has seconds).
fn utc_offset(c: &mut Cur, sub_minute: bool) -> Option<(i64, bool)> {
    let save = c.i;
    let r = (|| {
        let sign: i64 = match c.eat_any(b"+-")? {
            b'-' => -1,
            _ => 1,
        };
        let h = i64::from(hour(c)?);
        let ext = c.peek() == Some(b':');
        let before = c.i;
        if ext {
            c.i += 1;
        }
        let Some(m) = minute_second(c) else {
            c.i = before;
            if ext {
                return None;
            }
            return Some((sign * h * 3_600_000_000_000, false));
        };
        let mut ns = (h * 60 + i64::from(m)) * 60_000_000_000;
        let mut subm = false;
        let before_sec = c.i;
        let has_sep = ext && c.peek() == Some(b':');
        if (ext && has_sep) || (!ext && c.is_digit_at(0)) {
            if !sub_minute {
                return None;
            }
            if has_sep {
                c.i += 1;
            }
            let Some(s) = minute_second(c) else {
                c.i = before_sec;
                return None;
            };
            ns += i64::from(s) * 1_000_000_000;
            if let Some(f) = fraction(c)? {
                ns += frac_ns(f) as i64;
            }
            subm = true;
        } else if !ext && c.peek() == Some(b':') {
            return None;
        }
        Some((sign * ns, subm))
    })();
    if r.is_none() {
        c.i = save;
    }
    r
}

fn date_time_utc_offset(c: &mut Cur, allow_z: bool) -> Option<Option<OffsetPart>> {
    match c.peek() {
        Some(b'Z' | b'z') => {
            if !allow_z {
                return None;
            }
            c.i += 1;
            Some(Some(OffsetPart::Z))
        }
        Some(b'+' | b'-') => {
            let (ns, sub_minute) = utc_offset(c, true)?;
            Some(Some(OffsetPart::Num { ns, sub_minute }))
        }
        _ => Some(None),
    }
}

fn is_tz_leading(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'.' || c == b'_'
}

/// TimeZoneIANAName: components of `TZLeadingChar TZChar*` joined by `/`.
fn iana_name(c: &mut Cur) -> Option<()> {
    loop {
        let start = c.i;
        if !c.peek().is_some_and(is_tz_leading) {
            return None;
        }
        c.i += 1;
        while c.peek().is_some_and(|b| is_tz_leading(b) || b.is_ascii_digit() || b == b'-' || b == b'+') {
            c.i += 1;
        }
        let comp = &c.s[start..c.i];
        if comp == b"." || comp == b".." {
            return None;
        }
        if !c.eat(b'/') {
            return Some(());
        }
    }
}

/// TimeZoneIdentifier: an offset with minute precision or an IANA-style name.
fn tz_identifier(c: &mut Cur) -> Option<String> {
    let start = c.i;
    if matches!(c.peek(), Some(b'+' | b'-')) {
        utc_offset(c, false)?;
    } else {
        iana_name(c)?;
    }
    Some(String::from_utf8_lossy(&c.s[start..c.i]).into_owned())
}

/// Annotations: an optional time-zone annotation, then `[key=value]` annotations.
/// Records the first calendar; rejects critical unknown keys and a critical calendar
/// that is not the only one.
fn annotations(c: &mut Cur, p: &mut Parsed) -> Option<()> {
    // Time-zone annotation (must come first).
    if c.peek() == Some(b'[') {
        let save = c.i;
        c.i += 1;
        let _critical = c.eat(b'!');
        // A key=value annotation is not a time zone: look ahead for '='.
        let is_key = {
            let mut k = c.i;
            while k < c.s.len() && c.s[k] != b']' && c.s[k] != b'=' {
                k += 1;
            }
            k < c.s.len() && c.s[k] == b'='
        };
        if is_key {
            c.i = save;
        } else {
            let id = tz_identifier(c)?;
            if !c.eat(b']') {
                return None;
            }
            p.tz = Some(id);
        }
    }
    let mut calendars = 0;
    let mut critical_cal = false;
    while c.eat(b'[') {
        let critical = c.eat(b'!');
        let kstart = c.i;
        if !c.peek().is_some_and(|b| b.is_ascii_lowercase() || b == b'_') {
            return None;
        }
        c.i += 1;
        while c.peek().is_some_and(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit() || b == b'-') {
            c.i += 1;
        }
        let key = String::from_utf8_lossy(&c.s[kstart..c.i]).into_owned();
        if !c.eat(b'=') {
            return None;
        }
        let vstart = c.i;
        loop {
            let comp = c.i;
            while c.peek().is_some_and(|b| b.is_ascii_alphanumeric()) {
                c.i += 1;
            }
            if c.i == comp {
                return None;
            }
            if !c.eat(b'-') {
                break;
            }
        }
        let value = String::from_utf8_lossy(&c.s[vstart..c.i]).into_owned();
        if !c.eat(b']') {
            return None;
        }
        if key == "u-ca" {
            if calendars == 0 {
                p.calendar = Some(value);
            }
            calendars += 1;
            critical_cal |= critical;
        } else if critical {
            return None;
        }
    }
    if calendars > 1 && critical_cal {
        return None;
    }
    Some(())
}

/// DateTime: a date, optionally followed by a time and a UTC offset.
fn date_time(c: &mut Cur, p: &mut Parsed, allow_z: bool, time_required: bool) -> Option<()> {
    let (y, m, d) = date(c)?;
    p.year = Some(y);
    p.month = m;
    p.day = Some(d);
    if c.eat_any(b"Tt ").is_some() {
        p.time = Some(time(c)?);
        p.offset = date_time_utc_offset(c, allow_z)?;
    } else if time_required {
        return None;
    }
    Some(())
}

fn finish(c: &Cur) -> Option<()> {
    if c.done() { Some(()) } else { None }
}

// ---------------------------------------------------------------------------
// Entry points

/// TemporalDateTimeString[~Zoned] (PlainDate, PlainDateTime) or [+Zoned] (requires a
/// time-zone annotation; allows `Z`).
pub fn parse_date_time(s: &str, zoned: bool) -> Option<Parsed> {
    let mut c = Cur::new(s);
    let mut p = Parsed::default();
    date_time(&mut c, &mut p, zoned, false)?;
    annotations(&mut c, &mut p)?;
    finish(&c)?;
    if zoned && p.tz.is_none() {
        return None;
    }
    Some(p)
}

/// TemporalInstantString: a date and time with a UTC offset or `Z`.
pub fn parse_instant(s: &str) -> Option<Parsed> {
    let mut c = Cur::new(s);
    let mut p = Parsed::default();
    date_time(&mut c, &mut p, true, true)?;
    p.offset?;
    annotations(&mut c, &mut p)?;
    finish(&c)?;
    Some(p)
}

/// DateSpecYearMonth: `YYYY-MM` or `YYYYMM`.
fn year_month_spec(c: &mut Cur) -> Option<(i64, u8)> {
    let y = year(c)?;
    c.eat(b'-');
    let m = month(c)?;
    Some((y, m))
}

/// DateSpecMonthDay: `--MM-DD`, `MM-DD`, `--MMDD` or `MMDD`.
fn month_day_spec(c: &mut Cur) -> Option<(u8, u8)> {
    if c.peek() == Some(b'-') {
        if !(c.eat(b'-') && c.eat(b'-')) {
            return None;
        }
    }
    let m = month(c)?;
    c.eat(b'-');
    let d = day(c)?;
    if d > days_in_month(1972, m) {
        return None;
    }
    Some((m, d))
}

fn only(s: &str, f: impl Fn(&mut Cur) -> Option<()>) -> bool {
    let mut c = Cur::new(s);
    f(&mut c).is_some() && c.done()
}

/// TemporalTimeString: a time with optional `T`, or a date-time with a time.
pub fn parse_time(s: &str) -> Option<Parsed> {
    // AnnotatedTime with a designator, or without one when not ambiguous.
    let mut c = Cur::new(s);
    let designated = c.eat_any(b"Tt").is_some();
    let mut p = Parsed::default();
    let ok = (|| {
        p.time = Some(time(&mut c)?);
        p.offset = date_time_utc_offset(&mut c, false)?;
        let body_end = c.i;
        annotations(&mut c, &mut p)?;
        finish(&c)?;
        if !designated {
            let body = &s[..body_end];
            if only(body, |c| year_month_spec(c).map(|_| ())) || only(body, |c| month_day_spec(c).map(|_| ())) {
                return None;
            }
        }
        Some(())
    })();
    if ok.is_some() {
        return Some(p);
    }
    let mut c = Cur::new(s);
    let mut p = Parsed::default();
    date_time(&mut c, &mut p, false, true)?;
    annotations(&mut c, &mut p)?;
    finish(&c)?;
    Some(p)
}

/// TemporalYearMonthString. The short form `YYYY-MM` may carry only an ISO calendar.
pub fn parse_year_month(s: &str) -> Option<Parsed> {
    let mut c = Cur::new(s);
    let mut p = Parsed::default();
    let short = (|| {
        let (y, m) = year_month_spec(&mut c)?;
        p.year = Some(y);
        p.month = m;
        annotations(&mut c, &mut p)?;
        finish(&c)
    })();
    if short.is_some() {
        p.day = None;
        return Some(p);
    }
    parse_date_time(s, false)
}

/// TemporalMonthDayString. The short form `MM-DD` may carry only an ISO calendar.
pub fn parse_month_day(s: &str) -> Option<Parsed> {
    let mut c = Cur::new(s);
    let mut p = Parsed::default();
    let short = (|| {
        let (m, d) = month_day_spec(&mut c)?;
        p.month = m;
        p.day = Some(d);
        annotations(&mut c, &mut p)?;
        finish(&c)
    })();
    if short.is_some() {
        p.year = None;
        return Some(p);
    }
    parse_date_time(s, false)
}

/// Whether a year-month / month-day string used the short form (no day / no year).
pub fn is_short_form(p: &Parsed) -> bool {
    p.year.is_none() || p.day.is_none()
}

/// A parsed time-zone identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TzId {
    /// Offset in minutes.
    Offset(i64),
    Name(String),
}

/// ParseTimeZoneIdentifier.
pub fn parse_tz_identifier(s: &str) -> Option<TzId> {
    let mut c = Cur::new(s);
    if matches!(c.peek(), Some(b'+' | b'-')) {
        let (ns, _) = utc_offset(&mut c, false)?;
        finish(&c)?;
        return Some(TzId::Offset(ns / 60_000_000_000));
    }
    iana_name(&mut c)?;
    finish(&c)?;
    Some(TzId::Name(s.to_string()))
}

/// ParseTemporalTimeZoneString: a bare identifier, or a date-time string whose
/// annotation, `Z` or offset names the zone.
pub fn parse_tz_string(s: &str) -> Option<TzId> {
    if let Some(id) = parse_tz_identifier(s) {
        return Some(id);
    }
    let p = parse_date_time(s, true).or_else(|| parse_instant(s)).or_else(|| {
        // A date-time with only an offset (no annotation) also names a zone.
        let mut c = Cur::new(s);
        let mut p = Parsed::default();
        date_time(&mut c, &mut p, true, false)?;
        annotations(&mut c, &mut p)?;
        finish(&c)?;
        Some(p)
    })?;
    if let Some(tz) = p.tz {
        return parse_tz_identifier(&tz);
    }
    match p.offset? {
        OffsetPart::Z => Some(TzId::Name("UTC".into())),
        OffsetPart::Num { ns, sub_minute } => {
            if sub_minute {
                return None;
            }
            Some(TzId::Offset(ns / 60_000_000_000))
        }
    }
}

/// ParseDateTimeUTCOffset: a standalone offset string `±HH:MM(:SS.fff)`, in ns.
pub fn parse_offset_string(s: &str) -> Option<(i64, bool)> {
    let mut c = Cur::new(s);
    let r = utc_offset(&mut c, true)?;
    finish(&c)?;
    Some(r)
}

/// A calendar identifier taken from a string: either a bare identifier or the `u-ca`
/// annotation of any date/time string (ISO 8601 when there is none).
pub fn parse_calendar_string(s: &str) -> Option<String> {
    let parsed = parse_date_time(s, true)
        .or_else(|| parse_date_time(s, false))
        .or_else(|| parse_instant(s))
        .or_else(|| parse_time(s))
        .or_else(|| parse_year_month(s))
        .or_else(|| parse_month_day(s));
    if let Some(p) = parsed {
        return Some(p.calendar.unwrap_or_else(|| "iso8601".into()));
    }
    // A bare calendar type: 3-8 alphanumerics, '-'-separated.
    let ok = !s.is_empty()
        && s.split('-').all(|part| (3..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric()));
    ok.then(|| s.to_string())
}

/// A parsed ISO 8601 duration: sign and the ten fields as numbers (the date fields may
/// be huge; callers validate them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParsedDuration {
    pub fields: [f64; 10],
}

/// TemporalDurationString: `±PnYnMnWnDTnHnMnS` with a fraction on the smallest time unit.
pub fn parse_duration(s: &str) -> Option<ParsedDuration> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut sign = 1.0;
    if let Some(&c) = b.first()
        && (c == b'+' || c == b'-')
    {
        if c == b'-' {
            sign = -1.0;
        }
        i += 1;
    }
    if !matches!(b.get(i), Some(b'P' | b'p')) {
        return None;
    }
    i += 1;
    let mut f = [0f64; 10];
    let mut any = false;
    // Date part: Y, M, W, D in order.
    let date_units = [b'Y', b'M', b'W', b'D'];
    let mut next_date = 0;
    let mut in_time = false;
    let mut next_time = 0;
    let mut frac_seen = false;
    // Nanoseconds contributed by a fraction on hours / minutes / seconds.
    let mut frac_total_ns: u128 = 0;
    let mut frac_unit = 0usize;
    while i < b.len() {
        if matches!(b[i], b'T' | b't') {
            if in_time {
                return None;
            }
            in_time = true;
            i += 1;
            if i == b.len() {
                return None;
            }
            continue;
        }
        if frac_seen {
            return None;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        let digits = &s[start..i];
        let mut frac: Option<(u64, usize)> = None;
        if i < b.len() && (b[i] == b'.' || b[i] == b',') {
            if !in_time {
                return None;
            }
            i += 1;
            let fs = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let n = i - fs;
            if n == 0 || n > 9 {
                return None;
            }
            frac = Some((s[fs..i].parse().ok()?, n));
        }
        let unit = b.get(i)?.to_ascii_uppercase();
        i += 1;
        let value: f64 = digits.parse().ok()?;
        if !in_time {
            let pos = date_units[next_date..].iter().position(|&u| u == unit)? + next_date;
            f[pos] = value;
            next_date = pos + 1;
        } else {
            let units = [b'H', b'M', b'S'];
            let pos = units[next_time..].iter().position(|&u| u == unit)? + next_time;
            f[4 + pos] = value;
            next_time = pos + 1;
            if let Some(fr) = frac {
                frac_seen = true;
                let unit_ns: u128 = [3_600_000_000_000, 60_000_000_000, 1_000_000_000][pos];
                frac_total_ns = u128::from(fr.0) * unit_ns / 10u128.pow(fr.1 as u32);
                frac_unit = pos;
            }
        }
        any = true;
    }
    if !any {
        return None;
    }
    if in_time && next_time == 0 {
        return None;
    }
    if frac_total_ns > 0 {
        // Spread the fraction over the smaller units (minutes after an hour fraction,
        // seconds after a minute fraction, then ms / µs / ns).
        let mut ns = frac_total_ns;
        let unit_of_frac = frac_unit;
        if unit_of_frac == 0 {
            f[5] += (ns / 60_000_000_000) as f64;
            ns %= 60_000_000_000;
        }
        if unit_of_frac <= 1 {
            f[6] += (ns / 1_000_000_000) as f64;
            ns %= 1_000_000_000;
        }
        f[7] += (ns / 1_000_000) as f64;
        f[8] += (ns / 1000 % 1000) as f64;
        f[9] += (ns % 1000) as f64;
    }
    for v in &mut f {
        *v = if *v == 0.0 { 0.0 } else { *v * sign };
    }
    Some(ParsedDuration { fields: f })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_times() {
        let p = parse_date_time("2020-01-02T03:04:05.123456789", false).unwrap();
        assert_eq!(p.date(), Some(IsoDate::new(2020, 1, 2)));
        let t = p.time.unwrap();
        assert_eq!((t.hour, t.minute, t.second, t.millisecond, t.microsecond, t.nanosecond), (3, 4, 5, 123, 456, 789));
        assert!(parse_date_time("2020-01-02T03:04Z", false).is_none());
        assert!(parse_date_time("20200102T0304", false).is_some());
        assert!(parse_date_time("2020-0102", false).is_none());
        assert!(parse_date_time("-000000-01-01", false).is_none());
        assert!(parse_date_time("2021-02-29", false).is_none());
        let p = parse_date_time("2020-01-01T00:00+01:00[Europe/Paris][u-ca=iso8601]", false).unwrap();
        assert_eq!(p.tz.as_deref(), Some("Europe/Paris"));
        assert_eq!(p.calendar.as_deref(), Some("iso8601"));
        assert!(parse_date_time("2020-01-01[!foo=bar]", false).is_none());
        assert!(parse_date_time("2020-01-01[u-ca=iso8601][!u-ca=gregory]", false).is_none());
        assert!(parse_date_time("2020-01-01T23:59:60", false).unwrap().time.unwrap().second == 59);
    }

    #[test]
    fn times_and_ambiguity() {
        assert!(parse_time("12:34").is_some());
        assert!(parse_time("T1214").is_some());
        assert!(parse_time("1214").is_none()); // could be MMDD
        assert!(parse_time("2021-12").is_none()); // could be YYYY-MM
        assert!(parse_time("12:34Z").is_none());
        assert!(parse_time("2020-01-01T12:34").is_some());
        assert!(parse_time("2020-01-01").is_none());
    }

    #[test]
    fn offsets_and_zones() {
        assert_eq!(parse_tz_identifier("+01:30"), Some(TzId::Offset(90)));
        assert_eq!(parse_tz_identifier("-0800"), Some(TzId::Offset(-480)));
        assert!(parse_tz_identifier("+01:00:30").is_none());
        assert_eq!(parse_tz_string("2020-01-01T00:00Z"), Some(TzId::Name("UTC".into())));
        assert_eq!(parse_offset_string("+01:00:30.5"), Some((3_630_500_000_000, true)));
    }

    #[test]
    fn durations() {
        let d = parse_duration("P1Y2M3W4DT5H6M7.123456789S").unwrap();
        assert_eq!(d.fields, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 123.0, 456.0, 789.0]);
        let d = parse_duration("-PT1.5H").unwrap();
        assert_eq!(d.fields[4..6], [-1.0, -30.0]);
        assert!(parse_duration("P").is_none());
        assert!(parse_duration("PT").is_none());
        assert!(parse_duration("P1.5Y").is_none());
        assert!(parse_duration("PT1.5H2M").is_none());
        assert!(parse_duration("P1D1Y").is_none());
        assert!(parse_duration("pt1m").is_some());
    }
}
