//! Round 43: test262 conformance fixes. A repeated `__proto__: v` is an error only in an
//! object literal, not in a destructuring assignment; `{ __proto__ }` is an ordinary own
//! property and `__proto__: function () {}` names nothing; `var arguments` keeps the
//! arguments object (only a parameter, function or lexical declaration replaces it);
//! `new import.meta` parses while the call forms of `import` cannot follow `new`.
//! Expected values are what Node prints. Text and bytes imports are covered by test262's
//! `import-attributes` and `import-bytes` directories.

use priti12::{Value, Vm};

fn run(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval_script(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(e) => format!("threw {}", vm.describe_error(&e)),
    }
}

#[test]
fn proto_in_literals_and_patterns() {
    assert_eq!(run(r###"var value = Object.defineProperty({}, '__proto__', { value: 123 }); var x, y; var result = ({ __proto__: x, __proto__: y } = value); var shorthand = (function () { var __proto__ = 2; return { __proto__, a: 1 }; })(); var setter = { __proto__: function () {} }; var lit = { '__proto__': Array.prototype }; var r = [result === value, x, y, shorthand.hasOwnProperty('__proto__'), shorthand.__proto__, Object.getPrototypeOf(shorthand) === Object.prototype, Object.getPrototypeOf(setter).name, Array.isArray(lit) || lit instanceof Array, Object.keys(lit).length]; try { eval('({ __proto__: 1, __proto__: 2 })'); r.push('ok'); } catch (e) { r.push(e.constructor.name); } try { eval('({ __proto__: 1, "__proto__": 2 })'); r.push('ok'); } catch (e) { r.push(e.constructor.name); } try { eval('({ __proto__: 1, __proto__ })'); r.push('ok'); } catch (e) { r.push(e.constructor.name); } try { eval('({ __proto__: 1, ["__proto__"]: 2 })'); r.push('ok'); } catch (e) { r.push(e.constructor.name); } String(r)"###), r###"true,123,123,true,2,true,,true,0,SyntaxError,SyntaxError,ok,ok"###);
}

#[test]
fn var_arguments_keeps_the_object() {
    assert_eq!(run(r###"function a() { return typeof arguments; var arguments = 1; } function b() { var arguments; return arguments.length; } function c() { var arguments = 'x'; return arguments; } function d() { function arguments() { return 'fn'; } return typeof arguments; } function e(x) { let arguments = 'lex'; return arguments; } function f(arguments) { return arguments; } String([a(1, 2), b(1, 2, 3), c(9), d(), e(1), f('param')])"###), r###"object,3,x,function,lex,param"###);
}

#[test]
fn new_import_forms_are_rejected() {
    assert_eq!(run(r###"var r = []; for (var src of ['new import("x")', 'new import.source("x")', 'new import.defer("x")']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"SyntaxError,SyntaxError,SyntaxError"###);
}
