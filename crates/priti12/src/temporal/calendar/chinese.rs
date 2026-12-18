//! The Chinese and Korean (dangi) lunisolar calendars.
//!
//! A month starts on the local day of a new moon; month numbers follow the twelve major
//! solar terms, and a month that contains no major term is a leap month (`MxxL`, after
//! month `Mxx`). Years are named by their related ISO year (`year` = the ISO year in which
//! the new year falls).
//!
//! For 1900..=2102 the months come from tables of the observed calendars (`data.rs`).
//! Outside that range they come from a mean-motion model: solar terms are spaced by one
//! twelfth of the mean Gregorian year from a reference winter solstice, new moons by the
//! mean synodic month from a reference new moon, both read in the local time of the
//! calendar (China UTC+8, Korea UTC+9, and Beijing mean time before 1900). This is the
//! model ICU4X uses outside its tables, so the results agree with it.

use super::super::iso;
use super::{data, YearData};

/// Whose calendar: China (`chinese`) or Korea (`dangi`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    China,
    Korea,
}

const FIRST_TABLE_YEAR: i64 = 1900;
const LAST_TABLE_YEAR: i64 = 2102;

/// Milliseconds in a day.
const DAY: i128 = 86_400_000;
/// The mean Gregorian year (146,097 days per 400 years), exactly.
const MEAN_YEAR: i128 = DAY * 146_097 / 400;
/// One twelfth of it: the mean spacing of the major solar terms.
const MEAN_TERM: i128 = MEAN_YEAR / 12;
/// The mean synodic month, 29.5305888531 days.
const MEAN_MONTH: i128 = DAY * 295_305_888_531 / 10_000_000_000;

/// The UTC offsets used by the model, in milliseconds.
const UTC_PLUS_8: i128 = DAY * 8 / 24;
const UTC_PLUS_9: i128 = DAY * 9 / 24;
/// Beijing local mean time, UTC+7:45:40 (116°25' E).
const BEIJING_MEAN_TIME: i128 = DAY * 1397 / 180 / 24;

/// UTC moment (ms since 1970) of a date and time of day.
const fn utc_moment(days: i64, hour: i64, minute: i64) -> i128 {
    (days as i128) * DAY + ((hour * 60 + minute) * 60_000) as i128
}

/// The December 1999 solstice, 1999-12-22T07:44Z.
const SOLSTICE_1999: i128 = utc_moment(10_947, 7, 44);
/// The January 2000 new moon, 2000-01-06T18:14Z.
const NEW_MOON_2000: i128 = utc_moment(10_962, 18, 14);

/// The local day of a local moment.
fn day_of(moment: i128) -> i64 {
    moment.div_euclid(DAY) as i64
}

/// The last moment `base + n * period` (any integer `n`) that falls on or before local day `day`.
fn last_on_or_before(day: i64, base: i128, period: i128) -> i128 {
    let limit = (i128::from(day) + 1) * DAY - 1;
    base + (limit - base).div_euclid(period) * period
}

/// The months of the Chinese or Korean year whose new year falls in ISO year `y`.
pub fn year_data(region: Region, y: i64) -> YearData {
    if (FIRST_TABLE_YEAR..=LAST_TABLE_YEAR).contains(&y) {
        let table = match region {
            Region::China => &data::CHINA,
            Region::Korea => &data::KOREA,
        };
        return decode(y, table[(y - FIRST_TABLE_YEAR) as usize]);
    }
    let offset = if y < FIRST_TABLE_YEAR {
        BEIJING_MEAN_TIME
    } else {
        match region {
            Region::China => UTC_PLUS_8,
            Region::Korea => UTC_PLUS_9,
        }
    };
    mean_year(offset, y)
}

/// Unpacks a table entry (see `data.rs`).
fn decode(y: i64, packed: u32) -> YearData {
    let leap = ((packed >> 13) & 0xf) as u8;
    let months = if leap > 0 { 13 } else { 12 };
    let mut lens = [0u8; 13];
    for (i, l) in lens.iter_mut().enumerate().take(months as usize) {
        *l = if packed & (1 << i) != 0 { 30 } else { 29 };
    }
    let start = iso::epoch_days(y, 1, 1) + i64::from(packed >> 17);
    YearData { start, months, lens, leap }
}

/// The year from the mean-motion model, in local time `offset`.
fn mean_year(offset: i128, y: i64) -> YearData {
    // Winter solstice of the previous year: it falls in month 11.
    let mut term = last_on_or_before(iso::epoch_days(y, 1, 1) - 1, SOLSTICE_1999 + offset, MEAN_YEAR);
    let mut moon = last_on_or_before(day_of(term), NEW_MOON_2000 + offset, MEAN_MONTH);
    let mut next = moon + MEAN_MONTH;
    // Number of major terms passed since month 12 of the previous year; the solstice
    // month is -2. Only the first month without a major term in a winter-to-winter span
    // is a leap month.
    let mut terms: i64 = -2;
    let mut had_leap = false;
    let lacks_term = |next: i128, term: i128| day_of(next) <= day_of(term);

    // Skip month 11, month 12 and any leap month among them.
    while terms < 0 || (lacks_term(next, term) && !had_leap) {
        if lacks_term(next, term) && !had_leap {
            had_leap = true;
        } else {
            terms += 1;
            term += MEAN_TERM;
        }
        moon = next;
        next += MEAN_MONTH;
    }
    let start = day_of(moon);
    let mut lens = [0u8; 13];
    let mut leap = 0u8;
    while terms < 12 || (lacks_term(next, term) && !had_leap) {
        let index = terms as usize + usize::from(leap > 0);
        if index < 13 {
            lens[index] = (day_of(next) - day_of(moon)) as u8;
        }
        if lacks_term(next, term) && !had_leap {
            had_leap = true;
            leap = terms as u8 + 1;
        } else {
            terms += 1;
            term += MEAN_TERM;
        }
        moon = next;
        next += MEAN_MONTH;
    }
    YearData { start, months: if leap > 0 { 13 } else { 12 }, lens, leap }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants() {
        assert_eq!(MEAN_YEAR, 31_556_952_000);
        assert_eq!(MEAN_TERM * 12, MEAN_YEAR);
        assert_eq!(MEAN_MONTH, 2_551_442_876);
        assert_eq!(SOLSTICE_1999.div_euclid(DAY), iso::epoch_days(1999, 12, 22) as i128);
        assert_eq!(NEW_MOON_2000.div_euclid(DAY), iso::epoch_days(2000, 1, 6) as i128);
    }

    #[test]
    fn years_are_contiguous_across_the_tables_and_the_model() {
        for region in [Region::China, Region::Korea] {
            for y in -3000..3000 {
                let a = year_data(region, y);
                let b = year_data(region, y + 1);
                assert_eq!(a.start + a.days(), b.start, "{region:?} {y}");
                assert!(a.lens[..a.months as usize].iter().all(|&l| l == 29 || l == 30), "{region:?} {y}");
                let ny = iso::date_from_epoch_days(a.start);
                assert!(ny.year == y && (ny.month == 1 && ny.day >= 15 || ny.month == 2 && ny.day <= 25), "{region:?} {y} {ny:?}");
            }
        }
    }
}
