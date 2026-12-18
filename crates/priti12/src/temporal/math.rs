//! Durations and rounding (Temporal §7, §13): units, rounding modes, duration records,
//! ISO calendar date arithmetic, and the relative-rounding algorithms
//! (NudgeToCalendarUnit, NudgeToZonedTime, NudgeToDayOrTime, BubbleRelativeDuration).
//!
//! Time parts are exact `i128` nanoseconds; date parts are `f64` integers, as in the
//! spec's Number-valued duration fields.

use super::iso::*;
use super::calendar::{self, Cal};
use super::tz::{Disambiguation, TimeZone};
use super::{TErr, TRes};

/// Temporal units, largest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

impl Unit {
    pub const ALL: [Unit; 10] = [
        Unit::Year,
        Unit::Month,
        Unit::Week,
        Unit::Day,
        Unit::Hour,
        Unit::Minute,
        Unit::Second,
        Unit::Millisecond,
        Unit::Microsecond,
        Unit::Nanosecond,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn singular(self) -> &'static str {
        ["year", "month", "week", "day", "hour", "minute", "second", "millisecond", "microsecond", "nanosecond"][self as usize]
    }

    pub fn plural(self) -> &'static str {
        [
            "years",
            "months",
            "weeks",
            "days",
            "hours",
            "minutes",
            "seconds",
            "milliseconds",
            "microseconds",
            "nanoseconds",
        ][self as usize]
    }

    pub fn from_name(s: &str) -> Option<Unit> {
        Unit::ALL.into_iter().find(|u| u.singular() == s || u.plural() == s)
    }

    pub fn is_calendar(self) -> bool {
        self <= Unit::Week
    }

    pub fn is_date(self) -> bool {
        self <= Unit::Day
    }

    /// Nanoseconds in one unit (days are 24 hours).
    pub fn ns(self) -> i128 {
        match self {
            Unit::Day => NS_PER_DAY,
            Unit::Hour => 3_600_000_000_000,
            Unit::Minute => 60_000_000_000,
            Unit::Second => 1_000_000_000,
            Unit::Millisecond => 1_000_000,
            Unit::Microsecond => 1_000,
            Unit::Nanosecond => 1,
            _ => 0,
        }
    }

    /// LargerOfTwoTemporalUnits.
    pub fn larger(self, other: Unit) -> Unit {
        self.min(other)
    }

    /// MaximumTemporalDurationRoundingIncrement.
    pub fn max_increment(self) -> Option<u32> {
        match self {
            Unit::Hour => Some(24),
            Unit::Minute | Unit::Second => Some(60),
            Unit::Millisecond | Unit::Microsecond | Unit::Nanosecond => Some(1000),
            _ => None,
        }
    }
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
    pub fn from_name(s: &str) -> Option<RoundingMode> {
        Some(match s {
            "ceil" => RoundingMode::Ceil,
            "floor" => RoundingMode::Floor,
            "expand" => RoundingMode::Expand,
            "trunc" => RoundingMode::Trunc,
            "halfCeil" => RoundingMode::HalfCeil,
            "halfFloor" => RoundingMode::HalfFloor,
            "halfExpand" => RoundingMode::HalfExpand,
            "halfTrunc" => RoundingMode::HalfTrunc,
            "halfEven" => RoundingMode::HalfEven,
            _ => return None,
        })
    }

    /// NegateRoundingMode (for `since`).
    pub fn negate(self) -> RoundingMode {
        match self {
            RoundingMode::Ceil => RoundingMode::Floor,
            RoundingMode::Floor => RoundingMode::Ceil,
            RoundingMode::HalfCeil => RoundingMode::HalfFloor,
            RoundingMode::HalfFloor => RoundingMode::HalfCeil,
            m => m,
        }
    }

    fn unsigned(self, negative: bool) -> Unsigned {
        use RoundingMode::*;
        match (self, negative) {
            (Ceil, false) | (Floor, true) | (Expand, _) => Unsigned::Infinity,
            (Ceil, true) | (Floor, false) | (Trunc, _) => Unsigned::Zero,
            (HalfCeil, false) | (HalfFloor, true) | (HalfExpand, _) => Unsigned::HalfInfinity,
            (HalfCeil, true) | (HalfFloor, false) | (HalfTrunc, _) => Unsigned::HalfZero,
            (HalfEven, _) => Unsigned::HalfEven,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsigned {
    Infinity,
    Zero,
    HalfInfinity,
    HalfZero,
    HalfEven,
}

/// ApplyUnsignedRoundingMode on a magnitude between `r1` and `r1 + 1` (in increments):
/// `num / den` is how far past `r1` it is (0 ≤ num < den). Returns true to round up.
fn round_up(mode: Unsigned, r1_is_odd: bool, num: i128, den: i128) -> bool {
    if num == 0 {
        return false;
    }
    match mode {
        Unsigned::Zero => false,
        Unsigned::Infinity => true,
        _ => {
            let twice = num * 2;
            if twice < den {
                false
            } else if twice > den {
                true
            } else {
                match mode {
                    Unsigned::HalfZero => false,
                    Unsigned::HalfInfinity => true,
                    _ => r1_is_odd,
                }
            }
        }
    }
}

/// RoundNumberToIncrement on an exact integer.
pub fn round_i128(x: i128, increment: i128, mode: RoundingMode) -> i128 {
    let negative = x < 0;
    let a = x.abs();
    let q = a / increment;
    let r = a % increment;
    let up = round_up(mode.unsigned(negative), q % 2 == 1, r, increment);
    let m = if up { q + 1 } else { q } * increment;
    if negative { -m } else { m }
}

/// RoundNumberToIncrement on a Number (integral increments; `x` may be fractional).
pub fn round_f64(x: f64, increment: f64, mode: RoundingMode) -> f64 {
    let q = x / increment;
    let negative = q < 0.0;
    let a = q.abs();
    let r1 = a.floor();
    let frac = a - r1;
    let up = if frac == 0.0 {
        false
    } else {
        match mode.unsigned(negative) {
            Unsigned::Zero => false,
            Unsigned::Infinity => true,
            m => {
                if frac < 0.5 {
                    false
                } else if frac > 0.5 {
                    true
                } else {
                    match m {
                        Unsigned::HalfZero => false,
                        Unsigned::HalfInfinity => true,
                        _ => r1 % 2.0 == 1.0,
                    }
                }
            }
        }
    };
    let m = (if up { r1 + 1.0 } else { r1 }) * increment;
    if negative { -m } else { m + 0.0 }
}

/// maxTimeDuration: 2^53 × 10^9 − 1 ns.
pub const MAX_TIME_DURATION: i128 = 9_007_199_254_740_992 * 1_000_000_000 - 1;

/// A duration's ten Number fields.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Duration {
    pub f: [f64; 10],
}

impl Duration {
    pub fn years(&self) -> f64 {
        self.f[0]
    }
    pub fn months(&self) -> f64 {
        self.f[1]
    }
    pub fn weeks(&self) -> f64 {
        self.f[2]
    }
    pub fn days(&self) -> f64 {
        self.f[3]
    }

    /// DurationSign.
    pub fn sign(&self) -> i32 {
        for v in self.f {
            if v < 0.0 {
                return -1;
            }
            if v > 0.0 {
                return 1;
            }
        }
        0
    }

    pub fn negated(&self) -> Duration {
        let mut d = *self;
        for v in &mut d.f {
            *v = if *v == 0.0 { 0.0 } else { -*v };
        }
        d
    }

    /// DefaultTemporalLargestUnit.
    pub fn default_largest_unit(&self) -> Unit {
        self.f.iter().position(|v| *v != 0.0).map_or(Unit::Nanosecond, |i| Unit::ALL[i])
    }

    /// The time fields (hours … nanoseconds) as an exact nanosecond total, or `None`
    /// when the total cannot be a valid duration.
    pub fn time_ns(&self, with_days: bool) -> Option<i128> {
        let units = [Unit::Day, Unit::Hour, Unit::Minute, Unit::Second, Unit::Millisecond, Unit::Microsecond, Unit::Nanosecond];
        let mut total: i128 = 0;
        for (k, unit) in units.iter().enumerate() {
            if k == 0 && !with_days {
                continue;
            }
            let v = self.f[3 + k];
            // Each field alone must stay below 2^53 seconds for the sum to be valid.
            if v.abs() * (unit.ns() as f64) > 9.1e24 {
                return None;
            }
            total += (v as i128) * unit.ns();
        }
        Some(total)
    }

    /// IsValidDuration.
    pub fn is_valid(&self) -> bool {
        let mut sign = 0.0;
        for v in self.f {
            if !v.is_finite() {
                return false;
            }
            if v != 0.0 {
                let s = v.signum();
                if sign != 0.0 && s != sign {
                    return false;
                }
                sign = s;
            }
        }
        const LIM: f64 = 4_294_967_296.0;
        if self.f[0].abs() >= LIM || self.f[1].abs() >= LIM || self.f[2].abs() >= LIM {
            return false;
        }
        match self.time_ns(true) {
            Some(ns) => ns.abs() <= MAX_TIME_DURATION,
            None => false,
        }
    }

    pub fn date(&self) -> DateDuration {
        DateDuration { years: self.f[0], months: self.f[1], weeks: self.f[2], days: self.f[3] }
    }
}

/// A date duration (years, months, weeks, days).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct DateDuration {
    pub years: f64,
    pub months: f64,
    pub weeks: f64,
    pub days: f64,
}

impl DateDuration {
    pub fn new(years: f64, months: f64, weeks: f64, days: f64) -> Self {
        DateDuration { years, months, weeks, days }
    }

    pub fn sign(&self) -> i32 {
        for v in [self.years, self.months, self.weeks, self.days] {
            if v < 0.0 {
                return -1;
            }
            if v > 0.0 {
                return 1;
            }
        }
        0
    }

    /// CreateDateDurationRecord: validates as a duration.
    pub fn checked(self) -> TRes<DateDuration> {
        let d = Duration { f: [self.years, self.months, self.weeks, self.days, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] };
        if !d.is_valid() {
            return Err(TErr::range("duration out of range"));
        }
        Ok(self)
    }
}

/// An internal duration record: a date duration and an exact time duration.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct InternalDuration {
    pub date: DateDuration,
    pub time: i128,
}

impl InternalDuration {
    /// ToInternalDurationRecord.
    pub fn from_duration(d: &Duration) -> InternalDuration {
        InternalDuration { date: d.date(), time: d.time_ns(false).unwrap_or(0) }
    }

    /// ToInternalDurationRecordWith24HourDays.
    pub fn from_duration_24h(d: &Duration) -> InternalDuration {
        InternalDuration { date: DateDuration::new(d.f[0], d.f[1], d.f[2], 0.0), time: d.time_ns(true).unwrap_or(0) }
    }

    /// InternalDurationSign.
    pub fn sign(&self) -> i32 {
        let s = self.date.sign();
        if s != 0 { s } else { self.time.signum() as i32 }
    }
}

/// Checks a time duration against maxTimeDuration.
pub fn check_time(ns: i128) -> TRes<i128> {
    if ns.abs() > MAX_TIME_DURATION { Err(TErr::range("time duration out of range")) } else { Ok(ns) }
}

/// TemporalDurationFromInternal: balances the time part up to `largest`.
pub fn duration_from_internal(d: &InternalDuration, largest: Unit) -> TRes<Duration> {
    let sign = d.time.signum();
    let mut ns = d.time.abs();
    let (mut days, mut hours, mut minutes, mut seconds, mut ms, mut us) = (0i128, 0i128, 0i128, 0i128, 0i128, 0i128);
    let split = |v: &mut i128, by: i128| -> i128 {
        let q = *v / by;
        *v %= by;
        q
    };
    match largest {
        Unit::Year | Unit::Month | Unit::Week | Unit::Day => {
            us = split(&mut ns, 1000);
            ms = split(&mut us, 1000);
            seconds = split(&mut ms, 1000);
            minutes = split(&mut seconds, 60);
            hours = split(&mut minutes, 60);
            days = split(&mut hours, 24);
        }
        Unit::Hour => {
            us = split(&mut ns, 1000);
            ms = split(&mut us, 1000);
            seconds = split(&mut ms, 1000);
            minutes = split(&mut seconds, 60);
            hours = split(&mut minutes, 60);
        }
        Unit::Minute => {
            us = split(&mut ns, 1000);
            ms = split(&mut us, 1000);
            seconds = split(&mut ms, 1000);
            minutes = split(&mut seconds, 60);
        }
        Unit::Second => {
            us = split(&mut ns, 1000);
            ms = split(&mut us, 1000);
            seconds = split(&mut ms, 1000);
        }
        Unit::Millisecond => {
            us = split(&mut ns, 1000);
            ms = split(&mut us, 1000);
        }
        Unit::Microsecond => {
            us = split(&mut ns, 1000);
        }
        Unit::Nanosecond => {}
    }
    let s = |v: i128| -> f64 {
        let x = (v * sign) as f64;
        x + 0.0
    };
    let out = Duration {
        f: [
            d.date.years,
            d.date.months,
            d.date.weeks,
            d.date.days + s(days),
            s(hours),
            s(minutes),
            s(seconds),
            s(ms),
            s(us),
            s(ns),
        ],
    };
    if !out.is_valid() {
        return Err(TErr::range("duration out of range"));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// ISO calendar arithmetic

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Constrain,
    Reject,
}

/// RegulateISODate.
pub fn regulate_date(y: i64, m: f64, d: f64, overflow: Overflow) -> TRes<IsoDate> {
    match overflow {
        Overflow::Constrain => Ok(constrain_date(y, m, d)),
        Overflow::Reject => {
            if is_valid_date(y, m, d) {
                Ok(IsoDate::new(y, m as u8, d as u8))
            } else {
                Err(TErr::range("date is not valid"))
            }
        }
    }
}

/// CalendarDateAdd for the ISO calendar.
pub fn iso_date_add(date: IsoDate, dur: &DateDuration, overflow: Overflow) -> TRes<IsoDate> {
    let total_months = date.month as f64 + dur.months;
    let y = date.year as f64 + dur.years;
    if y.abs() > 1e9 || total_months.abs() > 1e11 {
        return Err(TErr::range("date out of range"));
    }
    let (y, m) = balance_year_month(y as i64, total_months as i64);
    let intermediate = regulate_date(y, f64::from(m), f64::from(date.day), overflow)?;
    let days = dur.days + 7.0 * dur.weeks;
    if days.abs() > 1e12 || y.abs() > 1_000_000 {
        return Err(TErr::range("date out of range"));
    }
    let result = intermediate.add_days(days as i64);
    if !date_within_limits(result) {
        return Err(TErr::range("date out of range"));
    }
    Ok(result)
}

/// CompareSurpasses.
fn compare_surpasses(sign: i64, y: i64, m: u8, d: u8, two: IsoDate) -> bool {
    if y != two.year {
        return sign * (y - two.year) > 0;
    }
    if m != two.month {
        return sign * (i64::from(m) - i64::from(two.month)) > 0;
    }
    if d != two.day {
        return sign * (i64::from(d) - i64::from(two.day)) > 0;
    }
    false
}

/// ISODateSurpasses (years and months only).
fn surpasses_ym(sign: i64, base: IsoDate, two: IsoDate, years: i64, months: i64) -> bool {
    let (y, m) = balance_year_month(base.year + years, i64::from(base.month) + months);
    compare_surpasses(sign, y, m, base.day, two)
}

/// CalendarDateUntil for the ISO calendar.
pub fn iso_date_until(one: IsoDate, two: IsoDate, largest: Unit) -> DateDuration {
    let sign = -i64::from(cmp(&one, &two));
    if sign == 0 {
        return DateDuration::default();
    }
    let mut years = 0i64;
    let mut months = 0i64;
    if largest == Unit::Year || largest == Unit::Month {
        let mut cand = two.year - one.year;
        if cand != 0 {
            cand -= sign;
        }
        while !surpasses_ym(sign, one, two, cand, 0) {
            years = cand;
            cand += sign;
        }
        let mut cm = sign;
        while !surpasses_ym(sign, one, two, years, cm) {
            months = cm;
            cm += sign;
        }
        if largest == Unit::Month {
            months += years * 12;
            years = 0;
        }
    }
    let (iy, im) = balance_year_month(one.year + years, i64::from(one.month) + months);
    let constrained = constrain_date(iy, f64::from(im), f64::from(one.day));
    let mut days = two.epoch_days() - constrained.epoch_days();
    let mut weeks = 0;
    if largest == Unit::Week {
        weeks = days / 7;
        days %= 7;
    }
    let z = |v: i64| (v as f64) + 0.0;
    DateDuration::new(z(years), z(months), z(weeks), z(days))
}

/// CalendarDateAdd: the ISO-month calendars (ISO 8601, Gregorian, Buddhist, ROC and
/// Japanese) share the ISO arithmetic; the others use NonISODateAdd.
pub fn date_add(cal: Cal, date: IsoDate, dur: &DateDuration, overflow: Overflow) -> TRes<IsoDate> {
    if cal.iso_months() {
        return iso_date_add(date, dur, overflow);
    }
    let big = |v: f64, limit: f64| if v.abs() > limit { Err(TErr::range("date out of range")) } else { Ok(v as i64) };
    let years = big(dur.years, 1e9)?;
    let months = big(dur.months, 1e11)?;
    let weeks = big(dur.weeks, 1e11)?;
    let days = big(dur.days, 1e12)?;
    let start = cal.cal_date(date);
    let r = calendar::arith::add(cal, start, years, months, weeks, days, overflow == Overflow::Constrain)?;
    let result = cal.iso_of(r);
    if !date_within_limits(result) {
        return Err(TErr::range("date out of range"));
    }
    Ok(result)
}

/// CalendarDateUntil.
pub fn date_until(cal: Cal, one: IsoDate, two: IsoDate, largest: Unit) -> TRes<DateDuration> {
    if cal.iso_months() {
        return Ok(iso_date_until(one, two, largest));
    }
    let largest = match largest {
        Unit::Year => calendar::arith::Largest::Year,
        Unit::Month => calendar::arith::Largest::Month,
        Unit::Week => calendar::arith::Largest::Week,
        _ => calendar::arith::Largest::Day,
    };
    let [y, m, w, d] = calendar::arith::until(cal, cal.cal_date(one), cal.cal_date(two), largest)?;
    let z = |v: i64| (v as f64) + 0.0;
    Ok(DateDuration::new(z(y), z(m), z(w), z(d)))
}

/// DifferenceISODateTime.
pub fn difference_date_time(cal: Cal, a: IsoDateTime, b: IsoDateTime, largest: Unit) -> TRes<InternalDuration> {
    let mut time = i128::from(b.time.ns_of_day() - a.time.ns_of_day());
    let time_sign = time.signum() as i8;
    let date_sign = cmp(&b.date, &a.date);
    let mut adjusted = b.date;
    if time_sign != 0 && time_sign == -date_sign {
        adjusted = adjusted.add_days(i64::from(time_sign));
        time -= i128::from(time_sign) * NS_PER_DAY;
    }
    let date_largest = largest.larger(Unit::Day);
    let mut date = date_until(cal, a.date, adjusted, date_largest)?;
    if largest != date_largest {
        time += (date.days as i128) * NS_PER_DAY;
        date.days = 0.0;
    }
    Ok(InternalDuration { date, time })
}

/// A relative-to anchor for rounding: a start date-time, optionally in a time zone.
#[derive(Clone, Copy)]
pub struct Anchor<'a> {
    pub dt: IsoDateTime,
    pub tz: Option<&'a TimeZone>,
    pub cal: Cal,
    /// The anchor's own instant (UTC wall time for a plain anchor). Adding nothing to the
    /// anchor gives this instant back, not the first instant of its wall time.
    pub origin_ns: i128,
}

impl Anchor<'_> {
    fn epoch_ns_of(&self, dt: IsoDateTime) -> TRes<i128> {
        match self.tz {
            None => Ok(dt.utc_epoch_ns()),
            Some(tz) => tz.epoch_ns_for(dt, Disambiguation::Compatible),
        }
    }
}

struct Nudge {
    duration: InternalDuration,
    nudged_ns: i128,
    expanded: bool,
}

/// The calendar window for NudgeToCalendarUnit (ComputeNudgeWindow):
/// (r1, r2, start, end, start_ns, end_ns).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn nudge_window(
    sign: i32,
    d: &InternalDuration,
    anchor: Anchor,
    increment: f64,
    unit: Unit,
    shift: bool,
) -> TRes<(f64, f64, DateDuration, DateDuration, i128, i128)> {
    let s = f64::from(sign);
    let trunc = |v: f64| round_f64(v, increment, RoundingMode::Trunc);
    let extra = if shift { increment * s } else { 0.0 };
    let (r1, r2, start, end) = match unit {
        Unit::Year => {
            let y = trunc(d.date.years) + extra;
            let r2 = y + increment * s;
            (y, r2, DateDuration::new(y, 0.0, 0.0, 0.0), DateDuration::new(r2, 0.0, 0.0, 0.0))
        }
        Unit::Month => {
            let m = trunc(d.date.months) + extra;
            let r2 = m + increment * s;
            (m, r2, DateDuration::new(d.date.years, m, 0.0, 0.0), DateDuration::new(d.date.years, r2, 0.0, 0.0))
        }
        Unit::Week => {
            let a = anchor.dt.date;
            let weeks_start = if anchor.cal.iso_months() {
                let (y1, m1) = balance_year_month(a.year + d.date.years as i64, i64::from(a.month) + d.date.months as i64);
                super::iso::date_from_epoch_days(super::iso::epoch_days(y1, m1, 1) + i64::from(a.day) - 1)
            } else {
                let ym = DateDuration::new(d.date.years, d.date.months, 0.0, 0.0);
                date_add(anchor.cal, a, &ym, Overflow::Constrain)?
            };
            let weeks_end = weeks_start.add_days(d.date.days as i64);
            let until = iso_date_until(weeks_start, weeks_end, Unit::Week);
            let w = trunc(d.date.weeks + until.weeks);
            let r2 = w + increment * s;
            (
                w,
                r2,
                DateDuration::new(d.date.years, d.date.months, w, 0.0),
                DateDuration::new(d.date.years, d.date.months, r2, 0.0),
            )
        }
        _ => {
            let dd = trunc(d.date.days);
            let r2 = dd + increment * s;
            (
                dd,
                r2,
                DateDuration::new(d.date.years, d.date.months, d.date.weeks, dd),
                DateDuration::new(d.date.years, d.date.months, d.date.weeks, r2),
            )
        }
    };
    let start = start.checked()?;
    let end = end.checked()?;
    let start_date = date_add(anchor.cal, anchor.dt.date, &start, Overflow::Constrain)?;
    let end_date = date_add(anchor.cal, anchor.dt.date, &end, Overflow::Constrain)?;
    let at = |dur: &DateDuration, date: IsoDate| {
        if dur.sign() == 0 { Ok(anchor.origin_ns) } else { anchor.epoch_ns_of(IsoDateTime::new(date, anchor.dt.time)) }
    };
    let start_ns = at(&start, start_date)?;
    let end_ns = at(&end, end_date)?;
    Ok((r1, r2, start, end, start_ns, end_ns))
}

/// NudgeToCalendarUnit; also returns the fractional total.
#[allow(clippy::too_many_arguments)]
fn nudge_to_calendar_unit(
    sign: i32,
    d: &InternalDuration,
    dest_ns: i128,
    anchor: Anchor,
    increment: f64,
    unit: Unit,
    mode: RoundingMode,
) -> TRes<(Nudge, f64)> {
    let inside = |a: i128, b: i128| if sign == 1 { a <= dest_ns && dest_ns <= b } else { b <= dest_ns && dest_ns <= a };
    let mut expanded = false;
    let mut w = nudge_window(sign, d, anchor, increment, unit, false)?;
    if !inside(w.4, w.5) {
        w = nudge_window(sign, d, anchor, increment, unit, true)?;
        if !inside(w.4, w.5) {
            return Err(TErr::range("rounding anchor out of range"));
        }
        expanded = true;
    }
    let (r1, r2, start, end, start_ns, end_ns) = w;
    if end_ns == start_ns {
        return Err(TErr::range("rounding anchor out of range"));
    }
    let num = dest_ns - start_ns;
    let den = end_ns - start_ns;
    // total = (r1 × den + num × increment × sign) / den, divided once.
    let total_num = (r1 as i128) * den + num * (increment as i128) * i128::from(sign);
    let total = div_to_f64(total_num, den);
    let expand = if num == den {
        true
    } else {
        let negative = sign < 0;
        let r1_cardinality_odd = ((r1.abs() / increment) as i64) % 2 == 1;
        round_up(mode.unsigned(negative), r1_cardinality_odd, num.abs(), den.abs())
    };
    let _ = r2;
    let (dur, nudged, ex) = if expand { (end, end_ns, true) } else { (start, start_ns, expanded) };
    Ok((Nudge { duration: InternalDuration { date: dur, time: 0 }, nudged_ns: nudged, expanded: ex }, total))
}

/// NudgeToZonedTime.
fn nudge_to_zoned_time(
    sign: i32,
    d: &InternalDuration,
    anchor: Anchor,
    tz: &TimeZone,
    increment: i128,
    unit: Unit,
    mode: RoundingMode,
) -> TRes<Nudge> {
    let start = date_add(anchor.cal, anchor.dt.date, &d.date, Overflow::Constrain)?;
    let start_dt = IsoDateTime::new(start, anchor.dt.time);
    let end_dt = IsoDateTime::new(start.add_days(i64::from(sign)), anchor.dt.time);
    let start_ns = tz.epoch_ns_for(start_dt, Disambiguation::Compatible)?;
    let end_ns = tz.epoch_ns_for(end_dt, Disambiguation::Compatible)?;
    let day_span = end_ns - start_ns;
    let unit_len = unit.ns();
    let mut rounded = check_time(round_i128(d.time, increment * unit_len, mode))?;
    let beyond = rounded - day_span;
    let (day_delta, nudged, expanded);
    if beyond.signum() as i32 != -sign {
        expanded = true;
        day_delta = sign;
        rounded = check_time(round_i128(beyond, increment * unit_len, mode))?;
        nudged = end_ns + rounded;
    } else {
        expanded = false;
        day_delta = 0;
        nudged = start_ns + rounded;
    }
    let date = DateDuration { days: d.date.days + f64::from(day_delta), ..d.date };
    Ok(Nudge { duration: InternalDuration { date, time: rounded }, nudged_ns: nudged, expanded })
}

/// NudgeToDayOrTime.
fn nudge_to_day_or_time(
    d: &InternalDuration,
    dest_ns: i128,
    largest: Unit,
    increment: i128,
    smallest: Unit,
    mode: RoundingMode,
) -> TRes<Nudge> {
    let time = check_time(d.time + (d.date.days as i128) * NS_PER_DAY)?;
    let rounded = check_time(round_i128(time, smallest.ns() * increment, mode))?;
    let diff = rounded - time;
    let whole_days = time / NS_PER_DAY;
    let rounded_whole_days = rounded / NS_PER_DAY;
    let day_delta = rounded_whole_days - whole_days;
    let expanded = day_delta.signum() == time.signum() && day_delta != 0;
    let nudged = dest_ns + diff;
    let mut days = 0.0;
    let mut remainder = rounded;
    if largest.is_date() {
        days = rounded_whole_days as f64;
        remainder = rounded - rounded_whole_days * NS_PER_DAY;
    }
    let date = DateDuration { days: days + 0.0, ..d.date };
    Ok(Nudge { duration: InternalDuration { date, time: remainder }, nudged_ns: nudged, expanded })
}

/// BubbleRelativeDuration.
fn bubble(sign: i32, mut d: InternalDuration, nudged: i128, anchor: Anchor, largest: Unit, smallest: Unit) -> TRes<InternalDuration> {
    if smallest == largest {
        return Ok(d);
    }
    let s = f64::from(sign);
    let mut idx = smallest.index() as isize - 1;
    while idx >= largest.index() as isize {
        let unit = Unit::ALL[idx as usize];
        idx -= 1;
        if unit == Unit::Week && largest != Unit::Week {
            continue;
        }
        let end = match unit {
            Unit::Year => DateDuration::new(d.date.years + s, 0.0, 0.0, 0.0),
            Unit::Month => DateDuration::new(d.date.years, d.date.months + s, 0.0, 0.0),
            _ => DateDuration::new(d.date.years, d.date.months, d.date.weeks + s, 0.0),
        };
        let end_date = date_add(anchor.cal, anchor.dt.date, &end, Overflow::Constrain)?;
        let end_ns = anchor.epoch_ns_of(IsoDateTime::new(end_date, anchor.dt.time))?;
        let beyond = nudged - end_ns;
        if beyond.signum() as i32 != -sign {
            d = InternalDuration { date: end, time: 0 };
        } else {
            break;
        }
    }
    Ok(d)
}

/// RoundRelativeDuration.
#[allow(clippy::too_many_arguments)]
pub fn round_relative(
    d: &InternalDuration,
    dest_ns: i128,
    anchor: Anchor,
    largest: Unit,
    increment: u32,
    smallest: Unit,
    mode: RoundingMode,
) -> TRes<InternalDuration> {
    let irregular = smallest.is_calendar() || (anchor.tz.is_some() && smallest == Unit::Day);
    let sign = if d.sign() < 0 { -1 } else { 1 };
    let nudge = if irregular {
        nudge_to_calendar_unit(sign, d, dest_ns, anchor, f64::from(increment), smallest, mode)?.0
    } else if let Some(tz) = anchor.tz {
        nudge_to_zoned_time(sign, d, anchor, tz, i128::from(increment), smallest, mode)?
    } else {
        nudge_to_day_or_time(d, dest_ns, largest, i128::from(increment), smallest, mode)?
    };
    let mut out = nudge.duration;
    if nudge.expanded && smallest != Unit::Week {
        let start_unit = smallest.larger(Unit::Day);
        out = bubble(sign, out, nudge.nudged_ns, anchor, largest, start_unit)?;
    }
    Ok(out)
}

/// TotalRelativeDuration.
pub fn total_relative(d: &InternalDuration, dest_ns: i128, anchor: Anchor, unit: Unit) -> TRes<f64> {
    if unit.is_calendar() || (anchor.tz.is_some() && unit == Unit::Day) {
        let sign = if d.sign() < 0 { -1 } else { 1 };
        return Ok(nudge_to_calendar_unit(sign, d, dest_ns, anchor, 1.0, unit, RoundingMode::Trunc)?.1);
    }
    let time = check_time(d.time + (d.date.days as i128) * NS_PER_DAY)?;
    Ok(total_time(time, unit))
}

/// TotalTimeDuration: an exact quotient, rounded once to a Number.
pub fn total_time(ns: i128, unit: Unit) -> f64 {
    div_to_f64(ns, unit.ns())
}

/// An exact quotient of two integers, rounded once to the nearest Number.
pub fn div_to_f64(num: i128, den: i128) -> f64 {
    let (num, den) = if den < 0 { (-num, -den) } else { (num, den) };
    let q = num / den;
    let r = num % den;
    if r == 0 {
        return q as f64 + 0.0;
    }
    // Long division to enough decimal digits for a correctly rounded parse.
    let mut frac = String::new();
    let mut rem = r.abs();
    for _ in 0..40 {
        rem *= 10;
        frac.push((b'0' + (rem / den) as u8) as char);
        rem %= den;
        if rem == 0 {
            break;
        }
    }
    if rem != 0 {
        // A sticky digit keeps ties from being mistaken for exact halves.
        frac.push('1');
    }
    let s = format!("{}{}.{}", if num < 0 { "-" } else { "" }, q.abs(), frac);
    s.parse().unwrap_or(0.0)
}

/// RoundTimeDuration.
pub fn round_time(ns: i128, increment: u32, unit: Unit, mode: RoundingMode) -> TRes<i128> {
    check_time(round_i128(ns, i128::from(increment) * unit.ns(), mode))
}

/// AddDurations-style addition of two internal durations' time parts with a check.
pub fn add_time(a: i128, b: i128) -> TRes<i128> {
    check_time(a + b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_modes() {
        let r = |x, m| round_i128(x, 10, m);
        assert_eq!(r(15, RoundingMode::HalfEven), 20);
        assert_eq!(r(25, RoundingMode::HalfEven), 20);
        assert_eq!(r(-15, RoundingMode::HalfCeil), -10);
        assert_eq!(r(-15, RoundingMode::HalfFloor), -20);
        assert_eq!(r(-11, RoundingMode::Ceil), -10);
        assert_eq!(r(-11, RoundingMode::Floor), -20);
        assert_eq!(r(11, RoundingMode::Expand), 20);
        assert_eq!(round_f64(-2.5, 1.0, RoundingMode::HalfExpand), -3.0);
    }

    #[test]
    fn date_differences() {
        let d = iso_date_until(IsoDate::new(2021, 1, 31), IsoDate::new(2021, 2, 28), Unit::Month);
        assert_eq!((d.months, d.days), (0.0, 28.0));
        let d = iso_date_until(IsoDate::new(2020, 2, 29), IsoDate::new(2021, 2, 28), Unit::Year);
        assert_eq!((d.years, d.months, d.days), (0.0, 11.0, 30.0));
        let d = iso_date_until(IsoDate::new(2021, 3, 31), IsoDate::new(2021, 1, 31), Unit::Month);
        assert_eq!((d.months, d.days), (-2.0, 0.0));
        let dt = difference_date_time(
            Cal::Iso,
            IsoDateTime::new(IsoDate::new(2020, 1, 1), Time { hour: 12, ..Time::MIDNIGHT }),
            IsoDateTime::new(IsoDate::new(2020, 1, 2), Time { hour: 6, ..Time::MIDNIGHT }),
            Unit::Day,
        )
        .unwrap();
        assert_eq!((dt.date.days, dt.time), (0.0, 18 * 3_600_000_000_000));
    }

    #[test]
    fn duration_balance() {
        let d = duration_from_internal(&InternalDuration { date: DateDuration::default(), time: 90_061_000_000_001 }, Unit::Day).unwrap();
        assert_eq!(d.f, [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0]);
        assert_eq!(total_time(5_400_000_000_000, Unit::Hour), 1.5);
    }
}
