//! Time values and calendar math for `Date` (ECMA-262 §21.4.1).
//!
//! A time value is a count of milliseconds since 1970-01-01T00:00:00Z, held in an `f64`
//! that is either NaN or an integer within ±8.64e15. The abstract operations here follow
//! the specification step by step; local time goes through a [`TimeZone`] so that the
//! host's zone, with its daylight-saving rules, is honoured.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::temporal::tz::TimeZone;

pub const MS_PER_SECOND: f64 = 1_000.0;
pub const MS_PER_MINUTE: f64 = 60_000.0;
pub const MS_PER_HOUR: f64 = 3_600_000.0;
pub const MS_PER_DAY: f64 = 86_400_000.0;
/// The largest magnitude a time value can have (±100,000,000 days).
pub const MAX_TIME: f64 = 8.64e15;

/// The current time value, from the host clock.
pub fn now_ms() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as f64,
        // A clock set before 1970.
        Err(e) => -(e.duration().as_millis() as f64),
    }
}

/// TimeClip (§21.4.1.31): NaN outside the range, otherwise the integer part (+0 for -0).
pub fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME {
        return f64::NAN;
    }
    t.trunc() + 0.0
}

/// Days from 1970-01-01 to the proleptic Gregorian date (`month` 1..=12), exact for any
/// year whose day count fits an `i64` (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date (year, month 1..=12, day 1..=31) of a day number.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn is_leap_year(y: i64) -> bool {
    y.rem_euclid(4) == 0 && (y.rem_euclid(100) != 0 || y.rem_euclid(400) == 0)
}

/// Day (§21.4.1.3): the day number of a finite time value.
pub fn day(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
}

/// TimeWithinDay (§21.4.1.4).
pub fn time_within_day(t: f64) -> f64 {
    t.rem_euclid(MS_PER_DAY)
}

/// MakeTime (§21.4.1.27).
pub fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !(hour.is_finite() && min.is_finite() && sec.is_finite() && ms.is_finite()) {
        return f64::NAN;
    }
    hour.trunc() * MS_PER_HOUR + min.trunc() * MS_PER_MINUTE + sec.trunc() * MS_PER_SECOND + ms.trunc()
}

/// MakeDay (§21.4.1.28): `month` is zero-based and may be out of range.
pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !(year.is_finite() && month.is_finite() && date.is_finite()) {
        return f64::NAN;
    }
    let y = year.trunc();
    let m = month.trunc();
    let dt = date.trunc();
    let ym = y + (m / 12.0).floor();
    // Beyond this no date can come back into the ±1e8 day range through `dt`
    // without first exceeding what an f64 counts exactly.
    if !ym.is_finite() || ym.abs() > 1e12 {
        return f64::NAN;
    }
    let mn = m.rem_euclid(12.0);
    let first = days_from_civil(ym as i64, mn as i64 + 1, 1) as f64;
    first + dt - 1.0
}

/// MakeDate (§21.4.1.29).
pub fn make_date(day: f64, time: f64) -> f64 {
    if !(day.is_finite() && time.is_finite()) {
        return f64::NAN;
    }
    let tv = day * MS_PER_DAY + time;
    if tv.is_finite() { tv } else { f64::NAN }
}

/// MakeFullYear (§21.4.1.30): years 0 to 99 mean 1900 to 1999.
pub fn make_full_year(year: f64) -> f64 {
    if year.is_nan() {
        return f64::NAN;
    }
    let t = crate::numconv::to_integer_or_infinity(year);
    if (0.0..=99.0).contains(&t) { 1900.0 + t } else { t }
}

/// The calendar fields of a time value (UTC or local, as the caller computed it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields {
    pub year: i64,
    /// 0 = January.
    pub month: u32,
    /// 1..=31.
    pub date: u32,
    /// 0 = Sunday.
    pub weekday: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub ms: u32,
}

impl Fields {
    /// Splits a finite time value into its fields; `None` for NaN or infinities.
    pub fn of(t: f64) -> Option<Fields> {
        if !t.is_finite() {
            return None;
        }
        let days = day(t) as i64;
        let rem = time_within_day(t) as i64;
        let (year, m, date) = civil_from_days(days);
        Some(Fields {
            year,
            month: m - 1,
            date,
            weekday: (days + 4).rem_euclid(7) as u32,
            hour: (rem / 3_600_000) as u32,
            minute: (rem / 60_000 % 60) as u32,
            second: (rem / 1_000 % 60) as u32,
            ms: (rem % 1_000) as u32,
        })
    }

    /// The fields as numbers in the order MakeDay/MakeTime take them:
    /// year, month, date, hours, minutes, seconds, milliseconds.
    pub fn to_array(self) -> [f64; 7] {
        [
            self.year as f64,
            f64::from(self.month),
            f64::from(self.date),
            f64::from(self.hour),
            f64::from(self.minute),
            f64::from(self.second),
            f64::from(self.ms),
        ]
    }
}

/// A time value from the seven fields (month zero-based), without clipping.
pub fn from_fields(f: [f64; 7]) -> f64 {
    make_date(make_day(f[0], f[1], f[2]), make_time(f[3], f[4], f[5], f[6]))
}

/// The UTC offset of `tz` in milliseconds at the time value `t` (finite).
pub fn offset_ms(tz: &TimeZone, t: f64) -> f64 {
    let ns = (t as i128) * 1_000_000;
    (tz.offset_ns(ns) / 1_000_000) as f64
}

/// LocalTime (§21.4.1.25).
pub fn local_time(tz: &TimeZone, t: f64) -> f64 {
    if !t.is_finite() {
        return t;
    }
    t + offset_ms(tz, t)
}

/// UTC (§21.4.1.26): the time value of a local wall-clock reading. When the reading
/// happens twice (the clocks went back), the earlier instant is used; when it does not
/// happen at all (the clocks went forward), the offset in force before the change is.
pub fn utc(tz: &TimeZone, t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME + 2.0 * MS_PER_DAY {
        return f64::NAN;
    }
    let before = offset_ms(tz, t - MS_PER_DAY);
    let after = offset_ms(tz, t + MS_PER_DAY);
    if before == after {
        return t - before;
    }
    let mut best: Option<f64> = None;
    for o in [before, after] {
        let u = t - o;
        if offset_ms(tz, u) == o {
            best = Some(best.map_or(u, |b: f64| b.min(u)));
        }
    }
    best.unwrap_or(t - before)
}

/// The time value of a UTC date given as full fields, clipped (used by `Date.UTC`).
pub fn clip_fields(f: [f64; 7]) -> f64 {
    time_clip(from_fields(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        for d in [-1_000_000_i64, -719_468, -1, 0, 1, 59, 365, 11_016, 1_000_000] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, i64::from(m), i64::from(dd)), d);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn make_day_normalizes_months() {
        assert_eq!(make_day(1970.0, 0.0, 1.0), 0.0);
        assert_eq!(make_day(1970.0, 12.0, 1.0), 365.0);
        assert_eq!(make_day(1971.0, -12.0, 1.0), 0.0);
        assert_eq!(make_day(1970.0, 0.0, 0.0), -1.0);
        assert!(make_day(f64::INFINITY, 0.0, 1.0).is_nan());
        assert!(make_day(1e300, 0.0, 1.0).is_nan());
        assert!(make_day(1970.0, 1e300, 1.0).is_nan());
    }

    #[test]
    fn fields_split() {
        let f = Fields::of(-1.0).unwrap();
        assert_eq!((f.year, f.month, f.date, f.hour, f.minute, f.second, f.ms), (1969, 11, 31, 23, 59, 59, 999));
        assert_eq!(f.weekday, 3);
        let f = Fields::of(951_782_400_000.0).unwrap(); // 2000-02-29
        assert_eq!((f.year, f.month, f.date, f.weekday), (2000, 1, 29, 2));
        assert!(Fields::of(f64::NAN).is_none());
    }

    #[test]
    fn clip() {
        assert_eq!(time_clip(8.64e15), 8.64e15);
        assert!(time_clip(8.64e15 + 1.0).is_nan());
        assert_eq!(time_clip(-0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(time_clip(1.9), 1.0);
        assert_eq!(make_full_year(99.0), 1999.0);
        assert_eq!(make_full_year(100.0), 100.0);
        assert_eq!(make_full_year(-1.0), -1.0);
    }

    #[test]
    fn local_and_utc_with_dst() {
        let tz = crate::temporal::tz::TimeZone::Named {
            id: "Test/NY".into(),
            primary: "Test/NY".into(),
            zone: crate::temporal::tz::Zone::Rules(std::rc::Rc::new(crate::temporal::tz::ZoneRules {
                transitions: vec![],
                offsets: vec![],
                dst: vec![],
                initial_dst: false,
                initial: -5 * 3600,
                tail: crate::temporal::tz::parse_posix_tz("EST5EDT,M3.2.0,M11.1.0"),
            })),
        };
        // 2021-03-14 02:30 local does not exist: the pre-change offset (-5h) is used.
        let local = from_fields([2021.0, 2.0, 14.0, 2.0, 30.0, 0.0, 0.0]);
        assert_eq!(utc(&tz, local), local + 5.0 * MS_PER_HOUR);
        // 2021-11-07 01:30 local happens twice: the earlier (EDT, -4h) instant.
        let local = from_fields([2021.0, 10.0, 7.0, 1.0, 30.0, 0.0, 0.0]);
        assert_eq!(utc(&tz, local), local + 4.0 * MS_PER_HOUR);
        // Round trip in summer.
        let t = from_fields([2021.0, 6.0, 1.0, 12.0, 0.0, 0.0, 0.0]);
        assert_eq!(local_time(&tz, t), t - 4.0 * MS_PER_HOUR);
        assert_eq!(utc(&tz, local_time(&tz, t)), t);
    }
}
