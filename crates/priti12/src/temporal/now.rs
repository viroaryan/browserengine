//! `Temporal.Now` (§2).

use super::iso::IsoDateTime;
use super::js::*;
use super::tz::TimeZone;
use super::Slot;
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let now = new_object(vm);
    tag(vm, now, "Temporal.Now");
    method(vm, now, "instant", 0, instant);
    method(vm, now, "timeZoneId", 0, time_zone_id);
    method(vm, now, "zonedDateTimeISO", 0, zoned_date_time_iso);
    method(vm, now, "plainDateTimeISO", 0, plain_date_time_iso);
    method(vm, now, "plainDateISO", 0, plain_date_iso);
    method(vm, now, "plainTimeISO", 0, plain_time_iso);
    vm.define_hidden_v(ns, "Now", Val::Object(now));
}

/// SystemUTCEpochNanoseconds.
fn system_ns() -> i128 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

fn zone_arg(vm: &mut Vm, v: &Val) -> Result<TimeZone, Val> {
    if v.is_undefined() { Ok((*vm.local_time_zone()).clone()) } else { to_time_zone(vm, v) }
}

/// SystemDateTime.
fn system_date_time(vm: &mut Vm, v: &Val) -> Result<IsoDateTime, Val> {
    let tz = zone_arg(vm, v)?;
    Ok(date_time_for(&tz, system_ns()))
}

fn instant(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    create(vm, Slot::Instant(system_ns()), None)
}

fn time_zone_id(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str(&vm.local_time_zone().id()))
}

fn zoned_date_time_iso(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let tz = zone_arg(vm, &arg(args, 0))?;
    create(vm, Slot::ZonedDateTime { ns: system_ns(), tz, cal: Cal::Iso }, None)
}

fn plain_date_time_iso(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = system_date_time(vm, &arg(args, 0))?;
    create(vm, Slot::PlainDateTime(dt, Cal::Iso), None)
}

fn plain_date_iso(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = system_date_time(vm, &arg(args, 0))?;
    create(vm, Slot::PlainDate(dt.date, Cal::Iso), None)
}

fn plain_time_iso(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = system_date_time(vm, &arg(args, 0))?;
    create(vm, Slot::PlainTime(dt.time), None)
}
