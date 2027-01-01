//! Hostile-input robustness: every script here used to abort the whole process with a
//! native stack overflow (or exhaust memory). A browser engine must turn all of them
//! into ordinary, catchable JavaScript errors or correct results.
//!
//! Each case runs on its own thread with a small 4 MiB stack (the size of the Android
//! app's network thread) so a regression shows up as a crash of this test binary.

use priti12::Vm;

/// Debug builds use several times more Rust stack per recursion level than release
/// builds, for which the engine's default stack budgets are tuned. In debug builds the
/// test threads and the budgets grow by the same factor, so the depths checked here
/// stay the same in both builds.
const STACK_SCALE: usize = if cfg!(debug_assertions) { 8 } else { 1 };

fn scaled_vm() -> Vm {
    let mut vm = Vm::new();
    if STACK_SCALE > 1 {
        vm.set_native_stack_limit(640 * 1024 * STACK_SCALE);
        priti12::stack::set_stack_budget(priti12::stack::DEFAULT_STACK_BUDGET * STACK_SCALE);
    }
    vm
}

fn on_small_stack(src: &'static str) -> String {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024 * STACK_SCALE)
        .spawn(move || {
            let mut vm = scaled_vm();
            match vm.eval(src) {
                Ok(v) => vm.display(&v),
                Err(e) => format!("ERROR {e}"),
            }
        })
        .expect("spawn")
        .join()
        .expect("script thread crashed")
}

/// Builds a program at runtime (the deep sources are too large to write literally).
fn run_built(src: String) -> String {
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024 * STACK_SCALE)
        .spawn(move || {
            let mut vm = scaled_vm();
            match vm.eval(&src) {
                Ok(v) => vm.display(&v),
                Err(e) => format!("ERROR {e}"),
            }
        })
        .expect("spawn")
        .join()
        .expect("script thread crashed")
}

fn is_stack_error(out: &str) -> bool {
    out.contains("Maximum call stack size exceeded") || out.contains("RangeError") || out.contains("too deep")
}

// ---------------------------------------------------------------------------
// Parser / compiler nesting

#[test]
fn deeply_nested_parentheses_are_a_syntax_error() {
    let n = 100_000;
    let out = run_built(format!("var x = {}1{};", "(".repeat(n), ")".repeat(n)));
    assert!(out.starts_with("ERROR SyntaxError") && is_stack_error(&out), "{out}");
}

#[test]
fn deeply_nested_array_literals_are_a_syntax_error() {
    let n = 100_000;
    let out = run_built(format!("var x = {}{};", "[".repeat(n), "]".repeat(n)));
    assert!(out.starts_with("ERROR SyntaxError"), "{out}");
}

#[test]
fn deeply_nested_blocks_are_a_syntax_error() {
    let n = 100_000;
    let out = run_built(format!("{}{}", "{".repeat(n), "}".repeat(n)));
    assert!(out.starts_with("ERROR SyntaxError"), "{out}");
}

#[test]
fn deeply_nested_conditionals_functions_and_templates() {
    for src in [
        format!("var x = {}1;", "a?b:".repeat(50_000)),
        format!("`{}1{}`", "${`".repeat(30_000), "`}".repeat(30_000)),
        format!("var {} a {} = 1", "[".repeat(30_000), "]".repeat(30_000)),
        format!("{}1", "- ".repeat(100_000)),
        format!("{}1", "2**".repeat(100_000)),
        format!("var a; {}1", "a=".repeat(100_000)),
        format!("{}1", "()=>".repeat(50_000)),
        format!("{}1", "if(0){{}} else ".repeat(50_000)),
    ] {
        let out = run_built(src);
        assert!(out.starts_with("ERROR SyntaxError"), "{out}");
    }
}

#[test]
fn deeply_nested_functions_in_a_big_script_are_read_as_deep_as_they_run() {
    // 30,000 nested functions make a 390 KB script, which is parsed lazily: each body is
    // parsed when its function is first called, so the nesting costs nothing up front.
    let nested = format!("{}{}", "function f(){".repeat(30_000), "}".repeat(30_000));
    assert_eq!(run_built(nested.clone()), "undefined");
    assert_eq!(run_built(format!("{nested}; f(); 'ran'")), "ran");
}

#[test]
fn eval_and_function_constructor_with_deep_nesting_throw_catchably() {
    let out = on_small_stack(
        r#"var r = [];
           try { eval("(".repeat(100000) + "1" + ")".repeat(100000)) } catch (e) { r.push(e.name) }
           try { Function("return " + "[".repeat(100000) + "]".repeat(100000)) } catch (e) { r.push(e.name) }
           r.join()"#,
    );
    assert_eq!(out, "SyntaxError,SyntaxError");
}

#[test]
fn long_left_associative_chains_compile_and_run() {
    // Generated code (string tables, minified bundles) chains thousands of operators.
    let n = 300_000;
    assert_eq!(run_built(format!("1{}", "+1".repeat(n))), (n + 1).to_string());
    assert_eq!(run_built(format!("('a'{}).length", "+'b'".repeat(n))), (n + 1).to_string());
    assert_eq!(run_built(format!("0{}||7", "||0".repeat(n))), "7");
    assert_eq!(run_built(format!("null{}??7", "??null".repeat(n))), "7");
    assert_eq!(run_built(format!("1{}", ",1".repeat(n))), "1");
    assert_eq!(run_built(format!("[{}].length", "1,".repeat(n))), n.to_string());
}

#[test]
fn chained_operators_keep_evaluation_order_and_short_circuit() {
    let out = on_small_stack(
        r#"var log = [];
           function t(x) { log.push(x); return x }
           var a = t(1) + t(2) * t(3) - t(4) + t(5);
           var b = t(0) || t(0) || t("x") || t("never");
           var c = t(1) && t(2) && t(0) && t("never");
           var d = t(null) ?? t(undefined) ?? t(9) ?? t("never");
           [a, b, c, d, log.join(" ")].join("|")"#,
    );
    assert_eq!(out, "8|x|0|9|1 2 3 4 5 0 0 x 1 2 0   9");
}

#[test]
fn very_long_member_and_call_chains_fail_cleanly() {
    let out = run_built(format!("function f(){{return f}} f{}", "()".repeat(300_000)));
    assert!(out.starts_with("ERROR") && is_stack_error(&out), "{out}");
    let out = run_built(format!("var o={{}}; o.o=o; o{}", ".o".repeat(300_000)));
    assert!(out.starts_with("ERROR") && is_stack_error(&out), "{out}");
    // Ordinary fluent chains still work.
    let out = run_built(format!("var o={{}}; o.o=o; o{} === o", ".o".repeat(500)));
    assert_eq!(out, "true");
}

// ---------------------------------------------------------------------------
// Runtime recursion

#[test]
fn json_stringify_of_deep_structure_throws_range_error() {
    let out = on_small_stack(
        "var o = {}; for (var i = 0; i < 200000; i++) o = { a: o };
         try { JSON.stringify(o); 'no error' } catch (e) { e.name }",
    );
    assert_eq!(out, "RangeError");
}

#[test]
fn json_parse_of_deep_text_throws_range_error() {
    let out = on_small_stack(
        r#"try { JSON.parse("[".repeat(200000) + "]".repeat(200000)); 'no error' } catch (e) { e.name }"#,
    );
    assert_eq!(out, "RangeError");
    let out = on_small_stack(r#"try { JSON.parse('{"a":'.repeat(200000) + "1" + "}".repeat(200000)); 'no error' } catch (e) { e.name }"#);
    assert_eq!(out, "RangeError");
    // Moderate nesting still parses.
    let out = on_small_stack(r#"JSON.stringify(JSON.parse("[".repeat(500) + "]".repeat(500))).length"#);
    assert_eq!(out, "1000");
}

#[test]
fn deeply_nested_regexp_groups_are_a_syntax_error() {
    let out = on_small_stack(
        r#"try { new RegExp("(".repeat(100000) + ")".repeat(100000)); 'no error' } catch (e) { e.name }"#,
    );
    assert_eq!(out, "SyntaxError");
}

#[test]
fn regexp_backtracking_on_huge_input_does_not_crash() {
    let out = on_small_stack(
        r#"var s = "ab".repeat(500000);
           try { /(?:ab)*/.exec(s)[0].length } catch (e) { e.name }"#,
    );
    assert!(out == "1000000" || out == "RangeError", "{out}");
}

#[test]
fn array_flat_infinity_on_deep_and_cyclic_arrays() {
    let out = on_small_stack(
        "var a = [1]; for (var i = 0; i < 200000; i++) a = [a];
         try { a.flat(Infinity).length } catch (e) { e.name }",
    );
    assert_eq!(out, "RangeError");
    let out = on_small_stack("var a = [1]; a.push(a); try { a.flat(Infinity) } catch (e) { e.name }");
    assert_eq!(out, "RangeError");
    let out = on_small_stack("var a = [1]; for (var i = 0; i < 1000; i++) a = [a, i]; a.flat(Infinity).length");
    assert_eq!(out, "1001");
    assert_eq!(on_small_stack("[1, [2, [3, [4, [5]]]]].flat(2).length"), "4");
    assert_eq!(on_small_stack("[1, , 3, [4, , 6]].flat().join()"), "1,3,4,6");
}

#[test]
fn deep_bind_chains_call_iteratively() {
    let out = on_small_stack(
        "var f = function (a, b, c) { return [this && this.tag, a, b, c].join() };
         var g = f.bind({ tag: 'T' }, 1);
         for (var i = 0; i < 200000; i++) g = g.bind(null);
         var h = g.bind(null, 2);
         h(3)",
    );
    assert_eq!(out, "T,1,2,3");
}

#[test]
fn bound_constructors_and_names() {
    let out = on_small_stack(
        "function P(a, b) { this.s = a + b }
         var B = P.bind(null, 'x').bind(null, 'y');
         var o = new B();
         [o.s, o instanceof P, B.name, typeof B.prototype].join()",
    );
    assert_eq!(out, "xy,true,bound bound P,undefined");
}

#[test]
fn deep_yield_star_recursion_throws_range_error() {
    let out = on_small_stack(
        "function* g(n) { if (n > 0) yield* g(n - 1); else yield 1 }
         try { [...g(100000)].length } catch (e) { e.name }",
    );
    assert_eq!(out, "RangeError");
    // Typical recursive generators (tree walkers) keep working.
    let out = on_small_stack("function* g(n) { if (n > 0) yield* g(n - 1); yield n } [...g(60)].length");
    assert_eq!(out, "61");
}

#[test]
fn callback_recursion_reaches_useful_depth() {
    // Rendering a tree with `children.map(render)` recurses through native callbacks.
    let out = on_small_stack(
        "function f(n) { return n == 0 ? 0 : [n].map(function (x) { return f(x - 1) })[0] + 1 } f(80)",
    );
    assert_eq!(out, "80");
}

#[test]
fn infinite_getter_and_tostring_recursion_throw() {
    let out = on_small_stack(
        "var r = [];
         var o = { get x() { return this.x } };
         try { o.x } catch (e) { r.push(e.name) }
         var p = { toString() { return String(this) } };
         try { String(p) } catch (e) { r.push(e.name) }
         r.join()",
    );
    assert_eq!(out, "RangeError,RangeError");
}

// ---------------------------------------------------------------------------
// Annex B `__proto__`

#[test]
fn proto_accessor_reads_and_writes_the_prototype() {
    let out = on_small_stack(
        "var base = { hi: 1 }; var o = {};
         o.__proto__ = base;
         var d = Object.getOwnPropertyDescriptor(Object.prototype, '__proto__');
         [o.hi, Object.getPrototypeOf(o) === base, o.__proto__ === base,
          Object.keys(o).length, typeof d.get, typeof d.set, d.enumerable, d.configurable].join()",
    );
    assert_eq!(out, "1,true,true,0,function,function,false,true");
}

#[test]
fn proto_accessor_rejects_cycles_and_ignores_primitives() {
    let out = on_small_stack(
        "var r = []; var o = {};
         try { o.__proto__ = o; r.push('no error') } catch (e) { r.push(e.name) }
         var a = {}, b = Object.create(a);
         try { a.__proto__ = b; r.push('no error') } catch (e) { r.push(e.name) }
         o.__proto__ = 5; r.push(Object.getPrototypeOf(o) === Object.prototype);
         o.__proto__ = null; r.push(Object.getPrototypeOf(o) === null);
         r.push((1).__proto__ === Number.prototype);
         var frozen = Object.preventExtensions({});
         try { frozen.__proto__ = {}; r.push('no error') } catch (e) { r.push(e.name) }
         r.join()",
    );
    assert_eq!(out, "TypeError,TypeError,true,true,true,TypeError");
}

#[test]
fn object_literal_and_json_proto_semantics() {
    let out = on_small_stack(
        "var p = { z: 1 };
         var lit = { __proto__: p };
         var json = JSON.parse('{\"__proto__\": {\"z\": 2}}');
         [lit.z, Object.getPrototypeOf(lit) === p, Object.keys(json).join(), json.z,
          Object.getPrototypeOf(json) === Object.prototype].join()",
    );
    assert_eq!(out, "1,true,__proto__,,true");
}

#[test]
fn legacy_accessor_helpers() {
    let out = on_small_stack(
        "var o = {};
         o.__defineGetter__('x', function () { return 42 });
         o.__defineSetter__('y', function (v) { this._y = v * 2 });
         o.y = 5;
         var child = Object.create(o);
         var d = Object.getOwnPropertyDescriptor(o, 'x');
         var r = [o.x, o._y, typeof child.__lookupGetter__('x'), typeof child.__lookupSetter__('y'),
                  child.__lookupGetter__('nope'), d.enumerable, d.configurable];
         try { o.__defineGetter__('z', 1) } catch (e) { r.push(e.name) }
         r.join()",
    );
    assert_eq!(out, "42,10,function,function,,true,true,TypeError");
}

// ---------------------------------------------------------------------------
// Proxies in the global object's prototype chain (reported by the browser engine:
// a page that puts a Proxy above `globalThis` crashed the process).

#[test]
fn proxy_cycle_above_global_object_is_a_range_error() {
    let out = on_small_stack(
        r#"
        Object.setPrototypeOf(globalThis, new Proxy(globalThis, {}));
        var out = [];
        try { out.push(String(foo)); } catch (e) { out.push(e.name); }
        try { out.push(typeof bar); } catch (e) { out.push(e.name); }
        try { out.push(String(globalThis.baz)); } catch (e) { out.push(e.name); }
        try { out.push(String(globalThis[Symbol.iterator])); } catch (e) { out.push(e.name); }
        try { out.push(String("qux" in globalThis)); } catch (e) { out.push(e.name); }
        out.join()
        "#,
    );
    assert_eq!(out, "RangeError,RangeError,RangeError,RangeError,RangeError");
}

#[test]
fn proxy_traps_above_global_object_keep_working() {
    let out = on_small_stack(
        r#"
        var seen = [];
        var p = new Proxy({ fromProxy: 7 }, {
          get(t, k, r) { if (typeof k === "string") seen.push(k); return Reflect.get(t, k, r); },
          has(t, k) { return k in t; },
        });
        Object.setPrototypeOf(globalThis, p);
        var r = [fromProxy, typeof missing, typeof Math];
        try { missing; } catch (e) { r.push(e.name); }
        r.concat(seen.indexOf("fromProxy") >= 0).join()
        "#,
    );
    assert_eq!(out, "7,undefined,object,ReferenceError,true");
}

#[test]
fn trap_recursing_through_global_lookup_is_a_range_error() {
    let out = on_small_stack(
        r#"
        Object.setPrototypeOf(globalThis, new Proxy({}, { has() { return true; }, get() { return stillMissing; } }));
        try { String(anything); "no error" } catch (e) { e.name }
        "#,
    );
    assert_eq!(out, "RangeError");
}
