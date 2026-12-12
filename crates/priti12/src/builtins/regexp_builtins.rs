//! `RegExp`, `RegExp.prototype` and the `Symbol.match`/`matchAll`/`replace`/`search`/
//! `split` protocol (ECMA-262 §22.2.4 – §22.2.9).
//!
//! The algorithms follow the spec step by step, so subclasses, overridden `exec`,
//! exotic `lastIndex` values and getters on flags all behave as in other engines.
//! Where the spec allows it to be unobservable (the built-in `exec` on a real RegExp),
//! match results stay internal and no intermediate arrays are allocated.

use std::rc::Rc;

use super::*;
use crate::regexp::{CompiledRegExp, MatchResult};

/// The result of RegExpExec: no match, a match from the built-in matcher, or whatever
/// object a user-defined `exec` returned.
enum ExecRes {
    Null,
    Native(MatchResult, Rc<CompiledRegExp>),
    Obj(Val),
}

/// The subject string with lazily computed UTF-16 units. ASCII input is sliced directly.
struct Src {
    s: Rc<str>,
    ascii: bool,
    u: Option<Rc<[u16]>>,
}

impl Src {
    fn new(vm: &mut Vm, s: Rc<str>) -> Self {
        // Reuse the ASCII flag of the cached regex input encoding when it is this
        // string: re-scanning a long subject on every `exec` makes global loops O(n²).
        let ascii = match &vm.regex_input {
            Some((k, e)) if Rc::ptr_eq(k, &s) => e.ascii,
            _ => s.is_ascii(),
        };
        let u = if ascii { None } else { Some(units_cached(vm, &s)) };
        Src { s, ascii, u }
    }

    fn len(&self) -> usize {
        match &self.u {
            Some(u) => u.len(),
            None => self.s.len(),
        }
    }

    fn slice(&self, a: usize, b: usize) -> Val {
        match &self.u {
            Some(u) => from_units(&u[a..b]),
            None => Val::String(Rc::from(&self.s[a..b])),
        }
    }

    fn slice_str(&self, a: usize, b: usize) -> Rc<str> {
        match &self.u {
            Some(u) => Rc::from(String::from_utf16_lossy(&u[a..b])),
            None => Rc::from(&self.s[a..b]),
        }
    }

    fn push(&self, out: &mut String, a: usize, b: usize) {
        if a >= b {
            return;
        }
        match &self.u {
            Some(u) => out.extend(char::decode_utf16(u[a..b].iter().copied()).map(|r| r.unwrap_or('\u{FFFD}'))),
            None => out.push_str(&self.s[a..b]),
        }
    }

    /// AdvanceStringIndex.
    fn advance(&self, idx: usize, unicode: bool) -> usize {
        if !unicode || self.ascii {
            return idx + 1;
        }
        let u = self.u.as_ref().expect("units");
        if idx + 1 < u.len() && (0xD800..0xDC00).contains(&u[idx]) && (0xDC00..0xE000).contains(&u[idx + 1]) {
            idx + 2
        } else {
            idx + 1
        }
    }
}

fn to_length(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    if let Val::Number(n) = v
        && *n >= 0.0
        && n.fract() == 0.0
    {
        return Ok(n.min(9007199254740991.0));
    }
    let n = to_integer_or_infinity(vm.to_number_v(v)?);
    Ok(n.clamp(0.0, 9007199254740991.0))
}

fn is_native(vm: &Vm, v: &Val, f: NativeFn) -> bool {
    if let Val::Object(o) = v
        && let ObjectKind::Native { f: g, .. } = &vm.heap.get(*o).kind
    {
        return std::ptr::fn_addr_eq(*g, f);
    }
    false
}

fn native_regexp(vm: &Vm, v: &Val) -> Option<(ObjRef, Rc<CompiledRegExp>)> {
    if let Val::Object(o) = v
        && let ObjectKind::RegExp(re) = &vm.heap.get(*o).kind
    {
        return Some((*o, Rc::clone(re)));
    }
    None
}

// ---------------------------------------------------------------------------
// lastIndex

fn get_last_index(vm: &mut Vm, r: &Val) -> Result<f64, Val> {
    if let Val::Object(ro) = r {
        let obj = vm.heap.get(*ro);
        if obj.shape == vm.realm.regexp_shape
            && let Some(Slot::Data(Val::Number(n))) = obj.slots.first()
            && *n >= 0.0
            && n.fract() == 0.0
        {
            return Ok(n.min(9007199254740991.0));
        }
    }
    let v = vm.get_v(r, "lastIndex")?;
    to_length(vm, &v)
}

fn set_last_index(vm: &mut Vm, r: &Val, n: f64) -> Result<(), Val> {
    if let Val::Object(ro) = r
        && vm.heap.get(*ro).shape == vm.realm.regexp_shape
        && let Some(Slot::Data(slot)) = vm.heap.get_mut(*ro).slots.first_mut()
    {
        // `regexp_shape` means `lastIndex` is still the original writable data slot.
        *slot = Val::Number(n);
        return Ok(());
    }
    vm.set_v(r, Rc::from("lastIndex"), Val::Number(n), true)
}

// ---------------------------------------------------------------------------
// Exec

/// RegExpBuiltinExec (§22.2.7.2) without building the result array.
fn builtin_exec(vm: &mut Vm, ro: ObjRef, re: &Rc<CompiledRegExp>, s: &Rc<str>) -> Result<Option<MatchResult>, Val> {
    let r = Val::Object(ro);
    let mut last_index = get_last_index(vm, &r)?;
    let (global, sticky) = (re.flags.global, re.flags.sticky);
    if !global && !sticky {
        last_index = 0.0;
    }
    let enc = rx_encoded(vm, s, re.is_unicode());
    if last_index > enc.len_utf16 as f64 {
        if global || sticky {
            set_last_index(vm, &r, 0.0)?;
        }
        return Ok(None);
    }
    let m = re
        .exec_encoded_mode(&enc, last_index as usize, sticky)
        .map_err(|_| vm.range_error_v("Maximum regular expression backtracking exceeded"))?;
    match m {
        Some(m) => {
            if global || sticky {
                set_last_index(vm, &r, m.end as f64)?;
            }
            update_legacy_statics(vm, ro, s, &m);
            Ok(Some(m))
        }
        None => {
            if global || sticky {
                set_last_index(vm, &r, 0.0)?;
            }
            Ok(None)
        }
    }
}

/// RegExpExec (§22.2.7.1).
fn regexp_exec_abstract(vm: &mut Vm, r: &Val, s: &Rc<str>) -> Result<ExecRes, Val> {
    let exec = vm.get_v(r, "exec")?;
    if vm.is_callable_v(&exec) {
        if is_native(vm, &exec, regexp_exec)
            && let Some((ro, re)) = native_regexp(vm, r)
        {
            return Ok(match builtin_exec(vm, ro, &re, s)? {
                Some(m) => ExecRes::Native(m, re),
                None => ExecRes::Null,
            });
        }
        let res = vm.call_v(&exec, r.clone(), &[Val::String(Rc::clone(s))])?;
        return match res {
            Val::Null => Ok(ExecRes::Null),
            Val::Object(_) => Ok(ExecRes::Obj(res)),
            _ => Err(vm.type_error_v("RegExp exec method returned something other than an Object or null")),
        };
    }
    let Some((ro, re)) = native_regexp(vm, r) else {
        return Err(vm.type_error_v("RegExp.prototype.exec called on incompatible receiver"));
    };
    Ok(match builtin_exec(vm, ro, &re, s)? {
        Some(m) => ExecRes::Native(m, re),
        None => ExecRes::Null,
    })
}

fn exec_res_to_val(vm: &mut Vm, res: ExecRes, s: &Rc<str>) -> Val {
    match res {
        ExecRes::Null => Val::Null,
        ExecRes::Obj(v) => v,
        ExecRes::Native(m, re) => {
            let src = Src::new(vm, Rc::clone(s));
            build_match_array(vm, &src, &m, &re)
        }
    }
}

/// `(name, value index)` per distinct group name, in order of first appearance. With
/// duplicate names the participating group wins.
fn group_value(m: &MatchResult, named: &[(Rc<str>, usize)], name: &str) -> Option<(usize, usize)> {
    named.iter().filter(|(n, _)| &**n == name).find_map(|(_, i)| m.captures.get(*i).copied().flatten())
}

fn distinct_names(named: &[(Rc<str>, usize)]) -> Vec<Rc<str>> {
    let mut out: Vec<Rc<str>> = Vec::new();
    for (n, _) in named {
        if !out.iter().any(|x| x == n) {
            out.push(Rc::clone(n));
        }
    }
    out
}

fn build_groups(vm: &mut Vm, src: &Src, m: &MatchResult, named: &[(Rc<str>, usize)]) -> Val {
    let g = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
    for name in distinct_names(named) {
        let v = match group_value(m, named, &name) {
            Some((a, b)) => src.slice(a, b),
            None => Val::Undefined,
        };
        vm.define_v(g, name, v);
    }
    Val::Object(g)
}

fn index_pair(vm: &mut Vm, span: Option<(usize, usize)>) -> Val {
    match span {
        Some((a, b)) => vm.new_array_v(vec![Val::Number(a as f64), Val::Number(b as f64)]),
        None => Val::Undefined,
    }
}

/// The array RegExpBuiltinExec returns: matched text and captures, `index`, `input`,
/// `groups`, and `indices` under the `d` flag.
fn build_match_array(vm: &mut Vm, src: &Src, m: &MatchResult, re: &CompiledRegExp) -> Val {
    let mut items = Vec::with_capacity(1 + m.captures.len());
    items.push(src.slice(m.start, m.end));
    for cap in &m.captures {
        items.push(match cap {
            Some((a, b)) => src.slice(*a, *b),
            None => Val::Undefined,
        });
    }
    let arr = vm.new_array_v(items);
    let Val::Object(ao) = arr else { unreachable!() };
    let groups = if re.named_groups.is_empty() { Val::Undefined } else { build_groups(vm, src, m, &re.named_groups) };
    let shape = vm.realm.match_array_shape;
    let obj = vm.heap.get_mut(ao);
    obj.shape = shape;
    obj.slots = vec![Slot::Data(Val::Number(m.start as f64)), Slot::Data(Val::String(Rc::clone(&src.s))), Slot::Data(groups)];
    if re.flags.has_indices {
        let mut pairs = Vec::with_capacity(1 + m.captures.len());
        pairs.push(index_pair(vm, Some((m.start, m.end))));
        for cap in &m.captures {
            pairs.push(index_pair(vm, *cap));
        }
        let indices = vm.new_array_v(pairs);
        let Val::Object(io) = indices else { unreachable!() };
        let igroups = if re.named_groups.is_empty() {
            Val::Undefined
        } else {
            let g = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
            for name in distinct_names(&re.named_groups) {
                let span = group_value(m, &re.named_groups, &name);
                let v = index_pair(vm, span);
                vm.define_v(g, name, v);
            }
            Val::Object(g)
        };
        vm.define_v(io, Rc::from("groups"), igroups);
        vm.define_v(ao, Rc::from("indices"), indices);
    }
    arr
}

// ---------------------------------------------------------------------------
// Constructor

pub(super) fn install_regexp(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.regexp_proto;
    let c = constructor(vm, "RegExp", 2, regexp_ctor, p);
    vm.realm.regexp_ctor = c;
    method(vm, c, "escape", 1, regexp_static_escape);
    install_legacy_statics(vm, c);
    let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
    vm.define_sym_accessor(c, realm.sym_species, Some(sp), None, false);
    method(vm, p, "exec", 1, regexp_exec);
    method(vm, p, "test", 1, regexp_test);
    method(vm, p, "toString", 0, regexp_to_string);
    method(vm, p, "compile", 2, regexp_compile);
    define_getter(vm, p, "source", regexp_get_source);
    define_getter(vm, p, "flags", regexp_get_flags);
    for (name, f) in FLAG_GETTERS {
        define_getter(vm, p, name, *f);
    }
    for (sym, label, len, f) in [
        (realm.sym_match, "[Symbol.match]", 1u32, regexp_sym_match as NativeFn),
        (realm.sym_match_all, "[Symbol.matchAll]", 1, regexp_sym_match_all),
        (realm.sym_replace, "[Symbol.replace]", 2, regexp_sym_replace),
        (realm.sym_search, "[Symbol.search]", 1, regexp_sym_search),
        (realm.sym_split, "[Symbol.split]", 2, regexp_sym_split),
    ] {
        let fn_obj = make_native(vm, label, len, f, false);
        vm.define_sym_hidden_v(p, sym, Val::Object(fn_obj));
    }
    let ip = realm.regexp_string_iterator_proto;
    method(vm, ip, "next", 0, regexp_string_iterator_next);
    let tag = realm.sym_to_string_tag;
    vm.heap.get_mut(ip).insert_sym(
        tag,
        Property { slot: Slot::Data(Val::str("RegExp String Iterator")), enumerable: false, writable: false, configurable: true },
    );
}

fn define_getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: true, configurable: true },
    );
}

/// IsRegExp (§7.2.8).
pub(super) fn is_regexp(vm: &mut Vm, v: &Val) -> Result<bool, Val> {
    if !matches!(v, Val::Object(_)) {
        return Ok(false);
    }
    let sym = vm.realm.sym_match;
    let matcher = vm.get_sym_v(v, sym)?;
    if !matcher.is_undefined() {
        return Ok(matcher.truthy());
    }
    Ok(native_regexp(vm, v).is_some())
}

/// RegExpAlloc + RegExpInitialize: `pattern`/`flags` are coerced here, after the
/// prototype was read from the new target.
fn regexp_alloc_init(vm: &mut Vm, proto: ObjRef, pattern: &Val, flags: &Val) -> Result<ObjRef, Val> {
    let p = if pattern.is_undefined() { Rc::from("") } else { vm.to_string_v(pattern)? };
    let f = if flags.is_undefined() { Rc::from("") } else { vm.to_string_v(flags)? };
    vm.new_regexp_v(&p, &f, Some(proto))
}

/// RegExpCreate (§22.2.3.1) with the intrinsic prototype.
pub(super) fn regexp_create(vm: &mut Vm, pattern: &Val, flags: &str) -> Result<Val, Val> {
    let proto = vm.realm.regexp_proto;
    let o = regexp_alloc_init(vm, proto, pattern, &Val::str(flags))?;
    Ok(Val::Object(o))
}

fn regexp_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let pattern = arg(args, 0);
    let flags = arg(args, 1);
    let pattern_is_regexp = is_regexp(vm, &pattern)?;
    let new_target = match nt {
        Some(n) => n,
        None => {
            let ctor = vm.realm.regexp_ctor;
            if pattern_is_regexp && flags.is_undefined() {
                let pc = vm.get_v(&pattern, "constructor")?;
                if let Val::Object(pco) = pc
                    && pco == ctor
                {
                    return Ok(pattern);
                }
            }
            ctor
        }
    };
    let (p, f) = if let Some((_, re)) = native_regexp(vm, &pattern) {
        let p = Val::String(Rc::from(re.original_source()));
        let f = if flags.is_undefined() { Val::String(Rc::from(re.flags.to_canonical_string())) } else { flags };
        (p, f)
    } else if pattern_is_regexp {
        let p = vm.get_v(&pattern, "source")?;
        let f = if flags.is_undefined() { vm.get_v(&pattern, "flags")? } else { flags };
        (p, f)
    } else {
        (pattern, flags)
    };
    let proto = proto_from(vm, Some(new_target), vm.realm.regexp_proto)?;
    let o = regexp_alloc_init(vm, proto, &p, &f)?;
    Ok(Val::Object(o))
}

/// Annex B `RegExp.prototype.compile(pattern, flags)`: reinitializes `this` in place.
fn regexp_compile(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some((ro, _)) = native_regexp(vm, &this) else {
        return Err(vm.type_error_v("RegExp.prototype.compile called on incompatible receiver"));
    };
    // Legacy RegExp features: only for plain %RegExp% instances of this realm (not
    // subclass instances or other realms' RegExps).
    if vm.heap.get(ro).proto != Some(vm.realm.regexp_proto) {
        return Err(vm.type_error_v("RegExp.prototype.compile is not available on this object"));
    }
    let pattern = arg(args, 0);
    let flags = arg(args, 1);
    let (p, f) = if let Some((_, re)) = native_regexp(vm, &pattern) {
        if !flags.is_undefined() {
            return Err(vm.type_error_v("Cannot supply flags when constructing one RegExp from another"));
        }
        (Rc::from(re.original_source()), Rc::from(re.flags.to_canonical_string()))
    } else {
        let p = if pattern.is_undefined() { Rc::from("") } else { vm.to_string_v(&pattern)? };
        let f = if flags.is_undefined() { Rc::from("") } else { vm.to_string_v(&flags)? };
        (p, f)
    };
    let compiled = vm.compile_regexp_cached(&p, &f)?;
    vm.heap.get_mut(ro).kind = ObjectKind::RegExp(compiled);
    vm.set_v(&this, Rc::from("lastIndex"), Val::Number(0.0), true)?;
    Ok(this)
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\n' | '\r' | '\u{2028}' | '\u{2029}'
    )
}

/// `RegExp.escape(string)` (ES2025 §22.2.5.1).
fn regexp_static_escape(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = match arg(args, 0) {
        Val::String(s) => s,
        Val::Rope(r) => r.flatten(),
        _ => return Err(vm.type_error_v("RegExp.escape requires a string argument")),
    };
    let mut out = String::with_capacity(s.len() + 8);
    for (idx, c) in s.chars().enumerate() {
        if idx == 0 && c.is_ascii_alphanumeric() {
            out.push_str(&format!("\\x{:02x}", c as u32));
            continue;
        }
        match c {
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000B}' => out.push_str("\\v"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\'' | '`' | '"' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if is_js_space(c) => {
                let cp = c as u32;
                if cp <= 0xFF {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else {
                    out.push_str(&format!("\\u{cp:04x}"));
                }
            }
            _ => out.push(c),
        }
    }
    Ok(Val::String(Rc::from(out)))
}

// ---------------------------------------------------------------------------
// exec / test / toString / getters

fn regexp_exec(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some((ro, re)) = native_regexp(vm, &this) else {
        return Err(vm.type_error_v("RegExp.prototype.exec called on incompatible receiver"));
    };
    let s = vm.to_string_v(&arg(args, 0))?;
    match builtin_exec(vm, ro, &re, &s)? {
        None => Ok(Val::Null),
        Some(m) => {
            let src = Src::new(vm, s);
            Ok(build_match_array(vm, &src, &m, &re))
        }
    }
}

fn require_object(vm: &mut Vm, this: &Val, what: &str) -> Result<(), Val> {
    if matches!(this, Val::Object(_)) {
        Ok(())
    } else {
        Err(vm.type_error_v(&format!("RegExp.prototype.{what} called on a non-object")))
    }
}

fn regexp_test(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "test")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Bool(!matches!(regexp_exec_abstract(vm, &this, &s)?, ExecRes::Null)))
}

fn regexp_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "toString")?;
    let src = vm.get_v(&this, "source")?;
    let s = vm.to_string_v(&src)?;
    let fl = vm.get_v(&this, "flags")?;
    let f = vm.to_string_v(&fl)?;
    Ok(Val::String(Rc::from(format!("/{s}/{f}"))))
}

fn regexp_get_source(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = this else {
        return Err(vm.type_error_v("RegExp.prototype.source getter called on non-object"));
    };
    if let ObjectKind::RegExp(re) = &vm.heap.get(o).kind {
        return Ok(Val::String(Rc::clone(&re.source)));
    }
    if o == vm.realm.regexp_proto {
        return Ok(Val::str("(?:)"));
    }
    Err(vm.type_error_v("RegExp.prototype.source getter called on incompatible receiver"))
}

const FLAG_ORDER: [(&str, char); 8] = [
    ("hasIndices", 'd'),
    ("global", 'g'),
    ("ignoreCase", 'i'),
    ("multiline", 'm'),
    ("dotAll", 's'),
    ("unicode", 'u'),
    ("unicodeSets", 'v'),
    ("sticky", 'y'),
];

const FLAG_GETTERS: &[(&str, NativeFn)] = &[
    ("hasIndices", regexp_get_has_indices),
    ("global", regexp_get_global),
    ("ignoreCase", regexp_get_ignore_case),
    ("multiline", regexp_get_multiline),
    ("dotAll", regexp_get_dot_all),
    ("unicode", regexp_get_unicode),
    ("unicodeSets", regexp_get_unicode_sets),
    ("sticky", regexp_get_sticky),
];

/// True when `this` is a plain RegExp (no own properties besides `lastIndex`) whose
/// prototype is the intrinsic one with every flag getter untouched: then reading the
/// flags has no observable effect and can skip the eight getter calls.
fn flags_pristine(vm: &Vm, this: &Val) -> Option<Rc<CompiledRegExp>> {
    let (ro, re) = native_regexp(vm, this)?;
    let obj = vm.heap.get(ro);
    let p = vm.realm.regexp_proto;
    if obj.shape != vm.realm.regexp_shape || obj.proto != Some(p) {
        return None;
    }
    for (name, f) in FLAG_GETTERS {
        match vm.heap.get_prop_slot(p, name) {
            Some((_, _, Slot::Accessor { get: Some(g), .. })) if is_native(vm, &Val::Object(*g), *f) => {}
            _ => return None,
        }
    }
    Some(re)
}

fn regexp_get_flags(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("RegExp.prototype.flags getter called on non-object"));
    }
    if let Some(re) = flags_pristine(vm, &this) {
        return Ok(Val::String(Rc::from(re.flags.to_canonical_string())));
    }
    let mut out = String::with_capacity(8);
    for (prop, ch) in FLAG_ORDER {
        if vm.get_v(&this, prop)?.truthy() {
            out.push(ch);
        }
    }
    Ok(Val::String(Rc::from(out)))
}

/// `ToString(Get(rx, "flags"))`, the first step of most `Symbol.*` methods.
fn flags_of(vm: &mut Vm, rx: &Val) -> Result<Rc<str>, Val> {
    if let Some(re) = flags_pristine(vm, rx) {
        let p = vm.realm.regexp_proto;
        if let Some((_, _, Slot::Accessor { get: Some(g), .. })) = vm.heap.get_prop_slot(p, "flags")
            && is_native(vm, &Val::Object(*g), regexp_get_flags)
        {
            return Ok(Rc::from(re.flags.to_canonical_string()));
        }
    }
    let f = vm.get_v(rx, "flags")?;
    vm.to_string_v(&f)
}

fn regexp_flag_getter(vm: &mut Vm, this: &Val, name: &str, extract: impl FnOnce(&crate::regexp::RegExpFlags) -> bool) -> R {
    let Val::Object(o) = *this else {
        return Err(vm.type_error_v(&format!("RegExp.prototype.{name} getter called on non-object")));
    };
    if let ObjectKind::RegExp(re) = &vm.heap.get(o).kind {
        return Ok(Val::Bool(extract(&re.flags)));
    }
    if o == vm.realm.regexp_proto {
        return Ok(Val::Undefined);
    }
    Err(vm.type_error_v(&format!("RegExp.prototype.{name} getter called on incompatible receiver")))
}

fn regexp_get_global(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "global", |f| f.global)
}
fn regexp_get_ignore_case(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "ignoreCase", |f| f.ignore_case)
}
fn regexp_get_multiline(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "multiline", |f| f.multiline)
}
fn regexp_get_dot_all(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "dotAll", |f| f.dot_all)
}
fn regexp_get_unicode(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "unicode", |f| f.unicode)
}
fn regexp_get_sticky(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "sticky", |f| f.sticky)
}
fn regexp_get_has_indices(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "hasIndices", |f| f.has_indices)
}
fn regexp_get_unicode_sets(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, "unicodeSets", |f| f.unicode_sets)
}

// ---------------------------------------------------------------------------
// Symbol.match / Symbol.search

/// `ToString(Get(result, "0"))` and whether it is empty, without allocating for a
/// built-in match.
fn matched_len(vm: &mut Vm, res: &ExecRes) -> Result<(usize, Option<Rc<str>>), Val> {
    match res {
        ExecRes::Native(m, _) => Ok((m.end - m.start, None)),
        ExecRes::Obj(v) => {
            let x = vm.get_v(v, "0")?;
            let s = vm.to_string_v(&x)?;
            Ok((s.encode_utf16().count(), Some(s)))
        }
        ExecRes::Null => Ok((0, None)),
    }
}

fn this_object(vm: &mut Vm, this: &Val, what: &str) -> Result<(), Val> {
    if matches!(this, Val::Object(_)) {
        Ok(())
    } else {
        Err(vm.type_error_v(&format!("RegExp.prototype[{what}] called on a non-object")))
    }
}

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn regexp_sym_match(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_object(vm, &this, "Symbol.match")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let flags = flags_of(vm, &this)?;
    if !flags.contains('g') {
        let res = regexp_exec_abstract(vm, &this, &s)?;
        return Ok(exec_res_to_val(vm, res, &s));
    }
    let full_unicode = flags.contains('u') || flags.contains('v');
    set_last_index(vm, &this, 0.0)?;
    let src = Src::new(vm, Rc::clone(&s));
    let mut out = Vec::new();
    loop {
        let res = regexp_exec_abstract(vm, &this, &s)?;
        if matches!(res, ExecRes::Null) {
            break;
        }
        let (len, text) = matched_len(vm, &res)?;
        out.push(match (&res, text) {
            (ExecRes::Native(m, _), _) => src.slice(m.start, m.end),
            (_, Some(t)) => Val::String(t),
            _ => Val::Undefined,
        });
        if len == 0 {
            let this_index = get_last_index(vm, &this)?;
            let next = src.advance(this_index as usize, full_unicode);
            set_last_index(vm, &this, next as f64)?;
        }
    }
    Ok(if out.is_empty() { Val::Null } else { vm.new_array_v(out) })
}

fn regexp_sym_search(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_object(vm, &this, "Symbol.search")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let previous = vm.get_v(&this, "lastIndex")?;
    if !val_same_value(&previous, &Val::Number(0.0)) {
        vm.set_v(&this, Rc::from("lastIndex"), Val::Number(0.0), true)?;
    }
    let res = regexp_exec_abstract(vm, &this, &s)?;
    let current = vm.get_v(&this, "lastIndex")?;
    if !val_same_value(&current, &previous) {
        vm.set_v(&this, Rc::from("lastIndex"), previous, true)?;
    }
    match res {
        ExecRes::Null => Ok(Val::Number(-1.0)),
        ExecRes::Native(m, _) => Ok(Val::Number(m.start as f64)),
        ExecRes::Obj(v) => vm.get_v(&v, "index"),
    }
}

// ---------------------------------------------------------------------------
// Symbol.replace

/// Captures of one match for GetSubstitution.
enum Caps<'a> {
    Native(&'a MatchResult, &'a CompiledRegExp),
    Obj { caps: Vec<Val>, groups: Val },
}

impl Caps<'_> {
    fn count(&self) -> usize {
        match self {
            Caps::Native(m, _) => m.captures.len(),
            Caps::Obj { caps, .. } => caps.len(),
        }
    }
}

/// GetSubstitution (§22.1.3.19.1). `position`/`match_len` are UTF-16 units of `src`.
#[allow(clippy::too_many_arguments)]
fn get_substitution(
    vm: &mut Vm,
    out: &mut String,
    template: &str,
    src: &Src,
    matched: &str,
    position: usize,
    match_len: usize,
    caps: &Caps,
) -> Result<(), Val> {
    let bytes = template.as_bytes();
    let m = caps.count();
    let mut i = 0;
    let mut lit = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' || i + 1 >= bytes.len() {
            i += 1;
            continue;
        }
        let flush = |out: &mut String, lit: usize, i: usize| out.push_str(&template[lit..i]);
        match bytes[i + 1] {
            b'$' => {
                flush(out, lit, i);
                out.push('$');
                i += 2;
                lit = i;
            }
            b'&' => {
                flush(out, lit, i);
                out.push_str(matched);
                i += 2;
                lit = i;
            }
            b'`' => {
                flush(out, lit, i);
                src.push(out, 0, position.min(src.len()));
                i += 2;
                lit = i;
            }
            b'\'' => {
                flush(out, lit, i);
                let tail = (position + match_len).min(src.len());
                src.push(out, tail, src.len());
                i += 2;
                lit = i;
            }
            d @ b'0'..=b'9' => {
                let d1 = (d - b'0') as usize;
                let two = (i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit()).then(|| d1 * 10 + (bytes[i + 2] - b'0') as usize);
                let (idx, used) = match two {
                    Some(n) if (1..=m).contains(&n) => (n, 3),
                    _ if (1..=m).contains(&d1) => (d1, 2),
                    _ => {
                        i += 1;
                        continue;
                    }
                };
                flush(out, lit, i);
                match caps {
                    Caps::Native(mr, _) => {
                        if let Some((a, b)) = mr.captures[idx - 1] {
                            src.push(out, a, b);
                        }
                    }
                    Caps::Obj { caps, .. } => {
                        if let Val::String(s) = &caps[idx - 1] {
                            out.push_str(s);
                        }
                    }
                }
                i += used;
                lit = i;
            }
            b'<' => {
                let has_groups = match caps {
                    Caps::Native(_, re) => !re.named_groups.is_empty(),
                    Caps::Obj { groups, .. } => !groups.is_undefined(),
                };
                let close = template[i + 2..].find('>');
                let (true, Some(close)) = (has_groups, close) else {
                    i += 1;
                    continue;
                };
                flush(out, lit, i);
                let name = &template[i + 2..i + 2 + close];
                match caps {
                    Caps::Native(mr, re) => {
                        if let Some((a, b)) = group_value(mr, &re.named_groups, name) {
                            src.push(out, a, b);
                        }
                    }
                    Caps::Obj { groups, .. } => {
                        let v = vm.get_v(groups, name)?;
                        if !v.is_undefined() {
                            let s = vm.to_string_v(&v)?;
                            out.push_str(&s);
                        }
                    }
                }
                i += close + 3;
                lit = i;
            }
            _ => i += 1,
        }
    }
    out.push_str(&template[lit..]);
    Ok(())
}

fn regexp_sym_replace(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_object(vm, &this, "Symbol.replace")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let replace_value = arg(args, 1);
    let functional = vm.is_callable_v(&replace_value);
    let template: Rc<str> = if functional { Rc::from("") } else { vm.to_string_v(&replace_value)? };
    let flags = flags_of(vm, &this)?;
    let global = flags.contains('g');
    let full_unicode = flags.contains('u') || flags.contains('v');
    if global {
        set_last_index(vm, &this, 0.0)?;
    }
    let src = Src::new(vm, Rc::clone(&s));
    let mut results = Vec::new();
    loop {
        let res = regexp_exec_abstract(vm, &this, &s)?;
        if matches!(res, ExecRes::Null) {
            break;
        }
        if !global {
            results.push(res);
            break;
        }
        let (len, _) = matched_len(vm, &res)?;
        results.push(res);
        if len == 0 {
            let this_index = get_last_index(vm, &this)?;
            let next = src.advance(this_index as usize, full_unicode);
            set_last_index(vm, &this, next as f64)?;
        }
    }
    let len_s = src.len();
    let plain = !functional && !template.contains('$');
    let mut out = String::with_capacity(s.len());
    let mut next_pos = 0usize;
    for res in &results {
        match res {
            ExecRes::Native(m, re) => {
                let position = m.start;
                let match_len = m.end - m.start;
                let mut repl = String::new();
                if functional {
                    let mut cb = Vec::with_capacity(m.captures.len() + 4);
                    cb.push(src.slice(m.start, m.end));
                    for c in &m.captures {
                        cb.push(match c {
                            Some((a, b)) => src.slice(*a, *b),
                            None => Val::Undefined,
                        });
                    }
                    cb.push(Val::Number(position as f64));
                    cb.push(Val::String(Rc::clone(&s)));
                    if !re.named_groups.is_empty() {
                        cb.push(build_groups(vm, &src, m, &re.named_groups));
                    }
                    let r = vm.call_v(&replace_value, Val::Undefined, &cb)?;
                    repl.push_str(&vm.to_string_v(&r)?);
                } else if !plain {
                    let matched = src.slice_str(m.start, m.end);
                    get_substitution(vm, &mut repl, &template, &src, &matched, position, match_len, &Caps::Native(m, re))?;
                }
                if position >= next_pos {
                    src.push(&mut out, next_pos, position);
                    out.push_str(if plain { &template } else { &repl });
                    next_pos = position + match_len;
                }
            }
            ExecRes::Obj(r) => {
                let len_v = vm.get_v(r, "length")?;
                let result_len = to_length(vm, &len_v)? as usize;
                let n_caps = result_len.saturating_sub(1);
                let m0 = vm.get_v(r, "0")?;
                let matched = vm.to_string_v(&m0)?;
                let match_len = matched.encode_utf16().count();
                let pos_v = vm.get_v(r, "index")?;
                let pos_n = to_integer_or_infinity(vm.to_number_v(&pos_v)?);
                let position = pos_n.clamp(0.0, len_s as f64) as usize;
                let mut caps = Vec::with_capacity(n_caps);
                for n in 1..=n_caps {
                    let c = vm.get_v(r, &n.to_string())?;
                    caps.push(if c.is_undefined() { Val::Undefined } else { Val::String(vm.to_string_v(&c)?) });
                }
                let mut groups = vm.get_v(r, "groups")?;
                let mut repl = String::new();
                if functional {
                    let mut cb = Vec::with_capacity(n_caps + 4);
                    cb.push(Val::String(Rc::clone(&matched)));
                    cb.extend(caps);
                    cb.push(Val::Number(position as f64));
                    cb.push(Val::String(Rc::clone(&s)));
                    if !groups.is_undefined() {
                        cb.push(groups);
                    }
                    let rv = vm.call_v(&replace_value, Val::Undefined, &cb)?;
                    repl.push_str(&vm.to_string_v(&rv)?);
                } else {
                    if !groups.is_undefined() {
                        groups = Val::Object(vm.to_object_v(&groups)?);
                    }
                    get_substitution(vm, &mut repl, &template, &src, &matched, position, match_len, &Caps::Obj { caps, groups })?;
                }
                if position >= next_pos {
                    src.push(&mut out, next_pos, position);
                    out.push_str(&repl);
                    next_pos = position + match_len;
                }
            }
            ExecRes::Null => {}
        }
    }
    if next_pos < len_s {
        src.push(&mut out, next_pos, len_s);
    }
    Ok(Val::String(Rc::from(out)))
}

// ---------------------------------------------------------------------------
// Symbol.split / Symbol.matchAll

/// SpeciesConstructor(O, %RegExp%) (§7.3.22).
fn species_constructor(vm: &mut Vm, o: &Val) -> Result<Val, Val> {
    let default = Val::Object(vm.realm.regexp_ctor);
    let c = match vm.inherited_data(o, "constructor", 0) { Some(c) => c, None => vm.get_v(o, "constructor")? };
    if c.is_undefined() {
        return Ok(default);
    }
    if !matches!(c, Val::Object(_)) {
        return Err(vm.type_error_v("object.constructor is not an object"));
    }
    let sym = vm.realm.sym_species;
    let sp = vm.get_sym_v(&c, sym)?;
    if sp.is_nullish() {
        return Ok(default);
    }
    if vm.is_constructor_v(&sp) {
        return Ok(sp);
    }
    Err(vm.type_error_v("object.constructor[Symbol.species] is not a constructor"))
}

/// True when `RegExp.prototype.exec` is still the built-in data property.
fn proto_exec_pristine(vm: &Vm) -> bool {
    let p = vm.realm.regexp_proto;
    matches!(vm.heap.get_prop_slot(p, "exec"), Some((_, _, Slot::Data(v))) if is_native(vm, v, regexp_exec))
}

fn regexp_sym_split(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_object(vm, &this, "Symbol.split")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let c = species_constructor(vm, &this)?;
    let flags = flags_of(vm, &this)?;
    let unicode = flags.contains('u') || flags.contains('v');
    let new_flags = if flags.contains('y') { flags.to_string() } else { format!("{flags}y") };
    let splitter = vm.construct_v(&c, &[this.clone(), Val::String(Rc::from(new_flags))])?;
    let lim = match arg(args, 1) {
        Val::Undefined => u32::MAX as usize,
        v => to_uint32(vm.to_number_v(&v)?) as usize,
    };
    if lim == 0 {
        return Ok(vm.new_array_v(Vec::new()));
    }
    let src = Src::new(vm, Rc::clone(&s));
    let size = src.len();
    if size == 0 {
        let z = regexp_exec_abstract(vm, &splitter, &s)?;
        return Ok(if matches!(z, ExecRes::Null) { vm.new_array_v(vec![Val::String(s)]) } else { vm.new_array_v(Vec::new()) });
    }
    let mut out = Vec::new();
    // With the intrinsic constructor and `exec`, the sticky retry at every position is
    // the same as one forward search per piece, which is linear instead of a call per
    // character.
    let fast = matches!(c, Val::Object(co) if co == vm.realm.regexp_ctor) && proto_exec_pristine(vm);
    if fast && let Some((_, re)) = native_regexp(vm, &splitter) {
        let enc = rx_encoded(vm, &s, re.is_unicode());
        let (mut p, mut q) = (0usize, 0usize);
        let splitter_obj = match &splitter { Val::Object(o) => *o, _ => unreachable!() };
        while q < size {
            let m = re
                .exec_encoded_mode(&enc, q, false)
                .map_err(|_| vm.range_error_v("Maximum regular expression backtracking exceeded"))?;
            let Some(m) = m else { break };
            if m.start >= size {
                break;
            }
            update_legacy_statics(vm, splitter_obj, &s, &m);
            let e = m.end.min(size);
            if e == p {
                q = src.advance(m.start.max(q), unicode);
                continue;
            }
            out.push(src.slice(p, m.start));
            if out.len() == lim {
                return Ok(vm.new_array_v(out));
            }
            for cap in &m.captures {
                out.push(match cap {
                    Some((a, b)) => src.slice(*a, *b),
                    None => Val::Undefined,
                });
                if out.len() == lim {
                    return Ok(vm.new_array_v(out));
                }
            }
            p = e;
            q = p;
        }
        out.push(src.slice(p, size));
        return Ok(vm.new_array_v(out));
    }
    let (mut p, mut q) = (0usize, 0usize);
    while q < size {
        set_last_index(vm, &splitter, q as f64)?;
        let z = regexp_exec_abstract(vm, &splitter, &s)?;
        if matches!(z, ExecRes::Null) {
            q = src.advance(q, unicode);
            continue;
        }
        let e = (get_last_index(vm, &splitter)? as usize).min(size);
        if e == p {
            q = src.advance(q, unicode);
            continue;
        }
        out.push(src.slice(p, q));
        if out.len() == lim {
            return Ok(vm.new_array_v(out));
        }
        p = e;
        let caps: Vec<Val> = match &z {
            ExecRes::Native(m, _) => {
                m.captures.iter().map(|c| c.map_or(Val::Undefined, |(a, b)| src.slice(a, b))).collect()
            }
            ExecRes::Obj(zv) => {
                let len_v = vm.get_v(zv, "length")?;
                let n = (to_length(vm, &len_v)? as usize).saturating_sub(1);
                let mut v = Vec::with_capacity(n);
                for i in 1..=n {
                    v.push(vm.get_v(zv, &i.to_string())?);
                }
                v
            }
            ExecRes::Null => Vec::new(),
        };
        for c in caps {
            out.push(c);
            if out.len() == lim {
                return Ok(vm.new_array_v(out));
            }
        }
        q = p;
    }
    out.push(src.slice(p, size));
    Ok(vm.new_array_v(out))
}

fn regexp_sym_match_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    this_object(vm, &this, "Symbol.matchAll")?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let c = species_constructor(vm, &this)?;
    let flags = flags_of(vm, &this)?;
    let matcher = vm.construct_v(&c, &[this.clone(), Val::String(Rc::clone(&flags))])?;
    let li = get_last_index(vm, &this)?;
    vm.set_v(&matcher, Rc::from("lastIndex"), Val::Number(li), true)?;
    let global = flags.contains('g');
    let unicode = flags.contains('u') || flags.contains('v');
    let proto = vm.realm.regexp_string_iterator_proto;
    let it = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::Iterator(IterState::RegExpString { matcher, s, global, unicode, done: false }),
    ));
    Ok(Val::Object(it))
}

/// %RegExpStringIteratorPrototype%.next (§22.2.9.2.1).
fn regexp_string_iterator_next(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = regexp_string_iter_step(vm, &this)?;
    let done = v.is_none();
    Ok(vm.make_iter_result_v(v.unwrap_or(Val::Undefined), done))
}

/// One step of a RegExp string iterator: the next match, or `None` when done.
pub(crate) fn regexp_string_iter_step(vm: &mut Vm, this: &Val) -> Result<Option<Val>, Val> {
    let state = match this {
        Val::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::Iterator(st @ IterState::RegExpString { .. }) => Some((*o, st.clone())),
            _ => None,
        },
        _ => None,
    };
    let Some((io, IterState::RegExpString { matcher, s, global, unicode, done })) = state else {
        return Err(vm.type_error_v("%RegExpStringIterator%.next called on incompatible receiver"));
    };
    let finish = |vm: &mut Vm| {
        if let ObjectKind::Iterator(IterState::RegExpString { done, .. }) = &mut vm.heap.get_mut(io).kind {
            *done = true;
        }
    };
    if done {
        return Ok(None);
    }
    let res = regexp_exec_abstract(vm, &matcher, &s)?;
    if matches!(res, ExecRes::Null) {
        finish(vm);
        return Ok(None);
    }
    if !global {
        finish(vm);
        return Ok(Some(exec_res_to_val(vm, res, &s)));
    }
    let (len, _) = matched_len(vm, &res)?;
    let v = exec_res_to_val(vm, res, &s);
    if len == 0 {
        let this_index = get_last_index(vm, &matcher)?;
        let src = Src::new(vm, Rc::clone(&s));
        let next = src.advance(this_index as usize, unicode);
        set_last_index(vm, &matcher, next as f64)?;
    }
    Ok(Some(v))
}

// ---------------------------------------------------------------------------
// String.prototype entry points that create a RegExp

/// `String.prototype.match` / `search` / `matchAll` with a non-RegExp argument:
/// RegExpCreate(arg, flags) then Invoke(rx, @@sym, [S]).
pub(super) fn string_regexp_invoke(vm: &mut Vm, s: Rc<str>, pattern: &Val, flags: &str, sym: SymId) -> R {
    let rx = regexp_create(vm, pattern, flags)?;
    let f = vm.get_sym_v(&rx, sym)?;
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v("RegExp method is not callable"));
    }
    vm.call_v(&f, rx, &[Val::String(s)])
}

/// For `replaceAll`/`matchAll`: a RegExp argument must have the `g` flag.
pub(super) fn require_global_flag(vm: &mut Vm, v: &Val, method: &str) -> Result<(), Val> {
    if is_regexp(vm, v)? {
        let flags = vm.get_v(v, "flags")?;
        if flags.is_nullish() {
            return Err(vm.type_error_v(&format!("String.prototype.{method} called with a RegExp whose flags are null or undefined")));
        }
        let f = vm.to_string_v(&flags)?;
        if !f.contains('g') {
            return Err(vm.type_error_v(&format!("String.prototype.{method} called with a non-global RegExp argument")));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy static properties (RegExp.lastMatch, RegExp.$1 ...), the "Legacy RegExp
// features" proposal that every browser ships: each successful match by a plain RegExp
// records its input and match; a match by a subclass instance makes them unreadable.

#[derive(Clone, Debug)]
pub(crate) struct LegacyRegExp {
    valid: bool,
    /// `RegExp.input`, which can also be assigned.
    input: Rc<str>,
    /// The string of the last match, and the match and captures in UTF-16 offsets.
    subject: Rc<str>,
    start: usize,
    end: usize,
    captures: Vec<Option<(usize, usize)>>,
}

impl Default for LegacyRegExp {
    fn default() -> Self {
        LegacyRegExp { valid: true, input: Rc::from(""), subject: Rc::from(""), start: 0, end: 0, captures: Vec::new() }
    }
}

/// UpdateLegacyRegExpStaticProperties, or InvalidateLegacyRegExpStaticProperties for a
/// RegExp not made by this realm's %RegExp% directly ([[LegacyFeaturesEnabled]] false).
fn update_legacy_statics(vm: &mut Vm, ro: ObjRef, s: &Rc<str>, m: &MatchResult) {
    let legacy = vm.heap.get(ro).proto == Some(vm.realm.regexp_proto);
    let st = &mut vm.legacy_regexp;
    if !legacy {
        st.valid = false;
        return;
    }
    st.valid = true;
    st.input = Rc::clone(s);
    st.subject = Rc::clone(s);
    st.start = m.start;
    st.end = m.end;
    st.captures.clear();
    st.captures.extend_from_slice(&m.captures);
}

#[derive(Clone, Copy)]
enum LegacyKind {
    Input,
    LastMatch,
    LastParen,
    LeftContext,
    RightContext,
    Paren(usize),
}

/// GetLegacyRegExpStaticProperty(%RegExp%, this, slot).
fn legacy_get(vm: &mut Vm, this: &Val, kind: LegacyKind) -> R {
    let is_ctor = matches!(this, Val::Object(o) if *o == vm.realm.regexp_ctor);
    if !is_ctor {
        return Err(vm.type_error_v("RegExp legacy static accessor called on an object that is not %RegExp%"));
    }
    if !vm.legacy_regexp.valid {
        return Err(vm.type_error_v("RegExp legacy static properties are unavailable after a match by a RegExp subclass"));
    }
    let st = vm.legacy_regexp.clone();
    if let LegacyKind::Input = kind {
        return Ok(Val::String(st.input));
    }
    let src = Src::new(vm, Rc::clone(&st.subject));
    let len = src.len();
    let range = match kind {
        LegacyKind::Input => unreachable!(),
        LegacyKind::LastMatch => Some((st.start, st.end)),
        LegacyKind::LastParen => st.captures.last().copied().flatten(),
        LegacyKind::LeftContext => Some((0, st.start)),
        LegacyKind::RightContext => Some((st.end, len)),
        LegacyKind::Paren(n) => st.captures.get(n - 1).copied().flatten(),
    };
    Ok(match range {
        Some((a, b)) if a <= b && b <= len => src.slice(a, b),
        _ => Val::String(Rc::from("")),
    })
}

/// SetLegacyRegExpStaticProperty(%RegExp%, this, [[RegExpInput]], v).
fn legacy_set_input(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let is_ctor = matches!(this, Val::Object(o) if o == vm.realm.regexp_ctor);
    if !is_ctor {
        return Err(vm.type_error_v("RegExp.input setter called on an object that is not %RegExp%"));
    }
    let s = vm.to_string_v(&arg(args, 0))?;
    vm.legacy_regexp.input = s;
    Ok(Val::Undefined)
}

macro_rules! legacy_getters {
    ($($f:ident => $k:expr),* $(,)?) => {
        $(fn $f(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R { legacy_get(vm, &this, $k) })*
    };
}

legacy_getters! {
    legacy_input => LegacyKind::Input,
    legacy_last_match => LegacyKind::LastMatch,
    legacy_last_paren => LegacyKind::LastParen,
    legacy_left_context => LegacyKind::LeftContext,
    legacy_right_context => LegacyKind::RightContext,
    legacy_paren1 => LegacyKind::Paren(1),
    legacy_paren2 => LegacyKind::Paren(2),
    legacy_paren3 => LegacyKind::Paren(3),
    legacy_paren4 => LegacyKind::Paren(4),
    legacy_paren5 => LegacyKind::Paren(5),
    legacy_paren6 => LegacyKind::Paren(6),
    legacy_paren7 => LegacyKind::Paren(7),
    legacy_paren8 => LegacyKind::Paren(8),
    legacy_paren9 => LegacyKind::Paren(9),
}

fn install_legacy_statics(vm: &mut Vm, c: ObjRef) {
    let put = |vm: &mut Vm, names: &[&str], get: NativeFn, set: Option<NativeFn>| {
        for name in names {
            let g = make_native(vm, &format!("get {name}"), 0, get, false);
            let s = set.map(|f| make_native(vm, &format!("set {name}"), 1, f, false));
            vm.heap.insert_prop(
                c,
                Rc::from(*name),
                Property { slot: Slot::Accessor { get: Some(g), set: s }, enumerable: false, writable: true, configurable: true },
            );
        }
    };
    put(vm, &["input", "$_"], legacy_input, Some(legacy_set_input));
    put(vm, &["lastMatch", "$&"], legacy_last_match, None);
    put(vm, &["lastParen", "$+"], legacy_last_paren, None);
    put(vm, &["leftContext", "$`"], legacy_left_context, None);
    put(vm, &["rightContext", "$'"], legacy_right_context, None);
    let parens: [(&str, NativeFn); 9] = [
        ("$1", legacy_paren1), ("$2", legacy_paren2), ("$3", legacy_paren3), ("$4", legacy_paren4), ("$5", legacy_paren5),
        ("$6", legacy_paren6), ("$7", legacy_paren7), ("$8", legacy_paren8), ("$9", legacy_paren9),
    ];
    for (name, f) in parens {
        put(vm, &[name], f, None);
    }
}
