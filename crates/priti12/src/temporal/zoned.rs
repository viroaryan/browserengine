//! `Temporal.ZonedDateTime` (§6) and the zone-aware algorithms other classes share.

use super::iso::{self, IsoDate, IsoDateTime, NS_PER_DAY, Time};
use super::js::*;
use super::math::*;
use super::tz::{Disambiguation, TimeZone};
use super::{Class, Slot, TErr, TRes};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OffsetBehaviour {
    Option,
    Exact,
    Wall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatchBehaviour {
    Exactly,
    Minutes,
}

/// GetPossibleEpochNanoseconds with the range check.
pub(crate) fn possible(tz: &TimeZone, dt: IsoDateTime) -> TRes<Vec<i128>> {
    let v = tz.possible_epoch_ns(dt);
    if v.iter().any(|ns| !iso::valid_epoch_ns(*ns)) {
        return Err(TErr::range("date-time out of range"));
    }
    Ok(v)
}

/// GetEpochNanosecondsFor.
pub(crate) fn epoch_for(tz: &TimeZone, dt: IsoDateTime, d: Disambiguation) -> TRes<i128> {
    let p = possible(tz, dt)?;
    let ns = super::tz::disambiguate(tz, &p, dt, d)?;
    if !iso::valid_epoch_ns(ns) {
        return Err(TErr::range("date-time out of range"));
    }
    Ok(ns)
}

/// GetStartOfDay.
pub(crate) fn start_of_day(tz: &TimeZone, date: IsoDate) -> TRes<i128> {
    let dt = IsoDateTime::new(date, Time::MIDNIGHT);
    check_days_range(date)?;
    let p = possible(tz, dt)?;
    if let Some(first) = p.first() {
        return Ok(*first);
    }
    let before = dt.utc_epoch_ns() - NS_PER_DAY;
    match tz.transition(before, true) {
        Some(t) if iso::valid_epoch_ns(t) => Ok(t),
        _ => Err(TErr::range("date-time out of range")),
    }
}

/// InterpretISODateTimeOffset; `time` of `None` means the start of the day.
#[allow(clippy::too_many_arguments)]
pub(crate) fn interpret_offset(
    date: IsoDate,
    time: Option<Time>,
    ob: OffsetBehaviour,
    offset_ns: i64,
    tz: &TimeZone,
    d: Disambiguation,
    opt: OffsetOpt,
    matching: MatchBehaviour,
) -> TRes<i128> {
    let Some(time) = time else {
        return start_of_day(tz, date);
    };
    let dt = IsoDateTime::new(date, time);
    if ob == OffsetBehaviour::Wall || (ob == OffsetBehaviour::Option && opt == OffsetOpt::Ignore) {
        return epoch_for(tz, dt, d);
    }
    if ob == OffsetBehaviour::Exact || (ob == OffsetBehaviour::Option && opt == OffsetOpt::Use) {
        let balanced = dt.add_ns(-i128::from(offset_ns));
        check_days_range(balanced.date)?;
        let ns = balanced.utc_epoch_ns();
        if !iso::valid_epoch_ns(ns) {
            return Err(TErr::range("date-time out of range"));
        }
        return Ok(ns);
    }
    check_days_range(date)?;
    let utc = dt.utc_epoch_ns();
    let p = possible(tz, dt)?;
    for &c in &p {
        let off = utc - c;
        if off == i128::from(offset_ns) {
            return Ok(c);
        }
        if matching == MatchBehaviour::Minutes
            && round_i128(off, 60_000_000_000, RoundingMode::HalfExpand) == i128::from(offset_ns)
        {
            return Ok(c);
        }
    }
    if opt == OffsetOpt::Reject {
        return Err(TErr::range("offset does not match the time zone"));
    }
    let ns = super::tz::disambiguate(tz, &p, dt, d)?;
    if !iso::valid_epoch_ns(ns) {
        return Err(TErr::range("date-time out of range"));
    }
    Ok(ns)
}

/// AddInstant.
pub(crate) fn add_instant(ns: i128, time: i128) -> TRes<i128> {
    let r = ns + time;
    if !iso::valid_epoch_ns(r) {
        return Err(TErr::range("instant out of range"));
    }
    Ok(r)
}

/// AddZonedDateTime.
pub(crate) fn add_zoned(ns: i128, tz: &TimeZone, cal: Cal, d: &InternalDuration, overflow: Overflow) -> TRes<i128> {
    if d.date.sign() == 0 {
        return add_instant(ns, d.time);
    }
    let dt = date_time_for(tz, ns);
    let added = date_add(cal, dt.date, &d.date, overflow)?;
    let inter = IsoDateTime::new(added, dt.time);
    if !iso::date_time_within_limits(inter) {
        return Err(TErr::range("date-time out of range"));
    }
    let ins = epoch_for(tz, inter, Disambiguation::Compatible)?;
    add_instant(ins, d.time)
}

/// DifferenceZonedDateTime.
pub(crate) fn diff_zoned(ns1: i128, ns2: i128, tz: &TimeZone, cal: Cal, largest: Unit) -> TRes<InternalDuration> {
    if ns1 == ns2 {
        return Ok(InternalDuration::default());
    }
    let start = date_time_for(tz, ns1);
    let end = date_time_for(tz, ns2);
    if start.date == end.date {
        return Ok(InternalDuration { date: DateDuration::default(), time: ns2 - ns1 });
    }
    let sign: i64 = if ns2 - ns1 < 0 { -1 } else { 1 };
    let max_correction = if sign == 1 { 2 } else { 1 };
    let mut correction = 0;
    let time_diff = i128::from(end.time.ns_of_day() - start.time.ns_of_day());
    if time_diff.signum() as i64 == -sign {
        correction += 1;
    }
    let mut found = None;
    while correction <= max_correction {
        let inter_date = end.date.add_days(-correction * sign);
        let inter = IsoDateTime::new(inter_date, start.time);
        let ins = epoch_for(tz, inter, Disambiguation::Compatible)?;
        let time = ns2 - ins;
        if time.signum() as i64 != -sign {
            found = Some((inter_date, time));
            break;
        }
        correction += 1;
    }
    let Some((inter_date, time)) = found else {
        return Err(TErr::range("could not compute the difference in this time zone"));
    };
    let date = date_until(cal, start.date, inter_date, largest.larger(Unit::Day))?;
    Ok(InternalDuration { date, time })
}

/// DifferenceZonedDateTimeWithRounding.
#[allow(clippy::too_many_arguments)]
pub(crate) fn diff_zoned_rounded(
    ns1: i128,
    ns2: i128,
    tz: &TimeZone,
    cal: Cal,
    largest: Unit,
    inc: u32,
    smallest: Unit,
    mode: RoundingMode,
) -> TRes<InternalDuration> {
    if !largest.is_date() {
        let time = round_time(ns2 - ns1, inc, smallest, mode)?;
        return Ok(InternalDuration { date: DateDuration::default(), time });
    }
    let diff = diff_zoned(ns1, ns2, tz, cal, largest)?;
    if smallest == Unit::Nanosecond && inc == 1 {
        return Ok(diff);
    }
    let dt = date_time_for(tz, ns1);
    round_relative(&diff, ns2, Anchor { dt, tz: Some(tz), cal, origin_ns: ns1 }, largest, inc, smallest, mode)
}

/// DifferenceZonedDateTimeWithTotal.
pub(crate) fn diff_zoned_total(ns1: i128, ns2: i128, tz: &TimeZone, cal: Cal, unit: Unit) -> TRes<f64> {
    if !unit.is_date() {
        return Ok(total_time(ns2 - ns1, unit));
    }
    let diff = diff_zoned(ns1, ns2, tz, cal, unit)?;
    let dt = date_time_for(tz, ns1);
    total_relative(&diff, ns2, Anchor { dt, tz: Some(tz), cal, origin_ns: ns1 }, unit)
}

// ---------------------------------------------------------------------------
// The class

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::ZonedDateTime, 2, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    install_cal_getters(vm, p, DATE_GETTERS);
    install_cal_getters(vm, p, TIME_GETTERS);
    getter(vm, p, "timeZoneId", g_time_zone_id);
    getter(vm, p, "epochMilliseconds", g_epoch_ms);
    getter(vm, p, "epochNanoseconds", g_epoch_ns);
    getter(vm, p, "offsetNanoseconds", g_offset_ns);
    getter(vm, p, "offset", g_offset);
    getter(vm, p, "hoursInDay", g_hours_in_day);
    method(vm, p, "with", 1, with);
    method(vm, p, "withPlainTime", 0, with_plain_time);
    method(vm, p, "withTimeZone", 1, with_time_zone);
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
    method(vm, p, "startOfDay", 0, start_of_day_m);
    method(vm, p, "getTimeZoneTransition", 1, get_time_zone_transition);
    method(vm, p, "toInstant", 0, to_instant);
    method(vm, p, "toPlainDate", 0, to_plain_date);
    method(vm, p, "toPlainTime", 0, to_plain_time);
    method(vm, p, "toPlainDateTime", 0, to_plain_date_time);
}

cal_getters!(Class::ZonedDateTime);

fn this_zdt(vm: &mut Vm, this: &Val) -> Result<(i128, TimeZone, Cal), Val> {
    match this_slot(vm, this, Class::ZonedDateTime)? {
        Slot::ZonedDateTime { ns, tz, cal } => Ok((ns, tz, cal)),
        _ => unreachable!(),
    }
}

pub(crate) fn create_zdt(vm: &mut Vm, ns: i128, tz: TimeZone, cal: Cal, nt: Option<ObjRef>) -> R {
    if !iso::valid_epoch_ns(ns) {
        return Err(vm.range_error_v("instant out of range"));
    }
    create(vm, Slot::ZonedDateTime { ns, tz, cal }, nt)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::ZonedDateTime)?;
    let ns = to_epoch_ns(vm, &arg(args, 0))?;
    let tzv = arg(args, 1);
    if !is_string(&tzv) {
        return Err(vm.type_error_v("time zone must be a string"));
    }
    let s = vm.to_string_v(&tzv)?;
    let Some(id) = super::parse::parse_tz_identifier(&s) else {
        return Err(vm.range_error_v(&format!("invalid time zone: {s}")));
    };
    let tz = t(vm, super::tz::time_zone_from_id(&id))?;
    let cal = ctor_calendar(vm, &arg(args, 2))?;
    create_zdt(vm, ns, tz, cal, nt)
}

/// ToTemporalZonedDateTime.
pub(crate) fn to_zdt(vm: &mut Vm, item: &Val, opts: &Val) -> Result<(i128, TimeZone, Cal), Val> {
    let mut ob = OffsetBehaviour::Option;
    let mut matching = MatchBehaviour::Exactly;
    let (date, time, tz, offset, disamb, opt, cal);
    if let Val::Object(obj) = item {
        if let Some(Slot::ZonedDateTime { ns, tz, cal }) = slot_of(vm, item) {
            let o = options(vm, opts)?;
            disambiguation(vm, o)?;
            offset_option(vm, o, OffsetOpt::Reject)?;
            overflow(vm, o)?;
            return Ok((ns, tz, cal));
        }
        cal = calendar_with_iso_default(vm, *obj)?;
        let want = Want { offset: true, time_zone: true, ..Want::DATE_TIME };
        let f = prepare_fields(vm, cal, *obj, want, Required::TimeZone)?;
        let o = options(vm, opts)?;
        disamb = disambiguation(vm, o)?;
        opt = offset_option(vm, o, OffsetOpt::Reject)?;
        let ov = overflow(vm, o)?;
        tz = f.time_zone.clone().expect("timeZone is required");
        offset = f.offset.as_ref().map(|x| x.1);
        let tf = f.time_or_zero();
        date = t(vm, date_from_fields(cal, f, ov))?;
        time = Some(t(vm, regulate_time(tf, ov))?);
        if offset.is_none() {
            ob = OffsetBehaviour::Wall;
        }
    } else {
        if !is_string(item) {
            return Err(vm.type_error_v("zoned date-time must be a string or object"));
        }
        let s = vm.to_string_v(item)?;
        let Some(p) = super::parse::parse_date_time(&s, true) else {
            return Err(vm.range_error_v(&format!("invalid zoned date-time: {s}")));
        };
        let ann = p.tz.clone().unwrap_or_default();
        tz = to_time_zone(vm, &Val::str(&ann))?;
        matching = MatchBehaviour::Minutes;
        offset = match p.offset {
            Some(super::parse::OffsetPart::Z) => {
                ob = OffsetBehaviour::Exact;
                None
            }
            None => {
                ob = OffsetBehaviour::Wall;
                None
            }
            Some(super::parse::OffsetPart::Num { ns, sub_minute }) => {
                if sub_minute {
                    matching = MatchBehaviour::Exactly;
                }
                Some(ns)
            }
        };
        cal = parsed_calendar(vm, &p.calendar)?;
        let o = options(vm, opts)?;
        disamb = disambiguation(vm, o)?;
        opt = offset_option(vm, o, OffsetOpt::Reject)?;
        overflow(vm, o)?;
        date = p.date().expect("date-time strings have dates");
        time = p.time;
    }
    let off = if ob == OffsetBehaviour::Option { offset.unwrap_or(0) } else { 0 };
    let ns = t(vm, interpret_offset(date, time, ob, off, &tz, disamb, opt, matching))?;
    Ok((ns, tz, cal))
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = to_zdt(vm, &arg(args, 0), &arg(args, 1))?;
    create_zdt(vm, ns, tz, cal, None)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (a, ..) = to_zdt(vm, &arg(args, 0), &Val::Undefined)?;
    let (b, ..) = to_zdt(vm, &arg(args, 1), &Val::Undefined)?;
    Ok(Val::Number(f64::from(iso::cmp(&a, &b))))
}

fn g_time_zone_id(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (_, tz, _) = this_zdt(vm, &this)?;
    Ok(Val::str(&tz.id()))
}

fn g_epoch_ms(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (ns, ..) = this_zdt(vm, &this)?;
    Ok(Val::Number(ns.div_euclid(1_000_000) as f64))
}

fn g_epoch_ns(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (ns, ..) = this_zdt(vm, &this)?;
    Ok(bigint(ns))
}

fn g_offset_ns(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (ns, tz, _) = this_zdt(vm, &this)?;
    Ok(Val::Number(tz.offset_ns(ns) as f64))
}

fn g_offset(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (ns, tz, _) = this_zdt(vm, &this)?;
    Ok(Val::str(&super::tz::format_offset_ns(tz.offset_ns(ns))))
}

fn g_hours_in_day(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
    let (ns, tz, _) = this_zdt(vm, &this)?;
    let today = date_time_for(&tz, ns).date;
    let a = t(vm, start_of_day(&tz, today))?;
    let b = t(vm, start_of_day(&tz, today.add_days(1)))?;
    Ok(Val::Number(total_time(b - a, Unit::Hour)))
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let like = reject_temporal_like(vm, &arg(args, 0))?;
    let off = tz.offset_ns(ns);
    let dt = date_time_for(&tz, ns);
    let mut base = fields_of(cal, dt.date, Some(dt.time));
    base.offset = Some((super::tz::format_offset_ns(off), off, true));
    let want = Want { offset: true, ..Want::DATE_TIME };
    let partial = prepare_fields(vm, cal, like, want, Required::Partial)?;
    let f = merge_fields(cal, base, partial);
    let o = options(vm, &arg(args, 1))?;
    let disamb = disambiguation(vm, o)?;
    let opt = offset_option(vm, o, OffsetOpt::Prefer)?;
    let ov = overflow(vm, o)?;
    let new_off = f.offset.as_ref().map_or(0, |x| x.1);
    let tf = f.time_or_zero();
    let date = t(vm, date_from_fields(cal, f, ov))?;
    let time = t(vm, regulate_time(tf, ov))?;
    let r = t(
        vm,
        interpret_offset(date, Some(time), OffsetBehaviour::Option, new_off, &tz, disamb, opt, MatchBehaviour::Exactly),
    )?;
    create_zdt(vm, r, tz, cal, None)
}

fn with_plain_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let date = date_time_for(&tz, ns).date;
    let a = arg(args, 0);
    let r = if a.is_undefined() {
        t(vm, start_of_day(&tz, date))?
    } else {
        let time = super::plain_time::to_time(vm, &a, &Val::Undefined)?;
        t(vm, epoch_for(&tz, IsoDateTime::new(date, time), Disambiguation::Compatible))?
    };
    create_zdt(vm, r, tz, cal, None)
}

fn with_time_zone(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, _, cal) = this_zdt(vm, &this)?;
    let tz = to_time_zone(vm, &arg(args, 0))?;
    create_zdt(vm, ns, tz, cal, None)
}

fn with_calendar(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, _) = this_zdt(vm, &this)?;
    let cal = to_calendar(vm, &arg(args, 0))?;
    create_zdt(vm, ns, tz, cal, None)
}

fn add_sub(vm: &mut Vm, this: &Val, args: &[Val], negate: bool) -> R {
    let (ns, tz, cal) = this_zdt(vm, this)?;
    let mut d = super::duration::to_duration(vm, &arg(args, 0))?;
    if negate {
        d = d.negated();
    }
    let o = options(vm, &arg(args, 1))?;
    let ov = overflow(vm, o)?;
    let internal = InternalDuration::from_duration(&d);
    let r = t(vm, add_zoned(ns, &tz, cal, &internal, ov))?;
    create_zdt(vm, r, tz, cal, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_sub(vm, &this, args, true)
}

fn difference(vm: &mut Vm, this: &Val, args: &[Val], since: bool) -> R {
    let (ns, tz, cal) = this_zdt(vm, this)?;
    let (other, other_tz, other_cal) = to_zdt(vm, &arg(args, 0), &Val::Undefined)?;
    if cal != other_cal {
        return Err(vm.range_error_v("zoned date-times must have the same calendar"));
    }
    let o = options(vm, &arg(args, 1))?;
    let s = diff_settings(vm, since, o, UnitGroup::DateTime, &[], Unit::Nanosecond, Unit::Hour)?;
    let out = if !s.largest.is_date() {
        let time = t(vm, round_time(other - ns, s.inc, s.smallest, s.mode))?;
        t(vm, duration_from_internal(&InternalDuration { date: DateDuration::default(), time }, s.largest))?
    } else {
        if !tz.equals(&other_tz) {
            return Err(vm.range_error_v("cannot compute a calendar difference across different time zones"));
        }
        if ns == other {
            Duration::default()
        } else {
            let r = t(vm, diff_zoned_rounded(ns, other, &tz, cal, s.largest, s.inc, s.smallest, s.mode))?;
            t(vm, duration_from_internal(&r, Unit::Hour))?
        }
    };
    let out = if since { out.negated() } else { out };
    super::duration::create_duration(vm, out, None)
}

fn until(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, false)
}

fn since(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    difference(vm, &this, args, true)
}

fn round(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let o = round_options(vm, &arg(args, 0))?;
    let (inc, mode, smallest) = round_settings(vm, o, true)?;
    if smallest == Unit::Day {
        validate_increment(vm, inc, 1, true)?;
    } else if let Some(max) = smallest.max_increment() {
        validate_increment(vm, inc, max, false)?;
    }
    if smallest == Unit::Nanosecond && inc == 1 {
        return create_zdt(vm, ns, tz, cal, None);
    }
    let dt = date_time_for(&tz, ns);
    let r = if smallest == Unit::Day {
        let start = t(vm, start_of_day(&tz, dt.date))?;
        let end = t(vm, start_of_day(&tz, dt.date.add_days(1)))?;
        let len = end - start;
        // After a backward shift the wall date can still read as this day when the next
        // day has already started (midnight happens twice). The result is still one of
        // the two starts of day: the instant counts as the last moment of this day.
        let progress = (ns - start).min(len - 1);
        start + round_i128(progress, len, mode)
    } else {
        let rounded = round_date_time(dt, inc, smallest, mode);
        let off = tz.offset_ns(ns);
        t(
            vm,
            interpret_offset(
                rounded.date,
                Some(rounded.time),
                OffsetBehaviour::Option,
                off,
                &tz,
                Disambiguation::Compatible,
                OffsetOpt::Prefer,
                MatchBehaviour::Exactly,
            ),
        )?
    };
    create_zdt(vm, r, tz, cal, None)
}

fn equals(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let (b, btz, bcal) = to_zdt(vm, &arg(args, 0), &Val::Undefined)?;
    Ok(Val::Bool(ns == b && tz.equals(&btz) && cal == bcal))
}

/// TemporalZonedDateTimeToString.
#[allow(clippy::too_many_arguments)]
pub(crate) fn zdt_to_string(
    ns: i128,
    tz: &TimeZone,
    cal: Cal,
    p: Precision,
    show_cal: ShowCalendar,
    show_tz: &str,
    show_offset: bool,
    inc: u32,
    unit: Unit,
    mode: RoundingMode,
) -> TRes<String> {
    let ns = round_as_if_positive(ns, i128::from(inc) * unit.ns(), mode);
    if !iso::valid_epoch_ns(ns) {
        return Err(TErr::range("instant out of range"));
    }
    let off = tz.offset_ns(ns);
    let dt = date_time_for(tz, ns);
    let mut s = format_date_time(dt, p);
    if show_offset {
        s.push_str(&offset_rounded(off));
    }
    match show_tz {
        "never" => {}
        "critical" => s.push_str(&format!("[!{}]", tz.id())),
        _ => s.push_str(&format!("[{}]", tz.id())),
    }
    s.push_str(&calendar_annotation(show_cal, cal));
    Ok(s)
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let show_cal = show_calendar(vm, o)?;
    let digits = fractional_digits(vm, o)?;
    let show_offset = string_option(vm, o, "offset", &["auto", "never"])?;
    let mode = rounding_mode(vm, o, RoundingMode::Trunc)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    let show_tz = string_option(vm, o, "timeZoneName", &["auto", "never", "critical"])?;
    validate_unit(vm, smallest, UnitGroup::Time, &[])?;
    if smallest == Some(UnitOpt::Unit(Unit::Hour)) {
        return Err(vm.range_error_v("smallestUnit must not be hour"));
    }
    let (p, unit, inc) = seconds_precision(vm, smallest, digits)?;
    let s = t(
        vm,
        zdt_to_string(
            ns,
            &tz,
            cal,
            p,
            show_cal,
            show_tz.as_deref().unwrap_or("auto"),
            show_offset.as_deref() != Some("never"),
            inc,
            unit,
            mode,
        ),
    )?;
    Ok(Val::str(&s))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let s = t(
        vm,
        zdt_to_string(ns, &tz, cal, Precision::Auto, ShowCalendar::Auto, "auto", true, 1, Unit::Nanosecond, RoundingMode::Trunc),
    )?;
    Ok(Val::str(&s))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    super::to_locale_string_via_intl(vm, this, args, super::Class::ZonedDateTime, to_json)
}

fn start_of_day_m(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let date = date_time_for(&tz, ns).date;
    let r = t(vm, start_of_day(&tz, date))?;
    create_zdt(vm, r, tz, cal, None)
}

fn get_time_zone_transition(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, tz, cal) = this_zdt(vm, &this)?;
    let a = arg(args, 0);
    if a.is_undefined() {
        return Err(vm.type_error_v("getTimeZoneTransition requires a direction"));
    }
    let o = if is_string(&a) {
        let o = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        data(vm, o, "direction", a.clone());
        Some(o)
    } else {
        options(vm, &a)?
    };
    let dir = string_option(vm, o, "direction", &["next", "previous"])?;
    let Some(dir) = dir else {
        return Err(vm.range_error_v("direction is required"));
    };
    match tz.transition(ns, dir == "next") {
        Some(r) if iso::valid_epoch_ns(r) => create_zdt(vm, r, tz, cal, None),
        _ => Ok(Val::Null),
    }
}

fn to_instant(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ns, ..) = this_zdt(vm, &this)?;
    create(vm, Slot::Instant(ns), None)
}

fn to_plain_date(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    create(vm, Slot::PlainDate(dt.date, cal), None)
}

fn to_plain_time(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let dt = dt_of(vm, &this)?;
    create(vm, Slot::PlainTime(dt.time), None)
}

fn to_plain_date_time(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (dt, cal) = cdt_of(vm, &this)?;
    create(vm, Slot::PlainDateTime(dt, cal), None)
}
