//! `Temporal.PlainDate` (§3).

use super::iso::{self, IsoDate, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::tz::Disambiguation;
use super::{Class, Slot};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::PlainDate, 3, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    install_cal_getters(vm, p, DATE_GETTERS);
    method(vm, p, "toPlainYearMonth", 0, to_plain_year_month);
    method(vm, p, "toPlainMonthDay", 0, to_plain_month_day);
    method(vm, p, "add", 1, add);
    method(vm, p, "subtract", 1, subtract);
    method(vm, p, "with", 1, with);
    method(vm, p, "withCalendar", 1, with_calendar);
    method(vm, p, "until", 1, until);
    method(vm, p, "since", 1, since);
    method(vm, p, "equals", 1, equals);
    method(vm, p, "toPlainDateTime", 0, to_plain_date_time);
    method(vm, p, "toZonedDateTime", 1, to_zoned_date_time);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "valueOf", 0, super::duration::value_of);
}

cal_getters!(Class::PlainDate);

fn this_date(vm: &mut Vm, this: &Val) -> Result<(IsoDate, Cal), Val> {
    let (dt, cal) = cdt_of(vm, this)?;
    Ok((dt.date, cal))
}

/// CreateTemporalDate.
pub(crate) fn create_date(vm: &mut Vm, d: IsoDate, cal: Cal, nt: Option<ObjRef>) -> R {
    if !iso::date_within_limits(d) {
        return Err(vm.range_error_v("date out of range"));
    }
    create(vm, Slot::PlainDate(d, cal), nt)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::PlainDate)?;
    let y = to_int_trunc(vm, &arg(args, 0))?;
    let m = to_int_trunc(vm, &arg(args, 1))?;
    let d = to_int_trunc(vm, &arg(args, 2))?;
    let cal = ctor_calendar(vm, &arg(args, 3))?;
    if y.abs() > 1e9 || !iso::is_valid_date(y as i64, m, d) {
        return Err(vm.range_error_v("date is not valid"));
    }
    create_date(vm, IsoDate::new(y as i64, m as u8, d as u8), cal, nt)
}

/// ToTemporalDate.
pub(crate) fn to_date(vm: &mut Vm, item: &Val, opts: &Val) -> Result<(IsoDate, Cal), Val> {
    if let Val::Object(obj) = item {
        if let Some(s) = slot_of(vm, item) {
            let found = match &s {
                Slot::PlainDate(d, c) => Some((*d, *c)),
                Slot::PlainDateTime(dt, c) => Some((dt.date, *c)),
                Slot::ZonedDateTime { ns, tz, cal } => Some((date_time_for(tz, *ns).date, *cal)),
                _ => None,
            };
            if let Some(d) = found {
                let o = options(vm, opts)?;
                overflow(vm, o)?;
                return Ok(d);
            }
        }
        let cal = calendar_with_iso_default(vm, *obj)?;
        let f = prepare_fields(vm, cal, *obj, Want::DATE, Required::None)?;
        let o = options(vm, opts)?;
        let ov = overflow(vm, o)?;
        return Ok((t(vm, date_from_fields(cal, f, ov))?, cal));
    }
    if !is_string(item) {
        return Err(vm.type_error_v("date must be a string or object"));
    }
    let s = vm.to_string_v(item)?;
    let Some(p) = super::parse::parse_date_time(&s, false) else {
        return Err(vm.range_error_v(&format!("invalid date: {s}")));
    };
    let cal = parsed_calendar(vm, &p.calendar)?;
    let o = options(vm, opts)?;
    overflow(vm, o)?;
    let d = p.date().expect("date-time strings have dates");
    if !iso::date_within_limits(d) {
        return Err(vm.range_error_v("date out of range"));
    }
    Ok((d, cal))
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = to_date(vm, &arg(args, 0), &arg(args, 1))?;
    create_date(vm, d, cal, None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (a, _) = to_date(vm, &arg(args, 0), &Val::Undefined)?;
    let (b, _) = to_date(vm, &arg(args, 1), &Val::Undefined)?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn to_plain_year_month(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_date(vm, &this)?;
    let r = t(vm, year_month_from_fields(cal, fields_of(cal, d, None), Overflow::Constrain))?;
    super::year_month::create_year_month(vm, r, cal, None)
}

fn to_plain_month_day(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (d, cal) = this_date(vm, &this)?;
    let r = t(vm, month_day_from_fields(cal, fields_of(cal, d, None), Overflow::Constrain))?;
    create(vm, Slot::PlainMonthDay(r, cal), None)
}

/// ToDateDurationRecordWithoutTime.
pub(crate) fn date_duration_without_time(vm: &mut Vm, d: &Duration) -> Result<DateDuration, Val> {
    let internal = InternalDuration::from_duration_24h(d);
    let days = internal.time / iso::NS_PER_DAY;
    t(vm, DateDuration::new(d.f[0], d.f[1], d.f[2], days as f64 + 0.0).checked())
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let (date, cal) = this_date(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    let dd = date_duration_without_time(vm, &d)?;
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let r = t(vm, date_add(cal, date, &dd, ov))?;
    create_date(vm, r, cal, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, cal) = this_date(vm, &this)?;
    let like = reject_temporal_like(vm, &arg(args, 0))?;
    let partial = prepare_fields(vm, cal, like, Want::DATE, Required::Partial)?;
    let f = merge_fields(cal, fields_of(cal, date, None), partial);
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let r = t(vm, date_from_fields(cal, f, ov))?;
    create_date(vm, r, cal, None)
}

fn with_calendar(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, _) = this_date(vm, &this)?;
    let cal = to_calendar(vm, &arg(args, 0))?;
    create_date(vm, date, cal, None)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let (a, cal) = this_date(vm, this)?;
    let (b, other) = to_date(vm, &arg(args, 0), &Val::Undefined)?;
    if cal != other {
        return Err(vm.range_error_v("dates must have the same calendar"));
    }
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::Date, &[], Unit::Day, Unit::Day)?;
    if a == b {
        return super::duration::create_duration(vm, Duration::default(), None);
    }
    let mut d = InternalDuration { date: t(vm, date_until(cal, a, b, s.largest))?, time: 0 };
    if !(s.smallest == Unit::Day && s.inc == 1) {
        let start = IsoDateTime::new(a, Time::MIDNIGHT);
        let dest = IsoDateTime::new(b, Time::MIDNIGHT).utc_epoch_ns();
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
    let a = this_date(vm, &this)?;
    let b = to_date(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(a == b))
}

fn to_plain_date_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, cal) = this_date(vm, &this)?;
    let time = super::plain_time::time_or_midnight(vm, &arg(args, 0))?;
    super::plain_date_time::create_date_time(vm, IsoDateTime::new(date, time), cal, None)
}

fn to_zoned_date_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, cal) = this_date(vm, &this)?;
    let item = arg(args, 0);
    let (tz, time) = if let Val::Object(_) = item {
        let like = vm.get_v(&item, "timeZone")?;
        if like.is_undefined() {
            (to_time_zone(vm, &item)?, Val::Undefined)
        } else {
            let tz = to_time_zone(vm, &like)?;
            (tz, vm.get_v(&item, "plainTime")?)
        }
    } else {
        (to_time_zone(vm, &item)?, Val::Undefined)
    };
    let ns = if time.is_undefined() {
        t(vm, super::zoned::start_of_day(&tz, date))?
    } else {
        let tm = super::plain_time::to_time(vm, &time, &Val::Undefined)?;
        let dt = IsoDateTime::new(date, tm);
        if !iso::date_time_within_limits(dt) {
            return Err(vm.range_error_v("date-time out of range"));
        }
        t(vm, super::zoned::epoch_for(&tz, dt, Disambiguation::Compatible))?
    };
    super::zoned::create_zdt(vm, ns, tz, cal, None)
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, cal) = this_date(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let show = show_calendar(vm, o)?;
    Ok(Val::str(&format!("{}{}", format_date(date), calendar_annotation(show, cal))))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (date, cal) = this_date(vm, &this)?;
    Ok(Val::str(&format!("{}{}", format_date(date), calendar_annotation(ShowCalendar::Auto, cal))))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::PlainDate, to_json)
}
