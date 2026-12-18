//! `Temporal.PlainTime` (§4).

use super::iso::{self, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::{Class, Slot};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::PlainTime, 0, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    install_cal_getters(vm, p, TIME_GETTERS);
    method(vm, p, "add", 1, add);
    method(vm, p, "subtract", 1, subtract);
    method(vm, p, "with", 1, with);
    method(vm, p, "until", 1, until);
    method(vm, p, "since", 1, since);
    method(vm, p, "round", 1, round);
    method(vm, p, "equals", 1, equals);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "valueOf", 0, super::duration::value_of);
}

cal_getters!(Class::PlainTime);

fn this_time(vm: &mut Vm, this: &Val) -> Result<Time, Val> {
    match this_slot(vm, this, Class::PlainTime)? {
        Slot::PlainTime(t) => Ok(t),
        _ => unreachable!(),
    }
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::PlainTime)?;
    let mut f = [0.0; 6];
    for (k, v) in f.iter_mut().enumerate() {
        *v = int_or_zero(vm, &arg(args, k))?;
    }
    if !iso::is_valid_time(f) {
        return Err(vm.range_error_v("time is not valid"));
    }
    create(vm, Slot::PlainTime(iso::time_from_fields(f)), nt)
}

/// ToTemporalTime.
pub(crate) fn to_time(vm: &mut Vm, item: &Val, opts: &Val) -> Result<Time, Val> {
    if let Val::Object(_) = item {
        if let Some(s) = slot_of(vm, item) {
            let found = match &s {
                Slot::PlainTime(t) => Some(*t),
                Slot::PlainDateTime(dt, _) => Some(dt.time),
                Slot::ZonedDateTime { ns, tz, .. } => Some(date_time_for(tz, *ns).time),
                _ => None,
            };
            if let Some(t) = found {
                let o = options(vm, opts)?;
                overflow(vm, o)?;
                return Ok(t);
            }
        }
        let rec = time_record(vm, item)?;
        let o = options(vm, opts)?;
        let ov = overflow(vm, o)?;
        return t(vm, regulate_time(rec.map(|v| v.unwrap_or(0.0)), ov));
    }
    if !is_string(item) {
        return Err(vm.type_error_v("time must be a string or object"));
    }
    let s = vm.to_string_v(item)?;
    let Some(p) = super::parse::parse_time(&s) else {
        return Err(vm.range_error_v(&format!("invalid time: {s}")));
    };
    let o = options(vm, opts)?;
    overflow(vm, o)?;
    Ok(p.time.unwrap_or(Time::MIDNIGHT))
}

/// ToTimeRecordOrMidnight.
pub(crate) fn time_or_midnight(vm: &mut Vm, v: &Val) -> Result<Time, Val> {
    if v.is_undefined() { Ok(Time::MIDNIGHT) } else { to_time(vm, v, &Val::Undefined) }
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let tm = to_time(vm, &arg(args, 0), &arg(args, 1))?;
    create(vm, Slot::PlainTime(tm), None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = to_time(vm, &arg(args, 0), &Val::Undefined)?;
    let b = to_time(vm, &arg(args, 1), &Val::Undefined)?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let tm = this_time(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    let internal = InternalDuration::from_duration(&d);
    let (_, r) = tm.add_ns(internal.time);
    create(vm, Slot::PlainTime(r), None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let tm = this_time(vm, &this)?;
    let like = arg(args, 0);
    reject_temporal_like(vm, &like)?;
    let rec = time_record(vm, &like)?;
    let cur = [
        f64::from(tm.hour),
        f64::from(tm.minute),
        f64::from(tm.second),
        f64::from(tm.millisecond),
        f64::from(tm.microsecond),
        f64::from(tm.nanosecond),
    ];
    let mut f = cur;
    for k in 0..6 {
        if let Some(v) = rec[k] {
            f[k] = v;
        }
    }
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let r = t(vm, regulate_time(f, ov))?;
    create(vm, Slot::PlainTime(r), None)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let a = this_time(vm, this)?;
    let b = to_time(vm, &arg(args, 0), &Val::Undefined)?;
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::Time, &[], Unit::Nanosecond, Unit::Hour)?;
    let diff = i128::from(b.ns_of_day() - a.ns_of_day());
    let time = t(vm, round_time(diff, s.inc, s.smallest, s.mode))?;
    let d = t(vm, duration_from_internal(&InternalDuration { date: DateDuration::default(), time }, s.largest))?;
    let d = if since { d.negated() } else { d };
    super::duration::create_duration(vm, d, None)
}

fn until(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, false)
}

fn since(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, true)
}

fn round(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let tm = this_time(vm, &this)?;
    let o = round_options(vm, &arg(args, 0))?;
    let (inc, mode, smallest) = round_settings(vm, o, false)?;
    if let Some(max) = smallest.max_increment() {
        validate_increment(vm, inc, max, false)?;
    }
    let (_, r) = round_time_of_day(tm, inc, smallest, mode);
    create(vm, Slot::PlainTime(r), None)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_time(vm, &this)?;
    let b = to_time(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(a == b))
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let tm = this_time(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let (p, unit, inc, mode) = to_string_rounding(vm, o)?;
    let (_, r) = round_time_of_day(tm, inc, unit, mode);
    Ok(Val::str(&format_time(r, p)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let tm = this_time(vm, &this)?;
    Ok(Val::str(&format_time(tm, Precision::Auto)))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::PlainTime, to_json)
}
