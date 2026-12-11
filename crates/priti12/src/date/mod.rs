//! The `Date` constructor and `Date.prototype` (ECMA-262 §21.4), with the locale methods
//! of ECMA-402 §20.4 and the Annex B methods.
//!
//! - [`time`]: time values, calendar math, local time through a time zone.
//! - [`format`]: `toString`, `toUTCString`, `toISOString` and friends.
//! - [`parse`]: `Date.parse`: the ISO format exactly, other common forms leniently.
//! - [`locale`]: `toLocaleString` and its options, shared with `Intl.DateTimeFormat`.
//! - [`zone_names`]: built-in zone rules and English zone names.

pub mod format;
pub mod locale;
pub mod parse;
pub mod time;
pub mod zone_names;

use std::rc::Rc;

use crate::collections::{ctor, make_native, method, proto_from};
use crate::heap::*;
use crate::temporal::tz::TimeZone;
use crate::value::*;
use crate::vm::{Hint, Realm, Vm};
use time::{Fields, local_time, make_full_year, time_clip, utc};

type R = Result<Val, Val>;

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

impl Vm {
    /// The local time zone used by `Date` and `Temporal.Now`.
    pub fn local_time_zone(&mut self) -> Rc<TimeZone> {
        if let Some(tz) = &self.date_tz {
            return tz.clone();
        }
        let tz = Rc::new(system_zone());
        self.date_tz = Some(tz.clone());
        tz
    }

    /// Sets the local time zone from an IANA name (`Asia/Kolkata`), a UTC offset
    /// (`+05:30`) or a POSIX TZ rule (`IST-5:30`). Returns false, changing nothing, when
    /// the zone is not known.
    pub fn set_time_zone(&mut self, id: &str) -> bool {
        match time_zone_from_str(id) {
            Some(tz) => {
                self.date_tz = Some(Rc::new(tz));
                true
            }
            None => false,
        }
    }
}

thread_local! {
    static SYSTEM_ZONE: std::cell::OnceCell<TimeZone> = const { std::cell::OnceCell::new() };
}

/// The host's zone, looked up once per thread.
fn system_zone() -> TimeZone {
    SYSTEM_ZONE.with(|c| c.get_or_init(crate::temporal::tz::system_time_zone).clone())
}

/// A zone from an identifier, an offset, or a POSIX rule.
pub fn time_zone_from_str(id: &str) -> Option<TimeZone> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    if let Some(m) = parse_offset_id(id) {
        return Some(TimeZone::Offset(m));
    }
    if let Ok(tz) = crate::temporal::tz::time_zone_from_id(&crate::temporal::parse::TzId::Name(id.to_string())) {
        return Some(tz);
    }
    let rule = crate::temporal::tz::parse_posix_tz(id)?;
    Some(TimeZone::Named {
        id: Rc::from(id),
        primary: Rc::from(id),
        zone: crate::temporal::tz::Zone::Rules(Rc::new(crate::temporal::tz::ZoneRules {
            transitions: Vec::new(),
            offsets: Vec::new(),
            initial: rule.std_offset,
            tail: Some(rule),
        })),
    })
}

/// `+05:30`, `-0800`, `+05` → minutes.
fn parse_offset_id(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let sign = match b.first()? {
        b'+' => 1,
        b'-' | b'\xe2' => -1,
        _ => return None,
    };
    let rest = s.get(1..)?;
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if !digits.bytes().all(|c| c.is_ascii_digit()) || !matches!(digits.len(), 2 | 4) {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = if digits.len() == 4 { digits[2..].parse().ok()? } else { 0 };
    (h < 24 && m < 60).then_some(sign * (h * 60 + m))
}

pub(crate) fn install(vm: &mut Vm, realm: Realm) {
    let p = realm.date_proto;
    let c = ctor(vm, "Date", 7, date_ctor, p);
    method(vm, c, "now", 0, date_now);
    method(vm, c, "parse", 1, date_parse);
    method(vm, c, "UTC", 7, date_utc);
    let methods: &[(&str, u32, NativeFn)] = &[
        ("getTime", 0, get_time),
        ("valueOf", 0, get_time),
        ("setTime", 1, set_time),
        ("getTimezoneOffset", 0, get_timezone_offset),
        ("getFullYear", 0, get_full_year),
        ("getUTCFullYear", 0, get_utc_full_year),
        ("getMonth", 0, get_month),
        ("getUTCMonth", 0, get_utc_month),
        ("getDate", 0, get_date),
        ("getUTCDate", 0, get_utc_date),
        ("getDay", 0, get_day),
        ("getUTCDay", 0, get_utc_day),
        ("getHours", 0, get_hours),
        ("getUTCHours", 0, get_utc_hours),
        ("getMinutes", 0, get_minutes),
        ("getUTCMinutes", 0, get_utc_minutes),
        ("getSeconds", 0, get_seconds),
        ("getUTCSeconds", 0, get_utc_seconds),
        ("getMilliseconds", 0, get_milliseconds),
        ("getUTCMilliseconds", 0, get_utc_milliseconds),
        ("setFullYear", 3, set_full_year),
        ("setUTCFullYear", 3, set_utc_full_year),
        ("setMonth", 2, set_month),
        ("setUTCMonth", 2, set_utc_month),
        ("setDate", 1, set_date),
        ("setUTCDate", 1, set_utc_date),
        ("setHours", 4, set_hours),
        ("setUTCHours", 4, set_utc_hours),
        ("setMinutes", 3, set_minutes),
        ("setUTCMinutes", 3, set_utc_minutes),
        ("setSeconds", 2, set_seconds),
        ("setUTCSeconds", 2, set_utc_seconds),
        ("setMilliseconds", 1, set_milliseconds),
        ("setUTCMilliseconds", 1, set_utc_milliseconds),
        ("toISOString", 0, to_iso_string),
        ("toJSON", 1, to_json),
        ("toString", 0, to_string),
        ("toDateString", 0, to_date_string),
        ("toTimeString", 0, to_time_string),
        ("toUTCString", 0, to_utc_string),
        ("toLocaleString", 0, to_locale_string),
        ("toLocaleDateString", 0, to_locale_date_string),
        ("toLocaleTimeString", 0, to_locale_time_string),
        ("toTemporalInstant", 0, to_temporal_instant),
        ("getYear", 0, get_year),
        ("setYear", 1, set_year),
    ];
    for (name, len, f) in methods {
        method(vm, p, name, *len, *f);
    }
    // Annex B: toGMTString is the same function object as toUTCString.
    if let Ok(v) = vm.get_v(&Val::Object(p), "toUTCString") {
        vm.define_hidden_v(p, "toGMTString", v);
    }
    let tp = make_native(vm, "[Symbol.toPrimitive]", 1, to_primitive, false);
    let sym = realm.sym_to_primitive;
    vm.heap.get_mut(p).insert_sym(
        sym,
        Property { slot: Slot::Data(Val::Object(tp)), enumerable: false, writable: false, configurable: true },
    );
}

/// thisTimeValue: the [[DateValue]] of a Date object, or a TypeError.
fn this_date(vm: &mut Vm, this: &Val) -> Result<(ObjRef, f64), Val> {
    if let Val::Object(o) = this
        && let ObjectKind::Date(t) = vm.heap.get(*o).kind
    {
        return Ok((*o, t));
    }
    Err(vm.type_error_v("this is not a Date object."))
}

fn set_value(vm: &mut Vm, o: ObjRef, t: f64) -> R {
    vm.heap.get_mut(o).kind = ObjectKind::Date(t);
    Ok(Val::Number(t))
}

// ---- constructor and statics --------------------------------------------------------

fn date_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        let tz = vm.local_time_zone();
        return Ok(Val::String(Rc::from(format::to_date_string(&tz, time::now_ms()))));
    }
    let tv = match args.len() {
        0 => time::now_ms(),
        1 => {
            let v = &args[0];
            if let Val::Object(o) = v
                && let ObjectKind::Date(t) = vm.heap.get(*o).kind
            {
                t
            } else {
                let p = vm.to_primitive_v(v, Hint::Default)?;
                if let Some(s) = p.flatten_str() {
                    let tz = vm.local_time_zone();
                    parse::parse(&s, &tz)
                } else {
                    time_clip(vm.to_number_v(&p)?)
                }
            }
        }
        _ => {
            let f = fields_from_args(vm, args)?;
            let tz = vm.local_time_zone();
            time_clip(utc(&tz, time::from_fields(f)))
        }
    };
    let proto = proto_from(vm, nt, vm.realm.date_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Date(tv)));
    Ok(Val::Object(o))
}

/// The year-to-millisecond arguments of `new Date(y, m, ...)` and `Date.UTC`.
fn fields_from_args(vm: &mut Vm, args: &[Val]) -> Result<[f64; 7], Val> {
    let mut f = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    f[0] = vm.to_number_v(&arg(args, 0))?;
    for (i, slot) in f.iter_mut().enumerate().skip(1) {
        if i < args.len() {
            *slot = vm.to_number_v(&args[i])?;
        }
    }
    f[0] = make_full_year(f[0]);
    Ok(f)
}

fn date_now(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(time::now_ms()))
}

fn date_parse(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    let tz = vm.local_time_zone();
    Ok(Val::Number(parse::parse(&s, &tz)))
}

fn date_utc(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let f = fields_from_args(vm, args)?;
    Ok(Val::Number(time::clip_fields(f)))
}

// ---- getters -------------------------------------------------------------------------

fn get_time(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(this_date(vm, &this)?.1))
}

/// A field of the date, in local time or UTC.
fn field(vm: &mut Vm, this: &Val, local: bool, pick: fn(&Fields) -> f64) -> R {
    let (_, t) = this_date(vm, this)?;
    if t.is_nan() {
        return Ok(Val::Number(f64::NAN));
    }
    let t = if local {
        let tz = vm.local_time_zone();
        local_time(&tz, t)
    } else {
        t
    };
    Ok(Val::Number(Fields::of(t).map_or(f64::NAN, |f| pick(&f))))
}

macro_rules! getters {
    ($($local:ident, $utc:ident, $pick:expr;)*) => {$(
        fn $local(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { field(vm, &this, true, $pick) }
        fn $utc(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { field(vm, &this, false, $pick) }
    )*};
}

getters! {
    get_full_year, get_utc_full_year, |f| f.year as f64;
    get_month, get_utc_month, |f| f64::from(f.month);
    get_date, get_utc_date, |f| f64::from(f.date);
    get_day, get_utc_day, |f| f64::from(f.weekday);
    get_hours, get_utc_hours, |f| f64::from(f.hour);
    get_minutes, get_utc_minutes, |f| f64::from(f.minute);
    get_seconds, get_utc_seconds, |f| f64::from(f.second);
    get_milliseconds, get_utc_milliseconds, |f| f64::from(f.ms);
}

fn get_timezone_offset(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    if t.is_nan() {
        return Ok(Val::Number(f64::NAN));
    }
    let tz = vm.local_time_zone();
    Ok(Val::Number((t - local_time(&tz, t)) / time::MS_PER_MINUTE))
}

/// Annex B getYear: the local year minus 1900.
fn get_year(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    field(vm, &this, true, |f| f.year as f64 - 1900.0)
}

// ---- setters -------------------------------------------------------------------------

fn set_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, _) = this_date(vm, &this)?;
    let t = vm.to_number_v(&arg(args, 0))?;
    set_value(vm, o, time_clip(t))
}

/// The shared steps of the setters (§21.4.4.20-28): read the date value, convert every
/// argument that is present (the first always) in order, then, for a valid date (or for
/// `setFullYear`, which starts from +0), replace fields `first..first + n` and store
/// TimeClip of the result. Field indices are those of [`Fields::to_array`].
fn setter(vm: &mut Vm, this: &Val, args: &[Val], local: bool, first: usize, max: usize) -> R {
    let (o, t) = this_date(vm, this)?;
    let mut vals = [None; 4];
    for (i, slot) in vals.iter_mut().enumerate().take(max) {
        if i == 0 || i < args.len() {
            *slot = Some(vm.to_number_v(&arg(args, i))?);
        }
    }
    let tz = if local { Some(vm.local_time_zone()) } else { None };
    let t = if t.is_nan() {
        if first != 0 {
            return Ok(Val::Number(f64::NAN));
        }
        0.0
    } else {
        match &tz {
            Some(tz) => local_time(tz, t),
            None => t,
        }
    };
    let mut f = Fields::of(t).map_or([0.0; 7], Fields::to_array);
    for (i, v) in vals.iter().enumerate().take(max) {
        if let Some(v) = v {
            f[first + i] = *v;
        }
    }
    let new_t = time::from_fields(f);
    let u = match &tz {
        Some(tz) => utc(tz, new_t),
        None => new_t,
    };
    set_value(vm, o, time_clip(u))
}

macro_rules! setters {
    ($($local:ident, $utc:ident, $first:expr, $max:expr;)*) => {$(
        fn $local(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R { setter(vm, &this, args, true, $first, $max) }
        fn $utc(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R { setter(vm, &this, args, false, $first, $max) }
    )*};
}

setters! {
    set_full_year, set_utc_full_year, 0, 3;
    set_month, set_utc_month, 1, 2;
    set_date, set_utc_date, 2, 1;
    set_hours, set_utc_hours, 3, 4;
    set_minutes, set_utc_minutes, 4, 3;
    set_seconds, set_utc_seconds, 5, 2;
    set_milliseconds, set_utc_milliseconds, 6, 1;
}

/// Annex B setYear (§B.2.3.2).
fn set_year(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let y = vm.to_number_v(&arg(args, 0))?;
    let tz = vm.local_time_zone();
    let t = if t.is_nan() { 0.0 } else { local_time(&tz, t) };
    let yyyy = make_full_year(y);
    if yyyy.is_nan() {
        return set_value(vm, o, f64::NAN);
    }
    let Some(f) = Fields::of(t) else { return set_value(vm, o, f64::NAN) };
    let d = time::make_day(yyyy, f64::from(f.month), f64::from(f.date));
    let date = time::make_date(d, time::time_within_day(t));
    set_value(vm, o, time_clip(utc(&tz, date)))
}

// ---- conversions ---------------------------------------------------------------------

fn to_iso_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    match format::iso(t) {
        Some(s) => Ok(Val::String(Rc::from(s))),
        None => Err(vm.range_error_v("Invalid time value")),
    }
}

/// Date.prototype.toJSON (§21.4.4.37): generic; calls `toISOString` on the receiver.
fn to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = Val::Object(vm.to_object_v(&this)?);
    let tv = vm.to_primitive_v(&o, Hint::Number)?;
    if let Val::Number(n) = tv
        && !n.is_finite()
    {
        return Ok(Val::Null);
    }
    let f = vm.get_v(&o, "toISOString")?;
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v("toISOString is not a function"));
    }
    vm.call_v(&f, o, &[])
}

fn to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    let tz = vm.local_time_zone();
    Ok(Val::String(Rc::from(format::to_date_string(&tz, t))))
}

fn to_date_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    let tz = vm.local_time_zone();
    Ok(Val::String(Rc::from(format::to_date_only_string(&tz, t))))
}

fn to_time_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    let tz = vm.local_time_zone();
    Ok(Val::String(Rc::from(format::to_time_string(&tz, t))))
}

fn to_utc_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    Ok(Val::String(Rc::from(format::to_utc_string(t))))
}

fn to_temporal_instant(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    if !t.is_finite() {
        return Err(vm.range_error_v("Invalid time value"));
    }
    crate::temporal::instant::create_instant(vm, (t as i128) * 1_000_000, None)
}

/// Date.prototype[@@toPrimitive] (§21.4.4.45).
fn to_primitive(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("Date.prototype[Symbol.toPrimitive] called on a non-object"));
    }
    let hint = arg(args, 0);
    let try_first = match hint.flatten_str().as_deref() {
        Some("string" | "default") => Hint::String,
        Some("number") => Hint::Number,
        _ => return Err(vm.type_error_v("Invalid hint for Date.prototype[Symbol.toPrimitive]")),
    };
    ordinary_to_primitive(vm, &this, try_first)
}

/// OrdinaryToPrimitive (§7.1.1.1).
pub(crate) fn ordinary_to_primitive(vm: &mut Vm, o: &Val, hint: Hint) -> R {
    let order = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
    for name in order {
        let f = vm.get_v(o, name)?;
        if vm.is_callable_v(&f) {
            let r = vm.call_v(&f, o.clone(), &[])?;
            if !matches!(r, Val::Object(_)) {
                return Ok(r);
            }
        }
    }
    Err(vm.type_error_v("Cannot convert object to primitive value"))
}

// ---- locale methods (ECMA-402 §20.4) -------------------------------------------------

/// The first locale of a `locales` argument (a string or a list), if any.
pub(crate) fn requested_locale(vm: &mut Vm, locales: &Val) -> Result<Option<String>, Val> {
    match locales {
        Val::Undefined => Ok(None),
        v if v.flatten_str().is_some() => Ok(v.flatten_str().map(|s| s.to_string())),
        Val::Object(_) => {
            let first = vm.get_v(locales, "0")?;
            if first.is_undefined() {
                return Ok(None);
            }
            Ok(Some(vm.to_string_v(&first)?.to_string()))
        }
        Val::Null => Err(vm.type_error_v("Cannot convert undefined or null to object")),
        _ => Err(vm.type_error_v("Incorrect locale information provided")),
    }
}

fn string_option(vm: &mut Vm, opts: &Val, name: &str) -> Result<Option<String>, Val> {
    let v = vm.get_v(opts, name)?;
    if v.is_undefined() {
        return Ok(None);
    }
    Ok(Some(vm.to_string_v(&v)?.to_string()))
}

fn width_option(vm: &mut Vm, opts: &Val, name: &str, text: bool, num: bool) -> Result<Option<locale::Width>, Val> {
    match string_option(vm, opts, name)? {
        None => Ok(None),
        Some(s) => match locale::Width::parse(&s, text, num) {
            Some(w) => Ok(Some(w)),
            None => Err(vm.range_error_v(&format!("Value {s} out of range for options property {name}"))),
        },
    }
}

/// Reads the options of a date formatter (ECMA-402 §11.1.2, CreateDateTimeFormat) in the
/// order the specification reads them. Returns the options and the `timeZone`, if given.
pub(crate) fn read_options(
    vm: &mut Vm,
    options: &Val,
    required: locale::Required,
    defaults: locale::Defaults,
) -> Result<(locale::Options, Option<TimeZone>), Val> {
    let mut o = locale::Options::default();
    if options.is_undefined() {
        o.apply_defaults(required, defaults);
        return Ok((o, None));
    }
    let opts = Val::Object(vm.to_object_v(options)?);
    // localeMatcher, calendar and numberingSystem are read but only one value is supported.
    let _ = string_option(vm, &opts, "localeMatcher")?;
    let _ = string_option(vm, &opts, "calendar")?;
    let _ = string_option(vm, &opts, "numberingSystem")?;
    let h12 = vm.get_v(&opts, "hour12")?;
    let hc = string_option(vm, &opts, "hourCycle")?;
    if !h12.is_undefined() {
        o.hour12 = Some(h12.truthy());
    }
    if let Some(s) = hc {
        o.hour_cycle = Some(locale::HourCycle::parse(&s).ok_or_else(|| vm.range_error_v(&format!("Value {s} out of range for options property hourCycle")))?);
    }
    let tz = match string_option(vm, &opts, "timeZone")? {
        None => None,
        Some(s) => Some(time_zone_from_str(&s).ok_or_else(|| vm.range_error_v(&format!("Invalid time zone specified: {s}")))?),
    };
    o.weekday = width_option(vm, &opts, "weekday", true, false)?;
    o.era = width_option(vm, &opts, "era", true, false)?;
    o.year = width_option(vm, &opts, "year", false, true)?;
    o.month = width_option(vm, &opts, "month", true, true)?;
    o.day = width_option(vm, &opts, "day", false, true)?;
    let _ = string_option(vm, &opts, "dayPeriod")?;
    o.hour = width_option(vm, &opts, "hour", false, true)?;
    o.minute = width_option(vm, &opts, "minute", false, true)?;
    o.second = width_option(vm, &opts, "second", false, true)?;
    let fsd = vm.get_v(&opts, "fractionalSecondDigits")?;
    if !fsd.is_undefined() {
        let n = vm.to_number_v(&fsd)?;
        if !(1.0..=3.0).contains(&n.floor()) {
            return Err(vm.range_error_v("fractionalSecondDigits value is out of range"));
        }
        o.fractional_digits = n.floor() as u8;
    }
    if let Some(s) = string_option(vm, &opts, "timeZoneName")? {
        o.time_zone_name =
            Some(locale::ZoneName::parse(&s).ok_or_else(|| vm.range_error_v(&format!("Value {s} out of range for options property timeZoneName")))?);
    }
    let _ = string_option(vm, &opts, "formatMatcher")?;
    if let Some(s) = string_option(vm, &opts, "dateStyle")? {
        o.date_style = Some(locale::Style::parse(&s).ok_or_else(|| vm.range_error_v(&format!("Value {s} out of range for options property dateStyle")))?);
    }
    if let Some(s) = string_option(vm, &opts, "timeStyle")? {
        o.time_style = Some(locale::Style::parse(&s).ok_or_else(|| vm.range_error_v(&format!("Value {s} out of range for options property timeStyle")))?);
    }
    if o.date_style.is_some() || o.time_style.is_some() {
        let explicit = o.weekday.is_some()
            || o.era.is_some()
            || o.year.is_some()
            || o.month.is_some()
            || o.day.is_some()
            || o.hour.is_some()
            || o.minute.is_some()
            || o.second.is_some()
            || o.fractional_digits > 0
            || o.time_zone_name.is_some();
        if explicit {
            return Err(vm.type_error_v("Can't set option dateStyle or timeStyle together with date-time component options"));
        }
        if required == locale::Required::Date && o.time_style.is_some() && o.date_style.is_none() {
            return Err(vm.type_error_v("Invalid option: timeStyle is not allowed here"));
        }
        if required == locale::Required::Time && o.date_style.is_some() && o.time_style.is_none() {
            return Err(vm.type_error_v("Invalid option: dateStyle is not allowed here"));
        }
    }
    o.apply_defaults(required, defaults);
    Ok((o, tz))
}

fn locale_method(vm: &mut Vm, this: &Val, args: &[Val], required: locale::Required, defaults: locale::Defaults) -> R {
    let (_, t) = this_date(vm, this)?;
    if t.is_nan() {
        return Ok(Val::str("Invalid Date"));
    }
    let tag = requested_locale(vm, &arg(args, 0))?;
    let (opts, tz) = read_options(vm, &arg(args, 1), required, defaults)?;
    let tz = match tz {
        Some(tz) => Rc::new(tz),
        None => vm.local_time_zone(),
    };
    let loc = locale::resolve(tag.as_deref().unwrap_or("en-US"));
    Ok(Val::String(Rc::from(locale::format(t, &tz, loc, &opts))))
}

fn to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    locale_method(vm, &this, args, locale::Required::Any, locale::Defaults::All)
}

fn to_locale_date_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    locale_method(vm, &this, args, locale::Required::Date, locale::Defaults::Date)
}

fn to_locale_time_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    locale_method(vm, &this, args, locale::Required::Time, locale::Defaults::Time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_rules() {
        assert_eq!(parse_offset_id("+05:30"), Some(330));
        assert_eq!(parse_offset_id("-0800"), Some(-480));
        assert_eq!(parse_offset_id("+05"), Some(300));
        assert_eq!(parse_offset_id("+25:00"), None);
        assert!(time_zone_from_str("Asia/Kolkata").is_some());
        assert!(time_zone_from_str("IST-5:30").is_some());
        assert!(time_zone_from_str("Not/AZone").is_none());
    }
}
