//! IteratorClose and AsyncIteratorClose: for-of, for-await-of, destructuring and
//! generator `return()` leaving try/finally blocks.

use priti12::Vm;

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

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

const ITER: &str = "var log = [];
function iter(opts) {
  opts = opts || {};
  var n = 0;
  var it = {
    next() { n++; if (opts.nextThrows && n === opts.nextThrows) throw 'next'; return { value: n, done: opts.len !== undefined && n > opts.len }; },
    [Symbol.iterator]() { return this; },
  };
  if (!opts.noReturn) it.return = function () { log.push('ret'); if (opts.retThrows) throw 'retErr'; return opts.retPrim ? 1 : {}; };
  return it;
}
";

fn with_iter(body: &str) -> String {
    val(&format!("{ITER}{body}"))
}

#[test]
fn break_closes_the_iterator() {
    assert_eq!(with_iter("for (var x of iter()) break; log.join()"), "ret");
}

#[test]
fn labeled_break_and_continue_to_an_outer_loop_close_the_inner_iterator() {
    assert_eq!(with_iter("o: for (var y of [1, 2]) for (var x of iter()) continue o; log.join()"), "ret,ret");
    assert_eq!(with_iter("o: { for (var x of iter()) break o; } log.join()"), "ret");
}

#[test]
fn continue_to_the_same_loop_does_not_close() {
    assert_eq!(with_iter("var c = 0; for (var x of iter({ len: 3 })) { c++; continue; } log.length + ':' + c"), "0:3");
}

#[test]
fn normal_exhaustion_does_not_close() {
    assert_eq!(with_iter("for (var x of iter({ len: 2 })); log.length"), "0");
}

#[test]
fn return_closes_every_enclosing_iterator() {
    assert_eq!(with_iter("function f() { for (var a of iter()) for (var b of iter()) return 7; } f() + ':' + log.join()"), "7:ret,ret");
}

#[test]
fn throw_in_the_body_closes_and_keeps_the_original_error() {
    assert_eq!(with_iter("try { for (var x of iter({ retThrows: true })) throw 'body'; } catch (e) { log.push(e) } log.join()"), "ret,body");
}

#[test]
fn errors_from_next_do_not_close() {
    assert_eq!(with_iter("try { for (var x of iter({ nextThrows: 2 })); } catch (e) { log.push(e) } log.join()"), "next");
}

#[test]
fn errors_in_the_head_assignment_close() {
    assert_eq!(with_iter("try { for ({}.a.b of iter()); } catch (e) { log.push(e.constructor.name) } log.join()"), "ret,TypeError");
    assert_eq!(with_iter("try { for (var [q] of iter()); } catch (e) { log.push(e.constructor.name) } log.join()"), "ret,TypeError");
}

#[test]
fn break_reports_a_bad_return_result() {
    assert_eq!(with_iter("try { for (var x of iter({ retPrim: true })) break; } catch (e) { log.push(e.constructor.name) } log.join()"), "ret,TypeError");
    assert_eq!(with_iter("try { for (var x of iter({ retThrows: true })) break; } catch (e) { log.push(e) } log.join()"), "ret,retErr");
}

#[test]
fn missing_return_is_fine() {
    assert_eq!(with_iter("for (var x of iter({ noReturn: true })) break; 'ok'"), "ok");
}

#[test]
fn break_in_a_switch_inside_for_of_does_not_close() {
    assert_eq!(with_iter("var c = 0; for (var x of iter({ len: 2 })) { switch (x) { case 1: break; } c++; } log.length + ':' + c"), "0:2");
}

#[test]
fn break_from_finally_and_catch_closes_once() {
    assert_eq!(with_iter("for (var x of iter()) { try { throw 1 } catch (e) { break } } log.join()"), "ret");
    assert_eq!(with_iter("for (var x of iter()) { try { } finally { break } } log.join()"), "ret");
}

#[test]
fn generators_run_finally_when_a_loop_breaks() {
    let src = "var log = []; function* g() { try { yield 1; yield 2; } finally { log.push('fin'); } }
        for (var v of g()) break; log.join()";
    assert_eq!(val(src), "fin");
}

#[test]
fn generator_return_runs_finally_and_can_be_overridden() {
    let src = "var log = []; function* g() { try { yield 1 } finally { log.push('f') } }
        var it = g(); it.next(); var r = it.return(5);
        log.join() + ':' + r.value + ':' + r.done + ':' + it.next().done";
    assert_eq!(val(src), "f:5:true:true");
    let src = "function* g() { try { yield 1 } finally { return 9 } } var it = g(); it.next(); JSON.stringify(it.return(5))";
    assert_eq!(val(src), "{\"value\":9,\"done\":true}");
    let src = "var log = []; function* g() { try { yield 1 } finally { yield 2; log.push('f') } }
        var it = g(); it.next(); var a = it.return(5); var b = it.next();
        log.join() + ':' + a.value + a.done + ':' + b.value + b.done";
    assert_eq!(val(src), "f:2false:5true");
}

#[test]
fn generator_return_closes_a_for_of_it_is_suspended_in() {
    let src = format!("{ITER} function* g() {{ for (var x of iter()) yield x; }} var it = g(); it.next(); it.return(); log.join()");
    assert_eq!(val(&src), "ret");
}

#[test]
fn generator_without_try_returns_directly() {
    let src = "function* g() { yield 1; yield 2 } var it = g(); it.next(); var r = it.return(3); r.value + ':' + r.done + ':' + it.next().done";
    assert_eq!(val(src), "3:true:true");
}

#[test]
fn generator_normal_resume_inside_try_still_works() {
    let src = "function* g() { try { var a = yield 1; var b = yield a + 1; return b * 2 } finally { } }
        var it = g(); [it.next().value, it.next(10).value, JSON.stringify(it.next(4))].join()";
    assert_eq!(val(src), "1,11,{\"value\":8,\"done\":true}");
}

#[test]
fn destructuring_closes_unfinished_iterators() {
    assert_eq!(with_iter("var a; [a] = iter(); log.join()"), "ret");
    assert_eq!(with_iter("var [a, b] = iter({ len: 1 }); log.length"), "0");
    assert_eq!(with_iter("var [...r] = iter({ len: 3 }); log.length + ':' + r.length"), "0:3");
}

#[test]
fn destructuring_errors_close_with_the_original_error() {
    assert_eq!(with_iter("try { var [a = (() => { throw 'dflt' })()] = iter({ len: 0 }); } catch (e) { log.push(e) } log.join()"), "dflt");
    assert_eq!(with_iter("try { [{}.x.y] = iter(); } catch (e) { log.push(e.constructor.name) } log.join()"), "ret,TypeError");
    assert_eq!(with_iter("try { [{}.x.y] = iter({ retThrows: true }); } catch (e) { log.push(e.constructor.name) } log.join()"), "ret,TypeError");
}

#[test]
fn destructuring_does_not_call_next_after_done() {
    let src = "var calls = 0; var it = { [Symbol.iterator]() { return this; }, next() { calls++; return { done: true }; } };
        var [a, b, c] = it; calls";
    assert_eq!(val(src), "1");
}

#[test]
fn destructuring_next_errors_do_not_close() {
    assert_eq!(with_iter("try { var [a, b] = iter({ nextThrows: 2 }); } catch (e) { log.push(e) } log.join()"), "next");
}

#[test]
fn for_await_closes_on_break_return_and_throw() {
    let src = "var log = [];
        function ai() { return { [Symbol.asyncIterator]() { return { next() { return Promise.resolve({ value: 1, done: false }); }, return() { log.push('ret'); return Promise.resolve({}); } }; } }; }
        (async function () {
          for await (var x of ai()) break;
          try { for await (var x of ai()) throw 'b'; } catch (e) { log.push(e); }
          async function f() { for await (var x of ai()) return 3; }
          log.push(await f());
          function* g() { try { yield 1; } finally { log.push('gfin'); } }
          for await (var x of g()) break;
        })().then(() => { globalThis.out = log.join(); }, e => { globalThis.out = 'ERR ' + e; });";
    assert_eq!(async_val(src), "ret,ret,b,ret,3,gfin");
}

#[test]
fn for_await_break_rejects_a_non_object_return_result() {
    let src = "var log = [];
        var bad = { [Symbol.asyncIterator]() { return { next() { return { value: 1, done: false }; }, return() { return 5; } }; } };
        (async function () {
          try { for await (var x of bad) break; } catch (e) { log.push(e.constructor.name); }
          try { for await (var x of bad) throw 'keep'; } catch (e) { log.push(e); }
        })().then(() => { globalThis.out = log.join(); });";
    assert_eq!(async_val(src), "TypeError,keep");
}

#[test]
fn for_of_over_arrays_stays_correct() {
    assert_eq!(val("var s = 0; for (var [a, b] of [[1, 2], [3, 4]]) s += a * b; s"), "14");
    assert_eq!(val("var s = 0; for (const x of [1, 2, 3]) { if (x === 2) continue; s += x; } s"), "4");
    assert_eq!(val("var fns = []; for (let x of [1, 2]) fns.push(() => x); fns.map(f => f()).join()"), "1,2");
}
