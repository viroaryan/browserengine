//! `Temporal.Duration` (§7).

use super::iso::{IsoDate, IsoDateTime, Time};
use super::js::*;
use super::math::*;
use super::tz::TimeZone;
use super::{Class, Slot, TErr};
use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

const FIELDS: [&str; 10] =
    ["years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds", "nanoseconds"];

pub(crate) fn install(vm: &mut Vm, ns: ObjRef) {
    let (c, p) = class(vm, ns, Class::Duration, 0, ctor);
    method(vm, c, "from", 1, from);
    method(vm, c, "compare", 2, compare);
    let getters: [(&str, NativeFn); 10] = [
        ("years", g_years),
        ("months", g_months),
        ("weeks", g_weeks),
        ("days", g_days),
        ("hours", g_hours),
        ("minutes", g_minutes),
        ("seconds", g_seconds),
        ("milliseconds", g_ms),
        ("microseconds", g_us),
        ("nanoseconds", g_ns),
    ];
    for (name, f) in getters {
        getter(vm, p, name, f);
    }
    getter(vm, p, "sign", g_sign);
    getter(vm, p, "blank", g_blank);
    method(vm, p, "with", 1, with);
    method(vm, p, "negated", 0, negated);
    method(vm, p, "abs", 0, abs);
    method(vm, p, "add", 1, add);
    method(vm, p, "subtract", 1, subtract);
    method(vm, p, "round", 1, round);
    method(vm, p, "total", 1, total);
    method(vm, p, "toString", 0, to_string);
    method(vm, p, "toJSON", 0, to_json);
    method(vm, p, "toLocaleString", 0, to_locale_string);
    method(vm, p, "valueOf", 0, value_of);
}

fn this_dur(vm: &mut Vm, this: &Val) -> Result<Duration, Val> {
    match this_slot(vm, this, Class::Duration)? {
        Slot::Duration(d) => Ok(d),
        _ => unreachable!(),
    }
}

/// CreateTemporalDuration.
pub(crate) fn create_duration(vm: &mut Vm, d: Duration, nt: Option<ObjRef>) -> R {
    if !d.is_valid() {
        return Err(vm.range_error_v("duration out of range"));
    }
    let mut d = d;
    for v in &mut d.f {
        *v += 0.0;
    }
    create(vm, Slot::Duration(d), nt)
}

fn ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    require_new(vm, nt, Class::Duration)?;
    let mut f = [0.0; 10];
    for (k, v) in f.iter_mut().enumerate() {
        let a = arg(args, k);
        if !a.is_undefined() {
            *v = to_int_if_integral(vm, &a)?;
        }
    }
    create_duration(vm, Duration { f }, nt)
}

/// ToTemporalPartialDurationRecord: reads the fields in alphabetical order.
fn partial(vm: &mut Vm, v: &Val) -> Result<[Option<f64>; 10], Val> {
    let Val::Object(o) = v else {
        return Err(vm.type_error_v("duration-like must be an object"));
    };
    let o = Val::Object(*o);
    let mut out = [None; 10];
    let mut sorted: Vec<(usize, &str)> = FIELDS.iter().copied().enumerate().collect();
    sorted.sort_by(|a, b| a.1.cmp(b.1));
    let mut any = false;
    for (k, name) in sorted {
        let v = vm.get_v(&o, name)?;
        if !v.is_undefined() {
            any = true;
            out[k] = Some(to_int_if_integral(vm, &v)?);
        }
    }
    if !any {
        return Err(vm.type_error_v("duration-like object has no duration properties"));
    }
    Ok(out)
}

/// ToTemporalDuration.
pub(crate) fn to_duration(vm: &mut Vm, item: &Val) -> Result<Duration, Val> {
    if let Some(Slot::Duration(d)) = slot_of(vm, item) {
        return Ok(d);
    }
    if !matches!(item, Val::Object(_)) {
        if !is_string(item) {
            return Err(vm.type_error_v("duration must be a string or object"));
        }
        let s = vm.to_string_v(item)?;
        let Some(p) = super::parse::parse_duration(&s) else {
            return Err(vm.range_error_v(&format!("invalid duration: {s}")));
        };
        let d = Duration { f: p.fields };
        if !d.is_valid() {
            return Err(vm.range_error_v("duration out of range"));
        }
        return Ok(d);
    }
    let p = partial(vm, item)?;
    let d = Duration { f: p.map(|v| v.unwrap_or(0.0)) };
    if !d.is_valid() {
        return Err(vm.range_error_v("duration out of range"));
    }
    Ok(d)
}

fn from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = to_duration(vm, &arg(args, 0))?;
    create_duration(vm, d, None)
}

/// The relativeTo option: a plain date or a zoned date-time.
pub(crate) enum RelativeTo {
    None,
    Plain(IsoDate, Cal),
    Zoned(i128, TimeZone, Cal),
}

/// GetTemporalRelativeToOption.
pub(crate) fn relative_to(vm: &mut Vm, o: Option<ObjRef>) -> Result<RelativeTo, Val> {
    let v = get(vm, o, "relativeTo")?;
    if v.is_undefined() {
        return Ok(RelativeTo::None);
    }
    use super::zoned::{MatchBehaviour, OffsetBehaviour};
    let mut offset_behaviour = OffsetBehaviour::Option;
    let mut matching = MatchBehaviour::Exactly;
    let (date, time, tz, offset_ns, cal): (IsoDate, Option<Time>, Option<TimeZone>, i64, Cal);
    if let Val::Object(obj) = v {
        match slot_of(vm, &v) {
            Some(Slot::ZonedDateTime { ns, tz, cal }) => return Ok(RelativeTo::Zoned(ns, tz, cal)),
            Some(Slot::PlainDate(d, cal)) => return Ok(RelativeTo::Plain(d, cal)),
            Some(Slot::PlainDateTime(dt, cal)) => return Ok(RelativeTo::Plain(dt.date, cal)),
            _ => {}
        }
        cal = calendar_with_iso_default(vm, obj)?;
        let want = Want { offset: true, time_zone: true, ..Want::DATE_TIME };
        let f = prepare_fields(vm, cal, obj, want, Required::None)?;
        let tz_field = f.time_zone.clone();
        let off = f.offset.clone();
        let tf = f.time_or_zero();
        let d = t(vm, date_from_fields(cal, f, Overflow::Constrain))?;
        let tm = t(vm, regulate_time(tf, Overflow::Constrain))?;
        if off.is_none() {
            offset_behaviour = OffsetBehaviour::Wall;
        }
        date = d;
        time = Some(tm);
        tz = tz_field;
        offset_ns = off.map_or(0, |o| o.1);
    } else {
        if !is_string(&v) {
            return Err(vm.type_error_v("relativeTo must be a string or object"));
        }
        let s = vm.to_string_v(&v)?;
        let parsed = super::parse::parse_date_time(&s, true).or_else(|| super::parse::parse_date_time(&s, false));
        let Some(p) = parsed else {
            return Err(vm.range_error_v(&format!("invalid relativeTo: {s}")));
        };
        let mut zone = None;
        let mut off = 0;
        if let Some(ann) = &p.tz {
            zone = Some(to_time_zone(vm, &Val::str(ann))?);
            match p.offset {
                Some(super::parse::OffsetPart::Z) => offset_behaviour = OffsetBehaviour::Exact,
                None => offset_behaviour = OffsetBehaviour::Wall,
                Some(super::parse::OffsetPart::Num { ns, sub_minute }) => {
                    off = ns;
                    if !sub_minute {
                        matching = MatchBehaviour::Minutes;
                    }
                }
            }
            if matches!(p.offset, Some(super::parse::OffsetPart::Z) | None) {
                matching = MatchBehaviour::Minutes;
            }
        }
        cal = parsed_calendar(vm, &p.calendar)?;
        date = p.date().expect("date-time strings have dates");
        time = p.time;
        tz = zone;
        offset_ns = off;
    }
    let Some(tz) = tz else {
        if !super::iso::date_within_limits(date) {
            return Err(vm.range_error_v("relativeTo date out of range"));
        }
        return Ok(RelativeTo::Plain(date, cal));
    };
    let ns = t(
        vm,
        super::zoned::interpret_offset(
            date,
            time,
            offset_behaviour,
            offset_ns,
            &tz,
            super::tz::Disambiguation::Compatible,
            OffsetOpt::Reject,
            matching,
        ),
    )?;
    Ok(RelativeTo::Zoned(ns, tz, cal))
}

/// DateDurationDays.
fn date_duration_days(d: &DateDuration, rel: IsoDate, cal: Cal) -> Result<f64, TErr> {
    let ymw = DateDuration::new(d.years, d.months, d.weeks, 0.0);
    if ymw.sign() == 0 {
        return Ok(d.days);
    }
    let later = date_add(cal, rel, &ymw, Overflow::Constrain)?;
    Ok(d.days + (later.epoch_days() - rel.epoch_days()) as f64)
}

fn compare(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let one = to_duration(vm, &arg(args, 0))?;
    let two = to_duration(vm, &arg(args, 1))?;
    let o = options(vm, &arg(args, 2))?;
    let rel = relative_to(vm, o)?;
    if one.f == two.f {
        return Ok(Val::Number(0.0));
    }
    let l1 = one.default_largest_unit();
    let l2 = two.default_largest_unit();
    let d1 = InternalDuration::from_duration(&one);
    let d2 = InternalDuration::from_duration(&two);
    if let RelativeTo::Zoned(ns, tz, cal) = &rel
        && (l1.is_date() || l2.is_date())
    {
        let a = t(vm, super::zoned::add_zoned(*ns, tz, *cal, &d1, Overflow::Constrain))?;
        let b = t(vm, super::zoned::add_zoned(*ns, tz, *cal, &d2, Overflow::Constrain))?;
        return Ok(Val::Number(f64::from(super::iso::cmp(&a, &b))));
    }
    let (days1, days2) = if l1.is_calendar() || l2.is_calendar() {
        let RelativeTo::Plain(p, cal) = rel else {
            return Err(vm.range_error_v("a relativeTo date is required to compare durations with calendar units"));
        };
        (t(vm, date_duration_days(&d1.date, p, cal))?, t(vm, date_duration_days(&d2.date, p, cal))?)
    } else {
        (one.days(), two.days())
    };
    let t1 = t(vm, check_time(d1.time + (days1 as i128) * super::iso::NS_PER_DAY))?;
    let t2 = t(vm, check_time(d2.time + (days2 as i128) * super::iso::NS_PER_DAY))?;
    Ok(Val::Number(f64::from(super::iso::cmp(&t1, &t2))))
}

fn field(vm: &mut Vm, this: &Val, k: usize) -> R {
    let d = this_dur(vm, this)?;
    Ok(Val::Number(d.f[k]))
}

macro_rules! dur_getter {
    ($name:ident, $k:expr) => {
        fn $name(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
            field(vm, &this, $k)
        }
    };
}
dur_getter!(g_years, 0);
dur_getter!(g_months, 1);
dur_getter!(g_weeks, 2);
dur_getter!(g_days, 3);
dur_getter!(g_hours, 4);
dur_getter!(g_minutes, 5);
dur_getter!(g_seconds, 6);
dur_getter!(g_ms, 7);
dur_getter!(g_us, 8);
dur_getter!(g_ns, 9);

fn g_sign(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    Ok(Val::Number(f64::from(d.sign())))
}

fn g_blank(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    Ok(Val::Bool(d.sign() == 0))
}

fn with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    let p = partial(vm, &arg(args, 0))?;
    let mut f = d.f;
    for (k, v) in p.iter().enumerate() {
        if let Some(v) = v {
            f[k] = *v;
        }
    }
    create_duration(vm, Duration { f }, None)
}

fn negated(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    create_duration(vm, d.negated(), None)
}

fn abs(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    create_duration(vm, Duration { f: d.f.map(f64::abs) }, None)
}

fn add_durations(vm: &mut Vm, this: &Val, other: &Val, subtract: bool) -> R {
    let d = this_dur(vm, this)?;
    let mut o = to_duration(vm, other)?;
    if subtract {
        o = o.negated();
    }
    let largest = d.default_largest_unit().larger(o.default_largest_unit());
    if largest.is_calendar() {
        return Err(vm.range_error_v("cannot add durations with years, months or weeks without a relativeTo"));
    }
    let a = InternalDuration::from_duration_24h(&d);
    let b = InternalDuration::from_duration_24h(&o);
    let time = t(vm, add_time(a.time, b.time))?;
    let r = t(vm, duration_from_internal(&InternalDuration { date: DateDuration::default(), time }, largest))?;
    create_duration(vm, r, None)
}

fn add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_durations(vm, &this, &arg(args, 0), false)
}

fn subtract(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    add_durations(vm, &this, &arg(args, 0), true)
}

/// A string argument turned into `{ [key]: s }` (a null-prototype object).
fn string_to_options(vm: &mut Vm, v: &Val, key: &str) -> Result<Option<ObjRef>, Val> {
    if is_string(v) {
        let o = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        data(vm, o, key, v.clone());
        return Ok(Some(o));
    }
    options(vm, v)
}

/// Difference of two plain date-times with rounding (DifferencePlainDateTimeWithRounding).
#[allow(clippy::too_many_arguments)]
pub(crate) fn diff_plain_rounded(
    cal: Cal,
    a: IsoDateTime,
    b: IsoDateTime,
    largest: Unit,
    inc: u32,
    smallest: Unit,
    mode: RoundingMode,
) -> Result<InternalDuration, TErr> {
    if a == b {
        return Ok(InternalDuration::default());
    }
    if !super::iso::date_time_within_limits(a) || !super::iso::date_time_within_limits(b) {
        return Err(TErr::range("date-time out of range"));
    }
    let diff = difference_date_time(cal, a, b, largest)?;
    if smallest == Unit::Nanosecond && inc == 1 {
        return Ok(diff);
    }
    round_relative(&diff, b.utc_epoch_ns(), Anchor { dt: a, tz: None, cal, origin_ns: a.utc_epoch_ns() }, largest, inc, smallest, mode)
}

/// DifferencePlainDateTimeWithTotal.
fn diff_plain_total(cal: Cal, a: IsoDateTime, b: IsoDateTime, unit: Unit) -> Result<f64, TErr> {
    if a == b {
        return Ok(0.0);
    }
    if !super::iso::date_time_within_limits(a) || !super::iso::date_time_within_limits(b) {
        return Err(TErr::range("date-time out of range"));
    }
    let diff = difference_date_time(cal, a, b, unit)?;
    if unit == Unit::Nanosecond {
        return Ok(diff.time as f64);
    }
    total_relative(&diff, b.utc_epoch_ns(), Anchor { dt: a, tz: None, cal, origin_ns: a.utc_epoch_ns() }, unit)
}

fn round(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    let a0 = arg(args, 0);
    if a0.is_undefined() {
        return Err(vm.type_error_v("round requires an argument"));
    }
    let o = string_to_options(vm, &a0, "smallestUnit")?;
    let largest_opt = unit_option(vm, o, "largestUnit")?;
    let rel = relative_to(vm, o)?;
    let inc = rounding_increment(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::HalfExpand)?;
    let smallest_opt = unit_option(vm, o, "smallestUnit")?;
    validate_unit(vm, smallest_opt, UnitGroup::DateTime, &[])?;
    let smallest_present = smallest_opt.is_some();
    let smallest = match smallest_opt {
        Some(UnitOpt::Unit(u)) => u,
        _ => Unit::Nanosecond,
    };
    let existing = d.default_largest_unit();
    let default_largest = existing.larger(smallest);
    let largest_present = largest_opt.is_some();
    let largest = match largest_opt {
        None | Some(UnitOpt::Auto) => default_largest,
        Some(UnitOpt::Unit(u)) => u,
    };
    if !smallest_present && !largest_present {
        return Err(vm.range_error_v("one of smallestUnit or largestUnit is required"));
    }
    if largest.larger(smallest) != largest {
        return Err(vm.range_error_v("largestUnit must be larger than smallestUnit"));
    }
    if let Some(max) = smallest.max_increment() {
        validate_increment(vm, inc, max, false)?;
    }
    if inc > 1 && largest != smallest && smallest.is_date() {
        return Err(vm.range_error_v("roundingIncrement must be 1 for date units unless largestUnit equals smallestUnit"));
    }
    match rel {
        RelativeTo::Zoned(ns, tz, cal) => {
            let internal = InternalDuration::from_duration(&d);
            let target = t(vm, super::zoned::add_zoned(ns, &tz, cal, &internal, Overflow::Constrain))?;
            let r = t(vm, super::zoned::diff_zoned_rounded(ns, target, &tz, cal, largest, inc, smallest, mode))?;
            let out = t(vm, duration_from_internal(&r, if largest.is_date() { Unit::Hour } else { largest }))?;
            create_duration(vm, out, None)
        }
        RelativeTo::Plain(p, cal) => {
            let internal = InternalDuration::from_duration_24h(&d);
            let (days, time) = Time::MIDNIGHT.add_ns(internal.time);
            let dd = DateDuration { days: internal.date.days + days as f64, ..internal.date };
            let target = t(vm, date_add(cal, p, &dd, Overflow::Constrain))?;
            let r = t(
                vm,
                diff_plain_rounded(cal, IsoDateTime::new(p, Time::MIDNIGHT), IsoDateTime::new(target, time), largest, inc, smallest, mode),
            )?;
            let out = t(vm, duration_from_internal(&r, largest))?;
            create_duration(vm, out, None)
        }
        RelativeTo::None => {
            if existing.is_calendar() || largest.is_calendar() {
                return Err(vm.range_error_v("a relativeTo is required to round durations with calendar units"));
            }
            let internal = InternalDuration::from_duration_24h(&d);
            let r = if smallest == Unit::Day {
                let days = round_i128(internal.time, i128::from(inc) * super::iso::NS_PER_DAY, mode) / super::iso::NS_PER_DAY;
                let dd = t(vm, DateDuration::new(0.0, 0.0, 0.0, days as f64 + 0.0).checked())?;
                InternalDuration { date: dd, time: 0 }
            } else {
                let time = t(vm, round_time(internal.time, inc, smallest, mode))?;
                InternalDuration { date: DateDuration::default(), time }
            };
            let out = t(vm, duration_from_internal(&r, largest))?;
            create_duration(vm, out, None)
        }
    }
}

fn total(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    let a0 = arg(args, 0);
    if a0.is_undefined() {
        return Err(vm.type_error_v("total requires an argument"));
    }
    let o = string_to_options(vm, &a0, "unit")?;
    let rel = relative_to(vm, o)?;
    let unit = unit_option(vm, o, "unit")?;
    let Some(unit_opt) = unit else {
        return Err(vm.range_error_v("unit is required"));
    };
    validate_unit(vm, Some(unit_opt), UnitGroup::DateTime, &[])?;
    let UnitOpt::Unit(unit) = unit_opt else { unreachable!() };
    let total = match rel {
        RelativeTo::Zoned(ns, tz, cal) => {
            let internal = InternalDuration::from_duration(&d);
            let target = t(vm, super::zoned::add_zoned(ns, &tz, cal, &internal, Overflow::Constrain))?;
            t(vm, super::zoned::diff_zoned_total(ns, target, &tz, cal, unit))?
        }
        RelativeTo::Plain(p, cal) => {
            let internal = InternalDuration::from_duration_24h(&d);
            let (days, time) = Time::MIDNIGHT.add_ns(internal.time);
            let dd = DateDuration { days: internal.date.days + days as f64, ..internal.date };
            let target = t(vm, date_add(cal, p, &dd, Overflow::Constrain))?;
            t(vm, diff_plain_total(cal, IsoDateTime::new(p, Time::MIDNIGHT), IsoDateTime::new(target, time), unit))?
        }
        RelativeTo::None => {
            let largest = d.default_largest_unit();
            if largest.is_calendar() || unit.is_calendar() {
                return Err(vm.range_error_v("a relativeTo is required for calendar units"));
            }
            let internal = InternalDuration::from_duration_24h(&d);
            total_time(internal.time, unit)
        }
    };
    Ok(Val::Number(total))
}

/// A Number as a plain integer string (no exponent).
pub(crate) fn int_string(v: f64) -> String {
    format!("{}", v.abs())
}

/// TemporalDurationToString.
pub(crate) fn duration_to_string(d: &Duration, p: Precision) -> String {
    let f = &d.f;
    let mut date = String::new();
    for (k, u) in ["Y", "M", "W", "D"].iter().enumerate() {
        if f[k] != 0.0 {
            date.push_str(&int_string(f[k]));
            date.push_str(u);
        }
    }
    let mut time = String::new();
    if f[4] != 0.0 {
        time.push_str(&int_string(f[4]));
        time.push('H');
    }
    if f[5] != 0.0 {
        time.push_str(&int_string(f[5]));
        time.push('M');
    }
    let zero_higher = f[..6].iter().all(|v| *v == 0.0);
    let secs: i128 = (f[6] as i128) * 1_000_000_000 + (f[7] as i128) * 1_000_000 + (f[8] as i128) * 1000 + f[9] as i128;
    if secs != 0 || zero_higher || p != Precision::Auto {
        let a = secs.abs();
        time.push_str(&format!("{}{}", a / 1_000_000_000, format_fraction((a % 1_000_000_000) as u32, p)));
        time.push('S');
    }
    let mut out = String::new();
    if d.sign() < 0 {
        out.push('-');
    }
    out.push('P');
    out.push_str(&date);
    if !time.is_empty() {
        out.push('T');
        out.push_str(&time);
    }
    out
}

fn to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    let o = options(vm, &arg(args, 0))?;
    let digits = fractional_digits(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::Trunc)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    validate_unit(vm, smallest, UnitGroup::Time, &[])?;
    if matches!(smallest, Some(UnitOpt::Unit(Unit::Hour | Unit::Minute))) {
        return Err(vm.range_error_v("smallestUnit must be seconds or smaller"));
    }
    let (p, unit, inc) = seconds_precision(vm, smallest, digits)?;
    if unit == Unit::Nanosecond && inc == 1 {
        return Ok(Val::str(&duration_to_string(&d, p)));
    }
    let largest = d.default_largest_unit();
    let internal = InternalDuration::from_duration(&d);
    let time = t(vm, round_time(internal.time, inc, unit, mode))?;
    let r = t(vm, duration_from_internal(&InternalDuration { date: internal.date, time }, largest.larger(Unit::Second)))?;
    Ok(Val::str(&duration_to_string(&r, p)))
}

fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let d = this_dur(vm, &this)?;
    Ok(Val::str(&duration_to_string(&d, Precision::Auto)))
}

/// Temporal.Duration.prototype.toLocaleString: `new Intl.DurationFormat(locales,
/// options).format(this)`, through the entry point that `intl_boot.js` defines (it uses the
/// realm's own %Intl.DurationFormat%). Without Intl it falls back to the ISO string.
fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_dur(vm, &this)?;
    let global = Val::Object(vm.global);
    let f = vm.get_v(&global, "__pritiIntlDurationToLocale")?;
    if let Val::Object(_) = f {
        let locales = args.first().cloned().unwrap_or(Val::Undefined);
        let options = args.get(1).cloned().unwrap_or(Val::Undefined);
        return vm.call_v(&f, Val::Undefined, &[this, locales, options]);
    }
    to_json(vm, this, &[], None)
}

pub(crate) fn value_of(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Err(vm.type_error_v("Temporal objects cannot be converted to primitives; use compare() or equals()"))
}
