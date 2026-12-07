//! End-to-end tests: parse, compile and run real programs.

use priti12::Vm;

/// Runs `src` and returns what it printed with `console.log`, one line per call.
fn out(src: &str) -> String {
    let mut vm = Vm::new();
    if let Err(e) = vm.eval(src) {
        panic!("script failed: {e}\n--- source ---\n{src}");
    }
    vm.console.join("\n")
}

/// The completion value of `src`, rendered for display.
fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

/// The uncaught error of `src`.
fn err(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => panic!("expected an error, got {}", vm.display(&v)),
        Err(e) => e,
    }
}

#[test]
fn arithmetic_and_numbers() {
    assert_eq!(val("1 + 2 * 3"), "7");
    assert_eq!(val("(1 + 2) * 3"), "9");
    assert_eq!(val("2 ** 10"), "1024");
    assert_eq!(val("7 % 3"), "1");
    assert_eq!(val("-7 % 3"), "-1");
    assert_eq!(val("0.1 + 0.2"), "0.30000000000000004");
    assert_eq!(val("1 / 0"), "Infinity");
    assert_eq!(val("1e21"), "1e+21");
    assert_eq!(val("123456789012345680000"), "123456789012345680000");
    assert_eq!(val("5 / 2 | 0"), "2");
    assert_eq!(val("-1 >>> 0"), "4294967295");
    assert_eq!(val("1 << 31"), "-2147483648");
    assert_eq!(val("(255).toString(16)"), "ff");
    assert_eq!(val("(3.14159).toFixed(2)"), "3.14");
    assert_eq!(val("Number('  42  ') + 1"), "43");
    assert_eq!(val("parseInt('0x1f')"), "31");
    assert_eq!(val("parseFloat('3.5px')"), "3.5");
    assert_eq!(val("typeof NaN"), "number");
}

#[test]
fn strings_and_coercion() {
    assert_eq!(val("'a' + 1 + 2"), "a12");
    assert_eq!(val("1 + 2 + 'a'"), "3a");
    assert_eq!(val("'5' * '2'"), "10");
    assert_eq!(val("[1, 2] + ''"), "1,2");
    assert_eq!(val("({}) + ''"), "[object Object]");
    assert_eq!(val("null == undefined"), "true");
    assert_eq!(val("null === undefined"), "false");
    assert_eq!(val("'1' == 1"), "true");
    assert_eq!(val("NaN == NaN"), "false");
    assert_eq!(val("'b' > 'a'"), "true");
    assert_eq!(val("`x=${1 + 1}!`"), "x=2!");
    assert_eq!(val("'héllo'.length"), "5");
    assert_eq!(val("'😀'.length"), "2");
    assert_eq!(val("'abc'[1]"), "b");
    assert_eq!(val("'a-b-c'.split('-').join('+')"), "a+b+c");
    assert_eq!(val("'  pad '.trim().padStart(5, '*')"), "**pad");
    assert_eq!(val("'Hello'.toUpperCase().slice(-3)"), "LLO");
    assert_eq!(val("'aXbXc'.replaceAll('X', '$&$&')"), "aXXbXXc");
    assert_eq!(val("'abc'.at(-1)"), "c");
}

#[test]
fn variables_and_scopes() {
    assert_eq!(val("var a = 1; { let a = 2; } a"), "1");
    assert_eq!(val("let x = 1; { let x = 2; x = 3; } x"), "1");
    assert_eq!(val("const c = 5; c * 2"), "10");
    assert_eq!(val("typeof undeclared"), "undefined");
    assert!(err("undeclared + 1").starts_with("ReferenceError"));
    assert!(err("const c = 1; c = 2").starts_with("TypeError"));
    assert!(err("{ x; let x = 1; }").starts_with("ReferenceError"));
    assert_eq!(val("function f() { return typeof g; function g() {} } f()"), "function");
    assert_eq!(val("hoisted(); function hoisted() { return 1 } hoisted()"), "1");
}

#[test]
fn functions_and_closures() {
    let src = "
        function counter() {
            let n = 0;
            return { inc: () => ++n, get: () => n };
        }
        const c = counter();
        c.inc(); c.inc(); c.inc();
        console.log(c.get());
        const add = (a) => (b) => a + b;
        console.log(add(2)(3));
        function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); }
        console.log(fact(10));
        const named = function inner(n) { return n ? inner(n - 1) + 1 : 0; };
        console.log(named(5), named.name, fact.length);
        function defaults(a, b = a * 2, ...rest) { return [a, b, rest.length]; }
        console.log(defaults(1).join(), defaults(1, 5, 7, 8).join());
        function args() { return arguments.length; }
        console.log(args(1, 2, 3));
    ";
    assert_eq!(out(src), "3\n5\n3628800\n5 inner 1\n1,2,0 1,5,2\n3");
}

#[test]
fn let_per_iteration_capture() {
    let src = "
        const fs = [];
        for (let i = 0; i < 3; i++) fs.push(() => i);
        console.log(fs.map(f => f()).join());
        const gs = [];
        for (var j = 0; j < 3; j++) gs.push(() => j);
        console.log(gs.map(g => g()).join());
    ";
    assert_eq!(out(src), "0,1,2\n3,3,3");
}

#[test]
fn this_and_methods() {
    let src = "
        const o = { x: 10, getX() { return this.x; }, arrow: () => typeof this };
        console.log(o.getX());
        const unbound = o.getX;
        console.log(unbound.call({ x: 7 }));
        console.log(o.getX.bind({ x: 3 })());
        function Point(x, y) { this.x = x; this.y = y; }
        Point.prototype.sum = function () { return this.x + this.y; };
        const p = new Point(2, 3);
        console.log(p.sum(), p instanceof Point, p.constructor === Point);
        console.log(Math.max.apply(null, [1, 9, 4]));
    ";
    assert_eq!(out(src), "10\n7\n3\n5 true true\n9");
}

#[test]
fn control_flow() {
    let src = "
        let s = '';
        outer: for (let i = 0; i < 3; i++) {
            for (let j = 0; j < 3; j++) {
                if (j === 1) continue outer;
                if (i === 2) break outer;
                s += i + '' + j + ' ';
            }
        }
        console.log(s.trim());
        let k = 0;
        do { k++; } while (k < 5);
        console.log(k);
        function grade(n) {
            switch (true) {
                case n >= 90: return 'A';
                case n >= 80: return 'B';
                default: return 'C';
            }
        }
        console.log(grade(95), grade(85), grade(10));
        let fall = '';
        switch (2) { case 1: fall += 1; case 2: fall += 2; case 3: fall += 3; break; case 4: fall += 4; }
        console.log(fall);
    ";
    assert_eq!(out(src), "00 10\n5\nA B C\n23");
}

#[test]
fn exceptions_and_finally() {
    let src = "
        function f() {
            try { return 'try'; } finally { console.log('finally runs'); }
        }
        console.log(f());
        function g() {
            for (let i = 0; i < 5; i++) {
                try { if (i === 2) break; } finally { console.log('f' + i); }
            }
            return 'done';
        }
        console.log(g());
        try { null.x; } catch (e) { console.log(e instanceof TypeError, e.name); }
        try { throw new RangeError('bad'); } catch ({ message }) { console.log(message); }
        const r = (() => { try { throw 1; } catch { return 'caught'; } finally { } })();
        console.log(r);
        class_like: try { throw { code: 42 }; } catch (e) { console.log(e.code); }
        function nested() {
            try { try { throw new Error('inner'); } finally { console.log('inner finally'); } }
            catch (e) { return e.message; }
        }
        console.log(nested());
    ";
    assert_eq!(out(src), "finally runs\ntry\nf0\nf1\nf2\ndone\ntrue TypeError\nbad\ncaught\n42\ninner finally\ninner");
    assert_eq!(err("throw new TypeError('boom')"), "TypeError: boom");
    assert_eq!(err("function r() { r(); } r()"), "RangeError: Maximum call stack size exceeded");
}

#[test]
fn destructuring_and_spread() {
    let src = "
        const { a, b: { c = 5 } = {}, ...rest } = { a: 1, d: 4, e: 5 };
        console.log(a, c, Object.keys(rest).join());
        const [x, , y = 9, ...zs] = [1, 2, undefined, 4, 5];
        console.log(x, y, zs.join());
        let p = 1, q = 2;
        [p, q] = [q, p];
        console.log(p, q);
        const merged = { ...{ m: 1 }, n: 2, ...null };
        console.log(JSON.stringify(merged));
        console.log(Math.max(...[3, 8, 1]), [...'abc'].join('|'));
        function sum(...n) { return n.reduce((s, v) => s + v, 0); }
        console.log(sum(...[1, 2], 3, ...[4]));
        for (const [k, v] of Object.entries({ u: 1, w: 2 })) console.log(k + '=' + v);
    ";
    assert_eq!(out(src), "1 5 d,e\n1 9 4,5\n2 1\n{\"m\":1,\"n\":2}\n8 a|b|c\n10\nu=1\nw=2");
}

#[test]
fn objects_and_properties() {
    let src = "
        const o = { a: 1, ['b' + 1]: 2, get g() { return this.a * 100; }, set s(v) { this.a = v; } };
        o.s = 5;
        console.log(o.a, o.b1, o.g);
        const keys = [];
        for (const k in { z: 1, 2: 1, y: 1, 1: 1 }) keys.push(k);
        console.log(keys.join());
        delete o.a;
        console.log('a' in o, o.a);
        const frozen = Object.freeze({ v: 1 });
        frozen.v = 2;
        console.log(frozen.v);
        const proto = { hi() { return 'hi ' + this.name; } };
        const child = Object.create(proto);
        child.name = 'kid';
        console.log(child.hi(), Object.getPrototypeOf(child) === proto);
        Object.defineProperty(child, 'hidden', { value: 1, enumerable: false });
        console.log(Object.keys(child).join(), child.hidden);
    ";
    assert_eq!(out(src), "5 2 500\n1,2,z,y\nfalse undefined\n1\nhi kid true\nname 1");
}

#[test]
fn optional_chaining_and_nullish() {
    let src = "
        const o = { a: { b: () => 42 }, n: null, z: 0 };
        console.log(o?.a?.b(), o.n?.x, o.missing?.(), o.a.c?.d.e);
        console.log(o.n ?? 'default', o.z ?? 'default', o.z || 'falsy');
        let u;
        u ??= 7;
        u ||= 8;
        console.log(u);
    ";
    assert_eq!(out(src), "42 undefined undefined undefined\ndefault 0 falsy\n7");
}

#[test]
fn arrays() {
    let src = "
        const a = [5, 1, 10, 2];
        console.log(a.slice().sort().join(), a.slice().sort((x, y) => x - y).join());
        console.log(a.map(x => x * 2).filter(x => x > 4).join());
        console.log(a.indexOf(10), a.includes(2), a.find(x => x > 4), a.findIndex(x => x > 100));
        const b = [1, [2, [3, [4]]]];
        console.log(b.flat(Infinity).join(), b.flat().length);
        const c = [1, 2, 3, 4, 5];
        console.log(c.splice(1, 2, 'x').join(), c.join());
        c.length = 2;
        console.log(c.join(), c.length);
        const holes = [1, , 3];
        console.log(holes.length, 1 in holes, holes.join('-'));
        console.log(Array.from({ length: 3 }, (_, i) => i * i).join(), Array.isArray([]), [].concat([1], 2, [3]).join());
        console.log([3, 1, 2].reverse().join(), new Array(3).fill(0).join(), [1, 2, 3].at(-1));
    ";
    assert_eq!(out(src), "1,10,2,5 1,2,5,10\n10,20\n2 true 5 -1\n1,2,3,4 3\n2,3 1,x,4,5\n1,x 2\n3 false 1--3\n0,1,4 true 1,2,3\n2,1,3 0,0,0 3");
}

#[test]
fn json_round_trip() {
    let src = r#"
        const text = '{"a":[1,2,{"b":null}],"s":"q\\"\\n","t":true,"n":-1.5e2}';
        const v = JSON.parse(text);
        console.log(v.a[2].b, v.s.length, v.n);
        console.log(JSON.stringify(v));
        console.log(JSON.stringify({ x: [1, { y: 2 }] }, null, 2));
        console.log(JSON.stringify({ u: undefined, f() {}, d: new Date0() }));
        function Date0() { this.toJSON = () => 'date'; }
    "#;
    assert_eq!(
        out(src),
        "null 3 -150\n{\"a\":[1,2,{\"b\":null}],\"s\":\"q\\\"\\n\",\"t\":true,\"n\":-150}\n{\n  \"x\": [\n    1,\n    {\n      \"y\": 2\n    }\n  ]\n}\n{\"d\":\"date\"}"
    );
}

#[test]
fn errors_have_names_and_messages() {
    assert_eq!(val("new Error('x').toString()"), "Error: x");
    assert_eq!(val("String(new TypeError('t'))"), "TypeError: t");
    assert_eq!(val("Object.prototype.toString.call([])"), "[object Array]");
    assert!(err("undefined()").starts_with("TypeError"));
    assert!(err("({}).x.y").contains("Cannot read properties of undefined"));
}

#[test]
fn termination_budget() {
    let mut vm = Vm::new();
    vm.budget = 1_000_000;
    let e = vm.eval("while (true) {}").unwrap_err();
    assert!(e.contains("terminated"), "{e}");
    // A try/catch cannot swallow termination.
    let mut vm = Vm::new();
    vm.budget = 1_000_000;
    let e = vm.eval("try { for (;;) {} } catch (e) { 'swallowed' }").unwrap_err();
    assert!(e.contains("terminated"), "{e}");
}

#[test]
fn a_real_program() {
    let src = "
        function primes(limit) {
            const sieve = new Array(limit + 1).fill(true);
            sieve[0] = sieve[1] = false;
            for (let i = 2; i * i <= limit; i++) {
                if (!sieve[i]) continue;
                for (let j = i * i; j <= limit; j += i) sieve[j] = false;
            }
            return sieve.reduce((acc, isP, n) => (isP ? (acc.push(n), acc) : acc), []);
        }
        const ps = primes(50);
        console.log(ps.length, ps.slice(-3).join());
        const words = 'the quick brown fox jumps over the lazy dog the end'.split(' ');
        const freq = {};
        for (const w of words) freq[w] = (freq[w] || 0) + 1;
        const top = Object.entries(freq).sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1))[0];
        console.log(top.join(':'));
        const memo = new Map0();
        function Map0() { this.data = {}; }
        Map0.prototype.get = function (k) { return this.data[k]; };
        Map0.prototype.set = function (k, v) { this.data[k] = v; return this; };
        function fib(n) { if (n < 2) return n; let m = memo.get(n); if (m !== undefined) return m; m = fib(n - 1) + fib(n - 2); memo.set(n, m); return m; }
        console.log(fib(80));
    ";
    assert_eq!(out(src), "15 41,43,47\nthe:3\n23416728348467684");
}
