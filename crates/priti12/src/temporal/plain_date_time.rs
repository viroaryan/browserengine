//! `Temporal.PlainDateTime` (§5).

use super::iso::{self, IsoDate, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::{Class, Slot};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::PlainDateTime, 3, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    install_cal_getters(vm, p, DATE_GETTERS);
    install_cal_getters(vm, p, TIME_GETTERS);
    method(vm, p, "with", 1, with);
    method(vm, p, "withPlainTime", 0, with_plain_time);
    method(vm, p, "withCalendar", 1, with_calendar);
    method(vm, p, "add", 1, add);
    method(vm, p, "subtract", 1, subtract);
    method(vm, p, "until", 1, until);
    method(vm, p, "since", 1, since);
    method(vm, p, "round", 1, round);
    method(vm, p, "equals", 1, equals);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "valueOf", 0, super::duration::value_of);
    method(vm, p, "toZonedDateTime", 1, to_zoned_date_time);
    method(vm, p, "toPlainDate", 0, to_plain_date);
    method(vm, p, "toPlainTime", 0, to_plain_time);
}

cal_getters!(Class::PlainDateTime);

/// CreateTemporalDateTime.
pub(crate) fn create_date_time(vm: &mut Vm, dt: IsoDateTime, cal: Cal, nt: Option<ObjRef>) -> R {
    if !iso::date_time_within_limits(dt) {
        return Err(vm.range_error_v("date-time out of range"));
    }
    create(vm, Slot::PlainDateTime(dt, cal), nt)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::PlainDateTime)?;
    let mut f = [0.0; 9];
    for (k, v) in f.iter_mut().enumerate() {
        *v = if k < 3 { to_int_trunc(vm, &arg(args, k))? } else { int_or_zero(vm, &arg(args, k))? };
    }
    let cal = ctor_calendar(vm, &arg(args, 9))?;
    if f[0].abs() > 1e9 || !iso::is_valid_date(f[0] as i64, f[1], f[2]) {
        return Err(vm.range_error_v("date is not valid"));
    }
    let tf = [f[3], f[4], f[5], f[6], f[7], f[8]];
    if !iso::is_valid_time(tf) {
        return Err(vm.range_error_v("time is not valid"));
    }
    let dt = IsoDateTime::new(IsoDate::new(f[0] as i64, f[1] as u8, f[2] as u8), iso::time_from_fields(tf));
    create_date_time(vm, dt, cal, nt)
}

/// ToTemporalDateTime.
pub(crate) fn to_date_time(vm: &mut Vm, item: &Val, opts: &Val) -> Result<(IsoDateTime, Cal), Val> {
    if let Val::Object(obj) = item {
        if let Some(s) = slot_of(vm, item) {
            let found = match &s {
                Slot::PlainDateTime(dt, c) => Some((*dt, *c)),
                Slot::PlainDate(d, c) => Some((IsoDateTime::new(*d, Time::MIDNIGHT), *c)),
                Slot::ZonedDateTime { ns, tz, cal } => Some((date_time_for(tz, *ns), *cal)),
                _ => None,
            };
            if let Some(dt) = found {
                let o = options(vm, opts)?;
                overflow(vm, o)?;
                return Ok(dt);
            }
        }
        let cal = calendar_with_iso_default(vm, *obj)?;
        let f = prepare_fields(vm, cal, *obj, Want::DATE_TIME, Required::None)?;
        let o = options(vm, opts)?;
        let ov = overflow(vm, o)?;
        let tf = f.time_or_zero();
        let d = t(vm, date_from_fields(cal, f, ov))?;
        let tm = t(vm, regulate_time(tf, ov))?;
        let dt = IsoDateTime::new(d, tm);
        if !iso::date_time_within_limits(dt) {
            return Err(vm.range_error_v("date-time out of range"));
        }
        return Ok((dt, cal));
    }
    if !is_string(item) {
        return Err(vm.type_error_v("date-time must be a string or object"));
    }
    let s = vm.to_string_v(item)?;
    let Some(p) = super::parse::parse_date_time(&s, false) else {
        return Err(vm.range_error_v(&format!("invalid date-time: {s}")));
    };
    let cal = parsed_calendar(vm, &p.calendar)?;
    let o = options(vm, opts)?;
    overflow(vm, o)?;
    let dt = IsoDateTime::new(p.date().expect("date-time strings have dates"), p.time.unwrap_or(Time::MIDNIGHT));
    if !iso::date_time_within_limits(dt) {
        return Err(vm.range_error_v("date-time out of range"));
    }
    Ok((dt, cal))
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = to_date_time(vm, &arg(args, 0), &arg(args, 1))?;
    create_date_time(vm, dt, cal, None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (a, _) = to_date_time(vm, &arg(args, 0), &Val::Undefined)?;
    let (b, _) = to_date_time(vm, &arg(args, 1), &Val::Undefined)?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    let like = reject_temporal_like(vm, &arg(args, 0))?;
    let partial = prepare_fields(vm, cal, like, Want::DATE_TIME, Required::Partial)?;
    let f = merge_fields(cal, fields_of(cal, dt.date, Some(dt.time)), partial);
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let tf = f.time_or_zero();
    let d = t(vm, date_from_fields(cal, f, ov))?;
    let tm = t(vm, regulate_time(tf, ov))?;
    create_date_time(vm, IsoDateTime::new(d, tm), cal, None)
}

fn with_plain_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    let tm = super::plain_time::time_or_midnight(vm, &arg(args, 0))?;
    create_date_time(vm, IsoDateTime::new(dt.date, tm), cal, None)
}

fn with_calendar(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = dt_of(vm, &this)?;
    let cal = to_calendar(vm, &arg(args, 0))?;
    create_date_time(vm, dt, cal, None)
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let (dt, cal) = cdt_of(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let internal = InternalDuration::from_duration_24h(&d);
    let (days, time) = dt.time.add_ns(internal.time);
    let dd = t(vm, DateDuration { days: days as f64 + 0.0, ..internal.date }.checked())?;
    let date = t(vm, date_add(cal, dt.date, &dd, ov))?;
    create_date_time(vm, IsoDateTime::new(date, time), cal, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let (a, cal) = cdt_of(vm, this)?;
    let (b, other) = to_date_time(vm, &arg(args, 0), &Val::Undefined)?;
    if cal != other {
        return Err(vm.range_error_v("date-times must have the same calendar"));
    }
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::DateTime, &[], Unit::Nanosecond, Unit::Day)?;
    if a == b {
        return super::duration::create_duration(vm, Duration::default(), None);
    }
    let r = t(vm, super::duration::diff_plain_rounded(cal, a, b, s.largest, s.inc, s.smallest, s.mode))?;
    let r = t(vm, duration_from_internal(&r, s.largest))?;
    let r = if since { r.negated() } else { r };
    super::duration::create_duration(vm, r, None)
}

fn until(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, false)
}

fn since(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, true)
}

fn round(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    let o = round_options(vm, &arg(args, 0))?;
    let (inc, mode, smallest) = round_settings(vm, o, true)?;
    if smallest == Unit::Day {
        validate_increment(vm, inc, 1, true)?;
    } else if let Some(max) = smallest.max_increment() {
        validate_increment(vm, inc, max, false)?;
    }
    if smallest == Unit::Nanosecond && inc == 1 {
        return create_date_time(vm, dt, cal, None);
    }
    create_date_time(vm, round_date_time(dt, inc, smallest, mode), cal, None)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = cdt_of(vm, &this)?;
    let b = to_date_time(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(a == b))
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let show = show_calendar(vm, o)?;
    let (p, unit, inc, mode) = to_string_rounding(vm, o)?;
    let r = round_date_time(dt, inc, unit, mode);
    if !iso::date_time_within_limits(r) {
        return Err(vm.range_error_v("date-time out of range"));
    }
    Ok(Val::str(&date_time_string(r, cal, p, show)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    Ok(Val::str(&date_time_string(dt, cal, Precision::Auto, ShowCalendar::Auto)))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::PlainDateTime, to_json)
}

fn to_zoned_date_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    let tz = to_time_zone(vm, &arg(args, 0))?;
    let o = options(vm, &arg(args, 1))?;
    let d = disambiguation(vm, o)?;
    let ns = t(vm, super::zoned::epoch_for(&tz, dt, d))?;
    super::zoned::create_zdt(vm, ns, tz, cal, None)
}

fn to_plain_date(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    create(vm, Slot::PlainDate(dt.date, cal), None)
}

fn to_plain_time(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = dt_of(vm, &this)?;
    create(vm, Slot::PlainTime(dt.time), None)
}
