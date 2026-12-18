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
