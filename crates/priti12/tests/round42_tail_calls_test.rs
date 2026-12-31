//! Round 42: proper tail calls (ES PrepareForTailCall). In strict function code a call
//! whose result is returned as it is (`return f(x)`, also through `?:`, `&&`, `||`, `??`
//! and the comma operator) replaces the caller's frame, so tail recursion runs in constant
//! space. The first cases run at small depths and their expected values are what Node
//! prints. Node does not implement tail calls, so the `deep_` cases at the end follow the
//! spec instead: strict tail recursion 200,000 deep completes, while sloppy-mode code and
//! calls that are not in tail position (inside `try`, or `1 + f()`) still reach the
//! stack limit.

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
fn tail_calls_keep_this_and_arguments() {
    assert_eq!(run(r###"'use strict'; var o = { k: 0, step(n, ...rest) { if (n === 0) return [this === o, this.k, rest.length, arguments.length].join(); this.k++; return this.step(n - 1, ...rest); } }; function viaArrow(n) { const f = (m) => m === 0 ? 'arrow-done' : f(m - 1); return f(n); } String([o.step(50, 'a', 'b'), viaArrow(40)])"###), r###"true,50,2,3,arrow-done"###);
}

#[test]
fn tail_calls_in_branches() {
    assert_eq!(run(r###"'use strict'; function f(n, acc) { return n === 0 ? acc : (n % 3 === 0 ? f(n - 1, acc + 1) : (n % 3 === 1 && f(n - 1, acc), n % 2 === 0 ? f(n - 1, acc) : g(n - 1, acc))); } function g(n, acc) { return (n < 0 || f(n, acc)); } String(f(30, 0))"###), r###"10"###);
}

#[test]
fn tail_calls_to_natives_and_bound() {
    assert_eq!(run(r###"'use strict'; function m(a, b) { return Math.max(a, b); } function bound(x) { return add.bind(null, 1)(x); } function add(a, b) { return a + b; } function thrower() { return JSON.parse('{bad'); } var caught; try { thrower(); } catch (e) { caught = e.constructor.name; } String([m(3, 9), bound(4), caught])"###), r###"9,5,SyntaxError"###);
}

#[test]
fn tail_call_from_constructor_and_generator() {
    assert_eq!(run(r###"'use strict'; function helper() { return 5; } function C() { this.x = 1; return helper(); } function D() { return makeObj(); } function makeObj() { return { made: true }; } function* gen() { yield 1; return helper(); } var it = gen(); it.next(); var last = it.next(); String([new C().x, new D().made, last.value, last.done])"###), r###"1,true,5,true"###);
}

#[test]
fn closures_survive_a_tail_call() {
    assert_eq!(run(r###"'use strict'; function outer(n) { let x = n * 2; const get = () => x; return use(get); } function use(g) { return g() + 1; } function counter() { let c = 0; return tail(() => ++c); } function tail(inc) { inc(); inc(); return inc; } var inc = counter(); inc(); String([outer(20), inc()])"###), r###"41,4"###);
}

#[test]
fn errors_unwind_through_tail_calls() {
    assert_eq!(run(r###"'use strict'; function a(n) { return b(n); } function b(n) { if (n > 2) throw new RangeError('too big ' + n); return n; } var r = []; try { a(5); } catch (e) { r.push(e.message, e instanceof RangeError); } function viaFinally() { try { return a(9); } finally { r.push('finally ran'); } } try { viaFinally(); } catch (e) { r.push('caught ' + e.message); } String(r)"###), r###"too big 5,true,finally ran,caught too big 9"###);
}

#[test]
fn deep_strict_tail_recursion() {
    assert_eq!(run(r###"'use strict'; function f(n) { return n === 0 ? 'done' : f(n - 1); } f(200000)"###), r###"done"###);
}

#[test]
fn deep_mutual_tail_recursion() {
    assert_eq!(run(r###"'use strict'; function even(n) { return n === 0 ? 'even' : odd(n - 1); } function odd(n) { return n === 0 ? 'odd' : even(n - 1); } String([even(100001), odd(100001)])"###), r###"odd,even"###);
}

#[test]
fn deep_tail_calls_in_logical_and_comma() {
    assert_eq!(run(r###"'use strict'; function a(n) { return n === 0 || a(n - 1); } function c(n) { return n === 0 ? 'c' : (0, c(n - 1)); } function q(n) { return n === 0 ? 'q' : null ?? q(n - 1); } String([a(150000), c(150000), q(150000)])"###), r###"true,c,q"###);
}

#[test]
fn deep_tail_call_in_catch_block() {
    assert_eq!(run(r###"'use strict'; function f(n) { if (n === 0) return 'caught all'; try { throw n; } catch (e) { return f(e - 1); } } f(120000)"###), r###"caught all"###);
}

#[test]
fn deep_sloppy_recursion_still_limited() {
    assert_eq!(run(r###"function f(n) { return n === 0 ? 'done' : f(n - 1); } try { f(200000); } catch (e) { e.constructor.name }"###), r###"RangeError"###);
}

#[test]
fn deep_non_tail_calls_still_limited() {
    assert_eq!(run(r###"'use strict'; function f(n) { return n === 0 ? 0 : 1 + f(n - 1); } function g(n) { try { return n === 0 ? 0 : g(n - 1); } finally { } } var r = []; for (var h of [f, g]) { try { h(200000); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"RangeError,RangeError"###);
}
