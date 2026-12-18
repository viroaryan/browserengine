//! Class fields are defined with CreateDataPropertyOrThrow, and parameter defaults do not
//! see the function body's own `var` bindings. Expected values are what Node prints.

use priti12::{Value, Vm};

fn run(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval_script(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(e) => format!("threw {}", vm.describe_error(&e)),
    }
}

fn caught(code: &str) -> String {
    run(&format!(
        "try {{ {code}; 'no error' }} catch (e) {{ e.constructor.name }}"
    ))
}

#[test]
fn a_proto_named_field_is_an_own_property() {
    let r = run("class C { __proto__ = 1 } var c = new C();
        [Object.getPrototypeOf(c) === C.prototype, c.hasOwnProperty('__proto__'), c.__proto__].join()");
    assert_eq!(r, "true,true,1");
    let r = run("class S { static __proto__ = null }
        [Object.getPrototypeOf(S) === Function.prototype, S.hasOwnProperty('__proto__')].join()");
    assert_eq!(r, "true,true");
}

#[test]
fn computed_field_keys_are_converted_once_when_the_class_is_defined() {
    let r = run("var sym = Symbol('s'), n = 0;
        var k = { [Symbol.toPrimitive]() { n++; return sym } };
        class K { [k] = 7 }
        var a = new K(), b = new K();
        [n, a[sym], b[sym], Object.getOwnPropertySymbols(a).length].join()");
    assert_eq!(r, "1,7,7,1");
    let r = run(
        "var t = 0; try { class T { [{ toString() { t++; throw 'boom' } }] = 1 } } catch (e) { t + e }",
    );
    assert_eq!(r, "1boom");
}

#[test]
fn a_static_prototype_field_throws() {
    assert_eq!(caught("class P { static ['prototype'] = 1 }"), "TypeError");
}

#[test]
fn a_field_on_a_locked_receiver_throws() {
    assert_eq!(
        caught(
            "class B { constructor() { return Object.preventExtensions({}) } } class D extends B { x = 1 } new D()"
        ),
        "TypeError"
    );
    assert_eq!(
        caught(
            "class B { constructor() { return Object.freeze({ x: 0 }) } } class D extends B { x = 1 } new D()"
        ),
        "TypeError"
    );
    assert_eq!(
        caught(
            "class B { constructor() { return Object.seal({}) } } class D extends B { ['y'] = 1 } new D()"
        ),
        "TypeError"
    );
}

#[test]
fn a_field_replaces_a_configurable_accessor_on_the_receiver() {
    let r = run("class B { constructor() { var o = {}; Object.defineProperty(o, 'x', { get() { return 0 }, configurable: true }); return o } }
        class D extends B { x = 5 } var d = new D(); var p = Object.getOwnPropertyDescriptor(d, 'x');
        [d.x, p.writable, p.enumerable, p.configurable, 'get' in p].join()");
    assert_eq!(r, "5,true,true,true,false");
}

#[test]
fn fields_keep_their_order_and_stay_fast_across_many_instances() {
    let r = run("class F { a = 1; b = 2; ['c'] = 3; static s = 4 }
        var sum = 0; for (var i = 0; i < 2000; i++) { var f = new F(); sum += f.a + f.b + f.c }
        Object.keys(new F()).join() + ':' + sum + ':' + F.s");
    assert_eq!(r, "a,b,c:12000:4");
}

#[test]
fn a_parameter_default_does_not_see_a_body_var_of_the_same_name() {
    assert_eq!(
        run("var x = 1; function f(a = x) { var x = 2; return '' + a } f()"),
        "1"
    );
    assert_eq!(
        run("var x = 'outer'; function f(a = () => x) { var x = 'inner'; return a() } f()"),
        "outer"
    );
    assert_eq!(
        run("var y = 3; function f({ a = y }) { var y = 4; return '' + a } f({})"),
        "3"
    );
    assert_eq!(
        run("var z = 5; function f([a = z]) { var z = 6; return '' + [a, z] } f([])"),
        "5,6"
    );
}

#[test]
fn a_body_var_without_a_parameter_reference_still_works() {
    assert_eq!(
        run("function f(a = 1) { var b = a + 1; return '' + [a, b] } f()"),
        "1,2"
    );
    assert_eq!(
        run("function f(a, b = a) { var a; return '' + [a, b] } f(9)"),
        "9,9"
    );
}

#[test]
fn a_computed_static_prototype_method_or_accessor_throws() {
    for src in [
        "class C { static ['prototype']() {} }",
        "class C { static get ['prototype']() {} }",
        "class C { static set ['prototype'](v) {} }",
        "class C { static *['prototype']() {} }",
    ] {
        assert_eq!(caught(src), "TypeError", "{src}");
    }
    assert_eq!(
        caught("class C { ['prototype']() {} } var o = { ['prototype']() {} }"),
        "no error"
    );
}

#[test]
fn private_methods_cannot_be_installed_twice_on_one_object() {
    let r = run("var r = []; class Base { constructor(o) { return o } }
        for (var C of [class extends Base { get #p() { return 1 } }, class extends Base { set #p(v) {} },
                       class extends Base { get #p() { return 2 } set #p(v) {} }, class extends Base { #m() {} }]) {
            var obj = {}; new C(obj);
            try { new C(obj); r.push('no error') } catch (e) { r.push(e.constructor.name) }
        }
        class G { get #a() { return 7 } set #a(v) { this.v = v } static t(o) { o.#a = 3; return o.#a + o.v } }
        r.push(G.t(new G())); r.join()");
    assert_eq!(r, "TypeError,TypeError,TypeError,TypeError,10");
}

#[test]
fn static_block_vars_stay_inside_their_block() {
    let r = run("var v = 'outer', p1, p2, p3;
        class C { static { var v = 'first'; p1 = v } static { p3 = v; var v = 'second'; p2 = v } }
        [v, p1, p2, String(p3)].join()");
    assert_eq!(r, "outer,first,second,undefined");
}

#[test]
fn eval_inside_a_class_sees_its_private_names() {
    let r = run("var r = [];
        class C { #x = 42; static #s = 5; y = eval('this.#x'); m() { return eval('this.#x') }
                  static t() { return eval('C.#s') } static { r.push(eval('C.#s')) } }
        var c = new C(); r.push(c.y, c.m(), C.t()); r.join()");
    assert_eq!(r, "5,42,42,5");
}

#[test]
fn eval_in_a_field_initializer_may_not_use_arguments() {
    assert_eq!(
        caught("class C { x = eval('arguments') } new C()"),
        "SyntaxError"
    );
    assert_eq!(
        caught("class C { x = () => eval('arguments') } new C().x()"),
        "SyntaxError"
    );
    assert_eq!(
        run("class C { x = function () { return eval('arguments.length') } } '' + new C().x(1, 2)"),
        "2"
    );
}

#[test]
fn arrows_see_new_target_this_and_super_of_their_constructor() {
    let r = run("var r = [];
        class A { constructor() { this.a = 1; r.push((() => new.target)() === B) } }
        class B extends A {
            f = this.a + 1;
            constructor() {
                var get = () => this;
                try { get() } catch (e) { r.push(e.constructor.name) }
                var sup = () => super();
                sup();
                r.push(get() === this, this.f);
                try { sup() } catch (e) { r.push(e.constructor.name) }
            }
        }
        new B();
        function F() { r.push((() => new.target)() === F) } new F();
        r.join()");
    assert_eq!(r, "ReferenceError,true,true,2,true,ReferenceError,true");
}

#[test]
fn eval_super_call_in_a_derived_constructor_binds_this() {
    let r = run("var r = []; class A { constructor() { this.a = 1 } }
        class D extends A { constructor() { eval('super()'); r.push(this.a) } } new D();
        class E extends A { constructor() { (() => eval('super()'))(); r.push(this.a, new.target === E) } } new E();
        class G extends A { constructor() { } } try { new G() } catch (e) { r.push(e.constructor.name) }
        r.join()");
    assert_eq!(r, "1,1,true,ReferenceError");
}

#[test]
fn a_constructors_this_cell_survives_garbage_collection() {
    let mut vm = Vm::new();
    vm.eval_script(
        "class A { constructor() { this.a = 7 } }
         class B extends A { constructor() { var s = () => super(); globalThis.keep = () => this.a + new.target.name.length; s() } }
         new B();",
    )
    .unwrap();
    vm.collect_garbage();
    vm.eval_script(
        "for (let i = 0; i < 2000; i++) globalThis['junk' + (i % 50)] = { i, s: 'x' + i };",
    )
    .unwrap();
    vm.collect_garbage();
    match vm.eval_script("'' + keep()") {
        Ok(Value::String(s)) => assert_eq!(&*s, "8"),
        other => panic!("{other:?}"),
    }
}
