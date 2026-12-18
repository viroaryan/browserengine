//! Language edge cases fixed in round 26: `super[expr]` references (order of the
//! `this` check, the base and ToPropertyKey; `delete super.x`; `super[k]++`), label sets,
//! async arrow early errors, `{...rest,}` patterns, iteration of primitives and of holes,
//! `(a?.b)()`, NamedEvaluation through parentheses and global declaration checks.
//!
//! Every expected value is what Node 22 prints for the same script, except where a test
//! says otherwise.

use priti12::Vm;

fn eval(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => format!("ERR {e}"),
    }
}

#[test]
fn super_elem_before_this() {
    assert_eq!(
        eval(
            "class B { constructor(){ throw new Error('base'); } } class D extends B { constructor(){ return super[super()]; } } try { new D(); 'no' } catch (e) { e.constructor.name }"
        ),
        "ReferenceError"
    );
}

#[test]
fn super_elem_base_before_key() {
    // test262 (prop-expr-getsuperbase-before-topropertykey-putvalue) expects the base read
    // before ToPropertyKey; V8 (Node 22) still reads it after and prints "bad".
    assert_eq!(
        eval(
            "var r; var p1={set p(v){r='ok'}}; var p2={set p(v){r='bad'}}; var o={__proto__:p1, m(){ super[k]=10; }}; var k={toString(){ Object.setPrototypeOf(o,p2); return 'p'; }}; o.m(); r"
        ),
        "ok"
    );
}

#[test]
fn super_assign_key_after_rhs() {
    assert_eq!(
        eval(
            "var log=[]; var o={__proto__:{}, m(){ super[{toString(){log.push('key');return 'x'}}] = (log.push('rhs'), 1); }}; o.m(); log.join()"
        ),
        "rhs,key"
    );
}

#[test]
fn super_update() {
    assert_eq!(
        eval(
            "var o={__proto__:{n:1}, m(){ var a=super['n']++; var b=++super['n']; return [a,b,this.n].join(); }}; o.m()"
        ),
        "1,2,2"
    );
}

#[test]
fn super_compound() {
    assert_eq!(
        eval(
            "var log=[]; var o={__proto__:{n:2}, m(){ super[(log.push('k'),'n')] *= (log.push('v'),5); return this.n; }}; o.m()+':'+log.join()"
        ),
        "10:k,v"
    );
}

#[test]
fn super_symbol_key() {
    assert_eq!(
        eval("var s=Symbol('s'); var o={__proto__:{[s]:'sym'}, m(){ return super[s]; }}; o.m()"),
        "sym"
    );
}

#[test]
fn delete_super() {
    assert_eq!(
        eval(
            "var o={m(){ try { delete super.x; } catch(e) { return e.constructor.name; } }}; o.m()"
        ),
        "ReferenceError"
    );
}

#[test]
fn delete_super_key_not_converted() {
    assert_eq!(
        eval(
            "var conv=false; var o={m(){ try { delete super[{toString(){conv=true;return 'x'}}]; } catch(e) { return e.constructor.name+':'+conv; } }}; o.m()"
        ),
        "ReferenceError:false"
    );
}

#[test]
fn label_set_continue() {
    assert_eq!(
        eval("var c=0, i; a: b: for (i=0;i<3;i++) { c++; continue a; } c+':'+i"),
        "3:3"
    );
}

#[test]
fn async_arrow_dup_lex() {
    assert_eq!(
        eval(
            "try { Function(\"async (bar) => { let bar; }\"); 'ok' } catch (e) { e.constructor.name }"
        ),
        "SyntaxError"
    );
}

#[test]
fn async_arrow_await_default() {
    assert_eq!(
        eval(
            "try { Function(\"async (x = await) => {}\"); 'ok' } catch (e) { e.constructor.name }"
        ),
        "SyntaxError"
    );
}

#[test]
fn object_rest_trailing_comma() {
    assert_eq!(
        eval(
            "var r=[]; try { Function(\"var rest; ({...rest,} = {})\"); r.push('ok') } catch (e) { r.push(e.constructor.name) } r.push(Object.keys({...{a:1},}).join()); r.join()"
        ),
        "SyntaxError,a"
    );
}

#[test]
fn boolean_iterator() {
    assert_eq!(
        eval(
            "Boolean.prototype[Symbol.iterator] = function* () { yield this.valueOf(); }; var r=[...true]; delete Boolean.prototype[Symbol.iterator]; r.join()"
        ),
        "true"
    );
}

#[test]
fn yield_star_in() {
    assert_eq!(
        eval(
            "Boolean.prototype[Symbol.iterator] = function* () { yield this.valueOf(); }; var o=Object.create({hit:true}); function* g(){ yield * 'hit' in o; } var v=g().next().value; delete Boolean.prototype[Symbol.iterator]; String(v)"
        ),
        "true"
    );
}

#[test]
fn array_getter_for_of() {
    assert_eq!(
        eval(
            "var a=[]; Object.defineProperty(a,'0',{get(){throw new Error('g')}}); try { for (var x of a) {} 'no' } catch (e) { e.message }"
        ),
        "g"
    );
}

#[test]
fn array_hole_inherited() {
    assert_eq!(
        eval(
            "Array.prototype[1]='p'; var r=[]; for (var x of [0,,2]) r.push(x); delete Array.prototype[1]; r.join()"
        ),
        "0,p,2"
    );
}

#[test]
fn optional_call_this() {
    assert_eq!(
        eval(
            "var a={b(){ return this._b; }, _b:{c:42}}; [(a?.b)().c, (a?.b)?.().c, (a.b)?.().c].join()"
        ),
        "42,42,42"
    );
}

#[test]
fn optional_call_short() {
    assert_eq!(
        eval("var a=null; try { (a?.b)(); 'no' } catch (e) { e.constructor.name }"),
        "TypeError"
    );
}

#[test]
fn paren_assign_name() {
    assert_eq!(
        eval("var f, g; (f) = function(){}; g = function(){}; JSON.stringify([f.name, g.name])"),
        "[\"\",\"g\"]"
    );
}

#[test]
fn for_in_let_head() {
    assert_eq!(
        eval(
            "var r=[]; try { Function(\"for (let x in (x, {})) ;\")(); } catch (e) { r.push(e.constructor.name) } r.join()"
        ),
        "ReferenceError"
    );
}

#[test]
fn for_per_iteration_env() {
    assert_eq!(
        eval("var fs=[]; for (let i=0, f=()=>i; i<2; i++) fs.push(f); fs.map(f=>f()).join()"),
        "0,0"
    );
}

/// Runs each script in turn on one VM, as separate Scripts sharing a global environment,
/// and reports each one's outcome (`ok` or the error's constructor name).
fn scripts(list: &[&str]) -> String {
    let mut vm = Vm::new();
    let mut out = Vec::new();
    for src in list {
        out.push(match vm.eval(src) {
            Ok(_) => "ok".to_string(),
            Err(e) => e.split(':').next().unwrap_or("").trim().to_string(),
        });
    }
    out.join(",")
}

#[test]
fn a_script_whose_declarations_collide_creates_no_bindings() {
    // GlobalDeclarationInstantiation checks every name before it binds any, so `x` of the
    // failing script never exists.
    let r = scripts(&["let a;", "var x; let a;", "typeof x"]);
    assert_eq!(r, "ok,SyntaxError,ok");
    let mut vm = Vm::new();
    vm.eval("let a;").unwrap();
    assert!(vm.eval("var x; let a;").is_err());
    let v = vm.eval("typeof x").unwrap();
    assert_eq!(vm.display(&v), "undefined");
}

#[test]
fn a_var_may_not_shadow_a_global_lexical_across_scripts() {
    assert_eq!(scripts(&["let v = 1;", "var v;"]), "ok,SyntaxError");
}

#[test]
fn a_lexical_may_not_shadow_a_non_configurable_global() {
    assert_eq!(scripts(&["let undefined;"]), "SyntaxError");
    assert_eq!(scripts(&["var g;", "let g;"]), "ok,SyntaxError");
}

#[test]
fn a_lexical_may_shadow_a_var_made_by_sloppy_direct_eval() {
    let mut vm = Vm::new();
    vm.eval("eval('var e1 = 0;');").unwrap();
    vm.eval("let e1 = 5;").unwrap();
    let v = vm.eval("e1").unwrap();
    assert_eq!(vm.display(&v), "5");
}

#[test]
fn declarations_on_a_non_extensible_global_are_type_errors() {
    let r = scripts(&[
        "globalThis.ran = 0; Object.preventExtensions(globalThis);",
        "ran = 1; var nope;",
        "function nf() {}",
        "ran",
    ]);
    assert_eq!(r, "ok,TypeError,TypeError,ok");
    let mut vm = Vm::new();
    vm.eval("globalThis.ran = 0; Object.preventExtensions(globalThis);")
        .unwrap();
    assert!(vm.eval("ran = 1; var nope;").is_err());
    let v = vm.eval("ran").unwrap();
    assert_eq!(vm.display(&v), "0", "the failing script's body never ran");
}

#[test]
fn a_function_declaration_redefines_a_configurable_global() {
    let mut vm = Vm::new();
    vm.eval("Object.defineProperty(globalThis, 'cf', { value: 1, configurable: true, writable: false, enumerable: false });").unwrap();
    vm.eval("function cf() {}").unwrap();
    let v = vm
        .eval("var d = Object.getOwnPropertyDescriptor(globalThis, 'cf'); [typeof d.value, d.writable, d.enumerable, d.configurable].join()")
        .unwrap();
    assert_eq!(vm.display(&v), "function,true,true,false");
}

#[test]
fn a_function_may_not_replace_a_non_configurable_read_only_global() {
    let mut vm = Vm::new();
    vm.eval("Object.defineProperty(globalThis, 'ro', { value: 1, configurable: false, writable: false, enumerable: true });").unwrap();
    let e = vm.eval("function ro() {}").unwrap_err();
    assert!(e.starts_with("TypeError"), "{e}");
    let e = vm.eval("eval('function ro() {}')").unwrap_err();
    assert!(e.starts_with("TypeError"), "{e}");
}

#[test]
fn global_eval_checks_all_names_before_binding_any() {
    let mut vm = Vm::new();
    vm.eval("Object.defineProperty(globalThis, 'ro2', { value: 1, configurable: false, writable: false });").unwrap();
    assert!(
        vm.eval("(0, eval)('var before; function ro2() {}')")
            .is_err()
    );
    let v = vm
        .eval("Object.getOwnPropertyDescriptor(globalThis, 'before') === undefined")
        .unwrap();
    assert_eq!(vm.display(&v), "true");
}
