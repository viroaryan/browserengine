//! The `Temporal` API (ECMA-262 2026 Temporal; formerly TC39 proposal-temporal).
//!
//! Pure Rust, the ISO 8601 calendar and fifteen others ([`calendar`]), UTC / offset / IANA time zones (the IANA database is
//! read from the host when present). The layout:
//!
//! - [`iso`]: date and time records and their arithmetic.
//! - [`parse`]: the ISO 8601 / RFC 9557 string grammar.
//! - [`tz`]: time zones (fixed offsets, named zones from TZif data).
//! - [`math`]: durations, units, rounding modes and relative rounding.
//! - [`js`]: shared glue between JS values and the records (options, property bags,
//!   string output, object creation).
//! - one module per class: [`duration`], [`instant`], [`plain_date`], [`plain_time`],
//!   [`plain_date_time`], [`year_month`], [`month_day`], [`zoned`], and [`now`].

pub mod calendar;
pub mod duration;
pub mod fields;
pub(crate) mod tz_links;
pub mod instant;
pub mod iso;
pub mod js;
pub mod math;
pub mod month_day;
pub mod now;
pub mod parse;
pub mod plain_date;
pub mod plain_date_time;
pub mod plain_time;
pub mod tz;
pub mod year_month;
pub mod zoned;

use crate::heap::*;
use crate::value::Val;
use crate::vm::Vm;

/// An error from the Temporal algorithms, turned into a JS exception at the boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TErr {
    Range(String),
    Type(String),
}

impl TErr {
    pub fn range(msg: &str) -> TErr {
        TErr::Range(msg.to_string())
    }
    pub fn type_(msg: &str) -> TErr {
        TErr::Type(msg.to_string())
    }
}

pub type TRes<T> = Result<T, TErr>;

/// The Temporal classes, in the order of `Realm::temporal_protos`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Duration,
    Instant,
    PlainDate,
    PlainTime,
    PlainDateTime,
    PlainYearMonth,
    PlainMonthDay,
    ZonedDateTime,
}

pub const CLASS_COUNT: usize = 8;

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Duration => "Temporal.Duration",
            Class::Instant => "Temporal.Instant",
            Class::PlainDate => "Temporal.PlainDate",
            Class::PlainTime => "Temporal.PlainTime",
            Class::PlainDateTime => "Temporal.PlainDateTime",
            Class::PlainYearMonth => "Temporal.PlainYearMonth",
            Class::PlainMonthDay => "Temporal.PlainMonthDay",
            Class::ZonedDateTime => "Temporal.ZonedDateTime",
        }
    }
}

/// The internal slots of a Temporal object.
#[derive(Clone, Debug)]
pub enum Slot {
    Duration(math::Duration),
    Instant(i128),
    PlainDate(iso::IsoDate, calendar::Cal),
    PlainTime(iso::Time),
    PlainDateTime(iso::IsoDateTime, calendar::Cal),
    /// The ISO date of the reference day (the first of the calendar month).
    PlainYearMonth(iso::IsoDate, calendar::Cal),
    /// The ISO date with the reference year.
    PlainMonthDay(iso::IsoDate, calendar::Cal),
    ZonedDateTime { ns: i128, tz: tz::TimeZone, cal: calendar::Cal },
}

impl Slot {
    pub fn class(&self) -> Class {
        match self {
            Slot::Duration(_) => Class::Duration,
            Slot::Instant(_) => Class::Instant,
            Slot::PlainDate(..) => Class::PlainDate,
            Slot::PlainTime(_) => Class::PlainTime,
            Slot::PlainDateTime(..) => Class::PlainDateTime,
            Slot::PlainYearMonth(..) => Class::PlainYearMonth,
            Slot::PlainMonthDay(..) => Class::PlainMonthDay,
            Slot::ZonedDateTime { .. } => Class::ZonedDateTime,
        }
    }
}

/// The shape of a Temporal class's `toJSON`, used as the fallback for a wrong receiver.
type ToJson = fn(&mut Vm, Val, &[Val], Option<ObjRef>) -> Result<Val, Val>;

/// `toLocaleString` of the date and time classes (Temporal ECMA-402 §15.12): formats
/// through `Intl.DateTimeFormat` once `%Intl%` is installed, else falls back to `toJSON`.
pub(crate) fn to_locale_string_via_intl(
    vm: &mut Vm,
    this: Val,
    args: &[Val],
    class: Class,
    to_json: ToJson,
) -> Result<Val, Val> {
    if js::slot_of(vm, &this).map(|s| s.class()) != Some(class) {
        return to_json(vm, this, &[], None);
    }
    let global = Val::Object(vm.global);
    let f = vm.get_v(&global, "__pritiIntlTemporalToLocale")?;
    if let Val::Object(_) = f {
        let locales = args.first().cloned().unwrap_or(Val::Undefined);
        let options = args.get(1).cloned().unwrap_or(Val::Undefined);
        return vm.call_v(&f, Val::Undefined, &[this, locales, options]);
    }
    to_json(vm, this, &[], None)
}

/// Installs the `Temporal` namespace and its classes on the global object.
pub fn install(vm: &mut Vm) {
    let ns = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    js::tag(vm, ns, "Temporal");
    duration::install(vm, ns);
    instant::install(vm, ns);
    plain_date::install(vm, ns);
    plain_time::install(vm, ns);
    plain_date_time::install(vm, ns);
    year_month::install(vm, ns);
    month_day::install(vm, ns);
    zoned::install(vm, ns);
    now::install(vm, ns);
    let g = vm.global;
    vm.define_hidden_v(g, "Temporal", Val::Object(ns));
}
