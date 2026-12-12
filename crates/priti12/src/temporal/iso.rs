//! ISO 8601 calendar arithmetic for Temporal: date and time records, balancing,
//! epoch conversions and the representable range (ECMA-262 Temporal §3, §4, §5, §8).
//!
//! Everything here is pure integer math. Years are `i64` so that intermediate results
//! of adding very large durations never overflow before range checks reject them.

/// Nanoseconds in one (24-hour) day.
pub const NS_PER_DAY: i128 = 86_400_000_000_000;
/// The largest representable epoch nanoseconds (±10^8 days).
pub const NS_MAX_INSTANT: i128 = 8_640_000_000_000_000_000_000;
pub const NS_MIN_INSTANT: i128 = -NS_MAX_INSTANT;

/// A calendar date in the proleptic Gregorian (ISO 8601) calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IsoDate {
    pub year: i64,
    pub month: u8,
    pub day: u8,
}

/// A wall-clock time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Time {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
    pub microsecond: u16,
    pub nanosecond: u16,
}

/// A date and a time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IsoDateTime {
    pub date: IsoDate,
    pub time: Time,
}

pub fn is_leap_year(y: i64) -> bool {
    y.rem_euclid(4) == 0 && (y.rem_euclid(100) != 0 || y.rem_euclid(400) == 0)
}

pub fn days_in_month(y: i64, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

pub fn days_in_year(y: i64) -> u16 {
    if is_leap_year(y) { 366 } else { 365 }
}

/// Days since 1970-01-01 of a (valid) date. Works for any year that fits in i64/400.
pub fn epoch_days(y: i64, m: u8, d: u8) -> i64 {
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` days after 1970-01-01.
pub fn date_from_epoch_days(days: i64) -> IsoDate {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    IsoDate { year: if m <= 2 { y + 1 } else { y }, month: m, day: d }
}

impl IsoDate {
    pub const fn new(year: i64, month: u8, day: u8) -> IsoDate {
        IsoDate { year, month, day }
    }

    pub fn epoch_days(self) -> i64 {
        epoch_days(self.year, self.month, self.day)
    }

    /// Day of week, 1 = Monday … 7 = Sunday.
    pub fn day_of_week(self) -> u8 {
        // 1970-01-01 was a Thursday (4).
        ((self.epoch_days() + 3).rem_euclid(7) + 1) as u8
    }

    pub fn day_of_year(self) -> u16 {
        (self.epoch_days() - epoch_days(self.year, 1, 1) + 1) as u16
    }

    /// ISO week number and week-year.
    pub fn week_of_year(self) -> (u8, i64) {
        let doy = i64::from(self.day_of_year());
        let dow = i64::from(self.day_of_week());
        let week = (doy - dow + 10).div_euclid(7);
        if week < 1 {
            let prev = self.year - 1;
            // Weeks in the previous year.
            return (weeks_in_year(prev), prev);
        }
        if week > i64::from(weeks_in_year(self.year)) {
            return (1, self.year + 1);
        }
        (week as u8, self.year)
    }

    /// Adds `n` days.
    pub fn add_days(self, n: i64) -> IsoDate {
        date_from_epoch_days(self.epoch_days() + n)
    }
}

/// Number of ISO weeks (52 or 53) in week-year `y`.
pub fn weeks_in_year(y: i64) -> u8 {
    let jan1 = IsoDate::new(y, 1, 1).day_of_week();
    if jan1 == 4 || (jan1 == 3 && is_leap_year(y)) { 53 } else { 52 }
}

/// IsValidISODate.
pub fn is_valid_date(y: i64, m: f64, d: f64) -> bool {
    (1.0..=12.0).contains(&m) && d >= 1.0 && d <= f64::from(days_in_month(y, m as u8))
}

/// RegulateISODate with overflow "constrain": clamps month and day.
pub fn constrain_date(y: i64, m: f64, d: f64) -> IsoDate {
    let m = m.clamp(1.0, 12.0) as u8;
    let d = d.clamp(1.0, f64::from(days_in_month(y, m))) as u8;
    IsoDate::new(y, m, d)
}

/// BalanceISOYearMonth.
pub fn balance_year_month(y: i64, m: i64) -> (i64, u8) {
    let m0 = m - 1;
    (y + m0.div_euclid(12), (m0.rem_euclid(12) + 1) as u8)
}

impl Time {
    pub const MIDNIGHT: Time = Time { hour: 0, minute: 0, second: 0, millisecond: 0, microsecond: 0, nanosecond: 0 };
    pub const NOON: Time = Time { hour: 12, minute: 0, second: 0, millisecond: 0, microsecond: 0, nanosecond: 0 };

    /// Nanoseconds since midnight.
    pub fn ns_of_day(self) -> i64 {
        ((i64::from(self.hour) * 60 + i64::from(self.minute)) * 60 + i64::from(self.second)) * 1_000_000_000
            + i64::from(self.millisecond) * 1_000_000
            + i64::from(self.microsecond) * 1_000
            + i64::from(self.nanosecond)
    }

    /// The time `ns` nanoseconds after midnight (`0 <= ns < NS_PER_DAY`).
    pub fn from_ns_of_day(ns: i64) -> Time {
        debug_assert!((0..NS_PER_DAY as i64).contains(&ns));
        let nanosecond = (ns % 1000) as u16;
        let us = ns / 1000;
        let microsecond = (us % 1000) as u16;
        let ms = us / 1000;
        let millisecond = (ms % 1000) as u16;
        let s = ms / 1000;
        Time {
            hour: (s / 3600) as u8,
            minute: ((s / 60) % 60) as u8,
            second: (s % 60) as u8,
            millisecond,
            microsecond,
            nanosecond,
        }
    }

    /// AddTimeDurationToTime: the resulting time and how many days it moved.
    pub fn add_ns(self, ns: i128) -> (i64, Time) {
        balance_time_ns(i128::from(self.ns_of_day()) + ns)
    }
}

/// BalanceTime on a nanosecond total: (days, time of day).
pub fn balance_time_ns(total: i128) -> (i64, Time) {
    let days = total.div_euclid(NS_PER_DAY);
    let rem = total.rem_euclid(NS_PER_DAY) as i64;
    (days as i64, Time::from_ns_of_day(rem))
}

/// IsValidTime on unbalanced numeric fields.
pub fn is_valid_time(f: [f64; 6]) -> bool {
    let max = [23.0, 59.0, 59.0, 999.0, 999.0, 999.0];
    f.iter().zip(max).all(|(v, m)| *v >= 0.0 && *v <= m)
}

/// ConstrainTime.
pub fn constrain_time(f: [f64; 6]) -> Time {
    let c = |v: f64, m: f64| v.clamp(0.0, m);
    Time {
        hour: c(f[0], 23.0) as u8,
        minute: c(f[1], 59.0) as u8,
        second: c(f[2], 59.0) as u8,
        millisecond: c(f[3], 999.0) as u16,
        microsecond: c(f[4], 999.0) as u16,
        nanosecond: c(f[5], 999.0) as u16,
    }
}

/// Time from already-valid numeric fields.
pub fn time_from_fields(f: [f64; 6]) -> Time {
    Time {
        hour: f[0] as u8,
        minute: f[1] as u8,
        second: f[2] as u8,
        millisecond: f[3] as u16,
        microsecond: f[4] as u16,
        nanosecond: f[5] as u16,
    }
}

impl IsoDateTime {
    pub const fn new(date: IsoDate, time: Time) -> Self {
        IsoDateTime { date, time }
    }

    /// GetUTCEpochNanoseconds: this wall-clock reading interpreted as UTC.
    pub fn utc_epoch_ns(self) -> i128 {
        i128::from(self.date.epoch_days()) * NS_PER_DAY + i128::from(self.time.ns_of_day())
    }

    /// The wall-clock date-time `ns` nanoseconds after the epoch (UTC).
    pub fn from_epoch_ns(ns: i128) -> Self {
        let days = ns.div_euclid(NS_PER_DAY) as i64;
        let rem = ns.rem_euclid(NS_PER_DAY) as i64;
        IsoDateTime { date: date_from_epoch_days(days), time: Time::from_ns_of_day(rem) }
    }

    /// Adds a nanosecond amount, rolling the date over.
    pub fn add_ns(self, ns: i128) -> Self {
        let (days, time) = self.time.add_ns(ns);
        IsoDateTime { date: self.date.add_days(days), time }
    }
}

/// IsValidEpochNanoseconds.
pub fn valid_epoch_ns(ns: i128) -> bool {
    (NS_MIN_INSTANT..=NS_MAX_INSTANT).contains(&ns)
}

/// ISODateTimeWithinLimits.
pub fn date_time_within_limits(dt: IsoDateTime) -> bool {
    if dt.date.year.abs() > 300_000 {
        return false;
    }
    let ns = dt.utc_epoch_ns();
    ns > NS_MIN_INSTANT - NS_PER_DAY && ns < NS_MAX_INSTANT + NS_PER_DAY
}

/// ISODateWithinLimits (the date at noon).
pub fn date_within_limits(d: IsoDate) -> bool {
    date_time_within_limits(IsoDateTime::new(d, Time::NOON))
}

/// ISOYearMonthWithinLimits.
pub fn year_month_within_limits(y: i64, m: u8) -> bool {
    if !(-271_821..=275_760).contains(&y) {
        return false;
    }
    !(y == -271_821 && m < 4) && !(y == 275_760 && m > 9)
}

/// CompareISODate / CompareTimeRecord / CompareISODateTime as -1, 0, 1.
pub fn cmp<T: Ord>(a: &T, b: &T) -> i8 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// The month code ("M01" … "M12") of an ISO month.
pub fn month_code(m: u8) -> String {
    format!("M{m:02}")
}

/// Pads a year the way Temporal prints it: 4 digits, or a sign and 6 digits.
pub fn format_year(y: i64) -> String {
    if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_day_round_trip() {
        for d in (-100_000_000i64..=100_000_000).step_by(9_973) {
            let date = date_from_epoch_days(d);
            assert_eq!(date.epoch_days(), d);
        }
        assert_eq!(epoch_days(1970, 1, 1), 0);
        assert_eq!(epoch_days(2000, 3, 1), 11_017);
        assert_eq!(date_from_epoch_days(-1), IsoDate::new(1969, 12, 31));
        assert_eq!(date_from_epoch_days(-100_000_000), IsoDate::new(-271_821, 4, 20));
        assert_eq!(date_from_epoch_days(100_000_000), IsoDate::new(275_760, 9, 13));
    }

    #[test]
    fn weeks_and_days() {
        assert_eq!(IsoDate::new(1970, 1, 1).day_of_week(), 4);
        assert_eq!(IsoDate::new(2024, 12, 30).week_of_year(), (1, 2025));
        assert_eq!(IsoDate::new(2021, 1, 3).week_of_year(), (53, 2020));
        assert_eq!(IsoDate::new(2020, 12, 31).day_of_year(), 366);
    }

    #[test]
    fn time_balance() {
        let (d, t) = balance_time_ns(-1);
        assert_eq!(d, -1);
        assert_eq!(t, Time { hour: 23, minute: 59, second: 59, millisecond: 999, microsecond: 999, nanosecond: 999 });
        assert_eq!(format_year(-1), "-000001");
        assert_eq!(format_year(12345), "+012345");
    }
}
