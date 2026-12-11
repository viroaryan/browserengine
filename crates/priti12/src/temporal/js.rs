//! Glue between JS values and Temporal records: object creation, receiver checks,
//! number conversions, option bags, property bags (PrepareCalendarFields and the ISO
//! calendar's field resolution), calendar and time-zone arguments, and string output.

use std::rc::Rc;

use super::iso::{IsoDate, IsoDateTime, Time};
use super::math::{Overflow, RoundingMode, Unit};
use super::tz::{Disambiguation, TimeZone};
use super::{Class, Slot, TErr, TRes};
use crate::heap::*;
use crate::typed_array::make_native;
use crate::value::Val;
use crate::vm::{Hint, Vm};

pub(crate) type R = Result<Val, Val>;

pub(crate) fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

/// Turns a Temporal error into a JS exception.
pub(crate) fn err(vm: &mut Vm, e: TErr) -> Val {
    match e {
        TErr::Range(m) => vm.range_error_v(&m),
        TErr::Type(m) => vm.type_error_v(&m),
    }
}

/// `?` for Temporal results inside native functions.
pub(crate) fn t<T>(vm: &mut Vm, r: TRes<T>) -> Result<T, Val> {
    r.map_err(|e| err(vm, e))
}

pub(crate) fn tag(vm: &mut Vm, o: ObjRef, name: &str) {
    let sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(o).insert_sym(
        sym,
        Property { slot: Slot_::Data(Val::str(name)), enumerable: false, writable: false, configurable: true },
    );
}

use crate::heap::Slot as Slot_;

pub(crate) fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden_v(target, name, Val::Object(m));
}

pub(crate) fn getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot_::Accessor { get: Some(g), set: None }, enumerable: false, writable: false, configurable: true },
    );
}

/// Creates a class constructor on the `Temporal` namespace; returns (ctor, proto).
pub(crate) fn class(vm: &mut Vm, ns: ObjRef, class: Class, len: u32, f: NativeFn) -> (ObjRef, ObjRef) {
    let proto = vm.realm.temporal_protos[class as usize];
    let short = &class.name()["Temporal.".len()..];
    let c = make_native(vm, short, len, f, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(c));
    tag(vm, proto, class.name());
    vm.define_hidden_v(ns, short, Val::Object(c));
    (c, proto)
}

/// The slots of `v` when it is a Temporal object of any class.
pub(crate) fn slot_of(vm: &Vm, v: &Val) -> Option<Slot> {
    if let Val::Object(o) = v
        && let ObjectKind::Temporal(s) = &vm.heap.get(*o).kind
    {
        return Some((**s).clone());
    }
    None
}

/// RequireInternalSlot for a Temporal class.
pub(crate) fn this_slot(vm: &mut Vm, this: &Val, class: Class) -> Result<Slot, Val> {
    match slot_of(vm, this) {
        Some(s) if s.class() == class => Ok(s),
        _ => Err(vm.type_error_v(&format!("receiver is not a {}", class.name()))),
    }
}

/// Allocates a Temporal object, with the prototype from `new_target` when given.
pub(crate) fn create(vm: &mut Vm, slot: Slot, nt: Option<ObjRef>) -> R {
    let default = vm.realm.temporal_protos[slot.class() as usize];
    let proto = match nt {
        Some(n) => match vm.get_v(&Val::Object(n), "prototype")? {
            Val::Object(p) => p,
            _ => vm.intrinsic_in_realm_of(n, default)?,
        },
        None => default,
    };
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::Temporal(Box::new(slot))))))
}

pub(crate) fn require_new(vm: &mut Vm, nt: Option<ObjRef>, class: Class) -> Result<(), Val> {
    if nt.is_none() {
        return Err(vm.type_error_v(&format!("Constructor {} requires 'new'", class.name())));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Numbers

/// ToIntegerWithTruncation: NaN and infinities are RangeErrors.
pub(crate) fn to_int_trunc(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    let n = vm.to_number_v(v)?;
    if !n.is_finite() {
        return Err(vm.range_error_v("value must be a finite number"));
    }
    Ok(n.trunc() + 0.0)
}

/// ToPositiveIntegerWithTruncation.
pub(crate) fn to_pos_int_trunc(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    let n = to_int_trunc(vm, v)?;
    if n <= 0.0 {
        return Err(vm.range_error_v("value must be a positive integer"));
    }
    Ok(n)
}

/// ToIntegerIfIntegral.
pub(crate) fn to_int_if_integral(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    let n = vm.to_number_v(v)?;
    if !n.is_finite() || n.trunc() != n {
        return Err(vm.range_error_v("value must be an integer"));
    }
    Ok(n + 0.0)
}

/// An `i128` as a BigInt value.
pub(crate) fn bigint(v: i128) -> Val {
    Val::from_bigint(crate::bigint::BigInt::from_i128(v))
}

/// A BigInt value as an `i128` (None when it does not fit).
pub(crate) fn bigint_to_i128(b: &crate::bigint::BigInt) -> Option<i128> {
    if b.bit_len() > 120 {
        return None;
    }
    b.to_radix_string(10).parse().ok()
}

// ---------------------------------------------------------------------------
// Options

/// GetOptionsObject.
pub(crate) fn options(vm: &mut Vm, v: &Val) -> Result<Option<ObjRef>, Val> {
    match v {
        Val::Undefined => Ok(None),
        Val::Object(o) => Ok(Some(*o)),
        _ => Err(vm.type_error_v("options must be an object or undefined")),
    }
}

pub(crate) fn get(vm: &mut Vm, o: Option<ObjRef>, key: &str) -> R {
    match o {
        Some(o) => vm.get_v(&Val::Object(o), key),
        None => Ok(Val::Undefined),
    }
}

/// GetOption with type string: `None` when undefined, else one of `allowed`.
pub(crate) fn string_option(vm: &mut Vm, o: Option<ObjRef>, key: &str, allowed: &[&str]) -> Result<Option<String>, Val> {
    let v = get(vm, o, key)?;
    if v.is_undefined() {
        return Ok(None);
    }
    let s = vm.to_string_v(&v)?.to_string();
    if !allowed.is_empty() && !allowed.contains(&s.as_str()) {
        return Err(vm.range_error_v(&format!("{s} is not a valid value for {key}")));
    }
    Ok(Some(s))
}

/// GetTemporalOverflowOption.
pub(crate) fn overflow(vm: &mut Vm, o: Option<ObjRef>) -> Result<Overflow, Val> {
    Ok(match string_option(vm, o, "overflow", &["constrain", "reject"])?.as_deref() {
        Some("reject") => Overflow::Reject,
        _ => Overflow::Constrain,
    })
}

/// GetTemporalDisambiguationOption.
pub(crate) fn disambiguation(vm: &mut Vm, o: Option<ObjRef>) -> Result<Disambiguation, Val> {
    Ok(match string_option(vm, o, "disambiguation", &["compatible", "earlier", "later", "reject"])?.as_deref() {
        Some("earlier") => Disambiguation::Earlier,
        Some("later") => Disambiguation::Later,
        Some("reject") => Disambiguation::Reject,
        _ => Disambiguation::Compatible,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OffsetOpt {
    Prefer,
    Use,
    Ignore,
    Reject,
}

/// GetTemporalOffsetOption.
pub(crate) fn offset_option(vm: &mut Vm, o: Option<ObjRef>, default: OffsetOpt) -> Result<OffsetOpt, Val> {
    Ok(match string_option(vm, o, "offset", &["prefer", "use", "ignore", "reject"])?.as_deref() {
        Some("prefer") => OffsetOpt::Prefer,
        Some("use") => OffsetOpt::Use,
        Some("ignore") => OffsetOpt::Ignore,
        Some("reject") => OffsetOpt::Reject,
        _ => default,
    })
}

/// GetRoundingModeOption.
pub(crate) fn rounding_mode(vm: &mut Vm, o: Option<ObjRef>, default: RoundingMode) -> Result<RoundingMode, Val> {
    const NAMES: &[&str] = &["ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfTrunc", "halfEven"];
    Ok(match string_option(vm, o, "roundingMode", NAMES)? {
        Some(s) => RoundingMode::from_name(&s).unwrap_or(default),
        None => default,
    })
}

/// GetRoundingIncrementOption: an integer 1 … 10^9.
pub(crate) fn rounding_increment(vm: &mut Vm, o: Option<ObjRef>) -> Result<u32, Val> {
    let v = get(vm, o, "roundingIncrement")?;
    if v.is_undefined() {
        return Ok(1);
    }
    let n = vm.to_number_v(&v)?;
    if !n.is_finite() {
        return Err(vm.range_error_v("roundingIncrement must be finite"));
    }
    let i = n.trunc();
    if !(1.0..=1e9).contains(&i) {
        return Err(vm.range_error_v("roundingIncrement out of range"));
    }
    Ok(i as u32)
}

/// ValidateTemporalRoundingIncrement.
pub(crate) fn validate_increment(vm: &mut Vm, inc: u32, dividend: u32, inclusive: bool) -> Result<(), Val> {
    let max = if inclusive { dividend } else { dividend - 1 };
    if inc > max || dividend % inc != 0 {
        return Err(vm.range_error_v("roundingIncrement does not divide the unit evenly"));
    }
    Ok(())
}

/// A unit option's value: a unit, or "auto".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnitOpt {
    Auto,
    Unit(Unit),
}

/// GetTemporalUnitValuedOption: reads and checks the spelling (singular, plural or
/// "auto"); category checks are separate.
pub(crate) fn unit_option(vm: &mut Vm, o: Option<ObjRef>, key: &str) -> Result<Option<UnitOpt>, Val> {
    let v = get(vm, o, key)?;
    if v.is_undefined() {
        return Ok(None);
    }
    let s = vm.to_string_v(&v)?;
    if &*s == "auto" {
        return Ok(Some(UnitOpt::Auto));
    }
    match Unit::from_name(&s) {
        Some(u) => Ok(Some(UnitOpt::Unit(u))),
        None => Err(vm.range_error_v(&format!("{s} is not a valid value for {key}"))),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnitGroup {
    Date,
    Time,
    DateTime,
}

/// ValidateTemporalUnitValue: the unit is in the group, or one of the extra values.
pub(crate) fn validate_unit(vm: &mut Vm, v: Option<UnitOpt>, group: UnitGroup, extra: &[UnitOpt]) -> Result<(), Val> {
    let Some(v) = v else { return Ok(()) };
    if extra.contains(&v) {
        return Ok(());
    }
    let ok = match v {
        UnitOpt::Auto => false,
        UnitOpt::Unit(u) => match group {
            UnitGroup::Date => u.is_date(),
            UnitGroup::Time => !u.is_date(),
            UnitGroup::DateTime => true,
        },
    };
    if !ok {
        return Err(vm.range_error_v("invalid unit for this operation"));
    }
    Ok(())
}

/// Fractional second digits: `None` for "auto".
pub(crate) fn fractional_digits(vm: &mut Vm, o: Option<ObjRef>) -> Result<Option<u8>, Val> {
    let v = get(vm, o, "fractionalSecondDigits")?;
    if v.is_undefined() {
        return Ok(None);
    }
    if let Val::Number(n) = v {
        if !n.is_finite() {
            return Err(vm.range_error_v("fractionalSecondDigits must be finite"));
        }
        let d = n.floor();
        if !(0.0..=9.0).contains(&d) {
            return Err(vm.range_error_v("fractionalSecondDigits out of range"));
        }
        return Ok(Some(d as u8));
    }
    let s = vm.to_string_v(&v)?;
    if &*s != "auto" {
        return Err(vm.range_error_v("fractionalSecondDigits must be 0-9 or \"auto\""));
    }
    Ok(None)
}

/// How many fraction digits to print.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Precision {
    Minute,
    Auto,
    Digits(u8),
}

/// ToSecondsStringPrecisionRecord: (precision, rounding unit, increment).
pub(crate) fn seconds_precision(vm: &mut Vm, smallest: Option<UnitOpt>, digits: Option<u8>) -> Result<(Precision, Unit, u32), Val> {
    match smallest {
        Some(UnitOpt::Unit(Unit::Minute)) => return Ok((Precision::Minute, Unit::Minute, 1)),
        Some(UnitOpt::Unit(Unit::Second)) => return Ok((Precision::Digits(0), Unit::Second, 1)),
        Some(UnitOpt::Unit(Unit::Millisecond)) => return Ok((Precision::Digits(3), Unit::Millisecond, 1)),
        Some(UnitOpt::Unit(Unit::Microsecond)) => return Ok((Precision::Digits(6), Unit::Microsecond, 1)),
        Some(UnitOpt::Unit(Unit::Nanosecond)) => return Ok((Precision::Digits(9), Unit::Nanosecond, 1)),
        Some(_) => return Err(vm.range_error_v("smallestUnit must be a time unit smaller than hour")),
        None => {}
    }
    Ok(match digits {
        None => (Precision::Auto, Unit::Nanosecond, 1),
        Some(0) => (Precision::Digits(0), Unit::Second, 1),
        Some(d @ 1..=3) => (Precision::Digits(d), Unit::Millisecond, 10u32.pow(u32::from(3 - d))),
        Some(d @ 4..=6) => (Precision::Digits(d), Unit::Microsecond, 10u32.pow(u32::from(6 - d))),
        Some(d) => (Precision::Digits(d), Unit::Nanosecond, 10u32.pow(u32::from(9 - d))),
    })
}

/// Reads `fractionalSecondDigits`, `roundingMode` and `smallestUnit` for toString,
/// in that order, and checks smallestUnit.
pub(crate) fn to_string_rounding(vm: &mut Vm, o: Option<ObjRef>) -> Result<(Precision, Unit, u32, RoundingMode), Val> {
    let digits = fractional_digits(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::Trunc)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    validate_unit(vm, smallest, UnitGroup::Time, &[])?;
    if smallest == Some(UnitOpt::Unit(Unit::Hour)) {
        return Err(vm.range_error_v("smallestUnit must not be hour"));
    }
    let (p, u, i) = seconds_precision(vm, smallest, digits)?;
    Ok((p, u, i, mode))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShowCalendar {
    Auto,
    Always,
    Never,
    Critical,
}

/// GetTemporalShowCalendarNameOption.
pub(crate) fn show_calendar(vm: &mut Vm, o: Option<ObjRef>) -> Result<ShowCalendar, Val> {
    Ok(match string_option(vm, o, "calendarName", &["auto", "always", "never", "critical"])?.as_deref() {
        Some("always") => ShowCalendar::Always,
        Some("never") => ShowCalendar::Never,
        Some("critical") => ShowCalendar::Critical,
        _ => ShowCalendar::Auto,
    })
}

// ---------------------------------------------------------------------------
// Calendars (ISO 8601 only)

pub(crate) const ISO: &str = "iso8601";

/// CanonicalizeCalendar: only `iso8601` (any case) is supported.
pub(crate) fn canonicalize_calendar(vm: &mut Vm, id: &str) -> Result<(), Val> {
    if id.eq_ignore_ascii_case(ISO) {
        Ok(())
    } else {
        Err(vm.range_error_v(&format!("unsupported calendar: {id}")))
    }
}

/// Whether a value carries a calendar (PlainDate, PlainDateTime, PlainYearMonth,
/// PlainMonthDay, ZonedDateTime).
fn has_calendar(s: &Slot) -> bool {
    !matches!(s, Slot::Duration(_) | Slot::Instant(_) | Slot::PlainTime(_))
}

/// ToTemporalCalendarIdentifier.
pub(crate) fn to_calendar(vm: &mut Vm, v: &Val) -> Result<(), Val> {
    if let Some(s) = slot_of(vm, v)
        && has_calendar(&s)
    {
        return Ok(());
    }
    let s = match v {
        Val::String(_) | Val::Rope(_) => vm.to_string_v(v)?,
        _ => return Err(vm.type_error_v("calendar must be a string")),
    };
    let Some(id) = super::parse::parse_calendar_string(&s) else {
        return Err(vm.range_error_v(&format!("invalid calendar: {s}")));
    };
    canonicalize_calendar(vm, &id)
}

/// GetTemporalCalendarIdentifierWithISODefault.
pub(crate) fn calendar_with_iso_default(vm: &mut Vm, item: ObjRef) -> Result<(), Val> {
    if let Some(s) = slot_of(vm, &Val::Object(item))
        && has_calendar(&s)
    {
        return Ok(());
    }
    let c = vm.get_v(&Val::Object(item), "calendar")?;
    if c.is_undefined() {
        return Ok(());
    }
    to_calendar(vm, &c)
}

/// Checks a parsed string's calendar annotation.
pub(crate) fn parsed_calendar(vm: &mut Vm, cal: &Option<String>) -> Result<(), Val> {
    match cal {
        Some(c) => canonicalize_calendar(vm, c),
        None => Ok(()),
    }
}

/// FormatCalendarAnnotation.
pub(crate) fn calendar_annotation(show: ShowCalendar) -> &'static str {
    match show {
        ShowCalendar::Auto | ShowCalendar::Never => "",
        ShowCalendar::Always => "[u-ca=iso8601]",
        ShowCalendar::Critical => "[!u-ca=iso8601]",
    }
}

// ---------------------------------------------------------------------------
// Time zones

/// ToTemporalTimeZoneIdentifier.
pub(crate) fn to_time_zone(vm: &mut Vm, v: &Val) -> Result<TimeZone, Val> {
    if let Some(Slot::ZonedDateTime { tz, .. }) = slot_of(vm, v) {
        return Ok(tz);
    }
    let s = match v {
        Val::String(_) | Val::Rope(_) => vm.to_string_v(v)?,
        _ => return Err(vm.type_error_v("time zone must be a string")),
    };
    let Some(id) = super::parse::parse_tz_string(&s) else {
        return Err(vm.range_error_v(&format!("invalid time zone: {s}")));
    };
    if let super::parse::TzId::Offset(m) = id
        && m.abs() >= 24 * 60
    {
        return Err(vm.range_error_v("offset out of range"));
    }
    t(vm, super::tz::time_zone_from_id(&id))
}

/// GetISODateTimeFor.
pub(crate) fn date_time_for(tz: &TimeZone, ns: i128) -> IsoDateTime {
    IsoDateTime::from_epoch_ns(ns + i128::from(tz.offset_ns(ns)))
}

// ---------------------------------------------------------------------------
// Property bags

/// Which fields PrepareCalendarFields reads.
#[derive(Clone, Copy, Default)]
pub(crate) struct Want {
    pub year: bool,
    pub month: bool,
    pub month_code: bool,
    pub day: bool,
    pub time: bool,
    pub offset: bool,
    pub time_zone: bool,
}

impl Want {
    pub const DATE: Want = Want { year: true, month: true, month_code: true, day: true, ..Want::NONE };
    pub const NONE: Want =
        Want { year: false, month: false, month_code: false, day: false, time: false, offset: false, time_zone: false };
    pub const DATE_TIME: Want = Want { time: true, ..Want::DATE };
}

/// Fields read from a property bag.
#[derive(Clone, Default, Debug)]
pub(crate) struct Fields {
    pub year: Option<f64>,
    pub month: Option<f64>,
    pub month_code: Option<String>,
    pub day: Option<f64>,
    /// hour, minute, second, millisecond, microsecond, nanosecond.
    pub time: [Option<f64>; 6],
    pub offset: Option<(String, i64, bool)>,
    pub time_zone: Option<TimeZone>,
}

impl Fields {
    pub fn time_or_zero(&self) -> [f64; 6] {
        self.time.map(|v| v.unwrap_or(0.0))
    }
}

/// Required fields: a list (missing ones throw), or partial (at least one present).
#[derive(Clone, Copy)]
pub(crate) enum Required {
    None,
    TimeZone,
    Partial,
}

const TIME_KEYS: [&str; 6] = ["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];

/// ParseMonthCode syntax: `M01`-`M99` with an optional `L`, or `M00L`.
fn month_code_syntax(s: &str) -> bool {
    let b = s.as_bytes();
    if !(b.len() == 3 || b.len() == 4) || b[0] != b'M' || !b[1].is_ascii_digit() || !b[2].is_ascii_digit() {
        return false;
    }
    if b.len() == 4 && b[3] != b'L' {
        return false;
    }
    !(b[1] == b'0' && b[2] == b'0' && b.len() == 3)
}

/// PrepareCalendarFields: reads the wanted fields in code-unit order, converting each
/// right after it is read.
pub(crate) fn prepare_fields(vm: &mut Vm, bag: ObjRef, want: Want, required: Required) -> Result<Fields, Val> {
    let mut f = Fields::default();
    let mut any = false;
    // Sorted: day, hour, microsecond, millisecond, minute, month, monthCode,
    // nanosecond, offset, second, timeZone, year.
    let order: [&str; 12] = [
        "day",
        "hour",
        "microsecond",
        "millisecond",
        "minute",
        "month",
        "monthCode",
        "nanosecond",
        "offset",
        "second",
        "timeZone",
        "year",
    ];
    let o = Val::Object(bag);
    for key in order {
        let wanted = match key {
            "day" => want.day,
            "month" => want.month,
            "monthCode" => want.month_code,
            "year" => want.year,
            "offset" => want.offset,
            "timeZone" => want.time_zone,
            _ => want.time,
        };
        if !wanted {
            continue;
        }
        let v = vm.get_v(&o, key)?;
        if v.is_undefined() {
            if key == "timeZone" && matches!(required, Required::TimeZone) {
                return Err(vm.type_error_v("timeZone is required"));
            }
            continue;
        }
        any = true;
        match key {
            "day" => f.day = Some(to_pos_int_trunc(vm, &v)?),
            "month" => f.month = Some(to_pos_int_trunc(vm, &v)?),
            "year" => f.year = Some(to_int_trunc(vm, &v)?),
            "monthCode" => {
                let p = vm.to_primitive_v(&v, Hint::String)?;
                if !matches!(p, Val::String(_) | Val::Rope(_)) {
                    return Err(vm.type_error_v("monthCode must be a string"));
                }
                let s = vm.to_string_v(&p)?.to_string();
                if !month_code_syntax(&s) {
                    return Err(vm.range_error_v(&format!("invalid monthCode: {s}")));
                }
                f.month_code = Some(s);
            }
            "offset" => {
                let p = vm.to_primitive_v(&v, Hint::String)?;
                if !matches!(p, Val::String(_) | Val::Rope(_)) {
                    return Err(vm.type_error_v("offset must be a string"));
                }
                let s = vm.to_string_v(&p)?.to_string();
                let Some((ns, sub)) = super::parse::parse_offset_string(&s) else {
                    return Err(vm.range_error_v(&format!("invalid offset: {s}")));
                };
                f.offset = Some((s, ns, sub));
            }
            "timeZone" => f.time_zone = Some(to_time_zone(vm, &v)?),
            _ => {
                let k = TIME_KEYS.iter().position(|k| *k == key).unwrap_or(0);
                f.time[k] = Some(to_int_trunc(vm, &v)?);
            }
        }
    }
    if matches!(required, Required::Partial) && !any {
        return Err(vm.type_error_v("at least one recognized property is required"));
    }
    Ok(f)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldsType {
    Date,
    YearMonth,
    MonthDay,
}

/// CalendarResolveFields for the ISO calendar: checks required fields and folds
/// monthCode into month.
pub(crate) fn resolve_fields(f: &mut Fields, ty: FieldsType) -> TRes<()> {
    if matches!(ty, FieldsType::Date | FieldsType::YearMonth) && f.year.is_none() {
        return Err(TErr::type_("year is required"));
    }
    if matches!(ty, FieldsType::Date | FieldsType::MonthDay) && f.day.is_none() {
        return Err(TErr::type_("day is required"));
    }
    let Some(code) = &f.month_code else {
        if f.month.is_none() {
            return Err(TErr::type_("month or monthCode is required"));
        }
        return Ok(());
    };
    let b = code.as_bytes();
    let n = (b[1] - b'0') * 10 + (b[2] - b'0');
    if b.len() != 3 || !(1..=12).contains(&n) {
        return Err(TErr::range(&format!("monthCode {code} is not valid for the ISO 8601 calendar")));
    }
    if let Some(m) = f.month
        && m != f64::from(n)
    {
        return Err(TErr::range("month and monthCode do not agree"));
    }
    f.month = Some(f64::from(n));
    Ok(())
}

fn year_i64(y: f64) -> TRes<i64> {
    if y.abs() > 1e9 { Err(TErr::range("year out of range")) } else { Ok(y as i64) }
}

/// CalendarDateFromFields.
pub(crate) fn date_from_fields(mut f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    resolve_fields(&mut f, FieldsType::Date)?;
    let y = year_i64(f.year.unwrap_or(0.0))?;
    let d = super::math::regulate_date(y, f.month.unwrap_or(1.0), f.day.unwrap_or(1.0), overflow)?;
    if !super::iso::date_within_limits(d) {
        return Err(TErr::range("date out of range"));
    }
    Ok(d)
}

/// CalendarYearMonthFromFields: the first of the month.
pub(crate) fn year_month_from_fields(mut f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    resolve_fields(&mut f, FieldsType::YearMonth)?;
    let y = year_i64(f.year.unwrap_or(0.0))?;
    let d = super::math::regulate_date(y, f.month.unwrap_or(1.0), 1.0, overflow)?;
    if !super::iso::year_month_within_limits(d.year, d.month) {
        return Err(TErr::range("year-month out of range"));
    }
    Ok(d)
}

/// CalendarMonthDayFromFields: reference year 1972.
pub(crate) fn month_day_from_fields(mut f: Fields, overflow: Overflow) -> TRes<IsoDate> {
    resolve_fields(&mut f, FieldsType::MonthDay)?;
    // Only the year's leap status matters here, so any year with the same position in
    // the 400-year cycle will do (the ISO year is not range-checked).
    let y = match f.year {
        Some(y) => 2000 + y.rem_euclid(400.0) as i64,
        None => 1972,
    };
    let d = super::math::regulate_date(y, f.month.unwrap_or(1.0), f.day.unwrap_or(1.0), overflow)?;
    Ok(IsoDate::new(1972, d.month, d.day))
}

/// RegulateTime.
pub(crate) fn regulate_time(f: [f64; 6], overflow: Overflow) -> TRes<Time> {
    match overflow {
        Overflow::Constrain => Ok(super::iso::constrain_time(f)),
        Overflow::Reject => {
            if super::iso::is_valid_time(f) {
                Ok(super::iso::time_from_fields(f))
            } else {
                Err(TErr::range("time is not valid"))
            }
        }
    }
}

/// Sets data properties on a fresh object (for getISOFields-like results).
pub(crate) fn data(vm: &mut Vm, o: ObjRef, key: &str, v: Val) {
    vm.heap.insert_prop(o, Rc::from(key), Property::data(v));
}

/// A fresh ordinary object.
pub(crate) fn new_object(vm: &mut Vm) -> ObjRef {
    vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary))
}

/// A string argument or a TypeError (for `from`-style string-or-object params).
pub(crate) fn is_string(v: &Val) -> bool {
    matches!(v, Val::String(_) | Val::Rope(_))
}

// ---------------------------------------------------------------------------
// String output

/// FormatFractionalSeconds.
pub(crate) fn format_fraction(sub_ns: u32, p: Precision) -> String {
    match p {
        Precision::Minute => String::new(),
        Precision::Auto => {
            if sub_ns == 0 {
                return String::new();
            }
            let s = format!("{sub_ns:09}");
            format!(".{}", s.trim_end_matches('0'))
        }
        Precision::Digits(0) => String::new(),
        Precision::Digits(d) => {
            let s = format!("{sub_ns:09}");
            format!(".{}", &s[..d as usize])
        }
    }
}

/// FormatTimeString.
pub(crate) fn format_time(t: Time, p: Precision) -> String {
    let hm = format!("{:02}:{:02}", t.hour, t.minute);
    if p == Precision::Minute {
        return hm;
    }
    let sub = u32::from(t.millisecond) * 1_000_000 + u32::from(t.microsecond) * 1000 + u32::from(t.nanosecond);
    format!("{hm}:{:02}{}", t.second, format_fraction(sub, p))
}

/// TemporalDateToString's date part.
pub(crate) fn format_date(d: IsoDate) -> String {
    format!("{}-{:02}-{:02}", super::iso::format_year(d.year), d.month, d.day)
}

/// ISODateTimeToString's main part.
pub(crate) fn format_date_time(dt: IsoDateTime, p: Precision) -> String {
    format!("{}T{}", format_date(dt.date), format_time(dt.time, p))
}

/// Rounds a date-time to an increment of a time unit (RoundISODateTime).
pub(crate) fn round_date_time(dt: IsoDateTime, inc: u32, unit: Unit, mode: RoundingMode) -> IsoDateTime {
    let ns = i128::from(dt.time.ns_of_day());
    let r = super::math::round_i128(ns, i128::from(inc) * unit.ns(), mode);
    let (days, time) = super::iso::balance_time_ns(r);
    IsoDateTime::new(dt.date.add_days(days), time)
}

/// Rounds a time of day (RoundTime): the time and the day carry.
pub(crate) fn round_time_of_day(time: Time, inc: u32, unit: Unit, mode: RoundingMode) -> (i64, Time) {
    let ns = i128::from(time.ns_of_day());
    let len = if unit == Unit::Day { super::iso::NS_PER_DAY } else { unit.ns() };
    let r = super::math::round_i128(ns, i128::from(inc) * len, mode);
    super::iso::balance_time_ns(r)
}

// ---------------------------------------------------------------------------
// Shared pieces for the classes

/// The date and time a Temporal object stands for (a time alone sits on 1970-01-01).
pub(crate) fn slot_date_time(s: &Slot) -> IsoDateTime {
    match s {
        Slot::PlainDate(d) | Slot::PlainYearMonth(d) | Slot::PlainMonthDay(d) => IsoDateTime::new(*d, Time::MIDNIGHT),
        Slot::PlainDateTime(dt) => *dt,
        Slot::PlainTime(t) => IsoDateTime::new(IsoDate::new(1970, 1, 1), *t),
        Slot::ZonedDateTime { ns, tz } => date_time_for(tz, *ns),
        Slot::Instant(ns) => IsoDateTime::from_epoch_ns(*ns),
        Slot::Duration(_) => IsoDateTime::new(IsoDate::new(1970, 1, 1), Time::MIDNIGHT),
    }
}

/// Getters shared by the date-bearing classes; `$class` picks the receiver check.
/// Defines `dt_of` and one native per getter, plus `install_cal_getters(vm, proto, names)`.
macro_rules! cal_getters {
    ($class:expr) => {
        fn dt_of(vm: &mut Vm, this: &Val) -> Result<IsoDateTime, Val> {
            let s = this_slot(vm, this, $class)?;
            Ok(slot_date_time(&s))
        }
        fn g_calendar_id(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            dt_of(vm, &this)?;
            Ok(Val::str(ISO))
        }
        fn g_era(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            dt_of(vm, &this)?;
            Ok(Val::Undefined)
        }
        fn g_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(dt_of(vm, &this)?.date.year as f64))
        }
        fn g_month(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.date.month)))
        }
        fn g_month_code(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::str(&super::iso::month_code(dt_of(vm, &this)?.date.month)))
        }
        fn g_day(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.date.day)))
        }
        fn g_day_of_week(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.date.day_of_week())))
        }
        fn g_day_of_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.date.day_of_year())))
        }
        fn g_week_of_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.date.week_of_year().0)))
        }
        fn g_year_of_week(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(dt_of(vm, &this)?.date.week_of_year().1 as f64))
        }
        fn g_days_in_week(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            dt_of(vm, &this)?;
            Ok(Val::Number(7.0))
        }
        fn g_days_in_month(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            let d = dt_of(vm, &this)?.date;
            Ok(Val::Number(f64::from(super::iso::days_in_month(d.year, d.month))))
        }
        fn g_days_in_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(super::iso::days_in_year(dt_of(vm, &this)?.date.year))))
        }
        fn g_months_in_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            dt_of(vm, &this)?;
            Ok(Val::Number(12.0))
        }
        fn g_in_leap_year(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Bool(super::iso::is_leap_year(dt_of(vm, &this)?.date.year)))
        }
        fn g_hour(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.hour)))
        }
        fn g_minute(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.minute)))
        }
        fn g_second(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.second)))
        }
        fn g_millisecond(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.millisecond)))
        }
        fn g_microsecond(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.microsecond)))
        }
        fn g_nanosecond(vm: &mut Vm, this: Val, _: &[Val], _: Option<ObjRef>) -> R {
            Ok(Val::Number(f64::from(dt_of(vm, &this)?.time.nanosecond)))
        }
        fn install_cal_getters(vm: &mut Vm, p: ObjRef, names: &[&str]) {
            let all: [(&str, NativeFn); 22] = [
                ("calendarId", g_calendar_id),
                ("era", g_era),
                ("eraYear", g_era),
                ("year", g_year),
                ("month", g_month),
                ("monthCode", g_month_code),
                ("day", g_day),
                ("dayOfWeek", g_day_of_week),
                ("dayOfYear", g_day_of_year),
                ("weekOfYear", g_week_of_year),
                ("yearOfWeek", g_year_of_week),
                ("daysInWeek", g_days_in_week),
                ("daysInMonth", g_days_in_month),
                ("daysInYear", g_days_in_year),
                ("monthsInYear", g_months_in_year),
                ("inLeapYear", g_in_leap_year),
                ("hour", g_hour),
                ("minute", g_minute),
                ("second", g_second),
                ("millisecond", g_millisecond),
                ("microsecond", g_microsecond),
                ("nanosecond", g_nanosecond),
            ];
            for (n, f) in all {
                if names.contains(&n) {
                    getter(vm, p, n, f);
                }
            }
        }
    };
}
pub(crate) use cal_getters;

pub(crate) const DATE_GETTERS: &[&str] = &[
    "calendarId",
    "era",
    "eraYear",
    "year",
    "month",
    "monthCode",
    "day",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "daysInWeek",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
];
pub(crate) const TIME_GETTERS: &[&str] = &["hour", "minute", "second", "millisecond", "microsecond", "nanosecond"];

/// RejectTemporalLikeObject.
pub(crate) fn reject_temporal_like(vm: &mut Vm, v: &Val) -> Result<ObjRef, Val> {
    let Val::Object(o) = v else {
        return Err(vm.type_error_v("argument must be an object"));
    };
    if let Some(s) = slot_of(vm, v)
        && !matches!(s, Slot::Duration(_) | Slot::Instant(_))
    {
        return Err(vm.type_error_v("argument must be a plain object, not a Temporal object"));
    }
    for key in ["calendar", "timeZone"] {
        if !vm.get_v(v, key)?.is_undefined() {
            return Err(vm.type_error_v(&format!("{key} is not allowed here")));
        }
    }
    Ok(*o)
}

/// CalendarMergeFields for the ISO calendar: `month` and `monthCode` replace each other.
pub(crate) fn merge_fields(mut base: Fields, add: Fields) -> Fields {
    if add.month.is_some() || add.month_code.is_some() {
        base.month = add.month;
        base.month_code = add.month_code;
    }
    if add.year.is_some() {
        base.year = add.year;
    }
    if add.day.is_some() {
        base.day = add.day;
    }
    for k in 0..6 {
        if add.time[k].is_some() {
            base.time[k] = add.time[k];
        }
    }
    if add.offset.is_some() {
        base.offset = add.offset;
    }
    if add.time_zone.is_some() {
        base.time_zone = add.time_zone;
    }
    base
}

/// ISODateToFields (with the time when given).
pub(crate) fn fields_of(d: IsoDate, t: Option<Time>) -> Fields {
    let mut f = Fields {
        year: Some(d.year as f64),
        month: Some(f64::from(d.month)),
        month_code: Some(super::iso::month_code(d.month)),
        day: Some(f64::from(d.day)),
        ..Fields::default()
    };
    if let Some(t) = t {
        f.time = [
            Some(f64::from(t.hour)),
            Some(f64::from(t.minute)),
            Some(f64::from(t.second)),
            Some(f64::from(t.millisecond)),
            Some(f64::from(t.microsecond)),
            Some(f64::from(t.nanosecond)),
        ];
    }
    f
}

/// Settings from GetDifferenceSettings.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DiffSettings {
    pub largest: Unit,
    pub smallest: Unit,
    pub inc: u32,
    pub mode: RoundingMode,
}

/// GetDifferenceSettings.
pub(crate) fn diff_settings(
    vm: &mut Vm,
    since: bool,
    o: Option<ObjRef>,
    group: UnitGroup,
    disallowed: &[Unit],
    fallback_smallest: Unit,
    default_largest: Unit,
) -> Result<DiffSettings, Val> {
    let largest = unit_option(vm, o, "largestUnit")?;
    let inc = rounding_increment(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::Trunc)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    validate_unit(vm, largest, group, &[UnitOpt::Auto])?;
    let largest = largest.unwrap_or(UnitOpt::Auto);
    if let UnitOpt::Unit(u) = largest
        && disallowed.contains(&u)
    {
        return Err(vm.range_error_v("largestUnit is not allowed here"));
    }
    validate_unit(vm, smallest, group, &[])?;
    let smallest = match smallest {
        Some(UnitOpt::Unit(u)) => u,
        _ => fallback_smallest,
    };
    if disallowed.contains(&smallest) {
        return Err(vm.range_error_v("smallestUnit is not allowed here"));
    }
    let def = default_largest.larger(smallest);
    let largest = match largest {
        UnitOpt::Auto => def,
        UnitOpt::Unit(u) => u,
    };
    if largest.larger(smallest) != largest {
        return Err(vm.range_error_v("largestUnit must be larger than smallestUnit"));
    }
    if let Some(max) = smallest.max_increment() {
        validate_increment(vm, inc, max, false)?;
    }
    Ok(DiffSettings { largest, smallest, inc, mode: if since { mode.negate() } else { mode } })
}

/// The options of a `round()` call: a string is `{ smallestUnit }`.
pub(crate) fn round_options(vm: &mut Vm, v: &Val) -> Result<Option<ObjRef>, Val> {
    if v.is_undefined() {
        return Err(vm.type_error_v("round requires an argument"));
    }
    if is_string(v) {
        let o = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        data(vm, o, "smallestUnit", v.clone());
        return Ok(Some(o));
    }
    options(vm, v)
}

/// Reads roundingIncrement, roundingMode and the required smallestUnit for round();
/// `day_ok` allows "day" (with increment 1).
pub(crate) fn round_settings(vm: &mut Vm, o: Option<ObjRef>, day_ok: bool) -> Result<(u32, RoundingMode, Unit), Val> {
    let inc = rounding_increment(vm, o)?;
    let mode = rounding_mode(vm, o, RoundingMode::HalfExpand)?;
    let smallest = unit_option(vm, o, "smallestUnit")?;
    let Some(smallest) = smallest else {
        return Err(vm.range_error_v("smallestUnit is required"));
    };
    let extra: &[UnitOpt] = if day_ok { &[UnitOpt::Unit(Unit::Day)] } else { &[] };
    validate_unit(vm, Some(smallest), UnitGroup::Time, extra)?;
    let UnitOpt::Unit(u) = smallest else { unreachable!() };
    Ok((inc, mode, u))
}

/// The epoch-day range check (CheckISODaysRange).
pub(crate) fn check_days_range(d: IsoDate) -> TRes<()> {
    if d.epoch_days().abs() > 100_000_000 { Err(TErr::range("date out of range")) } else { Ok(()) }
}

/// ToTemporalTimeRecord: hour … nanosecond, read in alphabetical order; partial keeps
/// missing fields as None.
pub(crate) fn time_record(vm: &mut Vm, v: &Val) -> Result<[Option<f64>; 6], Val> {
    let Val::Object(_) = v else {
        return Err(vm.type_error_v("time-like must be an object"));
    };
    // hour, microsecond, millisecond, minute, nanosecond, second
    let order = [(0, "hour"), (4, "microsecond"), (3, "millisecond"), (1, "minute"), (5, "nanosecond"), (2, "second")];
    let mut out = [None; 6];
    let mut any = false;
    for (k, key) in order {
        let x = vm.get_v(v, key)?;
        if !x.is_undefined() {
            any = true;
            out[k] = Some(to_int_trunc(vm, &x)?);
        }
    }
    if !any {
        return Err(vm.type_error_v("time-like object has no time properties"));
    }
    Ok(out)
}

/// ToBigInt and range check for epoch nanoseconds.
pub(crate) fn to_epoch_ns(vm: &mut Vm, v: &Val) -> Result<i128, Val> {
    let b = vm.to_bigint_v(v)?;
    match bigint_to_i128(&b) {
        Some(n) if super::iso::valid_epoch_ns(n) => Ok(n),
        _ => Err(vm.range_error_v("epoch nanoseconds out of range")),
    }
}

/// The calendar constructor argument: undefined means ISO; otherwise a string.
pub(crate) fn ctor_calendar(vm: &mut Vm, v: &Val) -> Result<(), Val> {
    if v.is_undefined() {
        return Ok(());
    }
    if !is_string(v) {
        return Err(vm.type_error_v("calendar must be a string"));
    }
    let s = vm.to_string_v(v)?;
    canonicalize_calendar(vm, &s)
}

/// ToIntegerWithTruncation with undefined as 0.
pub(crate) fn int_or_zero(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    if v.is_undefined() { Ok(0.0) } else { to_int_trunc(vm, v) }
}

/// The date-time string with its calendar annotation.
pub(crate) fn date_time_string(dt: IsoDateTime, p: Precision, show: ShowCalendar) -> String {
    format!("{}{}", format_date_time(dt, p), calendar_annotation(show))
}

/// FormatDateTimeUTCOffsetRounded: an offset rounded to minutes.
pub(crate) fn offset_rounded(ns: i64) -> String {
    let m = super::math::round_i128(i128::from(ns), 60_000_000_000, RoundingMode::HalfExpand) / 60_000_000_000;
    super::tz::format_offset_minutes(m as i64)
}

/// RoundNumberToIncrementAsIfPositive (for epoch nanoseconds).
pub(crate) fn round_as_if_positive(x: i128, inc: i128, mode: RoundingMode) -> i128 {
    use RoundingMode as M;
    let m = match mode {
        M::Ceil | M::Expand => M::Ceil,
        M::Floor | M::Trunc => M::Floor,
        M::HalfCeil | M::HalfExpand => M::HalfCeil,
        M::HalfFloor | M::HalfTrunc => M::HalfFloor,
        M::HalfEven => M::HalfEven,
    };
    super::math::round_i128(x, inc, m)
}
