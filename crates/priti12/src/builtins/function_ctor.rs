//! The function constructors and the rest of `Function.prototype`.
//!
//! * CreateDynamicFunction (§20.2.1.1.1) behind `Function`, %GeneratorFunction%,
//!   %AsyncGeneratorFunction% and %AsyncFunction%: the parameters and the body are
//!   checked as separate productions, so neither can close the other's parenthesis or
//!   brace, and the result is exactly one function of the requested kind.
//! * %GeneratorFunction%, %AsyncGeneratorFunction%, %AsyncFunction% (§27.3, §27.4, §27.7):
//!   constructors whose [[Prototype]] is %Function%, linked with their prototype objects.
//! * `Function.prototype.length` / `name`, the `caller` / `arguments` accessors
//!   (%ThrowTypeError%, §10.2.4 AddRestrictedFunctionProperties) and
//!   `Function.prototype[@@hasInstance]` (§20.2.3.6).

use std::rc::Rc;

use super::{arg, make_native, proto_from};
use crate::ast::{Expr, Stmt};
use crate::heap::*;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

/// The four kinds of CreateDynamicFunction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DynKind {
    Normal,
    Generator,
    Async,
    AsyncGenerator,
}

impl DynKind {
    fn prefix(self) -> &'static str {
        match self {
            DynKind::Normal => "function",
            DynKind::Generator => "function*",
            DynKind::Async => "async function",
            DynKind::AsyncGenerator => "async function*",
        }
    }

    fn flags(self) -> (bool, bool) {
        match self {
            DynKind::Normal => (false, false),
            DynKind::Generator => (true, false),
            DynKind::Async => (false, true),
            DynKind::AsyncGenerator => (true, true),
        }
    }

    fn fallback_proto(self, vm: &Vm) -> ObjRef {
        match self {
            DynKind::Normal => vm.realm.function_proto,
            DynKind::Generator => vm.realm.generator_function_proto,
            DynKind::Async => vm.realm.async_function_proto,
            DynKind::AsyncGenerator => vm.realm.async_generator_function_proto,
        }
    }
}

/// Whether `src` parses as a script holding exactly one parenthesised function
/// expression of the requested kind, and nothing else.
fn is_single_function(src: &str, kind: DynKind) -> Result<bool, String> {
    let program = crate::parser::parse_script(src).map_err(|e| e.to_string())?;
    let body = &program.body;
    if body.len() != 1 {
        return Ok(false);
    }
    let Stmt::Expr(e, ..) = &body[0] else { return Ok(false) };
    let mut e: &Expr = e;
    while let Expr::Paren(inner, _) = e {
        e = inner;
    }
    let Expr::Function(f) = e else { return Ok(false) };
    let (g, a) = kind.flags();
    Ok(f.is_generator == g && f.is_async == a && !f.is_arrow)
}

/// CreateDynamicFunction (§20.2.1.1.1).
pub(crate) fn create_dynamic_function(vm: &mut Vm, nt: Option<ObjRef>, kind: DynKind, args: &[Val]) -> R {
    // Steps 5-12: ToString every parameter, in order, then the body.
    let mut params = String::new();
    let mut body = String::new();
    if let Some((last, rest)) = args.split_last() {
        for (i, a) in rest.iter().enumerate() {
            if i > 0 {
                params.push(',');
            }
            params.push_str(&vm.to_string_v(a)?);
        }
        body.push_str(&vm.to_string_v(last)?);
    }
    let prefix = kind.prefix();
    // Steps 13-17: the source text, parsed as a whole only after both halves pass.
    let source = format!("{prefix} anonymous({params}\n) {{\n{body}\n}}");
    // The parameters alone: a function with an empty body must result.
    let param_src = format!("({prefix} anonymous({params}\n) {{}})");
    match is_single_function(&param_src, kind) {
        Ok(true) => {}
        Ok(false) => return Err(vm.syntax_error_v("Invalid function parameters")),
        Err(e) => return Err(vm.syntax_error_v(&e)),
    }
    // The body alone, with no parameters: a single function must result.
    let body_src = format!("({prefix} anonymous(\n) {{\n{body}\n}})");
    match is_single_function(&body_src, kind) {
        Ok(true) => {}
        Ok(false) => return Err(vm.syntax_error_v("Invalid function body")),
        Err(e) => return Err(vm.syntax_error_v(&e)),
    }
    let full = format!("({source})");
    match is_single_function(&full, kind) {
        Ok(true) => {}
        Ok(false) => return Err(vm.syntax_error_v("Invalid function source")),
        Err(e) => return Err(vm.syntax_error_v(&e)),
    }
    let val = vm.eval_script_v(&full)?;
    let Val::Object(f) = val else { return Ok(val) };
    // Steps 29-31: the prototype from newTarget, falling back to the kind's intrinsic.
    let fallback = kind.fallback_proto(vm);
    let proto = match nt {
        Some(n) => proto_from(vm, Some(n), fallback)?,
        None => fallback,
    };
    vm.heap.set_proto(f, Some(proto));
    Ok(Val::Object(f))
}

pub(crate) fn function_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    create_dynamic_function(vm, nt, DynKind::Normal, args)
}

fn generator_function_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    create_dynamic_function(vm, nt, DynKind::Generator, args)
}

fn async_function_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    create_dynamic_function(vm, nt, DynKind::Async, args)
}

fn async_generator_function_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    create_dynamic_function(vm, nt, DynKind::AsyncGenerator, args)
}

/// `Function.prototype[@@hasInstance](V)`: OrdinaryHasInstance(this, V).
// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn function_has_instance(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(vm.ordinary_has_instance_v(&this, &arg(args, 0))?))
}

pub(crate) fn is_has_instance_native(f: NativeFn) -> bool {
    std::ptr::fn_addr_eq(f, function_has_instance as NativeFn)
}

/// Installs the constructors, `Function.prototype`'s own `length` / `name`, its
/// restricted `caller` / `arguments` accessors and `@@hasInstance`. Runs after
/// %ThrowTypeError% exists.
pub(crate) fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let fp = realm.function_proto;
    let function_ctor_obj = match vm.heap.get_prop(fp, "constructor") {
        Some(Property { slot: Slot::Data(Val::Object(c)), .. }) => Some(c),
        _ => None,
    };

    // Function.prototype is itself a function with length 0 and name "" (§20.2.3),
    // in that property order.
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    if vm.heap.get_prop(fp, "length").is_none() {
        vm.heap.insert_prop(fp, Rc::from("length"), ro(Val::Number(0.0)));
    }
    if vm.heap.get_prop(fp, "name").is_none() {
        vm.heap.insert_prop(fp, Rc::from("name"), ro(Val::str("")));
    }

    // AddRestrictedFunctionProperties(%Function.prototype%, realm).
    let thrower = realm_throw_type_error(vm);
    for name in ["caller", "arguments"] {
        vm.heap.insert_prop(
            fp,
            Rc::from(name),
            Property { slot: Slot::Accessor { get: Some(thrower), set: Some(thrower) }, enumerable: false, writable: false, configurable: true },
        );
    }

    // Function.prototype[@@hasInstance]: { writable: false, enumerable: false, configurable: false }.
    let hi = make_native(vm, "[Symbol.hasInstance]", 1, function_has_instance, false);
    let sym = realm.sym_has_instance;
    vm.heap.get_mut(fp).insert_sym(sym, Property { slot: Slot::Data(Val::Object(hi)), enumerable: false, writable: false, configurable: false });

    // The three hidden constructors; none of them is a global.
    let ctors: [(&str, NativeFn, ObjRef); 3] = [
        ("GeneratorFunction", generator_function_ctor, realm.generator_function_proto),
        ("AsyncGeneratorFunction", async_generator_function_ctor, realm.async_generator_function_proto),
        ("AsyncFunction", async_function_ctor, realm.async_function_proto),
    ];
    for (name, f, proto) in ctors {
        let c = make_native(vm, name, 1, f, true);
        if let Some(fc) = function_ctor_obj {
            vm.heap.set_proto(c, Some(fc));
        }
        vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
        vm.heap.insert_prop(
            proto,
            Rc::from("constructor"),
            Property { slot: Slot::Data(Val::Object(c)), enumerable: false, writable: false, configurable: true },
        );
    }
    let tag = realm.sym_to_string_tag;
    if !vm.has_sym(realm.async_function_proto, tag) {
        vm.heap.get_mut(realm.async_function_proto).insert_sym(
            tag,
            Property { slot: Slot::Data(Val::str("AsyncFunction")), enumerable: false, writable: false, configurable: true },
        );
    }
}

fn realm_throw_type_error(vm: &mut Vm) -> ObjRef {
    vm.realm.throw_type_error
}
