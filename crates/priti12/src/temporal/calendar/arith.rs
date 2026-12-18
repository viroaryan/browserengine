//! Calendar date arithmetic of ECMA-402 Temporal: `BalanceNonISODate`, `NonISODateAdd`,
//! `NonISODateSurpasses` and `NonISODateUntil`.
//!
//! Adding a duration keeps the month code when adding years (constraining a leap month
//! that the target year lacks), counts months by ordinal, clamps the day to the end of
//! the month, and then adds weeks and days as plain days. `until` finds the largest
//! number of years, then months, then weeks and days that do not pass the target date.
//! The searches start from a safe estimate instead of zero, so long spans cost a few
//! steps rather than one step per unit.

use super::{Cal, CalDate, MonthCode};
use crate::temporal::{TErr, TRes};

/// Arithmetic years beyond this cannot reach a date Temporal represents (about 275,760
/// ISO years from 1970, in any calendar).
const YEAR_LIMIT: i64 = 600_000;

fn out_of_range() -> TErr {
    TErr::range("date outside the supported range")
}

/// Balances an ordinal month that may be outside `1..=monthsInYear` into a year and month.
pub fn balance_month(cal: Cal, mut y: i64, mut m: i64) -> TRes<(i64, u8)> {
    if y.abs() > YEAR_LIMIT || m.abs() > 14 * YEAR_LIMIT {
        return Err(out_of_range());
    }
    match cal {
        // Calendars whose years always have the same number of months.
        Cal::Hebrew | Cal::Chinese | Cal::Dangi => {}
        _ => {
            let n = i64::from(cal.months_in_year(y));
            y += (m - 1).div_euclid(n);
            m = (m - 1).rem_euclid(n) + 1;
            return Ok((y, m as u8));
        }
    }
    if cal == Cal::Hebrew {
        // 235 months in every 19-year cycle.
        let cycles = (m - 1).div_euclid(235);
        y += 19 * cycles;
        m -= 235 * cycles;
    }
    while m <= 0 {
        y -= 1;
        m += i64::from(cal.months_in_year(y));
    }
    loop {
        let n = i64::from(cal.months_in_year(y));
        if m <= n {
            break;
        }
        m -= n;
        y += 1;
        if y > YEAR_LIMIT {
            return Err(out_of_range());
        }
    }
    Ok((y, m as u8))
}

/// `BalanceNonISODate`: a calendar date from a year, an ordinal month and a day that may
/// each be out of range (day 0 is the last day of the previous month).
pub fn balance(cal: Cal, y: i64, m: i64, d: i64) -> TRes<CalDate> {
    let (y, m) = balance_month(cal, y, m)?;
    let dim = i64::from(cal.days_in_month(y, m));
    if (1..=dim).contains(&d) {
        return Ok(CalDate { year: y, month: m, day: d as u8 });
    }
    if d.abs() > 400 * YEAR_LIMIT {
        return Err(out_of_range());
    }
    Ok(cal.from_epoch_days(cal.to_epoch_days(y, m, 1) + d - 1))
}

/// `NonISODateAdd`. `constrain` is the `overflow` option; with `reject` a month code or
/// day that the result month lacks is a RangeError.
pub fn add(cal: Cal, date: CalDate, years: i64, months: i64, weeks: i64, days: i64, constrain: bool) -> TRes<CalDate> {
    let y0 = date.year.checked_add(years).filter(|y| y.abs() <= YEAR_LIMIT).ok_or_else(out_of_range)?;
    let code = cal.month_code(date.year, date.month);
    let m0 = cal
        .ordinal_of(y0, code, constrain)
        .ok_or_else(|| TErr::Range(format!("month code {code} does not exist in year {y0}")))?;
    let end = balance(cal, y0, i64::from(m0) + months + 1, 0)?;
    let day = if date.day <= end.day {
        date.day
    } else if constrain {
        end.day
    } else {
        return Err(TErr::range("day does not exist in the resulting month"));
    };
    let extra = weeks.checked_mul(7).and_then(|w| w.checked_add(days)).ok_or_else(out_of_range)?;
    balance(cal, end.year, i64::from(end.month), i64::from(day) + extra)
}

/// `CompareSurpasses` on the month code.
fn surpasses_by_code(cal: Cal, sign: i64, y: i64, code: MonthCode, day: u8, target: CalDate) -> bool {
    if y != target.year {
        return sign * (y - target.year) > 0;
    }
    let target_code = cal.month_code(target.year, target.month);
    if code != target_code {
        return if sign > 0 { code > target_code } else { code < target_code };
    }
    sign * (i64::from(day) - i64::from(target.day)) > 0
}

/// `CompareSurpasses` on the ordinal month.
fn surpasses_by_ordinal(sign: i64, y: i64, m: u8, day: u8, target: CalDate) -> bool {
    if y != target.year {
        return sign * (y - target.year) > 0;
    }
    if m != target.month {
        return sign * (i64::from(m) - i64::from(target.month)) > 0;
    }
    sign * (i64::from(day) - i64::from(target.day)) > 0
}

/// `NonISODateSurpasses` for a duration of only years and months.
fn surpasses(cal: Cal, sign: i64, one: CalDate, two: CalDate, years: i64, months: i64) -> TRes<bool> {
    let y0 = one.year + years;
    let code = cal.month_code(one.year, one.month);
    if surpasses_by_code(cal, sign, y0, code, one.day, two) {
        return Ok(true);
    }
    let m0 = cal.ordinal_of(y0, code, true).unwrap_or(1);
    let (y, m) = balance_month(cal, y0, i64::from(m0) + months)?;
    Ok(surpasses_by_ordinal(sign, y, m, one.day, two))
}

/// The largest unit of a date difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Largest {
    Year,
    Month,
    Week,
    Day,
}

/// `NonISODateUntil`: the difference from `one` to `two` as years, months, weeks, days.
pub fn until(cal: Cal, one: CalDate, two: CalDate, largest: Largest) -> TRes<[i64; 4]> {
    let ed1 = cal.to_epoch_days(one.year, one.month, one.day);
    let ed2 = cal.to_epoch_days(two.year, two.month, two.day);
    let sign = (ed2 - ed1).signum();
    if sign == 0 {
        return Ok([0; 4]);
    }
    if matches!(largest, Largest::Week | Largest::Day) {
        let diff = ed2 - ed1;
        return Ok(if largest == Largest::Week { [0, 0, diff / 7, diff % 7] } else { [0, 0, 0, diff] });
    }
    let mut years = 0;
    if largest == Largest::Year {
        // Two years short of the year difference never passes the target.
        let dy = two.year - one.year;
        if sign * dy >= 2 {
            years = dy - 2 * sign;
        }
        while !surpasses(cal, sign, one, two, years + sign, 0)? {
            years += sign;
        }
    }
    // Start the month search from a count that cannot pass the target: no month is
    // longer than 31 days.
    let base = add(cal, one, years, 0, 0, 0, true)?;
    let rest = (ed2 - cal.to_epoch_days(base.year, base.month, base.day)).abs();
    let mut months = sign * (rest / 31 - 1).max(0);
    while !surpasses(cal, sign, one, two, years, months + sign)? {
        months += sign;
    }
    let mid = add(cal, one, years, months, 0, 0, true)?;
    let days = ed2 - cal.to_epoch_days(mid.year, mid.month, mid.day);
    Ok([years, months, 0, days])
}
