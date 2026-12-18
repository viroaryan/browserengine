//! `Temporal.PlainYearMonth` (§9).

use super::iso::{self, IsoDate, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::{Class, Slot, TRes};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::PlainYearMonth, 2, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    install_cal_getters(
        vm,
        p,
        &["calendarId", "era", "eraYear", "year", "month", "monthCode", "daysInYear", "daysInMonth", "monthsInYear", "inLeapYear"],
    );
    method(vm, p, "with", 1, with);
    method(vm, p, "add", 1, add);
    method(vm, p, "subtract", 1, subtract);
    method(vm, p, "until", 1, until);
    method(vm, p, "since", 1, since);
    method(vm, p, "equals", 1, equals);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "valueOf", 0, super::duration::value_of);
    method(vm, p, "toPlainDate", 1, to_plain_date);
}

cal_getters!(Class::PlainYearMonth);

fn this_ym(vm: &mut Vm, this: &Val) -> Result<(IsoDate, Cal), Val> {
    let (dt, cal) = cdt_of(vm, this)?;
    Ok((dt.date, cal))
}

/// CreateTemporalYearMonth.
pub(crate) fn create_year_month(vm: &mut Vm, d: IsoDate, cal: Cal, nt: Option<ObjRef>) -> R {
    if !iso::year_month_within_limits(d.year, d.month) {
        return Err(vm.range_error_v("year-month out of range"));
    }
    create(vm, Slot::PlainYearMonth(d, cal), nt)
}

/// The year and month code of a year-month as fields (ISODateToFields, year-month).
fn ym_fields(cal: Cal, d: IsoDate) -> Fields {
    let mut f = fields_of(cal, d, None);
    f.day = None;
    f
}

/// The first day of the calendar month of a year-month, as an ISO date.
fn first_day(cal: Cal, d: IsoDate) -> TRes<IsoDate> {
    let mut f = ym_fields(cal, d);
    f.day = Some(1.0);
    date_from_fields(cal, f, Overflow::Constrain)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::PlainYearMonth)?;
    let y = to_int_trunc(vm, &arg(args, 0))?;
    let m = to_int_trunc(vm, &arg(args, 1))?;
    let cal = ctor_calendar(vm, &arg(args, 2))?;
    let r = arg(args, 3);
    let day = if r.is_undefined() { 1.0 } else { to_int_trunc(vm, &r)? };
    if y.abs() > 1e9 || !iso::is_valid_date(y as i64, m, day) {
        return Err(vm.range_error_v("year-month is not valid"));
    }
    create_year_month(vm, IsoDate::new(y as i64, m as u8, day as u8), cal, nt)
}

/// ToTemporalYearMonth.
pub(crate) fn to_year_month(vm: &mut Vm, item: &Val, opts: &Val) -> Result<(IsoDate, Cal), Val> {
    if let Val::Object(obj) = item {
        if let Some(Slot::PlainYearMonth(d, c)) = slot_of(vm, item) {
            let o = options(vm, opts)?;
            overflow(vm, o)?;
            return Ok((d, c));
        }
        let cal = calendar_with_iso_default(vm, *obj)?;
        let want = Want { day: false, ..Want::DATE };
        let f = prepare_fields(vm, cal, *obj, want, Required::None)?;
        let o = options(vm, opts)?;
        let ov = overflow(vm, o)?;
        return Ok((t(vm, year_month_from_fields(cal, f, ov))?, cal));
    }
    if !is_string(item) {
        return Err(vm.type_error_v("year-month must be a string or object"));
    }
    let s = vm.to_string_v(item)?;
    let Some(p) = super::parse::parse_year_month(&s) else {
        return Err(vm.range_error_v(&format!("invalid year-month: {s}")));
    };
    let cal = parsed_calendar(vm, &p.calendar)?;
    let o = options(vm, opts)?;
    overflow(vm, o)?;
    let y = p.year.unwrap_or(1972);
    if !iso::year_month_within_limits(y, p.month) {
        return Err(vm.range_error_v("year-month out of range"));
    }
    if cal == Cal::Iso {
        return Ok((IsoDate::new(y, p.month, 1), cal));
    }
    // A non-ISO calendar: the year-month of the calendar month that holds the date.
    // The day-less form names an ISO month, so it only goes with the ISO calendar.
    let Some(day) = p.day else {
        return Err(vm.range_error_v("a year-month string with a calendar needs a day"));
    };
    let d = IsoDate::new(y, p.month, day);
    let r = t(vm, year_month_from_fields(cal, ym_fields(cal, d), Overflow::Constrain))?;
    Ok((r, cal))
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = to_year_month(vm, &arg(args, 0), &arg(args, 1))?;
    create_year_month(vm, d, cal, None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (a, _) = to_year_month(vm, &arg(args, 0), &Val::Undefined)?;
    let (b, _) = to_year_month(vm, &arg(args, 1), &Val::Undefined)?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_ym(vm, &this)?;
    let like = reject_temporal_like(vm, &arg(args, 0))?;
    let want = Want { day: false, ..Want::DATE };
    let partial = prepare_fields(vm, cal, like, want, Required::Partial)?;
    let f = merge_fields(cal, ym_fields(cal, d), partial);
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let r = t(vm, year_month_from_fields(cal, f, ov))?;
    create_year_month(vm, r, cal, None)
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let (ym, cal) = this_ym(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    if d.f[2..].iter().any(|v| *v != 0.0) {
        return Err(vm.range_error_v("only years and months can be added to a PlainYearMonth"));
    }
    let date = t(vm, first_day(cal, ym))?;
    let dd = DateDuration::new(d.f[0], d.f[1], 0.0, 0.0);
    let added = t(vm, date_add(cal, date, &dd, ov))?;
    let r = t(vm, year_month_from_fields(cal, ym_fields(cal, added), ov))?;
    create_year_month(vm, r, cal, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let (a, cal) = this_ym(vm, this)?;
    let (b, other) = to_year_month(vm, &arg(args, 0), &Val::Undefined)?;
    if cal != other {
        return Err(vm.range_error_v("year-months must have the same calendar"));
    }
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::Date, &[Unit::Week, Unit::Day], Unit::Month, Unit::Year)?;
    if a == b {
        return super::duration::create_duration(vm, Duration::default(), None);
    }
    let (a1, b1) = if cal == Cal::Iso {
        (IsoDate::new(a.year, a.month, 1), IsoDate::new(b.year, b.month, 1))
    } else {
        (t(vm, first_day(cal, a))?, t(vm, first_day(cal, b))?)
    };
    if !iso::date_within_limits(a1) || !iso::date_within_limits(b1) {
        return Err(vm.range_error_v("year-month out of range"));
    }
    let diff = t(vm, date_until(cal, a1, b1, s.largest))?;
    let mut d = InternalDuration { date: DateDuration::new(diff.years, diff.months, 0.0, 0.0), time: 0 };
    if !(s.smallest == Unit::Month && s.inc == 1) {
        let start = IsoDateTime::new(a1, Time::MIDNIGHT);
        let dest = IsoDateTime::new(b1, Time::MIDNIGHT).utc_epoch_ns();
        d = t(vm, round_relative(&d, dest, Anchor { dt: start, tz: None, cal, origin_ns: start.utc_epoch_ns() }, s.largest, s.inc, s.smallest, s.mode))?;
    }
    let r = t(vm, duration_from_internal(&d, Unit::Day))?;
    let r = if since { r.negated() } else { r };
    super::duration::create_duration(vm, r, None)
}

fn until(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, false)
}

fn since(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, true)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_ym(vm, &this)?;
    let b = to_year_month(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(a == b))
}

/// TemporalYearMonthToString: the reference day is shown with a calendar annotation
/// or a non-ISO calendar.
fn ym_string(d: IsoDate, cal: Cal, show: ShowCalendar) -> String {
    let mut s = format!("{}-{:02}", iso::format_year(d.year), d.month);
    if matches!(show, ShowCalendar::Always | ShowCalendar::Critical) || cal != Cal::Iso {
        s.push_str(&format!("-{:02}", d.day));
    }
    s.push_str(&calendar_annotation(show, cal));
    s
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_ym(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let show = show_calendar(vm, o)?;
    Ok(Val::str(&ym_string(d, cal, show)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_ym(vm, &this)?;
    Ok(Val::str(&ym_string(d, cal, ShowCalendar::Auto)))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::PlainYearMonth, to_json)
}

fn to_plain_date(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_ym(vm, &this)?;
    let Val::Object(item) = arg(args, 0) else {
        return Err(vm.type_error_v("toPlainDate requires an object with a day"));
    };
    let input = prepare_fields(vm, cal, item, Want { day: true, ..Want::NONE }, Required::None)?;
    let f = merge_fields(cal, ym_fields(cal, d), input);
    let r = t(vm, date_from_fields(cal, f, Overflow::Constrain))?;
    super::plain_date::create_date(vm, r, cal, None)
}
