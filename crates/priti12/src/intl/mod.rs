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

pub mod cldr;
pub mod cldr_extra;
pub mod datetime;
pub mod number;
pub mod text;

use std::rc::Rc;

use crate::heap::{ObjRef, Object, ObjectKind, Property, Slot};
use crate::value::Val;
use crate::vm::Vm;

use cldr::{ParsedLocale, resolve_locale, supported_locales_of};
use datetime::{DateTimeOptions, DateTimeStyle, MonthStyle, NumericWidth, TextWidth, format_datetime, format_datetime_parts};
use number::{
    CurrencyDisplay, FormatPart, Notation, NumberFormatOptions, NumberStyle, SignDisplay,
    UseGrouping, format_number, format_number_parts,
};
use text::{
    CaseFirst, CollatorOptions, ListType, Sensitivity, collate_compare, display_name,
    format_list_parts, format_relative_time, segment_text, select_plural,
};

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
        cfg.min_frac_digits = v.min(20);
        true
    } else {
        false
    };
    let has_max_f = if let Some(v) = opt_u32(vm, opts, "maximumFractionDigits")? {
        cfg.max_frac_digits = v.min(20);
        true
    } else {
        false
    };
    cfg.min_sig_digits = opt_u32(vm, opts, "minimumSignificantDigits")?;
    cfg.max_sig_digits = opt_u32(vm, opts, "maximumSignificantDigits")?;
    cfg.apply_style_defaults(has_min_f, has_max_f);
    Ok(cfg)
}

fn parse_dt_style(s: &str) -> Option<DateTimeStyle> {
    match s {
        "full" => Some(DateTimeStyle::Full),
        "long" => Some(DateTimeStyle::Long),
        "medium" => Some(DateTimeStyle::Medium),
        "short" => Some(DateTimeStyle::Short),
        _ => None,
    }
}

fn parse_text_width(s: &str) -> Option<TextWidth> {
    match s {
        "long" => Some(TextWidth::Long),
        "short" => Some(TextWidth::Short),
        "narrow" => Some(TextWidth::Narrow),
        _ => None,
    }
}

fn parse_num_width(s: &str) -> Option<NumericWidth> {
    match s {
        "numeric" => Some(NumericWidth::Numeric),
        "2-digit" => Some(NumericWidth::TwoDigit),
        _ => None,
    }
}

fn parse_datetime_options(vm: &mut Vm, tag: &str, opts: &Val) -> Result<DateTimeOptions, Val> {
    let mut cfg = DateTimeOptions::default_for_locale(tag);
    if let Some(nu) = opt_str(vm, opts, "numberingSystem")? {
        cfg.numbering_system = nu;
    }
    if let Some(tz) = opt_str(vm, opts, "timeZone")? {
        cfg.set_time_zone(&tz);
    }
    if let Some(h12) = opt_bool(vm, opts, "hour12")? {
        cfg.hour12 = h12;
    } else if let Some(hc) = opt_str(vm, opts, "hourCycle")? {
        cfg.hour12 = matches!(hc.as_str(), "h11" | "h12");
    }
    if let Some(ds) = opt_str(vm, opts, "dateStyle")? {
        cfg.date_style = Some(parse_dt_style(&ds).ok_or_else(|| vm.range_error_v("Invalid dateStyle"))?);
    }
    if let Some(ts) = opt_str(vm, opts, "timeStyle")? {
        cfg.time_style = Some(parse_dt_style(&ts).ok_or_else(|| vm.range_error_v("Invalid timeStyle"))?);
    }
    if let Some(w) = opt_str(vm, opts, "weekday")? {
        cfg.weekday = parse_text_width(&w);
    }
    if let Some(e) = opt_str(vm, opts, "era")? {
        cfg.era = parse_text_width(&e);
    }
    if let Some(y) = opt_str(vm, opts, "year")? {
        cfg.year = parse_num_width(&y);
    }
    if let Some(m) = opt_str(vm, opts, "month")? {
        cfg.month = match m.as_str() {
            "numeric" => Some(MonthStyle::Numeric),
            "2-digit" => Some(MonthStyle::TwoDigit),
            "long" => Some(MonthStyle::Long),
            "short" => Some(MonthStyle::Short),
            "narrow" => Some(MonthStyle::Narrow),
            _ => None,
        };
    }
    if let Some(d) = opt_str(vm, opts, "day")? {
        cfg.day = parse_num_width(&d);
    }
    if let Some(h) = opt_str(vm, opts, "hour")? {
        cfg.hour = parse_num_width(&h);
    }
    if let Some(min) = opt_str(vm, opts, "minute")? {
        cfg.minute = parse_num_width(&min);
    }
    if let Some(sec) = opt_str(vm, opts, "second")? {
        cfg.second = parse_num_width(&sec);
    }
    if let Some(tzn) = opt_str(vm, opts, "timeZoneName")? {
        cfg.time_zone_name = Some(tzn);
    }
    cfg.finalize_defaults();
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

fn nf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let num = vm.to_number_v(&arg(args, 2))?;
    let cfg = parse_number_options(vm, &tag, &opts)?;
    Ok(Val::str(&format_number(&cfg, num)))
}

fn nf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let num = vm.to_number_v(&arg(args, 2))?;
    let cfg = parse_number_options(vm, &tag, &opts)?;
    Ok(parts_to_js(vm, format_number_parts(&cfg, num)))
}

fn dtf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let ms = vm.to_number_v(&arg(args, 2))?;
    let cfg = parse_datetime_options(vm, &tag, &opts)?;
    match format_datetime(&cfg, ms) {
        Ok(s) => Ok(Val::str(&s)),
        Err(e) => Err(vm.range_error_v(e)),
    }
}

fn dtf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let ms = vm.to_number_v(&arg(args, 2))?;
    let cfg = parse_datetime_options(vm, &tag, &opts)?;
    match format_datetime_parts(&cfg, ms) {
        Ok(p) => Ok(parts_to_js(vm, p)),
        Err(e) => Err(vm.range_error_v(e)),
    }
}

fn pr_select(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let loc = resolve_locale(&tag);
    let ordinal = opt_str(vm, &arg(args, 1), "type")?.as_deref() == Some("ordinal");
    let n = vm.to_number_v(&arg(args, 2))?;
    Ok(Val::str(select_plural(loc.language, ordinal, n).as_str()))
}

fn col_compare(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let opts_v = arg(args, 1);
    let a = vm.to_string_v(&arg(args, 2))?.to_string();
    let b = vm.to_string_v(&arg(args, 3))?.to_string();
    let mut cfg = CollatorOptions::default();
    if let Some(s) = opt_str(vm, &opts_v, "sensitivity")? {
        cfg.sensitivity = match s.as_str() {
            "base" => Sensitivity::Base,
            "accent" => Sensitivity::Accent,
            "case" => Sensitivity::Case,
            _ => Sensitivity::Variant,
        };
    }
    if let Some(ip) = opt_bool(vm, &opts_v, "ignorePunctuation")? {
        cfg.ignore_punctuation = ip;
    }
    if let Some(num) = opt_bool(vm, &opts_v, "numeric")? {
        cfg.numeric = num;
    }
    if let Some(cf) = opt_str(vm, &opts_v, "caseFirst")? {
        cfg.case_first = match cf.as_str() {
            "upper" => CaseFirst::Upper,
            "lower" => CaseFirst::Lower,
            _ => CaseFirst::False,
        };
    }
    Ok(Val::Number(collate_compare(&cfg, &a, &b) as f64))
}

fn rtf_format(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let loc = resolve_locale(&tag);
    let opts_v = arg(args, 1);
    let numeric_auto = opt_str(vm, &opts_v, "numeric")?.as_deref() == Some("auto");
    let val = vm.to_number_v(&arg(args, 2))?;
    if !val.is_finite() {
        return Err(vm.range_error_v("RelativeTimeFormat value must be finite"));
    }
    let unit = vm.to_string_v(&arg(args, 3))?.to_string();
    Ok(Val::str(&format_relative_time(loc, val, &unit, numeric_auto)))
}

fn lf_format_parts(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let loc = resolve_locale(&tag);
    let opts_v = arg(args, 1);
    let kind = match opt_str(vm, &opts_v, "type")?.as_deref() {
        Some("disjunction") => ListType::Disjunction,
        Some("unit") => ListType::Unit,
        _ => ListType::Conjunction,
    };
    let list = locale_list(vm, &arg(args, 2))?;
    Ok(parts_to_js(vm, format_list_parts(loc, kind, &list)))
}

fn dn_of(vm: &mut Vm, _this: Val, args: &[Val], _: Option<ObjRef>) -> R {
    let tag = first_locale_tag(vm, &arg(args, 0))?;
    let kind = vm.to_string_v(&arg(args, 1))?.to_string();
    let code = vm.to_string_v(&arg(args, 2))?.to_string();
    let fallback_none = opt_str(vm, &arg(args, 3), "fallback")?.as_deref() == Some("none");
    match display_name(&tag, &kind, &code) {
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
        vm.heap.insert_prop(o, Rc::from("input"), Property::data(Val::str(&input)));
        if let Some(wl) = s.is_word_like {
            vm.heap.insert_prop(o, Rc::from("isWordLike"), Property::data(Val::Bool(wl)));
        }
        arr.push(Val::Object(o));
    }
    let a = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(arr)));
    Ok(Val::Object(a))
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

/// Installs native CLDR-backed `Intl` primitives onto `vm` (called during `builtins::install`).
pub fn install_intl_hooks(vm: &mut Vm) {
    def_native_hook(vm, "__pritiIntlNfFormat", 3, nf_format);
    def_native_hook(vm, "__pritiIntlNfParts", 3, nf_format_parts);
    def_native_hook(vm, "__pritiIntlDtfFormat", 3, dtf_format);
    def_native_hook(vm, "__pritiIntlDtfParts", 3, dtf_format_parts);
    def_native_hook(vm, "__pritiIntlPluralSelect", 3, pr_select);
    def_native_hook(vm, "__pritiIntlColCompare", 4, col_compare);
    def_native_hook(vm, "__pritiIntlRtfFormat", 4, rtf_format);
    def_native_hook(vm, "__pritiIntlListParts", 3, lf_format_parts);
    def_native_hook(vm, "__pritiIntlDisplayName", 4, dn_of);
    def_native_hook(vm, "__pritiIntlSegment", 2, seg_run);
    def_native_hook(vm, "__pritiIntlLocaleParse", 2, locale_parse_hook);
    def_native_hook(vm, "__pritiIntlSupported", 1, supported_locales_hook);
    def_native_hook(vm, "__pritiIntlResolve", 1, resolve_locale_hook);
}

#[cfg(test)]
mod tests;
