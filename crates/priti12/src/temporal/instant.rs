//! `Temporal.Instant` (§8).

use super::iso::{self, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::tz::TimeZone;
use super::{Class, Slot};
use crate::heap::*;
use crate::value::Val;
use crate::vm::{Hint, Vm};

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::Instant, 1, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "fromEpochMilliseconds", 1, from_epoch_ms);
    method(vm, c, "fromEpochNanoseconds", 1, from_epoch_ns);
    method(vm, c, "compare", 2, compare);
    getter(vm, p, "epochMilliseconds", g_epoch_ms);
    getter(vm, p, "epochNanoseconds", g_epoch_ns);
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
    method(vm, p, "toZonedDateTimeISO", 1, to_zoned_date_time_iso);
}

fn this_ns(vm: &mut Vm, this: &Val) -> Result<i128, Val> {
    match this_slot(vm, this, Class::Instant)? {
        Slot::Instant(n) => Ok(n),
        _ => unreachable!(),
    }
}

pub(crate) fn create_instant(vm: &mut Vm, ns: i128, nt: Option<ObjRef>) -> R {
    if !iso::valid_epoch_ns(ns) {
        return Err(vm.range_error_v("instant out of range"));
    }
    create(vm, Slot::Instant(ns), nt)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::Instant)?;
    let ns = to_epoch_ns(vm, &arg(args, 0))?;
    create_instant(vm, ns, nt)
}

/// ToTemporalInstant.
pub(crate) fn to_instant(vm: &mut Vm, item: &Val) -> Result<i128, Val> {
    let mut item = item.clone();
    if let Val::Object(_) = item {
        match slot_of(vm, &item) {
            Some(Slot::Instant(ns)) | Some(Slot::ZonedDateTime { ns, .. }) => return Ok(ns),
            _ => {}
        }
        item = vm.to_primitive_v(&item, Hint::String)?;
    }
    if !is_string(&item) {
        return Err(vm.type_error_v("instant must be a string or object"));
    }
    let s = vm.to_string_v(&item)?;
    let Some(p) = super::parse::parse_instant(&s) else {
        return Err(vm.range_error_v(&format!("invalid instant: {s}")));
    };
    let off = match p.offset {
        Some(super::parse::OffsetPart::Num { ns, .. }) => ns,
        _ => 0,
    };
    let dt = IsoDateTime::new(p.date().expect("instant strings have dates"), p.time.unwrap_or(Time::MIDNIGHT));
    let balanced = dt.add_ns(-i128::from(off));
    t(vm, check_days_range(balanced.date))?;
    let ns = balanced.utc_epoch_ns();
    if !iso::valid_epoch_ns(ns) {
        return Err(vm.range_error_v("instant out of range"));
    }
    Ok(ns)
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ns = to_instant(vm, &arg(args, 0))?;
    create_instant(vm, ns, None)
}

fn from_epoch_ms(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let n = vm.to_number_v(&arg(args, 0))?;
    if !n.is_finite() || n.trunc() != n {
        return Err(vm.range_error_v("epoch milliseconds must be an integer"));
    }
    if n.abs() > 8.64e15 {
        return Err(vm.range_error_v("instant out of range"));
    }
    create_instant(vm, (n as i128) * 1_000_000, None)
}

fn from_epoch_ns(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ns = to_epoch_ns(vm, &arg(args, 0))?;
    create_instant(vm, ns, None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = to_instant(vm, &arg(args, 0))?;
    let b = to_instant(vm, &arg(args, 1))?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn g_epoch_ms(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let ns = this_ns(vm, &this)?;
    Ok(Val::Number(ns.div_euclid(1_000_000) as f64))
}

fn g_epoch_ns(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let ns = this_ns(vm, &this)?;
    Ok(bigint(ns))
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let ns = this_ns(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    if d.default_largest_unit().is_date() {
        return Err(vm.range_error_v("cannot add days, weeks, months or years to an Instant"));
    }
    let internal = InternalDuration::from_duration_24h(&d);
    let r = t(vm, super::zoned::add_instant(ns, internal.time))?;
    create_instant(vm, r, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let a = this_ns(vm, this)?;
    let b = to_instant(vm, &arg(args, 0))?;
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::Time, &[], Unit::Nanosecond, Unit::Second)?;
    let time = t(vm, round_time(b - a, s.inc, s.smallest, s.mode))?;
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
    let ns = this_ns(vm, &this)?;
    let o = round_options(vm, &arg(args, 0))?;
    let (inc, mode, smallest) = round_settings(vm, o, false)?;
    let max = (iso::NS_PER_DAY / smallest.ns()) as u64;
    if u64::from(inc) > max || !max.is_multiple_of(u64::from(inc)) {
        return Err(vm.range_error_v("roundingIncrement does not divide a day evenly"));
    }
    let r = round_as_if_positive(ns, i128::from(inc) * smallest.ns(), mode);
    create_instant(vm, r, None)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_ns(vm, &this)?;
    let b = to_instant(vm, &arg(args, 0))?;
    Ok(Val::Bool(a == b))
}

/// TemporalInstantToString.
pub(crate) fn instant_string(ns: i128, tz: Option<&TimeZone>, p: Precision) -> String {
    let utc = TimeZone::utc();
    let zone = tz.unwrap_or(&utc);
    let dt = date_time_for(zone, ns);
    let mut s = format_date_time(dt, p);
    match tz {
        None => s.push('Z'),
        Some(z) => s.push_str(&offset_rounded(z.offset_ns(ns))),
    }
    s
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ns = this_ns(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let digits = fractional_digits(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::Trunc)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    let tzv = get(vm, o, "timeZone")?;
    validate_unit(vm, smallest, UnitGroup::Time, &[])?;
    if smallest == Some(UnitOpt::Unit(Unit::Hour)) {
        return Err(vm.range_error_v("smallestUnit must not be hour"));
    }
    let tz = if tzv.is_undefined() { None } else { Some(to_time_zone(vm, &tzv)?) };
    let (p, unit, inc) = seconds_precision(vm, smallest, digits)?;
    let r = round_as_if_positive(ns, i128::from(inc) * unit.ns(), mode);
    if !iso::valid_epoch_ns(r) {
        return Err(vm.range_error_v("instant out of range"));
    }
    Ok(Val::str(&instant_string(r, tz.as_ref(), p)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let ns = this_ns(vm, &this)?;
    Ok(Val::str(&instant_string(ns, None, Precision::Auto)))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::Instant, to_json)
}

fn to_zoned_date_time_iso(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ns = this_ns(vm, &this)?;
    let tz = to_time_zone(vm, &arg(args, 0))?;
    super::zoned::create_zdt(vm, ns, tz, Cal::Iso, None)
}
