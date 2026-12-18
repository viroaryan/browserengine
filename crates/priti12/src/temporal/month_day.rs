//! `Temporal.PlainMonthDay` (§10).

use super::iso::{self, IsoDate, IsoDateTime};
use super::js::*;
use super::math::*;
use super::{Class, Slot};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::PlainMonthDay, 2, ctor);
    method(vm, c, "from", 1, from);
    install_cal_getters(vm, p, &["calendarId", "monthCode", "day"]);
    method(vm, p, "with", 1, with);
    method(vm, p, "equals", 1, equals);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "valueOf", 0, super::duration::value_of);
    method(vm, p, "toPlainDate", 1, to_plain_date);
}

cal_getters!(Class::PlainMonthDay);

fn this_md(vm: &mut Vm, this: &Val) -> Result<(IsoDate, Cal), Val> {
    let (dt, cal) = cdt_of(vm, this)?;
    Ok((dt.date, cal))
}

fn create_md(vm: &mut Vm, d: IsoDate, cal: Cal, nt: Option<ObjRef>) -> R {
    if !iso::date_within_limits(d) {
        return Err(vm.range_error_v("month-day out of range"));
    }
    create(vm, Slot::PlainMonthDay(d, cal), nt)
}

/// The month code and day of a month-day as fields (ISODateToFields, month-day).
fn md_fields(cal: Cal, d: IsoDate) -> Fields {
    let mut f = fields_of(cal, d, None);
    f.year = None;
    f
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::PlainMonthDay)?;
    let m = to_int_trunc(vm, &arg(args, 0))?;
    let d = to_int_trunc(vm, &arg(args, 1))?;
    let cal = ctor_calendar(vm, &arg(args, 2))?;
    let r = arg(args, 3);
    let y = if r.is_undefined() { 1972.0 } else { to_int_trunc(vm, &r)? };
    if y.abs() > 1e9 || !iso::is_valid_date(y as i64, m, d) {
        return Err(vm.range_error_v("month-day is not valid"));
    }
    create_md(vm, IsoDate::new(y as i64, m as u8, d as u8), cal, nt)
}

/// ToTemporalMonthDay.
fn to_month_day(vm: &mut Vm, item: &Val, opts: &Val) -> Result<(IsoDate, Cal), Val> {
    if let Val::Object(obj) = item {
        if let Some(Slot::PlainMonthDay(d, c)) = slot_of(vm, item) {
            let o = options(vm, opts)?;
            overflow(vm, o)?;
            return Ok((d, c));
        }
        let cal = calendar_with_iso_default(vm, *obj)?;
        let f = prepare_fields(vm, cal, *obj, Want::DATE, Required::None)?;
        let o = options(vm, opts)?;
        let ov = overflow(vm, o)?;
        return Ok((t(vm, month_day_from_fields(cal, f, ov))?, cal));
    }
    if !is_string(item) {
        return Err(vm.type_error_v("month-day must be a string or object"));
    }
    let s = vm.to_string_v(item)?;
    let Some(p) = super::parse::parse_month_day(&s) else {
        return Err(vm.range_error_v(&format!("invalid month-day: {s}")));
    };
    let cal = parsed_calendar(vm, &p.calendar)?;
    let o = options(vm, opts)?;
    overflow(vm, o)?;
    if cal == Cal::Iso {
        return Ok((IsoDate::new(1972, p.month, p.day.unwrap_or(1)), cal));
    }
    // A non-ISO calendar: the month code and day of the date in that calendar.
    let Some(y) = p.year else {
        return Err(vm.range_error_v("a month-day string with a calendar needs a year"));
    };
    let d = IsoDate::new(y, p.month, p.day.unwrap_or(1));
    if !iso::date_within_limits(d) {
        return Err(vm.range_error_v("date out of range"));
    }
    let r = t(vm, month_day_from_fields(cal, md_fields(cal, d), Overflow::Constrain))?;
    Ok((r, cal))
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = to_month_day(vm, &arg(args, 0), &arg(args, 1))?;
    create_md(vm, d, cal, None)
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_md(vm, &this)?;
    let like = reject_temporal_like(vm, &arg(args, 0))?;
    let partial = prepare_fields(vm, cal, like, Want::DATE, Required::Partial)?;
    let f = merge_fields(cal, md_fields(cal, d), partial);
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let r = t(vm, month_day_from_fields(cal, f, ov))?;
    create_md(vm, r, cal, None)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_md(vm, &this)?;
    let b = to_month_day(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(a == b))
}

/// TemporalMonthDayToString: the reference year is shown with a calendar annotation or
/// a non-ISO calendar.
fn md_string(d: IsoDate, cal: Cal, show: ShowCalendar) -> String {
    let mut s = String::new();
    if matches!(show, ShowCalendar::Always | ShowCalendar::Critical) || cal != Cal::Iso {
        s.push_str(&iso::format_year(d.year));
        s.push('-');
    }
    s.push_str(&format!("{:02}-{:02}", d.month, d.day));
    s.push_str(&calendar_annotation(show, cal));
    s
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_md(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let show = show_calendar(vm, o)?;
    Ok(Val::str(&md_string(d, cal, show)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_md(vm, &this)?;
    Ok(Val::str(&md_string(d, cal, ShowCalendar::Auto)))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::PlainMonthDay, to_json)
}

fn to_plain_date(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_md(vm, &this)?;
    let Val::Object(item) = arg(args, 0) else {
        return Err(vm.type_error_v("toPlainDate requires an object with a year"));
    };
    let input = prepare_fields(vm, cal, item, Want { year: true, ..Want::NONE }, Required::None)?;
    let f = merge_fields(cal, md_fields(cal, d), input);
    let r = t(vm, date_from_fields(cal, f, Overflow::Constrain))?;
    super::plain_date::create_date(vm, r, cal, None)
}
