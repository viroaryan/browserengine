//! Round 47: classic scripts of 2 KB and more are compiled once per thread and reused (a
//! code cache). Every run must still behave as a fresh compile: its own inline caches, its
//! own function objects, and the realm it runs in, never state from an earlier run.

use priti12::{Value, Vm};

/// A script just over the cache's size floor, so it is cached.
fn big(body: &str) -> String {
    format!("{body}\n/*{}*/\n", "x".repeat(2100))
}

fn run_in_new_vm(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => vm.display(&other),
        Err(e) => format!("threw {e}"),
    }
}

#[test]
fn cached_script_runs_fresh_in_every_realm() {
    let src = big(r#"
        var counter = (typeof counter === 'number' ? counter : 0) + 1;
        function Point(x, y) { this.x = x; this.y = y; }
        Point.prototype.len = function () { return Math.sqrt(this.x * this.x + this.y * this.y); };
        Point.made = (Point.made || 0) + 1;
        var ps = []; for (var i = 0; i < 50; i++) ps.push(new Point(i, i + 1));
        var total = 0; for (var j = 0; j < ps.length; j++) total += ps[j].len();
        String([counter, Point.made, Math.round(total), typeof lazyLater, lazyLater(3)]);
        function lazyLater(n) { return n * 7; }
    "#);
    let first = run_in_new_vm(&src);
    assert_eq!(first, "1,1,1769,function,21");
    for _ in 0..3 {
        assert_eq!(run_in_new_vm(&src), first);
    }
}

#[test]
fn cached_script_twice_in_one_realm_sees_its_own_globals() {
    let src = big("var runs = (typeof runs === 'number' ? runs : 0) + 1; function f() { return runs; } String(f());");
    let mut vm = Vm::new();
    let a = vm.eval(&src).map(|v| vm.display(&v)).unwrap();
    let b = vm.eval(&src).map(|v| vm.display(&v)).unwrap();
    assert_eq!((a.as_str(), b.as_str()), ("1", "2"));
}

#[test]
fn syntax_errors_are_not_cached_as_success() {
    let bad = big("var x = ;");
    for _ in 0..2 {
        let r = run_in_new_vm(&bad);
        assert!(r.starts_with("threw") && r.contains("SyntaxError"), "got {r}");
    }
}

#[test]
fn different_sources_never_share_code() {
    let a = big("'first script'");
    let b = big("'second script'");
    assert_eq!(run_in_new_vm(&a), "first script");
    assert_eq!(run_in_new_vm(&b), "second script");
    assert_eq!(run_in_new_vm(&a), "first script");
}
