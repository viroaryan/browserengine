//! Sovereign Multi-Locale ECMA-402 `Intl` Engine for `priti12`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.
//!
//! Provides native `globalThis.Intl` backed by embedded CLDR data for 18 locales
//! (including 10 Indian locales: `hi-IN`, `bn-IN`, `ta-IN`, `te-IN`, `mr-IN`, `gu-IN`,
//! `kn-IN`, `ml-IN`, `pa-IN`, `en-IN`, plus `en-US`, `en-GB`, `fr-FR`, `de-DE`,
//! `es-ES`, `ja-JP`, `zh-CN`, `ar-SA`, `ru-RU`):
//! - `Intl.Locale`
//! - `Intl.NumberFormat`
//! - `Intl.DateTimeFormat`
//! - `Intl.PluralRules`
//! - `Intl.Collator`
//! - `Intl.RelativeTimeFormat`
//! - `Intl.ListFormat`
//! - `Intl.DisplayNames`
//! - `Intl.Segmenter`
//! - `Intl.getCanonicalLocales` & `Intl.supportedValuesOf`

pub mod casing;
pub mod cldr;
pub mod cldr_extra;
pub mod collation;
pub mod collation_data;
pub mod datetime_data;
pub mod dt_data;
pub mod dt_format;
pub mod dt_pattern;
pub mod decimal;
pub mod display_names;
pub mod duration;
pub mod locale_data;
pub mod list;
pub mod locale_id;
pub mod lzma;
pub mod number;
pub mod number_data;
pub mod packed;
pub mod plural;
pub mod relative;
pub mod dict_data;
pub mod dictbreak;
pub mod segment;
pub mod segment_data;
pub mod text;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::heap::{ObjRef, Object, ObjectKind, Property, Slot};
use crate::value::Val;
use crate::vm::Vm;

use cldr::{ParsedLocale, resolve_locale, supported_locales_of};
use decimal::{NumValue, RoundingMode, RoundingType};
use number::{
    CurrencyDisplay, FormatPart, Notation, NumberFormatOptions, NumberStyle, SignDisplay,
    UseGrouping, format_value, format_value_parts,
};
use segment::segment_text;
use text::display_name;

type R = Result<Val, Val>;

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

fn first_locale_tag(vm: &mut Vm, v: &Val) -> Result<String, Val> {
    if v.is_undefined() {
        return Ok("en-US".into());
    }
    if let Val::Object(o) = v {
        if let ObjectKind::Array(elems) = &vm.heap.get(*o).kind {
            if let Some(first) = elems.first().cloned() {
                return Ok(vm.to_string_v(&first)?.to_string());
            }
            return Ok("en-US".into());
        }
        // `Intl.Locale` instance has `baseName` / `toString()`.
        if let Ok(s) = vm.to_string_v(v) {
            return Ok(s.to_string());
        }
    }
    Ok(vm.to_string_v(v)?.to_string())
}

fn locale_list(vm: &mut Vm, v: &Val) -> Result<Vec<String>, Val> {
    if v.is_undefined() {
        return Ok(Vec::new());
    }
    if let Val::Object(o) = v
        && let ObjectKind::Array(elems) = &vm.heap.get(*o).kind
    {
        let items = elems.clone();
        let mut out = Vec::with_capacity(items.len());
        for it in &items {
            out.push(vm.to_string_v(it)?.to_string());
        }
        return Ok(out);
    }
    Ok(vec![vm.to_string_v(v)?.to_string()])
}

fn opt_str(vm: &mut Vm, opts: &Val, key: &str) -> Result<Option<String>, Val> {
    if opts.is_nullish() {
        return Ok(None);
    }
    let v = vm.get_v(opts, key)?;
    if v.is_undefined() {
        Ok(None)
    } else {
        Ok(Some(vm.to_string_v(&v)?.to_string()))
    }
}

fn opt_u32(vm: &mut Vm, opts: &Val, key: &str) -> Result<Option<u32>, Val> {
    if opts.is_nullish() {
        return Ok(None);
    }
    let v = vm.get_v(opts, key)?;
    if v.is_undefined() {
        return Ok(None);
    }
    let n = vm.to_number_v(&v)?;
    if !n.is_finite() || n < 0.0 || n > 100.0 {
        return Err(vm.range_error_v(&format!("Intl option '{key}' out of range")));
    }
    Ok(Some(n as u32))
}

fn opt_bool(vm: &mut Vm, opts: &Val, key: &str) -> Result<Option<bool>, Val> {
    if opts.is_nullish() {
        return Ok(None);
    }
    let v = vm.get_v(opts, key)?;
    if v.is_undefined() { Ok(None) } else { Ok(Some(v.truthy())) }
}

fn parts_to_js(vm: &mut Vm, parts: Vec<FormatPart>) -> Val {
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(parts.len());
    for p in parts {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("type"), Property::data(Val::str(p.kind)));
        vm.heap.insert_prop(o, Rc::from("value"), Property::data(Val::str(&p.value)));
        arr.push(Val::Object(o));
    }
    let a = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)));
    Val::Object(a)
}

fn parse_number_options(vm: &mut Vm, tag: &str, opts: &Val) -> Result<NumberFormatOptions, Val> {
    let mut cfg = NumberFormatOptions::default_for_locale(tag);
    if let Some(nu) = opt_str(vm, opts, "numberingSystem")? {
        cfg.numbering_system = nu;
    }
    if let Some(style) = opt_str(vm, opts, "style")? {
        cfg.style = match style.as_str() {
            "decimal" => NumberStyle::Decimal,
            "currency" => NumberStyle::Currency,
            "percent" => NumberStyle::Percent,
            "unit" => NumberStyle::Unit,
            _ => return Err(vm.range_error_v(&format!("Invalid Intl.NumberFormat style: '{style}'"))),
        };
    }
    if let Some(curr) = opt_str(vm, opts, "currency")? {
        if curr.len() != 3 || !curr.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(vm.range_error_v(&format!("Invalid currency code: '{curr}'")));
        }
        cfg.currency = Some(curr.to_ascii_uppercase());
    } else if cfg.style == NumberStyle::Currency {
        return Err(vm.type_error_v("Currency code is required with currency style"));
    }
    if let Some(cd) = opt_str(vm, opts, "currencyDisplay")? {
        cfg.currency_display = match cd.as_str() {
            "symbol" => CurrencyDisplay::Symbol,
            "narrowSymbol" => CurrencyDisplay::NarrowSymbol,
            "code" => CurrencyDisplay::Code,
            "name" => CurrencyDisplay::Name,
            _ => return Err(vm.range_error_v("Invalid currencyDisplay")),
        };
    }
    cfg.accounting = opt_str(vm, opts, "currencySign")?.as_deref() == Some("accounting");
    if let Some(u) = opt_str(vm, opts, "unit")? {
        cfg.unit = Some(u);
    } else if cfg.style == NumberStyle::Unit {
        return Err(vm.type_error_v("Unit is required with unit style"));
    }
    if let Some(ud) = opt_str(vm, opts, "unitDisplay")? {
        cfg.unit_display = ud;
    }
    if let Some(not) = opt_str(vm, opts, "notation")? {
        let compact_disp = opt_str(vm, opts, "compactDisplay")?.unwrap_or_else(|| "short".into());
        cfg.notation = match not.as_str() {
            "standard" => Notation::Standard,
            "scientific" => Notation::Scientific,
            "engineering" => Notation::Engineering,
            "compact" => {
                if compact_disp == "long" {
                    Notation::CompactLong
                } else {
                    Notation::CompactShort
                }
            }
            _ => return Err(vm.range_error_v("Invalid notation")),
        };
    }
    if let Some(sd) = opt_str(vm, opts, "signDisplay")? {
        cfg.sign_display = match sd.as_str() {
            "auto" => SignDisplay::Auto,
            "never" => SignDisplay::Never,
            "always" => SignDisplay::Always,
            "exceptZero" => SignDisplay::ExceptZero,
            "negative" => SignDisplay::Negative,
            _ => return Err(vm.range_error_v("Invalid signDisplay")),
        };
    }
    if !opts.is_nullish() {
        let ug = vm.get_v(opts, "useGrouping")?;
        if !ug.is_undefined() {
            cfg.use_grouping = match ug {
                Val::Bool(false) => UseGrouping::False,
                Val::Bool(true) => UseGrouping::Always,
                _ => match vm.to_string_v(&ug)?.as_ref() {
                    "false" => UseGrouping::False,
                    "always" => UseGrouping::Always,
                    "min2" => UseGrouping::Min2,
                    _ => UseGrouping::Auto,
                },
            };
        }
    }
    if let Some(v) = opt_u32(vm, opts, "minimumIntegerDigits")? {
        cfg.min_int_digits = v.clamp(1, 21);
    }
    let has_min_f = if let Some(v) = opt_u32(vm, opts, "minimumFractionDigits")? {
        cfg.min_frac_digits = v;
        true
    } else {
        false
    };
    let has_max_f = if let Some(v) = opt_u32(vm, opts, "maximumFractionDigits")? {
        cfg.max_frac_digits = v;
        true
    } else {
        false
    };
    if let Some(rt) = opt_str(vm, opts, "roundingType")? {
        cfg.rounding_type = Some(match rt.as_str() {
            "significantDigits" => RoundingType::SignificantDigits,
            "morePrecision" => RoundingType::MorePrecision,
            "lessPrecision" => RoundingType::LessPrecision,
            _ => RoundingType::FractionDigits,
        });
    }
    if let Some(m) = opt_str(vm, opts, "roundingMode")? {
        cfg.rounding_mode = RoundingMode::parse(&m).ok_or_else(|| vm.range_error_v("Invalid roundingMode"))?;
    }
    if let Some(inc) = opt_str(vm, opts, "roundingIncrement")? {
        cfg.rounding_increment = inc.parse().unwrap_or(1);
    }
    cfg.strip_if_integer = opt_str(vm, opts, "trailingZeroDisplay")?.as_deref() == Some("stripIfInteger");
    cfg.min_sig_digits = opt_u32(vm, opts, "minimumSignificantDigits")?;
    cfg.max_sig_digits = opt_u32(vm, opts, "maximumSignificantDigits")?;
    cfg.apply_style_defaults(has_min_f, has_max_f);
    Ok(cfg)
}

fn make_native_fn(vm: &mut Vm, name: &str, len: u32, f: crate::heap::NativeFn) -> ObjRef {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::Native { f, ctor: false }));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(o, Rc::from("length"), ro(Val::Number(len as f64)));
    vm.heap.insert_prop(o, Rc::from("name"), ro(Val::str(name)));
    o
}

fn def_native_hook(vm: &mut Vm, name: &str, len: u32, f: crate::heap::NativeFn) {
    let fn_obj = make_native_fn(vm, name, len, f);
    let g = vm.global;
    vm.define_hidden_v(g, name, Val::Object(fn_obj));
}

// ---------------------------------------------------------------------------
// Native hooks called by the lightweight Intl class wrapper

/// The value to format: a Number, or a string holding an exact decimal (numeric strings and
/// BigInt digits from the JS layer).
fn num_value(vm: &mut Vm, v: &Val) -> Result<NumValue, Val> {
    match v {
        Val::String(s) => return Ok(NumValue::parse(s)),
        Val::BigInt(b) => return Ok(NumValue::parse(&b.to_string())),
        _ => {}
    }
    Ok(NumValue::from_f64(vm.to_number_v(v)?))
}

/// Prepared number formats: by handle, and the handle of each configuration's key.
type NfPrepared = (Vec<Rc<NumberFormatOptions>>, HashMap<String, usize>);

thread_local! {
    /// Number format configurations registered by `__pritiIntlNfPrepare`, deduplicated,
    /// so a formatter's options are read once and not on every `format` call.
    static NF_PREPARED: RefCell<NfPrepared> = RefCell::default();
}

/// `__pritiIntlNfPrepare(locale, options)`: a handle (a number) for the configuration.
fn nf_prepare(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let cfg = parse_number_options(vm, &tag, &arg(args, 1))?;
    let key = format!("{tag}\u{0}{cfg:?}");
    let id = NF_PREPARED.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(&id) = p.1.get(&key) {
            return id;
        }
        let id = p.0.len();
        p.0.push(Rc::new(cfg));
        p.1.insert(key, id);
        id
    });
    Ok(Val::Number(id as f64))
}

/// The configuration of `(locale, options)`, or of a prepared handle passed as the locale.
fn number_config(vm: &mut Vm, locale: &Val, opts: &Val) -> Result<Rc<NumberFormatOptions>, Val> {
    if let Val::Number(n) = locale
        && let Some(cfg) = NF_PREPARED.with(|p| p.borrow().0.get(*n as usize).cloned())
    {
        return Ok(cfg);
    }
    let tag = first_locale_tag(vm, locale)?;
    Ok(Rc::new(parse_number_options(vm, &tag, opts)?))
}

fn nf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let cfg = number_config(vm, &arg(args, 0), &arg(args, 1))?;
    let num = num_value(vm, &arg(args, 2))?;
    Ok(Val::str(&format_value(&cfg, &num)))
}

/// `__pritiIntlNfRange(locale, options, x, y)`: `formatRangeToParts` parts with `source`.
fn nf_range_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let x = num_value(vm, &arg(args, 2))?;
    let y = num_value(vm, &arg(args, 3))?;
    let cfg = parse_number_options(vm, &tag, &opts)?;
    let parts = number::format_range_parts(&cfg, &x, &y);
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(parts.len());
    for p in parts {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("type"), Property::data(Val::str(p.kind)));
        vm.heap.insert_prop(o, Rc::from("value"), Property::data(Val::str(&p.value)));
        vm.heap.insert_prop(o, Rc::from("source"), Property::data(Val::str(p.source)));
        arr.push(Val::Object(o));
    }
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)))))
}

fn nf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let cfg = number_config(vm, &arg(args, 0), &arg(args, 1))?;
    let num = num_value(vm, &arg(args, 2))?;
    Ok(parts_to_js(vm, format_value_parts(&cfg, &num)))
}

const DTF_FIELDS: [&str; 11] =
    ["weekday", "era", "year", "month", "day", "dayPeriod", "hour", "minute", "second", "fractionalSecondDigits", "timeZoneName"];

/// Reads the resolved `Intl.DateTimeFormat` options object the JS layer passes.
fn dtf_spec(vm: &mut Vm, locale: &Val, opts: &Val) -> Result<dt_format::Spec, Val> {
    let mut spec = dt_format::Spec { locale: first_locale_tag(vm, locale)?, ..Default::default() };
    spec.calendar = opt_str(vm, opts, "calendar")?.unwrap_or_else(|| "gregory".into());
    spec.numbering = opt_str(vm, opts, "numberingSystem")?.unwrap_or_else(|| "latn".into());
    spec.time_zone = opt_str(vm, opts, "timeZone")?.unwrap_or_else(|| "UTC".into());
    spec.hour_cycle = opt_str(vm, opts, "hourCycle")?;
    spec.date_style = opt_str(vm, opts, "dateStyle")?;
    spec.time_style = opt_str(vm, opts, "timeStyle")?;
    spec.restrict = opt_str(vm, opts, "restrict")?;
    for name in DTF_FIELDS {
        if let Some(v) = opt_str(vm, opts, name)? {
            spec.fields.push((name.to_string(), v));
        }
    }
    Ok(spec)
}

fn time_value(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    let ms = vm.to_number_v(v)?;
    if !ms.is_finite() {
        return Err(vm.range_error_v("Invalid time value"));
    }
    Ok(ms)
}

/// `__pritiIntlDtfFormat(locale, options, ms)`.
fn dtf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let spec = dtf_spec(vm, &arg(args, 0), &arg(args, 1))?;
    let ms = time_value(vm, &arg(args, 2))?;
    Ok(Val::str(&dt_format::compile(&spec).format(ms)))
}

/// `__pritiIntlDtfParts(locale, options, ms)`: `formatToParts`.
fn dtf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let spec = dtf_spec(vm, &arg(args, 0), &arg(args, 1))?;
    let ms = time_value(vm, &arg(args, 2))?;
    let parts = dt_format::compile(&spec).format_parts(ms);
    let parts = parts.into_iter().map(|p| FormatPart { kind: p.kind, value: p.value }).collect();
    Ok(parts_to_js(vm, parts))
}

/// `__pritiIntlDtfRange(locale, options, x, y)`: `formatRangeToParts` parts with `source`.
fn dtf_range_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let spec = dtf_spec(vm, &arg(args, 0), &arg(args, 1))?;
    let x = time_value(vm, &arg(args, 2))?;
    let y = time_value(vm, &arg(args, 3))?;
    let parts = dt_format::compile(&spec).range_parts(x, y);
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(parts.len());
    for p in parts {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("type"), Property::data(Val::str(p.kind)));
        vm.heap.insert_prop(o, Rc::from("value"), Property::data(Val::str(&p.value)));
        vm.heap.insert_prop(o, Rc::from("source"), Property::data(Val::str(p.source)));
        arr.push(Val::Object(o));
    }
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)))))
}

/// `__pritiIntlDtfResolve(locale, options)`: `[name, value, ...]` of what the chosen pattern
/// shows (the `resolvedOptions` component values and `hourCycle`), then `pattern` and the
/// pattern itself.
fn dtf_resolve(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let spec = dtf_spec(vm, &arg(args, 0), &arg(args, 1))?;
    let f = dt_format::compile(&spec);
    let mut vals = Vec::new();
    for (k, v) in f.resolved_fields() {
        vals.push(Val::str(k));
        vals.push(Val::str(&v));
    }
    vals.push(Val::str("pattern"));
    vals.push(Val::str(&f.pattern));
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(vals)))))
}

/// `__pritiIntlTemporalEpochMs(value)`: the time value a Temporal object formats as: the
/// epoch milliseconds of an Instant, or the wall clock of a plain value read as UTC
/// (a PlainTime on 1970-01-01); `NaN` for other values.
fn temporal_epoch_ms(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    use crate::temporal::{Slot, iso};
    let ns: Option<i128> = match crate::temporal::js::slot_of(vm, &arg(args, 0)) {
        Some(Slot::Instant(ns)) => Some(ns),
        Some(Slot::ZonedDateTime { ns, .. }) => Some(ns),
        Some(Slot::PlainDate(d, _) | Slot::PlainYearMonth(d, _) | Slot::PlainMonthDay(d, _)) => {
            Some(iso::IsoDateTime::new(d, iso::Time::default()).utc_epoch_ns())
        }
        Some(Slot::PlainDateTime(dt, _)) => Some(dt.utc_epoch_ns()),
        Some(Slot::PlainTime(t)) => Some(i128::from(t.ns_of_day())),
        _ => None,
    };
    Ok(Val::Number(ns.map_or(f64::NAN, |ns| ns.div_euclid(1_000_000) as f64)))
}

/// `__pritiIntlPluralSelect(locale, options, n)`: the plural category of `n` rounded with the
/// PluralRules digit options in `options` (which also carries `type` and `notation`). A
/// string `n` is taken as already-formatted plain digits.
fn pr_select(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let ordinal = opt_str(vm, &opts, "type")?.as_deref() == Some("ordinal");
    let ops = match arg(args, 2) {
        Val::String(s) if plural::Operands::parse(s.trim_start_matches('-')).is_some() => {
            plural::Operands::parse(s.trim_start_matches('-')).unwrap_or_else(|| plural::Operands::from_f64(0.0))
        }
        v => {
            let num = num_value(vm, &v)?;
            let cfg = parse_number_options(vm, &tag, &opts)?;
            number::plural_operands(&cfg, &num)
        }
    };
    Ok(Val::str(plural::select(&tag, ordinal, &ops)))
}

/// `__pritiIntlPluralRange(locale, {type}, start, end)`: the category of a range from the
/// categories of its ends (CLDR plural ranges).
fn pr_select_range(vm: &mut Vm, this: Val, args: &[Val], f: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let a = pr_select(vm, this.clone(), &[arg(args, 0), arg(args, 1), arg(args, 2)], f)?;
    let b = pr_select(vm, this, &[arg(args, 0), arg(args, 1), arg(args, 3)], f)?;
    let ordinal = opt_str(vm, &arg(args, 1), "type")?.as_deref() == Some("ordinal");
    let cat = |v: &Val| plural::CATEGORIES.iter().copied().find(|c| matches!(v, Val::String(s) if s.as_ref() == *c)).unwrap_or("other");
    let (ca, cb) = (cat(&a), cat(&b));
    if ordinal {
        return Ok(Val::str(cb));
    }
    Ok(Val::str(plural::select_range(&tag, ca, cb)))
}

/// `__pritiIntlColCompare(locale, {sensitivity, caseFirst, numeric, ignorePunctuation, usage,
/// collation}, a, b)`: the UCA comparison of two strings under the locale's CLDR tailoring.
/// With a number in place of the locale it compares under a collator that
/// `__pritiIntlColPrepare` registered.
fn col_compare(vm: &mut Vm, this: Val, args: &[Val], f: Option<ObjRef>) -> R {
    let id = match arg(args, 0) {
        Val::Number(n) => n as usize,
        _ => match col_prepare(vm, this, &[arg(args, 0), arg(args, 1)], f)? {
            Val::Number(n) => n as usize,
            _ => 0,
        },
    };
    let a = vm.to_string_v(&arg(args, 2))?;
    let b = vm.to_string_v(&arg(args, 3))?;
    let o = collation::compare_prepared(id, &a, &b).unwrap_or(std::cmp::Ordering::Equal);
    Ok(Val::Number(match o {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }))
}

/// `__pritiIntlColBind(handle)`: the collator's `compare` function (ECMA-402 §10.3.3.1), a
/// native function of two arguments that compares under the prepared configuration.
fn col_bind(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let id = match arg(args, 0) {
        Val::Number(n) => n as usize,
        _ => 0,
    };
    let Some((t, params)) = collation::prepared(id) else { return Ok(Val::Undefined) };
    let f = vm.new_host_fn("", 2, move |vm, _this, args, _| {
        let get = |i: usize| args.get(i).map(Val::from_value_ref).unwrap_or(Val::Undefined);
        let a = vm.to_string_v(&get(0)).map_err(Val::into_value)?;
        let b = vm.to_string_v(&get(1)).map_err(Val::into_value)?;
        Ok(crate::Value::Number(match collation::compare(&t, &params, &a, &b) {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        }))
    });
    Ok(Val::Object(f))
}

/// `__pritiIntlColPrepare(locale, options)`: resolves a collator's tailoring and parameters
/// once and returns the handle that `__pritiIntlColCompare` takes.
fn col_prepare(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    use collation::{CaseFirst as Cf, Params, Strength};
    let locale = first_locale_tag(vm, &arg(args, 0))?;
    let opts_v = arg(args, 1);
    let co = opt_str(vm, &opts_v, "collation")?.filter(|c| c != "default");
    let search = opt_str(vm, &opts_v, "usage")?.as_deref() == Some("search");
    let t = collation::tailoring(&locale, co.as_deref(), search);
    let (strength, case_level) = match opt_str(vm, &opts_v, "sensitivity")?.as_deref() {
        Some("base") => (Strength::Primary, false),
        Some("accent") => (Strength::Secondary, false),
        Some("case") => (Strength::Primary, true),
        _ => (Strength::Tertiary, false),
    };
    let case_first = match opt_str(vm, &opts_v, "caseFirst")?.as_deref() {
        Some("upper") => Cf::Upper,
        Some("lower") => Cf::Lower,
        Some(_) => Cf::Off,
        None => t.case_first,
    };
    let shifted = opt_bool(vm, &opts_v, "ignorePunctuation")?.unwrap_or(t.shifted);
    let numeric = opt_bool(vm, &opts_v, "numeric")?.unwrap_or(false);
    let params = Params { strength, case_level, case_first, shifted, numeric };
    Ok(Val::Number(collation::prepare(&locale, co.as_deref(), search, params) as f64))
}

/// `__pritiIntlRtfFormat(locale, {style, numeric, numberingSystem}, value, unit)`: a relative
/// time as a string, kept for embedders that call the hook directly.
fn rtf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts_v = arg(args, 1);
    let auto = opt_str(vm, &opts_v, "numeric")?.as_deref() == Some("auto");
    let width = opt_str(vm, &opts_v, "style")?.unwrap_or_else(|| "long".into());
    let mut cfg = NumberFormatOptions::default_for_locale(&tag);
    if let Some(nu) = opt_str(vm, &opts_v, "numberingSystem")? {
        cfg.numbering_system = nu;
    }
    cfg.max_frac_digits = 3;
    let val = vm.to_number_v(&arg(args, 2))?;
    let unit = vm.to_string_v(&arg(args, 3))?.to_string();
    match relative::format_relative(&cfg, &tag, val, &unit, &width, auto) {
        Some(s) => Ok(Val::str(&s)),
        None => Err(vm.range_error_v("Invalid RelativeTimeFormat value or unit")),
    }
}

/// `__pritiIntlRtfParts(locale, numberOptions, value, unit, style, numericAuto)`: the
/// `formatToParts` parts of a relative time; number parts carry `unit`.
fn rtf_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let cfg = parse_number_options(vm, &tag, &arg(args, 1))?;
    let value = vm.to_number_v(&arg(args, 2))?;
    let unit = vm.to_string_v(&arg(args, 3))?.to_string();
    let width = vm.to_string_v(&arg(args, 4))?.to_string();
    let auto = matches!(arg(args, 5), Val::Bool(true));
    let Some(parts) = relative::format_relative_parts(&cfg, &tag, value, &unit, &width, auto) else {
        return Err(vm.range_error_v("Invalid RelativeTimeFormat value or unit"));
    };
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(parts.len());
    for p in parts {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("type"), Property::data(Val::str(p.kind)));
        vm.heap.insert_prop(o, Rc::from("value"), Property::data(Val::str(&p.value)));
        if let Some(u) = p.unit {
            vm.heap.insert_prop(o, Rc::from("unit"), Property::data(Val::str(u)));
        }
        arr.push(Val::Object(o));
    }
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)))))
}

/// `__pritiIntlListParts(locale, {type, style}, list)`: the `formatToParts` parts of a list.
fn lf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts_v = arg(args, 1);
    let kind = opt_str(vm, &opts_v, "type")?.as_deref().and_then(list::ListType::parse).unwrap_or(list::ListType::Conjunction);
    let style = opt_str(vm, &opts_v, "style")?.unwrap_or_else(|| "long".into());
    let items = locale_list(vm, &arg(args, 2))?;
    Ok(parts_to_js(vm, list::format_list_parts(&tag, kind, &style, &items)))
}

/// ToDurationRecord (ECMA-402 §15.5.2): a duration-like object, a Temporal.Duration or an ISO
/// duration string, as ten integral values.
fn to_duration_record(vm: &mut Vm, input: &Val) -> Result<[f64; 10], Val> {
    if !matches!(input, Val::Object(_)) {
        if input.is_str() {
            let s = vm.to_string_v(input)?.to_string();
            let Some(d) = crate::temporal::parse::parse_duration(&s) else {
                return Err(vm.range_error_v(&format!("Invalid duration string: {s}")));
            };
            if !duration::is_valid(&d.fields) {
                return Err(vm.range_error_v("Invalid duration"));
            }
            return Ok(d.fields.map(|v| v + 0.0));
        }
        return Err(vm.type_error_v("Duration must be an object or a string"));
    }
    if let Some(crate::temporal::Slot::Duration(d)) = crate::temporal::js::slot_of(vm, input) {
        return Ok(d.f);
    }
    // The fields in alphabetical order, each read and converted before the next.
    const ORDER: [(&str, usize); 10] = [
        ("days", 3),
        ("hours", 4),
        ("microseconds", 8),
        ("milliseconds", 7),
        ("minutes", 5),
        ("months", 1),
        ("nanoseconds", 9),
        ("seconds", 6),
        ("weeks", 2),
        ("years", 0),
    ];
    let mut out = [0f64; 10];
    let mut any = false;
    for (key, i) in ORDER {
        let v = vm.get_v(input, key)?;
        if v.is_undefined() {
            continue;
        }
        any = true;
        let n = vm.to_number_v(&v)?;
        if !n.is_finite() || n.trunc() != n {
            return Err(vm.range_error_v(&format!("Duration field '{key}' must be an integer")));
        }
        out[i] = n + 0.0;
    }
    if !any {
        return Err(vm.type_error_v("Duration object has no duration fields"));
    }
    if !duration::is_valid(&out) {
        return Err(vm.range_error_v("Invalid duration"));
    }
    Ok(out)
}

/// `__pritiIntlDurationParts(locale, {style, numberingSystem, units, fractionalDigits}, input)`:
/// the parts of a formatted duration. `units` lists the ten resolved unit styles, comma
/// separated, each ending in `!` when its display is `always`.
fn duration_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let native = arg(args, 1);
    let style = opt_str(vm, &native, "style")?.unwrap_or_else(|| "short".into());
    let numbering_system = match opt_str(vm, &native, "numberingSystem")? {
        Some(nu) => nu,
        None => locale_id::default_numbering_system(&tag).to_string(),
    };
    let units_spec = opt_str(vm, &native, "units")?.unwrap_or_default();
    let mut units: Vec<duration::UnitOptions> = units_spec
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| duration::UnitOptions { style: s.trim_end_matches('!').to_string(), always: s.ends_with('!') })
        .collect();
    if units.len() != 10 {
        units = (0..10).map(|_| duration::UnitOptions { style: style.clone(), always: false }).collect();
    }
    let fractional_digits = opt_u32(vm, &native, "fractionalDigits")?;
    let opts = duration::DurationFormatOptions { tag, numbering_system, style, units, fractional_digits };
    let values = to_duration_record(vm, &arg(args, 2))?;
    let parts = duration::format_duration_parts(&opts, &values);
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(parts.len());
    for p in parts {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("type"), Property::data(Val::str(p.kind)));
        vm.heap.insert_prop(o, Rc::from("value"), Property::data(Val::str(&p.value)));
        if let Some(u) = p.unit {
            vm.heap.insert_prop(o, Rc::from("unit"), Property::data(Val::str(u)));
        }
        arr.push(Val::Object(o));
    }
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)))))
}

fn dn_of(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let kind = vm.to_string_v(&arg(args, 1))?.to_string();
    let code = vm.to_string_v(&arg(args, 2))?.to_string();
    let opts = arg(args, 3);
    let fallback_none = opt_str(vm, &opts, "fallback")?.as_deref() == Some("none");
    let style = opt_str(vm, &opts, "style")?.unwrap_or_else(|| "long".into());
    let dialect = opt_str(vm, &opts, "languageDisplay")?.as_deref() != Some("standard");
    let language = tag.split('-').next().unwrap_or("en").to_ascii_lowercase();
    let name = display_names::display_name(&language, &kind, &code, &style, dialect)
        .or_else(|| display_name(&tag, &kind, &code).filter(|n| *n != code));
    match name {
        Some(s) => Ok(Val::str(&s)),
        None if fallback_none => Ok(Val::Undefined),
        None => Ok(Val::str(&code)),
    }
}

fn seg_run(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let gran = vm.to_string_v(&arg(args, 0))?.to_string();
    let input = vm.to_string_v(&arg(args, 1))?.to_string();
    let segs = segment_text(&input, &gran);
    let proto = vm.realm.object_proto;
    let mut arr = Vec::with_capacity(segs.len());
    for s in segs {
        let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
        vm.heap.insert_prop(o, Rc::from("segment"), Property::data(Val::str(&s.segment)));
        vm.heap.insert_prop(o, Rc::from("index"), Property::data(Val::Number(s.utf16_index as f64)));
        if let Some(wl) = s.is_word_like {
            vm.heap.insert_prop(o, Rc::from("isWordLike"), Property::data(Val::Bool(wl)));
        }
        arr.push(Val::Object(o));
    }
    let a = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)));
    Ok(Val::Object(a))
}

/// `__pritiIntlCaseMap(string, language, upper)`: TransformCase's mapping (ECMA-402
/// §19.1.2.1) once the locale has been matched to `language` (`"tr"`, `"az"`, `"lt"` or
/// `"und"`).
fn case_map_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    let lang = vm.to_string_v(&arg(args, 1))?;
    let out = if arg(args, 2).truthy() { casing::to_upper(&s, &lang) } else { casing::to_lower(&s, &lang) };
    Ok(Val::str(&out))
}

/// `__pritiIntlRealmIntl(newTarget)`: GetPrototypeFromConstructor's fallback realm (ECMA-262
/// §10.1.14 step 4). Undefined when `newTarget` belongs to the current realm, otherwise the
/// `Intl` object of its realm, whose constructors hold the intrinsic prototypes.
fn realm_intl_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let Val::Object(f) = arg(args, 0) else { return Ok(Val::Undefined) };
    if let ObjectKind::Proxy(pd) = &vm.heap.get(f).kind
        && pd.revoked.get()
    {
        return Err(vm.type_error_v("Cannot perform operation on a revoked proxy"));
    }
    let r = vm.heap.function_realm(f);
    if r == vm.heap.cur_realm {
        return Ok(Val::Undefined);
    }
    let Some(global) = vm.realm_global(r) else { return Ok(Val::Undefined) };
    vm.get_v(&Val::Object(global), "Intl")
}

fn locale_parse_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let raw = vm.to_string_v(&arg(args, 0))?.to_string();
    let mode = opt_str(vm, &arg(args, 1), "mode")?;
    let parsed = ParsedLocale::parse(&raw).map_err(|e| vm.range_error_v(&e))?;
    let p = match mode.as_deref() {
        Some("maximize") => parsed.maximize(),
        Some("minimize") => parsed.minimize(),
        _ => parsed,
    };
    let o = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    vm.heap.insert_prop(o, Rc::from("tag"), Property::data(Val::str(&p.to_tag_string())));
    vm.heap.insert_prop(o, Rc::from("baseName"), Property::data(Val::str(&p.base_name())));
    vm.heap.insert_prop(o, Rc::from("language"), Property::data(Val::str(&p.language)));
    if let Some(ref s) = p.script {
        vm.heap.insert_prop(o, Rc::from("script"), Property::data(Val::str(s)));
    }
    if let Some(ref r) = p.region {
        vm.heap.insert_prop(o, Rc::from("region"), Property::data(Val::str(r)));
    }
    if let Some(ref v) = p.calendar {
        vm.heap.insert_prop(o, Rc::from("calendar"), Property::data(Val::str(v)));
    }
    if let Some(ref v) = p.numbering_system {
        vm.heap.insert_prop(o, Rc::from("numberingSystem"), Property::data(Val::str(v)));
    }
    if let Some(ref v) = p.hour_cycle {
        vm.heap.insert_prop(o, Rc::from("hourCycle"), Property::data(Val::str(v)));
    }
    Ok(Val::Object(o))
}

fn supported_locales_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let req = locale_list(vm, &arg(args, 0))?;
    let matched = supported_locales_of(&req);
    let items: Vec<Val> = matched.iter().map(|s| Val::str(s)).collect();
    let a = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(items)));
    Ok(Val::Object(a))
}

fn resolve_locale_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let loc = resolve_locale(&tag);
    Ok(Val::str(loc.tag))
}

// ---------------------------------------------------------------------------
// Locale identifier and locale data hooks for the ECMA-402 layer (`intl.js`)

/// `__pritiIntlCanonicalize(tag)`: the canonical form of a structurally valid tag, or null.
fn canonicalize_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = vm.to_string_v(&arg(args, 0))?.to_string();
    Ok(match locale_id::canonicalize(&tag) {
        Some(c) => Val::str(&c),
        None => Val::Null,
    })
}

/// `__pritiIntlTemporalCalendarClash(value, calendar)`: whether a Temporal date value has a
/// calendar that a DateTimeFormat with `calendar` must refuse (HandleDateTimeValue). A plain
/// date or date-time may also use iso8601; a year-month or month-day must match exactly.
fn temporal_calendar_clash(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    use crate::temporal::Slot;
    let Some(slot) = crate::temporal::js::slot_of(vm, &arg(args, 0)) else { return Ok(Val::Bool(false)) };
    let fmt = vm.to_string_v(&arg(args, 1))?.to_string();
    let clash = match slot {
        Slot::PlainDate(_, c) | Slot::PlainDateTime(_, c) => c.id() != "iso8601" && c.id() != fmt,
        Slot::PlainYearMonth(_, c) | Slot::PlainMonthDay(_, c) => c.id() != fmt,
        Slot::ZonedDateTime { cal, .. } => cal.id() != "iso8601" && cal.id() != fmt,
        _ => false,
    };
    Ok(Val::Bool(clash))
}

/// `__pritiIntlZonedTimeZone(value)`: the time zone identifier of a Temporal.ZonedDateTime
/// (undefined for anything else), for its toLocaleString.
fn zoned_time_zone(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    match crate::temporal::js::slot_of(vm, &arg(args, 0)) {
        Some(crate::temporal::Slot::ZonedDateTime { tz, .. }) => Ok(Val::str(&tz.id())),
        _ => Ok(Val::Undefined),
    }
}

/// `__pritiIntlTemporalKind(value)`: the Temporal class of a value ("PlainDate", ...), or
/// the empty string for any other value, so that formatRange can refuse mixed kinds.
fn temporal_kind(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    use crate::temporal::Slot;
    let kind = match crate::temporal::js::slot_of(vm, &arg(args, 0)) {
        None => "",
        Some(Slot::PlainDate(..)) => "PlainDate",
        Some(Slot::PlainDateTime(..)) => "PlainDateTime",
        Some(Slot::PlainYearMonth(..)) => "PlainYearMonth",
        Some(Slot::PlainMonthDay(..)) => "PlainMonthDay",
        Some(Slot::PlainTime(..)) => "PlainTime",
        Some(Slot::Instant(..)) => "Instant",
        Some(Slot::ZonedDateTime { .. }) => "ZonedDateTime",
        Some(Slot::Duration(..)) => "Duration",
    };
    Ok(Val::str(kind))
}

/// `__pritiIntlLikely(tag, add)`: Add Likely Subtags (`add` true) or Remove Likely Subtags.
fn likely_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = vm.to_string_v(&arg(args, 0))?.to_string();
    let out = if arg(args, 1).truthy() { locale_id::add_likely_subtags(&tag) } else { locale_id::remove_likely_subtags(&tag) };
    Ok(Val::str(&out))
}

fn str_array(vm: &mut Vm, items: &[&str]) -> Val {
    let vals: Vec<Val> = items.iter().map(|s| Val::str(s)).collect();
    Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(vals))))
}

/// The locales the ECMA-402 layer reports as available: every embedded locale and its language.
pub fn available_locales() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in cldr::LOCALES {
        for t in [l.tag.to_string(), l.language.to_string()] {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    // Every locale with CLDR number data, and its likely region (`ko` -> `ko-KR`,
    // `zh-Hant` -> `zh-TW`) when that region maximizes back to the same script.
    for l in number_data::locales() {
        let max = locale_id::add_likely_subtags(&l);
        let parts: Vec<&str> = max.split('-').collect();
        let mut tags = vec![l.clone()];
        if parts.len() == 3 {
            let region_tag = format!("{}-{}", parts[0], parts[2]);
            if locale_id::add_likely_subtags(&region_tag) == max {
                tags.push(region_tag);
            }
        }
        for t in tags {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// The canonical, case-normalized identifier of an available named time zone, or `None`.
pub fn time_zone_identifier(name: &str) -> Option<String> {
    use crate::temporal::{parse::TzId, tz};
    if name.is_empty() || name.starts_with(['+', '-', '\u{2212}']) {
        return None;
    }
    match tz::time_zone_from_id(&TzId::Name(name.to_string())) {
        Ok(z @ tz::TimeZone::Named { .. }) => Some(z.id()),
        _ => None,
    }
}

/// Offset in minutes of a time zone (named or `±HH:MM`) at `epoch_ms`, with DST.
pub fn time_zone_offset_minutes(name: &str, epoch_ms: f64) -> Option<i32> {
    use crate::temporal::{parse::TzId, tz};
    if let Some(rest) = name.strip_prefix(['+', '-']) {
        let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
        let total = h.parse::<i32>().ok()? * 60 + m.parse::<i32>().ok()?;
        return Some(if name.starts_with('-') { -total } else { total });
    }
    let z = tz::time_zone_from_id(&TzId::Name(name.to_string())).ok()?;
    let ns = (epoch_ms as i128) * 1_000_000;
    Some((z.offset_ns(ns) / 60_000_000_000) as i32)
}

/// The primary identifiers of every available named time zone, sorted (with `UTC`).
pub fn primary_time_zones() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in locale_data::TIME_ZONES.split_whitespace() {
        let Some((_, names)) = line.split_once('>') else { continue };
        let first = names.split(',').next().unwrap_or("");
        if first == "Etc/Unknown" || first.is_empty() {
            continue;
        }
        let name = if first == "Etc/UTC" || first == "Etc/GMT" { "UTC".to_string() } else { first.to_string() };
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// The plural categories a locale uses, in CLDR order (zero, one, two, few, many, other).
pub fn plural_categories(locale: &str, ordinal: bool) -> Vec<&'static str> {
    plural::categories(locale, ordinal)
}

/// `__pritiIntlLocaleInfo(kind, a, b)`: locale data the ECMA-402 layer reads.
fn locale_info_hook(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let kind = vm.to_string_v(&arg(args, 0))?.to_string();
    let a = if arg(args, 1).is_undefined() { String::new() } else { vm.to_string_v(&arg(args, 1))?.to_string() };
    let b = if arg(args, 2).is_undefined() { String::new() } else { vm.to_string_v(&arg(args, 2))?.to_string() };
    Ok(match kind.as_str() {
        "available" if a == "plural" => {
            let mut list = available_locales();
            for l in plural::locales() {
                if !list.contains(&l) {
                    list.push(l);
                }
            }
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        "available" if a == "collator" => {
            let mut list = available_locales();
            // Every CLDR language collates (by the root order when it has no tailoring).
            for l in collation::data_locales().into_iter().chain(plural::locales()) {
                if !list.contains(&l) {
                    list.push(l);
                }
            }
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        "available" => {
            let list = available_locales();
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        "default" => Val::str("en-US"),
        "defaultTimeZone" => {
            let id = crate::temporal::tz::system_time_zone().id();
            Val::str(if id == "Etc/UTC" { "UTC" } else { &id })
        }
        "timeZoneName" => match time_zone_identifier(&a) {
            Some(id) => Val::str(&id),
            None => Val::Null,
        },
        "uvalue" => Val::str(&locale_id::canonical_unicode_value(&a, &b)),
        "numberingSystems" => {
            let list = locale_id::numbering_systems();
            str_array(vm, &list)
        }
        "twoDigitHours" => Val::Bool(duration::two_digit_hours(&a)),
        "defaultNumberingSystem" => Val::str(locale_id::default_numbering_system(&a)),
        "nativeNumberingSystem" => match locale_id::native_numbering_system(&a) {
            Some(nu) => Val::str(nu),
            None => Val::Undefined,
        },
        "collations" => {
            let list = collation::all_collation_types();
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        // The `co` values a locale supports besides its default.
        "localeCollations" => {
            let list = collation::collation_types(&a);
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        // The tailoring's own caseFirst ("upper", "lower" or "false").
        "collationCaseFirst" => {
            let co = if b.is_empty() { None } else { Some(b.as_str()) };
            Val::str(match collation::locale_defaults(&a, co).0 {
                collation::CaseFirst::Upper => "upper",
                collation::CaseFirst::Lower => "lower",
                collation::CaseFirst::Off => "false",
            })
        }
        // Whether the tailoring ignores punctuation by default (alternate=shifted).
        "collationShifted" => {
            let co = if b.is_empty() { None } else { Some(b.as_str()) };
            Val::Bool(collation::locale_defaults(&a, co).1)
        }
        "currencies" => {
            let list = display_names::named_currencies();
            str_array(vm, &list)
        }
        "timeZones" => {
            let list = primary_time_zones();
            let refs: Vec<&str> = list.iter().map(String::as_str).collect();
            str_array(vm, &refs)
        }
        "regionTimeZones" => {
            let list = locale_id::time_zones_for_region(&a);
            str_array(vm, &list)
        }
        "calendars" => {
            let list = locale_id::calendars_for_region(&a);
            str_array(vm, &list)
        }
        "hourCycles" => {
            let list = locale_id::hour_cycles(&a, &b);
            str_array(vm, &list)
        }
        "week" => {
            let (f, m, ws, we) = locale_id::week_info(&a);
            let vals = vec![Val::Number(f as f64), Val::Number(m as f64), Val::Number(ws as f64), Val::Number(we as f64)];
            Val::Object(vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(vals))))
        }
        // Whether `a` (a title-case script code) is a registered script with a known writing
        // direction: CLDR names it, and it is not a special code (Zyyy, Zinh, Zxxx, Zzzz, symbols,
        // math, emoji) or in the private-use range Qaaa..Qabx.
        "scriptKnown" => {
            let lower = a.to_ascii_lowercase();
            let special = matches!(lower.as_str(), "zyyy" | "zinh" | "zxxx" | "zzzz" | "zmth" | "zsym" | "zsye" | "brai")
                || (lower.as_str() >= "qaaa" && lower.as_str() <= "qabx");
            Val::Bool(!special && display_names::display_name("en", "script", &a, "long", false).is_some())
        }
        "currencyDigits" => Val::Number(locale_id::currency_minor_digits(&a) as f64),
        "pluralCategories" => {
            let list = plural_categories(&a, b == "ordinal");
            str_array(vm, &list)
        }
        _ => return Err(vm.range_error_v(&format!("unknown Intl locale info kind '{kind}'"))),
    })
}

/// `__pritiIntlLoad()`: the lazily compiled part of Intl (see `intl/intl.js`).
fn intl_load_hook(vm: &mut Vm, _this: Val, _args: &[Val], _: Option<ObjRef>) -> R {
    vm.load_intl_body_v()
}

/// Installs native CLDR-backed `Intl` primitives onto `vm` (called during `builtins::install`).
pub fn install_intl_hooks(vm: &mut Vm) {
    def_native_hook(vm, "__pritiIntlLoad", 0, intl_load_hook);
    def_native_hook(vm, "__pritiIntlNfFormat", 3, nf_format);
    def_native_hook(vm, "__pritiIntlNfPrepare", 2, nf_prepare);
    def_native_hook(vm, "__pritiIntlNfParts", 3, nf_format_parts);
    def_native_hook(vm, "__pritiIntlDtfFormat", 3, dtf_format);
    def_native_hook(vm, "__pritiIntlDtfParts", 3, dtf_format_parts);
    def_native_hook(vm, "__pritiIntlDtfRange", 4, dtf_range_parts);
    def_native_hook(vm, "__pritiIntlDtfResolve", 2, dtf_resolve);
    def_native_hook(vm, "__pritiIntlTemporalEpochMs", 1, temporal_epoch_ms);
    def_native_hook(vm, "__pritiIntlTemporalCalendarClash", 2, temporal_calendar_clash);
    def_native_hook(vm, "__pritiIntlTemporalKind", 1, temporal_kind);
    def_native_hook(vm, "__pritiIntlZonedTimeZone", 1, zoned_time_zone);
    def_native_hook(vm, "__pritiIntlPluralSelect", 3, pr_select);
    def_native_hook(vm, "__pritiIntlPluralRange", 4, pr_select_range);
    def_native_hook(vm, "__pritiIntlNfRange", 4, nf_range_parts);
    def_native_hook(vm, "__pritiIntlColCompare", 4, col_compare);
    def_native_hook(vm, "__pritiIntlColPrepare", 2, col_prepare);
    def_native_hook(vm, "__pritiIntlCaseMap", 3, case_map_hook);
    def_native_hook(vm, "__pritiIntlRealmIntl", 1, realm_intl_hook);
    def_native_hook(vm, "__pritiIntlColBind", 1, col_bind);
    def_native_hook(vm, "__pritiIntlRtfFormat", 4, rtf_format);
    def_native_hook(vm, "__pritiIntlRtfParts", 6, rtf_parts);
    def_native_hook(vm, "__pritiIntlListParts", 3, lf_format_parts);
    def_native_hook(vm, "__pritiIntlDurationParts", 3, duration_parts);
    def_native_hook(vm, "__pritiIntlDisplayName", 4, dn_of);
    def_native_hook(vm, "__pritiIntlSegment", 2, seg_run);
    def_native_hook(vm, "__pritiIntlLocaleParse", 2, locale_parse_hook);
    def_native_hook(vm, "__pritiIntlSupported", 1, supported_locales_hook);
    def_native_hook(vm, "__pritiIntlResolve", 1, resolve_locale_hook);
    def_native_hook(vm, "__pritiIntlCanonicalize", 1, canonicalize_hook);
    def_native_hook(vm, "__pritiIntlLikely", 2, likely_hook);
    def_native_hook(vm, "__pritiIntlLocaleInfo", 3, locale_info_hook);
}

#[cfg(test)]
mod tests;
