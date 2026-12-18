//! Calendar fields for every supported calendar: reading property bags
//! (PrepareCalendarFields), CalendarResolveFields, the `*FromFields` operations,
//! CalendarMergeFields and ISODateToFields.
//!
//! The ISO 8601 calendar keeps its own resolution rules (any year, `month` and
//! `monthCode` are the same thing); the other calendars resolve `era`/`eraYear`,
//! month codes with leap months and ordinal months through [`super::calendar`].

use super::calendar::{Cal, MonthCode};
use super::iso::{self, IsoDate, Time};
use super::js::{to_int_trunc, to_pos_int_trunc, to_time_zone};
use super::math::Overflow;
use super::tz::TimeZone;
use super::{TErr, TRes};
use crate::heap::ObjRef;
use crate::value::Val;
use crate::vm::{Hint, Vm};

/// Which fields PrepareCalendarFields reads. `era` and `eraYear` are read along with
/// `year` for the calendars that have eras.
#[derive(Clone, Copy, Default)]
pub(crate) struct Want {
    pub year: bool,
    pub month: bool,
    pub month_code: bool,
    pub day: bool,
    pub time: bool,
    pub offset: bool,
    pub time_zone: bool,
}

impl Want {
    pub const DATE: Want = Want { year: true, month: true, month_code: true, day: true, ..Want::NONE };
    pub const NONE: Want =
        Want { year: false, month: false, month_code: false, day: false, time: false, offset: false, time_zone: false };
    pub const DATE_TIME: Want = Want { time: true, ..Want::DATE };
}

/// Fields read from a property bag.
#[derive(Clone, Default, Debug)]
pub(crate) struct Fields {
    pub era: Option<String>,
    pub era_year: Option<f64>,
    pub year: Option<f64>,
    pub month: Option<f64>,
    pub month_code: Option<String>,
    pub day: Option<f64>,
    /// hour, minute, second, millisecond, microsecond, nanosecond.
    pub time: [Option<f64>; 6],
    pub offset: Option<(String, i64, bool)>,
    pub time_zone: Option<TimeZone>,
}

impl Fields {
    pub fn time_or_zero(&self) -> [f64; 6] {
        self.time.map(|v| v.unwrap_or(0.0))
    }
}

/// Required fields: a list (missing ones throw), or partial (at least one present).
#[derive(Clone, Copy)]
pub(crate) enum Required {
    None,
    TimeZone,
    Partial,
}

const TIME_KEYS: [&str; 6] = ["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];

/// Every key PrepareCalendarFields can read, sorted by code units.
const ALL_KEYS: [&str; 14] = [
    "day",
    "era",
    "eraYear",
    "hour",
    "microsecond",
    "millisecond",
    "minute",
    "month",
    "monthCode",
    "nanosecond",
    "offset",
    "second",
    "timeZone",
    "year",
];

/// PrepareCalendarFields: reads the wanted fields in code-unit order, converting each
/// right after it is read.
pub(crate) fn prepare_fields(vm: &mut Vm, cal: Cal, bag: ObjRef, want: Want, required: Required) -> Result<Fields, Val> {
    let mut f = Fields::default();
    let mut any = false;
    let eras = want.year && cal.has_eras();
    let o = Val::Object(bag);
    for key in ALL_KEYS {
        let wanted = match key {
            "day" => want.day,
            "era" | "eraYear" => eras,
            "month" => want.month,
            "monthCode" => want.month_code,
            "year" => want.year,
            "offset" => want.offset,
            "timeZone" => want.time_zone,
            _ => want.time,
        };
        if !wanted {
            continue;
        }
        let v = vm.get_v(&o, key)?;
        if v.is_undefined() {
            if key == "timeZone" && matches!(required, Required::TimeZone) {
                return Err(vm.type_error_v("timeZone is required"));
            }
            continue;
        }
        any = true;
        match key {
            "day" => f.day = Some(to_pos_int_trunc(vm, &v)?),
            "era" => {
                let p = vm.to_primitive_v(&v, Hint::String)?;
                if !matches!(p, Val::String(_) | Val::Rope(_)) {
                    return Err(vm.type_error_v("era must be a string"));
                }
                f.era = Some(vm.to_string_v(&p)?.to_string());
            }
            "eraYear" => f.era_year = Some(to_int_trunc(vm, &v)?),
            "month" => f.month = Some(to_pos_int_trunc(vm, &v)?),
            "year" => f.year = Some(to_int_trunc(vm, &v)?),
            "monthCode" => {
                let p = vm.to_primitive_v(&v, Hint::String)?;
                if !matches!(p, Val::String(_) | Val::Rope(_)) {
                    return Err(vm.type_error_v("monthCode must be a string"));
                }
                let s = vm.to_string_v(&p)?.to_string();
                if MonthCode::parse(&s).is_none() {
                    return Err(vm.range_error_v(&format!("invalid monthCode: {s}")));
                }
                f.month_code = Some(s);
            }
            "offset" => {
                let p = vm.to_primitive_v(&v, Hint::String)?;
                if !matches!(p, Val::String(_) | Val::Rope(_)) {
                    return Err(vm.type_error_v("offset must be a string"));
                }
                let s = vm.to_string_v(&p)?.to_string();
                let Some((ns, sub)) = super::parse::parse_offset_string(&s) else {
                    return Err(vm.range_error_v(&format!("invalid offset: {s}")));
                };
                f.offset = Some((s, ns, sub));
            }
            "timeZone" => f.time_zone = Some(to_time_zone(vm, &v)?),
            _ => {
                let k = TIME_KEYS.iter().position(|k| *k == key).unwrap_or(0);
                f.time[k] = Some(to_int_trunc(vm, &v)?);
            }
        }
    }
    if matches!(required, Required::Partial) && !any {
        return Err(vm.type_error_v("at least one recognized property is required"));
    }
    Ok(f)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FieldsType {
    Date,
    YearMonth,
    MonthDay,
}

/// The years a calendar date may have before any conversion is attempted: a little
/// beyond the ISO limits in every calendar, so that the precise check happens on the
/// ISO date and absurd years fail fast.
const CAL_YEAR_LIMIT: f64 = 300_000.0;

/// A resolved calendar date: the arithmetic year, a month code or ordinal month, and the
/// day, all still unregulated.
#[derive(Clone, Copy, Debug)]
struct Resolved {
    year: Option<i64>,
    code: Option<MonthCode>,
    month: Option<f64>,
    day: f64,
}

/// CalendarResolveFields: the type checks for missing fields come first (TypeError),
/// then the range checks (RangeError), for every calendar.
fn resolve(cal: Cal, f: &Fields, ty: FieldsType) -> TRes<Resolved> {
    if cal == Cal::Iso {
        return resolve_iso(f, ty);
    }
    // TypeErrors.
    if f.era.is_some() != f.era_year.is_some() {
        return Err(TErr::type_("era and eraYear must be given together"));
    }
    let has_year = f.year.is_some() || f.era.is_some();
    if ty != FieldsType::MonthDay && !has_year {
        return Err(TErr::type_("year (or era and eraYear) is required"));
    }
    if f.month.is_none() && f.month_code.is_none() {
        return Err(TErr::type_("month or monthCode is required"));
    }
    if ty == FieldsType::MonthDay && f.month.is_some() && !has_year {
        return Err(TErr::type_("monthCode is required (or a year with month)"));
    }
    if ty != FieldsType::YearMonth && f.day.is_none() {
        return Err(TErr::type_("day is required"));
    }
    // RangeErrors.
    let mut year = f.year;
    if let (Some(era), Some(era_year)) = (&f.era, f.era_year) {
        if era_year.abs() > CAL_YEAR_LIMIT {
            return Err(TErr::range("date out of range"));
        }
        let Some(y) = cal.year_of_era(era, era_year as i64) else {
            return Err(TErr::Range(format!("era {era} is not valid for the {} calendar", cal.id())));
        };
        if let Some(given) = year
            && given != y as f64
        {
            return Err(TErr::range("year does not agree with era and eraYear"));
        }
        year = Some(y as f64);
    }
    if let Some(y) = year
        && y.abs() > CAL_YEAR_LIMIT
    {
        return Err(TErr::range("date out of range"));
    }
    let code = match &f.month_code {
        Some(s) => Some(super::calendar::parse_month_code(cal, s)?),
        None => None,
    };
    if let (Some(code), Some(m)) = (code, f.month)
        && let Some(y) = year
    {
        // The ordinal must be the month the code names in this year.
        let ordinal = cal.ordinal_of(y as i64, code, true);
        if ordinal.is_some_and(|o| f64::from(o) != m) && !(code.leap && cal.ordinal_of(y as i64, code, false).is_none()) {
            return Err(TErr::range("month and monthCode do not agree"));
        }
    }
    Ok(Resolved { year: year.map(|y| y as i64), code, month: f.month, day: f.day.unwrap_or(1.0) })
}

/// CalendarResolveFields for the ISO 8601 calendar.
fn resolve_iso(f: &Fields, ty: FieldsType) -> TRes<Resolved> {
    if matches!(ty, FieldsType::Date | FieldsType::YearMonth) && f.year.is_none() {
        return Err(TErr::type_("year is required"));
    }
    if matches!(ty, FieldsType::Date | FieldsType::MonthDay) && f.day.is_none() {
        return Err(TErr::type_("day is required"));
    }
    let Some(code) = &f.month_code else {
        if f.month.is_none() {
            return Err(TErr::type_("month or monthCode is required"));
        }
        return Ok(Resolved { year: iso_year(f.year, ty)?, code: None, month: f.month, day: f.day.unwrap_or(1.0) });
    };
    let parsed = MonthCode::parse(code).filter(|c| !c.leap && (1..=12).contains(&c.num));
    let Some(parsed) = parsed else {
        return Err(TErr::range(&format!("monthCode {code} is not valid for the ISO 8601 calendar")));
    };
    if let Some(m) = f.month
        && m != f64::from(parsed.num)
    {
        return Err(TErr::range("month and monthCode do not agree"));
    }
    Ok(Resolved { year: iso_year(f.year, ty)?, code: Some(parsed), month: f.month, day: f.day.unwrap_or(1.0) })
}

fn iso_year(y: Option<f64>, ty: FieldsType) -> TRes<Option<i64>> {
    match y {
        // A month-day only needs the year's leap status, and the year is not range-checked:
        // any year at the same place in the 400-year cycle will do.
        Some(y) if ty == FieldsType::MonthDay => Ok(Some(2000 + y.rem_euclid(400.0) as i64)),
        Some(y) if y.abs() > 1e9 => Err(TErr::range("year out of range")),
        Some(y) => Ok(Some(y as i64)),
        None => Ok(None),
    }
}

/// Regulates a resolved date with a year into an ISO date (CalendarDateToISO).
fn to_iso_date(cal: Cal, r: &Resolved, overflow: Overflow) -> TRes<IsoDate> {
    let y = r.year.ok_or_else(|| TErr::type_("year is required"))?;
    let constrain = overflow == Overflow::Constrain;
    if cal == Cal::Iso {
        let m = r.code.map(|c| f64::from(c.num)).or(r.month).unwrap_or(1.0);
        return super::math::regulate_date(y, m, r.day, overflow);
    }
    let months = cal.months_in_year(y);
    let month = match r.code {
        Some(code) => cal
            .ordinal_of(y, code, constrain)
            .ok_or_else(|| TErr::Range(format!("month code {code} does not exist in year {y}")))?,
        None => {
            let m = r.month.unwrap_or(1.0);
            if m > f64::from(months) {
                if !constrain {
                    return Err(TErr::range("month out of range"));
                }
                months
            } else {
                m as u8
            }
        }
    };
    let dim = cal.days_in_month(y, month);
    let day = if r.day > f64::from(dim) {
        if !constrain {
            return Err(TErr::range("day out of range"));
        }
        dim
    } else {
        r.day as u8
    };
    Ok(cal.to_iso(y, month, day))
}

/// CalendarDateFromFields.
pub(crate) fn date_from_fields(cal: Cal, f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    let r = resolve(cal, &f, FieldsType::Date)?;
    let d = to_iso_date(cal, &r, overflow)?;
    if !iso::date_within_limits(d) {
        return Err(TErr::range("date out of range"));
    }
    Ok(d)
}

/// CalendarYearMonthFromFields: the first day of the calendar month.
pub(crate) fn year_month_from_fields(cal: Cal, f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    let mut r = resolve(cal, &f, FieldsType::YearMonth)?;
    r.day = 1.0;
    let d = to_iso_date(cal, &r, overflow)?;
    if !iso::year_month_within_limits(d.year, d.month) {
        return Err(TErr::range("year-month out of range"));
    }
    Ok(d)
}

/// CalendarMonthDayFromFields: the reference ISO date of a month and day.
pub(crate) fn month_day_from_fields(cal: Cal, f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    let r = resolve(cal, &f, FieldsType::MonthDay)?;
    if cal == Cal::Iso {
        let y = r.year.unwrap_or(1972);
        let m = r.code.map(|c| f64::from(c.num)).or(r.month).unwrap_or(1.0);
        let d = super::math::regulate_date(y, m, r.day, overflow)?;
        return Ok(IsoDate::new(1972, d.month, d.day));
    }
    let (code, day) = if r.year.is_some() {
        // A year is given: resolve the date in that year, then keep its month and day.
        let d = to_iso_date(cal, &r, overflow)?;
        if !iso::date_within_limits(d) {
            return Err(TErr::range("date out of range"));
        }
        let info = cal.info(d);
        (info.code, f64::from(info.day))
    } else {
        (r.code.expect("resolve requires a monthCode without a year"), r.day)
    };
    month_day_reference(cal, code, day, overflow)
}

/// The largest day a month code can ever have in a calendar.
fn max_day(cal: Cal, code: MonthCode) -> u8 {
    match cal {
        _ if cal.iso_months() => iso::days_in_month(1972, code.num),
        Cal::Coptic | Cal::Ethiopic | Cal::Ethioaa => {
            if code.num == 13 {
                6
            } else {
                30
            }
        }
        Cal::Indian | Cal::Persian => {
            if code.num <= 6 {
                31
            } else {
                30
            }
        }
        // Tevet, Adar (Adar II), Iyar, Tammuz and Elul always have 29 days.
        Cal::Hebrew if !code.leap && matches!(code.num, 4 | 6 | 8 | 10 | 12) => 29,
        // The tabular Islamic calendars give every even month but the last 29 days.
        Cal::IslamicCivil | Cal::IslamicTbla if code.num.is_multiple_of(2) && code.num != 12 => 29,
        _ => 30,
    }
}

/// CalendarMonthDayToISOReferenceDate for a month code and day.
fn month_day_reference(cal: Cal, code: MonthCode, day: f64, overflow: Overflow) -> TRes<IsoDate> {
    let constrain = overflow == Overflow::Constrain;
    let max = max_day(cal, code);
    let day = if day > f64::from(max) {
        if !constrain {
            return Err(TErr::range("day out of range"));
        }
        max
    } else {
        day as u8
    };
    if cal.iso_months() {
        return Ok(IsoDate::new(1972, code.num, day));
    }
    if matches!(cal, Cal::Chinese | Cal::Dangi) {
        return match east_asian_reference_year(cal, code, day) {
            Some(y) => {
                let m = cal.ordinal_of(y, code, false).expect("the reference years have the month");
                let dim = cal.days_in_month(y, m);
                let d = if day > dim {
                    if !constrain {
                        return Err(TErr::range("day out of range"));
                    }
                    dim
                } else {
                    day
                };
                Ok(cal.to_iso(y, m, d))
            }
            // A leap month with no reference year: the ordinary month when constraining.
            None if constrain && code.leap => {
                month_day_reference(cal, MonthCode { num: code.num, leap: false }, f64::from(day), overflow)
            }
            None => Err(TErr::Range(format!("month code {code} with day {day} has no reference year"))),
        };
    }
    cal.month_day_reference(code, day).ok_or_else(|| TErr::Range(format!("month code {code} with day {day} does not exist")))
}

/// The reference year of the Chinese and Korean calendars (the year the day falls in,
/// as a calendar year): the latest date on or before 1972-12-31 that has the month code
/// and day, searching 1900 on; leap months that occur only later take the first later
/// year; `None` for month-days that do not occur in the computable range (they fall back
/// to the ordinary month with `constrain`). Matches the table ICU4X uses.
fn east_asian_reference_year(cal: Cal, code: MonthCode, day: u8) -> Option<i64> {
    let long = day > 29;
    Some(match (code.num, code.leap, long) {
        (1, false, false) => 1972,
        (1, false, true) => 1970,
        (2, false, _) => 1972,
        (2, true, false) => 1947,
        (3, false, false) => 1972,
        (3, false, true) => {
            if cal == Cal::Chinese {
                1966
            } else {
                1968
            }
        }
        (3, true, false) => 1966,
        (3, true, true) => 1955,
        (4, false, false) => 1972,
        (4, false, true) => 1970,
        (4, true, false) => 1963,
        (4, true, true) => 1944,
        (5, false, _) => 1972,
        (5, true, false) => 1971,
        (5, true, true) => 1952,
        (6, false, false) => 1972,
        (6, false, true) => 1971,
        (6, true, false) => 1960,
        (6, true, true) => 1941,
        (7, false, _) => 1972,
        (7, true, false) => 1968,
        (7, true, true) => 1938,
        (8, false, false) => 1972,
        (8, false, true) => 1971,
        (8, true, false) => 1957,
        (9, false, _) => 1972,
        (9, true, false) => 2014,
        (10, false, _) => 1972,
        (10, true, false) => 1984,
        // 1972-12-31 is 1972-M11-26, so later days of M11 come from 1971.
        (11, false, false) if day > 26 => 1971,
        (11, false, false) => 1972,
        (11, false, true) => 1969,
        (11, true, false) => 2033,
        // M12 of calendar year 1971 is the one in ISO 1972.
        (12, false, _) => 1971,
        _ => return None,
    })
}

/// CalendarMergeFields: the fields of `add` replace those of `base`, and fields that
/// would conflict with them are dropped from `base` (CalendarFieldKeysToIgnore).
pub(crate) fn merge_fields(cal: Cal, mut base: Fields, add: Fields) -> Fields {
    if add.month.is_some() || add.month_code.is_some() {
        base.month = None;
        base.month_code = None;
    }
    if cal.has_eras() && (add.era.is_some() || add.era_year.is_some() || add.year.is_some()) {
        base.era = None;
        base.era_year = None;
        base.year = None;
    }
    if cal.has_mid_year_eras() && (add.day.is_some() || add.month.is_some() || add.month_code.is_some()) {
        base.era = None;
        base.era_year = None;
    }
    macro_rules! take {
        ($($f:ident),*) => {
            $(if add.$f.is_some() {
                base.$f = add.$f;
            })*
        };
    }
    take!(era, era_year, year, month, month_code, day, offset, time_zone);
    for k in 0..6 {
        if add.time[k].is_some() {
            base.time[k] = add.time[k];
        }
    }
    base
}

/// ISODateToFields (with the time when given): the arithmetic year, the month code and
/// the day; `month`, `era` and `eraYear` are left for the merged fields to supply.
pub(crate) fn fields_of(cal: Cal, d: IsoDate, t: Option<Time>) -> Fields {
    let info = cal.info(d);
    let mut f = Fields {
        year: Some(info.year as f64),
        month_code: Some(info.code.to_string()),
        day: Some(f64::from(info.day)),
        ..Fields::default()
    };
    if let Some(t) = t {
        f.time = [
            Some(f64::from(t.hour)),
            Some(f64::from(t.minute)),
            Some(f64::from(t.second)),
            Some(f64::from(t.millisecond)),
            Some(f64::from(t.microsecond)),
            Some(f64::from(t.nanosecond)),
        ];
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bag(year: Option<f64>, code: Option<&str>, month: Option<f64>, day: Option<f64>) -> Fields {
        Fields { year, month, month_code: code.map(str::to_string), day, ..Fields::default() }
    }

    #[test]
    fn type_errors_come_before_range_errors() {
        let f = bag(None, Some("M05"), Some(6.0), Some(1.0));
        assert!(matches!(date_from_fields(Cal::Chinese, f, Overflow::Constrain), Err(TErr::Type(_))));
        let f = bag(Some(2020.0), None, None, Some(32.0));
        assert!(matches!(date_from_fields(Cal::Chinese, f, Overflow::Reject), Err(TErr::Type(_))));
        let f = bag(Some(2020.0), Some("M05"), Some(12.0), Some(1.0));
        assert!(matches!(date_from_fields(Cal::Chinese, f, Overflow::Constrain), Err(TErr::Range(_))));
        // A month-day with month but no year is a TypeError before the code conflict.
        let f = bag(None, Some("M04"), Some(5.0), Some(1.0));
        assert!(matches!(month_day_from_fields(Cal::Hebrew, f, Overflow::Constrain), Err(TErr::Type(_))));
    }

    #[test]
    fn hebrew_leap_month_constrains_to_adar() {
        // 5785 is a common year: Adar I (M05L) constrains to Adar (M06).
        let f = bag(Some(5785.0), Some("M05L"), None, Some(1.0));
        let d = date_from_fields(Cal::Hebrew, f.clone(), Overflow::Constrain).unwrap();
        assert_eq!(Cal::Hebrew.info(d).code, MonthCode { num: 6, leap: false });
        assert!(date_from_fields(Cal::Hebrew, f, Overflow::Reject).is_err());
    }

    #[test]
    fn eras_resolve_to_years() {
        let f = Fields { era: Some("bce".into()), era_year: Some(44.0), ..bag(None, Some("M03"), None, Some(15.0)) };
        let d = date_from_fields(Cal::Gregory, f, Overflow::Reject).unwrap();
        assert_eq!(d, IsoDate::new(-43, 3, 15));
        let f = Fields { era: Some("xyz".into()), era_year: Some(1.0), ..bag(None, None, Some(1.0), Some(1.0)) };
        assert!(matches!(date_from_fields(Cal::Gregory, f, Overflow::Reject), Err(TErr::Range(_))));
        let f = Fields { era: Some("ce".into()), ..bag(Some(2000.0), None, Some(1.0), Some(1.0)) };
        assert!(matches!(date_from_fields(Cal::Gregory, f, Overflow::Reject), Err(TErr::Type(_))));
    }

    #[test]
    fn month_day_references() {
        let md = |cal, code: &str, day: f64| {
            month_day_from_fields(cal, bag(None, Some(code), None, Some(day)), Overflow::Constrain).unwrap()
        };
        assert_eq!(md(Cal::Gregory, "M02", 29.0), IsoDate::new(1972, 2, 29));
        // Chinese leap months with day 30: the years of the test262 table.
        for (code, year) in [("M03L", 1955), ("M04L", 1944), ("M05L", 1952), ("M06L", 1941), ("M07L", 1938)] {
            let d = md(Cal::Chinese, code, 30.0);
            assert_eq!(d.year, year, "{code}");
            assert_eq!(Cal::Chinese.info(d).code.to_string(), code);
        }
        // Even tabular Islamic months never have day 30: constrain to 29.
        assert_eq!(Cal::IslamicCivil.info(md(Cal::IslamicCivil, "M02", 30.0)).day, 29);
        assert!(month_day_from_fields(Cal::IslamicTbla, bag(None, Some("M04"), None, Some(30.0)), Overflow::Reject).is_err());
        // A leap month that never has day 30 falls back to the ordinary month.
        assert_eq!(md(Cal::Chinese, "M02L", 30.0), md(Cal::Chinese, "M02", 30.0));
        // Coptic M13 day 6 only exists in leap years: 1687 AM is the latest before 1973.
        let d = md(Cal::Coptic, "M13", 6.0);
        assert_eq!(Cal::Coptic.info(d).year, 1687);
        assert!(month_day_from_fields(Cal::Hebrew, bag(None, Some("M04"), None, Some(30.0)), Overflow::Reject).is_err());
    }

    #[test]
    fn merging_drops_conflicting_era_fields() {
        let base = Fields { era: Some("heisei".into()), era_year: Some(31.0), ..bag(None, Some("M04"), None, Some(30.0)) };
        let merged = merge_fields(Cal::Japanese, base.clone(), bag(None, None, None, Some(1.0)));
        assert!(merged.era.is_none() && merged.era_year.is_none());
        let merged = merge_fields(Cal::Gregory, base, bag(Some(2000.0), None, Some(2.0), None));
        assert!(merged.era.is_none() && merged.month_code.is_none());
        assert_eq!((merged.year, merged.month, merged.day), (Some(2000.0), Some(2.0), Some(30.0)));
    }
}
