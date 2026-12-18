//! The calendars of ECMA-402 Temporal (Intl era and month code).
//!
//! Every Temporal date keeps its ISO date; a calendar only changes how that date is
//! read (year, month, month code, day, era) and how calendar units are added. This
//! module turns ISO dates into calendar dates and back, resolves property bags with
//! `era`, `eraYear` and `monthCode`, and implements the calendar date arithmetic of the
//! specification (`NonISODateAdd`, `NonISODateUntil`, `BalanceNonISODate`).
//!
//! The calendars fall in three groups:
//!
//! - ISO months with another year count: `gregory`, `buddhist`, `roc`, `japanese`.
//!   Arithmetic on them is ISO arithmetic.
//! - Arithmetic calendars with a fixed rule: `coptic`, `ethiopic`, `ethioaa`, `indian`,
//!   `persian` (33-year rule with a correction table), `islamic-civil`, `islamic-tbla`,
//!   `hebrew`.
//! - Observational calendars with a year table for the modern range and a rule outside
//!   it: `islamic-umalqura` (table for AH 1300..=1600, civil rule outside) and the
//!   Chinese and Korean lunisolar calendars (`chinese`, `dangi`: tables for 1900..=2100,
//!   a mean-motion model outside).
//!
//! All dates are counted in epoch days (days since 1970-01-01).

pub mod arith;
pub mod chinese;
pub mod data;
pub mod hebrew;

use super::iso::{self, IsoDate};
use super::{TErr, TRes};

/// A calendar supported by Temporal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cal {
    Iso,
    Gregory,
    Buddhist,
    Roc,
    Japanese,
    Coptic,
    Ethiopic,
    Ethioaa,
    Indian,
    Persian,
    IslamicCivil,
    IslamicTbla,
    IslamicUmalqura,
    Hebrew,
    Chinese,
    Dangi,
}

/// Every calendar with its canonical identifier, in the order of
/// `Intl.supportedValuesOf("calendar")`.
pub const ALL: [(Cal, &str); 16] = [
    (Cal::Buddhist, "buddhist"),
    (Cal::Chinese, "chinese"),
    (Cal::Coptic, "coptic"),
    (Cal::Dangi, "dangi"),
    (Cal::Ethioaa, "ethioaa"),
    (Cal::Ethiopic, "ethiopic"),
    (Cal::Gregory, "gregory"),
    (Cal::Hebrew, "hebrew"),
    (Cal::Indian, "indian"),
    (Cal::IslamicCivil, "islamic-civil"),
    (Cal::IslamicTbla, "islamic-tbla"),
    (Cal::IslamicUmalqura, "islamic-umalqura"),
    (Cal::Iso, "iso8601"),
    (Cal::Japanese, "japanese"),
    (Cal::Persian, "persian"),
    (Cal::Roc, "roc"),
];

// Epoch days of the calendar epochs (the first day of year 1).
const COPTIC_EPOCH: i64 = 103_605 - RD_OFFSET;
const ETHIOPIC_EPOCH: i64 = 2_796 - RD_OFFSET;
const PERSIAN_EPOCH: i64 = 226_896 - RD_OFFSET;
const ISLAMIC_CIVIL_EPOCH: i64 = 227_015 - RD_OFFSET;
const ISLAMIC_TBLA_EPOCH: i64 = 227_014 - RD_OFFSET;
/// Rata Die (day 1 = 0001-01-01 proleptic Gregorian) of 1970-01-01, plus one.
pub const RD_OFFSET: i64 = 719_163;
/// Ethiopic years count from the incarnation; the Amete Alem era starts 5500 years earlier.
pub const AMETE_ALEM_OFFSET: i64 = 5500;
/// 1873-01-01, the first day the Japanese calendar names a Meiji era year.
const MEIJI_START: i64 = -35_428;

impl Cal {
    /// The canonical calendar identifier.
    pub fn id(self) -> &'static str {
        ALL.iter().find(|(c, _)| *c == self).map(|(_, s)| *s).unwrap_or("iso8601")
    }

    /// Resolves a calendar identifier: ASCII case-insensitive, with the deprecated
    /// aliases of CLDR. `islamic` and `islamic-rgsa` are not supported by Temporal.
    pub fn from_id(s: &str) -> Option<Cal> {
        if !s.is_ascii() {
            return None;
        }
        let lower = s.to_ascii_lowercase();
        let canon = match lower.as_str() {
            "islamicc" => "islamic-civil",
            "ethiopic-amete-alem" => "ethioaa",
            "gregorian" => "gregory",
            other => other,
        };
        ALL.iter().find(|(_, id)| *id == canon).map(|(c, _)| *c)
    }

    /// Whether the calendar has the twelve ISO months (only the year differs).
    pub fn iso_months(self) -> bool {
        matches!(self, Cal::Iso | Cal::Gregory | Cal::Buddhist | Cal::Roc | Cal::Japanese)
    }

    /// The calendar year of ISO year 0 for the calendars with ISO months.
    fn iso_year_offset(self) -> i64 {
        match self {
            Cal::Buddhist => 543,
            Cal::Roc => -1911,
            _ => 0,
        }
    }

    /// Whether the calendar has eras (`era` and `eraYear` are meaningful).
    pub fn has_eras(self) -> bool {
        !matches!(self, Cal::Iso | Cal::Chinese | Cal::Dangi)
    }

    /// Whether the calendar has leap months (a month code with an `L` suffix).
    pub fn has_leap_months(self) -> bool {
        matches!(self, Cal::Hebrew | Cal::Chinese | Cal::Dangi)
    }

    /// The largest month number of a month code (13 for the 13-month calendars).
    pub fn max_month_number(self) -> u8 {
        match self {
            Cal::Coptic | Cal::Ethiopic | Cal::Ethioaa => 13,
            _ => 12,
        }
    }

    /// Whether `code` names a month of this calendar in some year.
    pub fn valid_month_code(self, code: MonthCode) -> bool {
        if code.num < 1 || code.num > self.max_month_number() {
            return false;
        }
        if !code.leap {
            return true;
        }
        match self {
            Cal::Hebrew => code.num == 5,
            Cal::Chinese | Cal::Dangi => true,
            _ => false,
        }
    }

    /// The months of calendar year `y` (the arithmetic year, which may be zero or negative).
    pub fn year_data(self, y: i64) -> YearData {
        match self {
            Cal::Iso | Cal::Gregory | Cal::Buddhist | Cal::Roc | Cal::Japanese => {
                let iy = y - self.iso_year_offset();
                let mut lens = [0u8; 13];
                for (m, l) in lens.iter_mut().enumerate().take(12) {
                    *l = iso::days_in_month(iy, m as u8 + 1);
                }
                YearData { start: iso::epoch_days(iy, 1, 1), months: 12, lens, leap: 0 }
            }
            Cal::Coptic => coptic_like(COPTIC_EPOCH, y),
            Cal::Ethiopic => coptic_like(ETHIOPIC_EPOCH, y),
            Cal::Ethioaa => coptic_like(ETHIOPIC_EPOCH, y - AMETE_ALEM_OFFSET),
            Cal::Indian => indian_year(y),
            Cal::Persian => persian_year(y),
            Cal::IslamicCivil => islamic_tabular(ISLAMIC_CIVIL_EPOCH, y),
            Cal::IslamicTbla => islamic_tabular(ISLAMIC_TBLA_EPOCH, y),
            Cal::IslamicUmalqura => umalqura_year(y),
            Cal::Hebrew => hebrew::year_data(y),
            Cal::Chinese => chinese::year_data(chinese::Region::China, y),
            Cal::Dangi => chinese::year_data(chinese::Region::Korea, y),
        }
    }

    /// The epoch day of the first day of year `y`, cheaper than [`Cal::year_data`] for
    /// the rule-based calendars.
    pub fn year_start(self, y: i64) -> i64 {
        match self {
            Cal::Coptic => coptic_start(COPTIC_EPOCH, y),
            Cal::Ethiopic => coptic_start(ETHIOPIC_EPOCH, y),
            Cal::Ethioaa => coptic_start(ETHIOPIC_EPOCH, y - AMETE_ALEM_OFFSET),
            Cal::Persian => persian_start(y),
            Cal::IslamicCivil => islamic_start(ISLAMIC_CIVIL_EPOCH, y),
            Cal::IslamicTbla => islamic_start(ISLAMIC_TBLA_EPOCH, y),
            Cal::Hebrew => hebrew::new_year(y),
            _ => self.year_data(y).start,
        }
    }

    /// A year near the one containing epoch day `ed` (at most a few years off).
    fn year_guess(self, ed: i64) -> i64 {
        let iy = iso::date_from_epoch_days(ed).year;
        match self {
            Cal::Iso | Cal::Gregory | Cal::Japanese | Cal::Chinese | Cal::Dangi => iy,
            Cal::Buddhist | Cal::Roc => iy + self.iso_year_offset(),
            Cal::Coptic => (4 * (ed - COPTIC_EPOCH) + 1463).div_euclid(1461),
            Cal::Ethiopic | Cal::Ethioaa => {
                let am = (4 * (ed - ETHIOPIC_EPOCH) + 1463).div_euclid(1461);
                if self == Cal::Ethioaa {
                    am + AMETE_ALEM_OFFSET
                } else {
                    am
                }
            }
            Cal::Indian => iy - 78,
            // 33 Persian years have 12,053 days.
            Cal::Persian => (33 * (ed - PERSIAN_EPOCH)).div_euclid(12_053) + 1,
            Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura => {
                (30 * (ed - ISLAMIC_CIVIL_EPOCH) + 10646).div_euclid(10631)
            }
            Cal::Hebrew => hebrew::year_guess(ed),
        }
    }

    /// The calendar date of an ISO date.
    pub fn from_iso(self, d: IsoDate) -> CalDate {
        if self.iso_months() {
            return CalDate { year: d.year + self.iso_year_offset(), month: d.month, day: d.day };
        }
        self.from_epoch_days(d.epoch_days())
    }

    /// The calendar date of an epoch day.
    pub fn from_epoch_days(self, ed: i64) -> CalDate {
        if self.iso_months() {
            return self.from_iso(iso::date_from_epoch_days(ed));
        }
        let mut y = self.year_guess(ed);
        while self.year_start(y + 1) <= ed {
            y += 1;
        }
        while self.year_start(y) > ed {
            y -= 1;
        }
        let yd = self.year_data(y);
        let mut rest = ed - yd.start;
        let mut m = 1u8;
        while m < yd.months && rest >= i64::from(yd.lens[m as usize - 1]) {
            rest -= i64::from(yd.lens[m as usize - 1]);
            m += 1;
        }
        CalDate { year: y, month: m, day: (rest + 1) as u8 }
    }

    /// The epoch day of a calendar date (the month and day must exist).
    pub fn to_epoch_days(self, y: i64, month: u8, day: u8) -> i64 {
        if self.iso_months() {
            return iso::epoch_days(y - self.iso_year_offset(), month, day);
        }
        self.year_data(y).epoch_days(month, day)
    }

    /// The ISO date of a calendar date (the month and day must exist).
    pub fn to_iso(self, y: i64, month: u8, day: u8) -> IsoDate {
        if self.iso_months() {
            return IsoDate::new(y - self.iso_year_offset(), month, day);
        }
        iso::date_from_epoch_days(self.to_epoch_days(y, month, day))
    }

    /// The number of months in year `y`.
    pub fn months_in_year(self, y: i64) -> u8 {
        if self.iso_months() {
            return 12;
        }
        self.year_data(y).months
    }

    /// The number of days in month `m` (ordinal) of year `y`.
    pub fn days_in_month(self, y: i64, m: u8) -> u8 {
        if self.iso_months() {
            return iso::days_in_month(y - self.iso_year_offset(), m);
        }
        self.year_data(y).lens[m as usize - 1]
    }

    /// The era and era year of a date, for the calendars with eras.
    pub fn era(self, d: CalDate, ed: i64) -> Option<(&'static str, i64)> {
        let y = d.year;
        Some(match self {
            Cal::Iso | Cal::Chinese | Cal::Dangi => return None,
            Cal::Gregory => gregorian_era(y),
            Cal::Japanese => {
                if ed < MEIJI_START {
                    gregorian_era(y)
                } else {
                    let (era, first) = JAPANESE_ERAS
                        .iter()
                        .rev()
                        .find(|(_, start, _)| ed >= *start)
                        .map(|(e, _, f)| (*e, *f))
                        .unwrap_or(("meiji", 1868));
                    (era, y - first + 1)
                }
            }
            Cal::Roc => {
                if y >= 1 {
                    ("roc", y)
                } else {
                    ("broc", 1 - y)
                }
            }
            Cal::Buddhist => ("be", y),
            Cal::Coptic => ("am", y),
            Cal::Ethiopic => {
                if y >= 1 {
                    ("am", y)
                } else {
                    ("aa", y + AMETE_ALEM_OFFSET)
                }
            }
            Cal::Ethioaa => ("aa", y),
            Cal::Hebrew => ("am", y),
            Cal::Indian => ("shaka", y),
            Cal::Persian => ("ap", y),
            Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura => {
                if y >= 1 {
                    ("ah", y)
                } else {
                    ("bh", 1 - y)
                }
            }
        })
    }

    /// The arithmetic year of an era and era year, or `None` when the era does not
    /// belong to the calendar. Era names are case-sensitive.
    pub fn year_of_era(self, era: &str, era_year: i64) -> Option<i64> {
        let era = match (self, era) {
            (Cal::Gregory | Cal::Japanese, "ad") => "ce",
            (Cal::Gregory | Cal::Japanese, "bc") => "bce",
            (_, e) => e,
        };
        Some(match (self, era) {
            (Cal::Gregory | Cal::Japanese, "ce") => era_year,
            (Cal::Gregory | Cal::Japanese, "bce") => 1 - era_year,
            (Cal::Japanese, e) => {
                let (_, _, first) = JAPANESE_ERAS.iter().find(|(n, _, _)| *n == e)?;
                era_year + first - 1
            }
            (Cal::Roc, "roc") => era_year,
            (Cal::Roc, "broc") => 1 - era_year,
            (Cal::Buddhist, "be") => era_year,
            (Cal::Coptic, "am") => era_year,
            (Cal::Ethiopic, "am") => era_year,
            (Cal::Ethiopic, "aa") => era_year - AMETE_ALEM_OFFSET,
            (Cal::Ethioaa, "aa") => era_year,
            (Cal::Hebrew, "am") => era_year,
            (Cal::Indian, "shaka") => era_year,
            (Cal::Persian, "ap") => era_year,
            (Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura, "ah") => era_year,
            (Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura, "bh") => 1 - era_year,
            _ => return None,
        })
    }

    /// The month code of ordinal month `m` in year `y`.
    pub fn month_code(self, y: i64, m: u8) -> MonthCode {
        if !self.has_leap_months() {
            return MonthCode { num: m, leap: false };
        }
        self.year_data(y).month_code(m)
    }

    /// The ordinal month of `code` in year `y`. When the year has no such month, a
    /// leap month is constrained to its neighbour (`M05L` to `M06` in the Hebrew calendar,
    /// `MxxL` to `Mxx` in the Chinese ones), or `None` is returned with `reject`.
    pub fn ordinal_of(self, y: i64, code: MonthCode, constrain: bool) -> Option<u8> {
        if !self.has_leap_months() {
            return if code.leap || code.num > self.months_in_year(y) {
                None
            } else {
                Some(code.num)
            };
        }
        self.year_data(y).ordinal_of(self, code, constrain)
    }

    /// The reference ISO year of a `PlainMonthDay`: the latest ISO year at most 1972 whose
    /// calendar year has the month code and day, searching back at most a few decades.
    /// Returns the ISO date, or `None` when the month never has that day in range.
    pub fn month_day_reference(self, code: MonthCode, day: u8) -> Option<IsoDate> {
        if self == Cal::Iso || self.iso_months() {
            return Some(IsoDate::new(1972, code.num, day));
        }
        // Scan the calendar years that overlap ISO 1972 and earlier, newest first.
        let end = iso::epoch_days(1972, 12, 31);
        let start_year = self.from_epoch_days(end).year;
        for y in (start_year - 400..=start_year).rev() {
            let yd = self.year_data(y);
            let Some(m) = yd.ordinal_of(self, code, false) else { continue };
            if yd.lens[m as usize - 1] < day {
                continue;
            }
            let ed = yd.epoch_days(m, day);
            if ed <= end {
                return Some(iso::date_from_epoch_days(ed));
            }
        }
        None
    }
}

/// The eras of the Japanese calendar from Meiji on: name, first epoch day, first ISO year.
const JAPANESE_ERAS: [(&str, i64, i64); 5] = [
    ("meiji", MEIJI_START, 1868),
    ("taisho", -20_974, 1912),
    ("showa", -15_713, 1926),
    ("heisei", 6_947, 1989),
    ("reiwa", 18_017, 2019),
];

fn gregorian_era(y: i64) -> (&'static str, i64) {
    if y >= 1 {
        ("ce", y)
    } else {
        ("bce", 1 - y)
    }
}

/// A calendar month code: a month number and whether it is a leap month.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MonthCode {
    pub num: u8,
    pub leap: bool,
}

impl MonthCode {
    /// Parses `M01`..`M99` with an optional `L` suffix (not `M00`).
    pub fn parse(s: &str) -> Option<MonthCode> {
        let b = s.as_bytes();
        if (b.len() != 3 && b.len() != 4) || b[0] != b'M' || !b[1].is_ascii_digit() || !b[2].is_ascii_digit() {
            return None;
        }
        let leap = b.len() == 4;
        if leap && b[3] != b'L' {
            return None;
        }
        let num = (b[1] - b'0') * 10 + (b[2] - b'0');
        if num == 0 && !leap {
            return None;
        }
        Some(MonthCode { num, leap })
    }

}

impl std::fmt::Display for MonthCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "M{:02}{}", self.num, if self.leap { "L" } else { "" })
    }
}

/// A date of a calendar: the arithmetic year, the ordinal month (1-based) and the day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CalDate {
    pub year: i64,
    pub month: u8,
    pub day: u8,
}

/// The months of one calendar year.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YearData {
    /// Epoch day of the first day of the year.
    pub start: i64,
    /// Number of months (12 or 13).
    pub months: u8,
    /// Days in each month, by ordinal (unused entries are 0).
    pub lens: [u8; 13],
    /// Ordinal of the leap month, or 0 when the year has none.
    pub leap: u8,
}

impl YearData {
    pub fn days(&self) -> i64 {
        self.lens.iter().map(|&l| i64::from(l)).sum()
    }

    pub fn epoch_days(&self, m: u8, d: u8) -> i64 {
        self.start + self.lens[..m as usize - 1].iter().map(|&l| i64::from(l)).sum::<i64>() + i64::from(d) - 1
    }

    pub fn month_code(&self, m: u8) -> MonthCode {
        if self.leap > 0 && m >= self.leap {
            MonthCode { num: m - 1, leap: m == self.leap }
        } else {
            MonthCode { num: m, leap: false }
        }
    }

    fn ordinal_of(&self, cal: Cal, code: MonthCode, constrain: bool) -> Option<u8> {
        if code.leap {
            if self.leap > 0 && self.leap - 1 == code.num {
                return Some(self.leap);
            }
            if !constrain {
                return None;
            }
            return match cal {
                // Adar I constrains to Adar (M06), the month after it.
                Cal::Hebrew => Some(6),
                _ => self.ordinal_of(cal, MonthCode { num: code.num, leap: false }, true),
            };
        }
        let m = code.num + u8::from(self.leap > 0 && code.num >= self.leap);
        if m > self.months {
            return None;
        }
        Some(m)
    }
}

// ---- Coptic and Ethiopic ----

fn coptic_start(epoch: i64, y: i64) -> i64 {
    epoch + 365 * (y - 1) + y.div_euclid(4)
}

fn coptic_like(epoch: i64, y: i64) -> YearData {
    let mut lens = [30u8; 13];
    lens[12] = if y.rem_euclid(4) == 3 { 6 } else { 5 };
    YearData { start: coptic_start(epoch, y), months: 13, lens, leap: 0 }
}

// ---- Indian national (Saka) ----

fn indian_year(y: i64) -> YearData {
    let g = y + 78;
    let leap = iso::is_leap_year(g);
    let start = iso::epoch_days(g, 3, if leap { 21 } else { 22 });
    let mut lens = [30u8; 13];
    lens[0] = if leap { 31 } else { 30 };
    for l in lens.iter_mut().take(6).skip(1) {
        *l = 31;
    }
    lens[12] = 0;
    YearData { start, months: 12, lens, leap: 0 }
}

// ---- Persian (solar Hijri) ----

fn persian_corrected(y: i64) -> bool {
    i32::try_from(y).map(|y| data::PERSIAN_NON_LEAP.binary_search(&y).is_ok()).unwrap_or(false)
}

fn persian_start(y: i64) -> i64 {
    PERSIAN_EPOCH - 1 + 365 * (y - 1) + (8 * y + 21).div_euclid(33) - i64::from(persian_corrected(y - 1))
}

fn persian_year(y: i64) -> YearData {
    let start = persian_start(y);
    let len = persian_start(y + 1) - start;
    let mut lens = [0u8; 13];
    for (m, l) in lens.iter_mut().enumerate().take(12) {
        *l = if m < 6 { 31 } else { 30 };
    }
    lens[11] = if len == 366 { 30 } else { 29 };
    YearData { start, months: 12, lens, leap: 0 }
}

// ---- Islamic ----

/// Whether year `y` of the tabular Islamic calendar (type II leap rule) is leap.
pub fn islamic_leap(y: i64) -> bool {
    (14 + 11 * y).rem_euclid(30) < 11
}

fn islamic_start(epoch: i64, y: i64) -> i64 {
    epoch + (y - 1) * 354 + (3 + 11 * y).div_euclid(30)
}

fn islamic_tabular(epoch: i64, y: i64) -> YearData {
    let mut lens = [0u8; 13];
    for (m, l) in lens.iter_mut().enumerate().take(12) {
        *l = if m % 2 == 0 { 30 } else { 29 };
    }
    if islamic_leap(y) {
        lens[11] = 30;
    }
    YearData { start: islamic_start(epoch, y), months: 12, lens, leap: 0 }
}

fn umalqura_year(y: i64) -> YearData {
    if !(1300..=1600).contains(&y) {
        return islamic_tabular(ISLAMIC_CIVIL_EPOCH, y);
    }
    let packed = data::UMALQURA[(y - 1300) as usize];
    let mut lens = [0u8; 13];
    for (m, l) in lens.iter_mut().enumerate().take(12) {
        *l = if packed & (1 << m) != 0 { 30 } else { 29 };
    }
    let start = islamic_start(ISLAMIC_CIVIL_EPOCH, y) + i64::from(packed >> 12) - 8;
    YearData { start, months: 12, lens, leap: 0 }
}

/// Error for a month code that names no month of the calendar.
pub fn bad_month_code(code: &str, cal: Cal) -> TErr {
    TErr::Range(format!("month code {code} is not valid for the {} calendar", cal.id()))
}

/// Parses and checks a month code for a calendar (syntax errors are RangeErrors too).
pub fn parse_month_code(cal: Cal, s: &str) -> TRes<MonthCode> {
    let code = MonthCode::parse(s).ok_or_else(|| TErr::Range(format!("invalid month code {s}")))?;
    if !cal.valid_month_code(code) {
        return Err(bad_month_code(s, cal));
    }
    Ok(code)
}

/// What the calendar getters report for one ISO date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateInfo {
    pub era: Option<(&'static str, i64)>,
    pub year: i64,
    pub month: u8,
    pub code: MonthCode,
    pub day: u8,
    pub day_of_year: u16,
    pub days_in_month: u8,
    pub days_in_year: u16,
    pub months_in_year: u8,
    pub in_leap_year: bool,
}

impl Cal {
    /// The calendar view of an ISO date (CalendarISOToDate).
    pub fn info(self, d: IsoDate) -> DateInfo {
        let ed = d.epoch_days();
        if self.iso_months() {
            let cd = self.from_iso(d);
            return DateInfo {
                era: self.era(cd, ed),
                year: cd.year,
                month: d.month,
                code: MonthCode { num: d.month, leap: false },
                day: d.day,
                day_of_year: d.day_of_year(),
                days_in_month: iso::days_in_month(d.year, d.month),
                days_in_year: iso::days_in_year(d.year),
                months_in_year: 12,
                in_leap_year: iso::is_leap_year(d.year),
            };
        }
        let cd = self.from_epoch_days(ed);
        let yd = self.year_data(cd.year);
        DateInfo {
            era: self.era(cd, ed),
            year: cd.year,
            month: cd.month,
            code: yd.month_code(cd.month),
            day: cd.day,
            day_of_year: (ed - yd.start + 1) as u16,
            days_in_month: yd.lens[cd.month as usize - 1],
            days_in_year: yd.days() as u16,
            months_in_year: yd.months,
            in_leap_year: self.leap_year_data(&yd),
        }
    }

    /// Whether a year is a leap year: a 13-month year in the lunisolar calendars, a
    /// 355-day year in the Islamic ones, and a 366-day year elsewhere.
    fn leap_year_data(self, yd: &YearData) -> bool {
        if self.has_leap_months() {
            yd.months == 13
        } else if matches!(self, Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura) {
            yd.days() == 355
        } else {
            yd.days() == 366
        }
    }

    /// The calendar date of an ISO date, by ordinal month.
    pub fn cal_date(self, d: IsoDate) -> CalDate {
        self.from_iso(d)
    }

    /// The ISO date of a calendar date that exists.
    pub fn iso_of(self, d: CalDate) -> IsoDate {
        self.to_iso(d.year, d.month, d.day)
    }

    /// Whether the calendar has an era that can start in the middle of a year (the
    /// Japanese calendar), so that `month`, `monthCode` and `day` can change the era.
    pub fn has_mid_year_eras(self) -> bool {
        self == Cal::Japanese
    }
}

#[cfg(test)]
mod info_tests {
    use super::*;

    #[test]
    fn getters_of_well_known_dates() {
        // 2024-10-03 is 1 Tishri 5785, the first day of a 355-day (complete) common year.
        let h = Cal::Hebrew.info(IsoDate::new(2024, 10, 3));
        assert_eq!((h.year, h.month, h.day, h.day_of_year), (5785, 1, 1, 1));
        assert_eq!((h.months_in_year, h.in_leap_year, h.era), (12, false, Some(("am", 5785))));
        // 2024-03-11 is 1 Adar II 5784 (a leap year): ordinal 7, code M06.
        let h = Cal::Hebrew.info(IsoDate::new(2024, 3, 11));
        assert_eq!((h.year, h.month, h.code, h.day), (5784, 7, MonthCode { num: 6, leap: false }, 1));
        assert!(h.in_leap_year);
        assert_eq!(h.months_in_year, 13);
        // Chinese new year 2023 (leap M02); 2023-03-22 is the first day of the leap month.
        let c = Cal::Chinese.info(IsoDate::new(2023, 3, 22));
        assert_eq!((c.year, c.month, c.code, c.day), (2023, 3, MonthCode { num: 2, leap: true }, 1));
        assert_eq!(c.era, None);
        // The Japanese calendar keeps ISO months; the era follows the date.
        let j = Cal::Japanese.info(IsoDate::new(2019, 4, 30));
        assert_eq!(j.era, Some(("heisei", 31)));
        let j = Cal::Japanese.info(IsoDate::new(2019, 5, 1));
        assert_eq!(j.era, Some(("reiwa", 1)));
        assert_eq!(Cal::Roc.info(IsoDate::new(1911, 12, 31)).era, Some(("broc", 1)));
        let i = Cal::IslamicCivil.info(IsoDate::new(2000, 1, 1));
        assert_eq!(i.era.map(|e| e.0), Some("ah"));
        assert!(i.days_in_year == 354 || i.days_in_year == 355);
    }
}
