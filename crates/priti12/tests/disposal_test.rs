//! Explicit Resource Management: `using`, `await using`, `DisposableStack` and
//! `AsyncDisposableStack`.

use priti12::Vm;

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

/// Runs `src`, drains the job queue, then evaluates `globalThis.out`.
fn async_val(src: &str) -> String {
    let mut vm = Vm::new();
    if let Err(e) = vm.eval(src) {
        panic!("script failed: {e}\n--- source ---\n{src}");
    }
    vm.run_jobs().unwrap_or_else(|e| panic!("jobs failed: {}", vm.display(&e)));
    match vm.eval("globalThis.out") {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("reading out failed: {e}"),
    }
}

fn syntax_error(src: &str) -> bool {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(_) => false,
        Err(e) => e.contains("SyntaxError"),
    }
}

const RES: &str = "var log = [];
function res(n) { return { [Symbol.dispose]() { log.push('d' + n); } }; }
function ares(n) { return { async [Symbol.asyncDispose]() { log.push('a' + n); } }; }
";

fn with_res(body: &str) -> String {
    format!("{RES}{body}")
}

#[test]
fn block_disposes_in_reverse_order_after_the_body() {
    let src = with_res("{ using a = res(1), b = res(2); using c = res(3); log.push('body'); } log.join()");
    assert_eq!(val(&src), "body,d3,d2,d1");
}

#[test]
fn function_body_disposes_after_return_value_is_computed() {
    let src = with_res("function f() { using x = res(1); log.push('ret'); return log.length; } var n = f(); n + ':' + log.join()");
    assert_eq!(val(&src), "1:ret,d1");
}

#[test]
fn null_and_undefined_initializers_are_skipped() {
    let src = with_res("{ using a = null, b = undefined, c = res(1); } log.join()");
    assert_eq!(val(&src), "d1");
}

#[test]
fn for_of_disposes_each_iteration() {
    let src = with_res("for (using x of [res(1), res(2), res(3)]) log.push('it'); log.join()");
    assert_eq!(val(&src), "it,d1,it,d2,it,d3");
}

#[test]
fn for_statement_disposes_after_the_loop() {
    let src = with_res("for (using x = res(1), y = null; ; ) { log.push('i'); if (log.length > 2) break; } log.join()");
    assert_eq!(val(&src), "i,i,i,d1");
}

#[test]
fn break_continue_and_labels_dispose() {
    let src = with_res(
        "outer: for (var i = 0; i < 3; i++) { using r = res(i); if (i === 0) continue; if (i === 1) break outer; } log.join()",
    );
    assert_eq!(val(&src), "d0,d1");
}

#[test]
fn body_error_is_rethrown_after_disposal() {
    let src = with_res("try { using a = res(1); throw new Error('boom'); } catch (e) { log.push(e.message); } log.join()");
    assert_eq!(val(&src), "d1,boom");
}

#[test]
fn disposal_errors_chain_into_suppressed_errors() {
    let src = "var thrower = (m) => ({ [Symbol.dispose]() { throw new Error(m); } });
        try { { using a = thrower('first'), b = thrower('second'); throw new Error('body'); } }
        catch (e) {
          [e instanceof SuppressedError, e.error.message, e.suppressed instanceof SuppressedError,
           e.suppressed.error.message, e.suppressed.suppressed.message].join()
        }";
    assert_eq!(val(src), "true,first,true,second,body");
}

#[test]
fn single_disposal_error_is_thrown_as_is() {
    let src = "try { { using a = { [Symbol.dispose]() { throw 42; } }; } } catch (e) { e }";
    assert_eq!(val(src), "42");
}

#[test]
fn bad_initializers_throw_type_errors_and_dispose_earlier_ones() {
    for bad in ["1", "'s'", "{}", "{ [Symbol.dispose]: 1 }"] {
        let src = with_res(&format!(
            "try {{ using a = res(1); using b = {bad}; log.push('unreached'); }} catch (e) {{ log.push(e.constructor.name); }} log.join()"
        ));
        assert_eq!(val(&src), "d1,TypeError", "initializer {bad}");
    }
}

#[test]
fn dispose_method_is_read_once_and_called_with_the_resource() {
    let src = "var reads = 0, self;
        var r = { get [Symbol.dispose]() { reads++; return function () { self = this; }; } };
        { using x = r; }
        reads + ',' + (self === r)";
    assert_eq!(val(src), "1,true");
}

#[test]
fn using_keeps_function_names_and_completion_values() {
    let src = "Function.prototype[Symbol.dispose] = function () {};
        var name; { using f = function () {}; name = f.name; } name";
    assert_eq!(val(src), "f");
    assert_eq!(val("eval('4; {using a = null;}')"), "4");
}

#[test]
fn using_is_tdz_before_its_declaration() {
    let src = "try { { x; using x = null; } 'no error' } catch (e) { e.constructor.name }";
    assert_eq!(val(src), "ReferenceError");
}

#[test]
fn generator_return_disposes_a_suspended_scope() {
    let src = with_res("function* g() { using a = res(1); yield 1; yield 2; } var it = g(); it.next(); it.return(); log.join()");
    assert_eq!(val(&src), "d1");
}

#[test]
fn using_is_still_an_identifier_where_no_declaration_can_start() {
    assert_eq!(val("var using = 5; using + 1"), "6");
    assert_eq!(val("var using = [1, 2]; var s = 0; for (using of [3]) s += using; s"), "3");
    assert_eq!(val("var using = {}; using\nx = 1; typeof x"), "number");
}

#[test]
fn syntax_errors() {
    assert!(syntax_error("using x = null;"), "script top level");
    // `using [` starts an expression (a computed member access), not a declaration.
    assert!(!syntax_error("{ using [a] = null; }"), "using[a] is an expression");
    assert!(syntax_error("{ using x; }"), "no initializer");
    assert!(syntax_error("switch (1) { case 1: using x = null; }"), "case clause");
    assert!(syntax_error("for (using x in {}) ;"), "for-in");
    assert!(syntax_error("class C { static { using await = null; } }"), "await in static block");
    assert!(syntax_error("async function f() { { await using x; } }"), "await using without initializer");
    assert!(!syntax_error("for (using of = null;;) break;"), "using named of in a for statement");
    assert!(!syntax_error("class C { static { (() => { let await; }); } }"), "await in an arrow in a static block");
}

#[test]
fn await_using_awaits_each_async_disposal() {
    let src = with_res(
        "async function f() {
           await using a = ares(1);
           await using b = res(2);
           await using c = null;
           using d = res(4);
           log.push('body');
         }
         f().then(() => { globalThis.out = log.join(); });",
    );
    assert_eq!(async_val(&src), "body,d4,d2,a1");
}

#[test]
fn await_using_rejections_become_the_completion() {
    let src = "var log = [];
        async function f() {
          await using a = { [Symbol.asyncDispose]() { return Promise.reject(new Error('r1')); } };
          await using b = { async [Symbol.asyncDispose]() { throw new Error('r2'); } };
        }
        f().then(() => { globalThis.out = 'resolved'; },
                 e => { globalThis.out = [e.constructor.name, e.error.message, e.suppressed.message].join(); });";
    assert_eq!(async_val(src), "SuppressedError,r1,r2");
}

#[test]
fn for_await_of_with_await_using() {
    let src = with_res(
        "async function f() { for await (await using x of [ares(1), Promise.resolve(ares(2))]) log.push('it'); }
         f().then(() => { globalThis.out = log.join(); });",
    );
    assert_eq!(async_val(&src), "it,a1,it,a2");
}

#[test]
fn disposable_stack_basics() {
    let src = with_res(
        "var s = new DisposableStack();
         var v = s.use(res(1));
         s.defer(() => log.push('defer'));
         var a = s.adopt(7, x => log.push('adopt' + x));
         s.use(null);
         log.push(s.disposed);
         s.dispose();
         log.push(s.disposed);
         s.dispose();
         [log.join(), a, typeof v, Object.prototype.toString.call(s)].join('|')",
    );
    assert_eq!(val(&src), "false,adopt7,defer,d1,true|7|object|[object DisposableStack]");
}

#[test]
fn disposable_stack_rejects_use_after_dispose_and_bad_arguments() {
    let src = "var s = new DisposableStack(); s.dispose(); var out = [];
        for (var f of [() => s.use(null), () => s.defer(() => {}), () => s.adopt(1, () => {}), () => s.move()]) {
          try { f(); out.push('ok'); } catch (e) { out.push(e.constructor.name); }
        }
        var t = new DisposableStack();
        try { t.defer(1) } catch (e) { out.push(e.constructor.name) }
        try { t.adopt(1, 2) } catch (e) { out.push(e.constructor.name) }
        try { t.use(5) } catch (e) { out.push(e.constructor.name) }
        try { DisposableStack() } catch (e) { out.push(e.constructor.name) }
        try { DisposableStack.prototype.dispose.call({}) } catch (e) { out.push(e.constructor.name) }
        out.join()";
    assert_eq!(
        val(src),
        "ReferenceError,ReferenceError,ReferenceError,ReferenceError,TypeError,TypeError,TypeError,TypeError,TypeError"
    );
}

#[test]
fn disposable_stack_move_transfers_resources() {
    let src = with_res(
        "var s = new DisposableStack(); s.use(res(1)); s.use(res(2));
         var t = s.move();
         s.dispose(); log.push(s.disposed, t.disposed); t.dispose();
         [log.join(), Object.getPrototypeOf(t) === DisposableStack.prototype].join('|')",
    );
    assert_eq!(val(&src), "true,false,d2,d1|true");
}

#[test]
fn disposable_stack_with_using_and_subclassing() {
    let src = with_res(
        "class MyStack extends DisposableStack { extra() { return 'x'; } }
         { using s = new MyStack(); s.use(res(1)); log.push(s.extra()); }
         log.join() + '|' + (DisposableStack.prototype[Symbol.dispose] === DisposableStack.prototype.dispose)",
    );
    assert_eq!(val(&src), "x,d1|true");
}

#[test]
fn disposable_stack_errors_chain() {
    let src = "var s = new DisposableStack();
        s.defer(() => { throw 'a'; }); s.defer(() => { throw 'b'; });
        try { s.dispose(); } catch (e) { [e instanceof SuppressedError, e.error, e.suppressed].join() }";
    assert_eq!(val(src), "true,a,b");
}

#[test]
fn async_disposable_stack_disposes_in_order_with_awaits() {
    let src = with_res(
        "var s = new AsyncDisposableStack();
         s.use(ares(1));
         s.use(res(2));
         s.defer(async () => { await null; log.push('defer'); });
         s.adopt(9, async v => log.push('adopt' + v));
         var p = s.disposeAsync();
         log.push('sync');
         p.then(v => { log.push(v === undefined, s.disposed); globalThis.out = log.join(); });",
    );
    assert_eq!(async_val(&src), "adopt9,sync,defer,d2,a1,true,true");
}

#[test]
fn async_disposable_stack_rejects_instead_of_throwing() {
    let src = "var out = [];
        AsyncDisposableStack.prototype.disposeAsync.call({}).then(null, e => out.push(e.constructor.name));
        var s = new AsyncDisposableStack();
        s.defer(() => { throw new Error('x'); });
        s.defer(() => Promise.reject(new Error('y')));
        s.disposeAsync().then(null, e => out.push(e.constructor.name + ':' + e.error.message + ':' + e.suppressed.message));
        Promise.resolve().then(() => null).then(() => null).then(() => null).then(() => { globalThis.out = out.join(); });";
    assert_eq!(async_val(src), "TypeError,SuppressedError:x:y");
}

#[test]
fn async_disposable_stack_with_await_using() {
    let src = with_res(
        "async function f() {
           await using s = new AsyncDisposableStack();
           s.use(ares(1));
           s.defer(() => log.push('defer'));
           log.push('body');
         }
         f().then(() => { globalThis.out = log.join(); });",
    );
    assert_eq!(async_val(&src), "body,defer,a1");
}

#[test]
fn resources_survive_garbage_collection() {
    let mut vm = Vm::new();
    vm.eval(
        "var log = []; var s = new DisposableStack();
         for (var i = 0; i < 100; i++) s.use({ n: i, [Symbol.dispose]() { log.push(this.n); } });
         function* g() { using a = { [Symbol.dispose]() { log.push('gen'); } }; yield 1; }
         var it = g(); it.next();",
    )
    .unwrap();
    vm.eval("var junk = []; for (var i = 0; i < 50000; i++) junk.push({ i }); junk = null;").unwrap();
    vm.collect_garbage();
    let v = vm.eval("s.dispose(); it.return(); log.length + ':' + log[0] + ':' + log[99] + ':' + log[100]").unwrap();
    assert_eq!(vm.display(&v), "101:99:0:gen");
}

#[test]
fn many_resources_and_deep_nesting() {
    let src = "var n = 0; var r = { [Symbol.dispose]() { n++; } };
        var s = new DisposableStack(); for (var i = 0; i < 100000; i++) s.use(r); s.dispose();
        function rec(d) { using x = r; return d === 0 ? 0 : rec(d - 1); } rec(500);
        n";
    assert_eq!(val(src), "100501");
}
