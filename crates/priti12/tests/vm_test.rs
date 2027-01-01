//! End-to-end tests: parse, compile and run real programs.

use priti12::{Value, Vm};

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

#[test]
fn classes_basics_and_accessors() {
    let src = "
        const key = 'dyn';
        class Point {
            constructor(x, y) { this.x = x; this.y = y; }
            get sum() { return this.x + this.y; }
            set scale(k) { this.x *= k; this.y *= k; }
            [key]() { return this.x * 10 + this.y; }
            static origin() { return new Point(0, 0); }
        }
        const p = new Point(2, 3);
        p.scale = 2;
        console.log(p.sum, p.dyn(), p instanceof Point, Point.name);
        console.log(Point.origin().sum, Object.keys(Point.prototype).length);
        const Named = class Inner { static who() { return Inner.name; } };
        console.log(Named.who(), typeof Inner);
    ";
    assert_eq!(out(src), "10 46 true Point\n0 0\nInner undefined");
    assert!(err("class A {} A();").starts_with("TypeError"));
    assert!(err("new A(); class A {}").starts_with("ReferenceError"));
}

#[test]
fn classes_inheritance_super_and_new_target() {
    let src = "
        class Animal {
            constructor(name) {
                this.name = name;
                this.ctor = new.target.name;
            }
            speak() { return this.name + ' makes a noise'; }
            get label() { return '[' + this.name + ']'; }
            static kind() { return 'animal'; }
        }
        class Dog extends Animal {
            constructor(name, breed) {
                super(name);
                this.breed = breed;
            }
            speak() { return super.speak() + ' -> woof (' + super.label + ')'; }
            static kind() { return super.kind() + ':dog'; }
        }
        class Puppy extends Dog {}
        const d = new Dog('Rex', 'Lab');
        const pup = new Puppy('Max', 'Pug');
        console.log(d.speak());
        console.log(d.ctor, pup.ctor, pup.breed, pup instanceof Animal, pup instanceof Dog);
        console.log(Dog.kind(), Puppy.kind());
        function fn() { return new.target ? new.target.name : 'call'; }
        console.log(fn(), new fn().constructor.name);
    ";
    assert_eq!(
        out(src),
        "Rex makes a noise -> woof ([Rex])\nDog Puppy Pug true true\nanimal:dog animal:dog\ncall fn"
    );
    // Derived constructor `this` TDZ, double `super()`, and primitive return errors.
    assert!(err("class A {} class B extends A { constructor() { this.x = 1; super(); } } new B();").starts_with("ReferenceError"));
    assert!(err("class A {} class B extends A { constructor() { super(); super(); } } new B();").starts_with("ReferenceError"));
    assert!(err("class A {} class B extends A { constructor() {} } new B();").starts_with("ReferenceError"));
    assert!(err("class A {} class B extends A { constructor() { return 42; } } new B();").starts_with("TypeError"));
    // Returning an explicit object from derived constructor without `super()` is allowed.
    assert_eq!(val("class A {} class B extends A { constructor() { return { ok: 7 }; } } new B().ok"), "7");
}

#[test]
fn classes_fields_and_static_blocks() {
    let src = "
        const log = [];
        let keyRuns = 0;
        function makeKey() { keyRuns++; return 'k' + keyRuns; }
        class Base {
            baseField = 10;
            [makeKey()] = 99;
            static s1 = (log.push('s1'), 1);
            static { log.push('blk1:' + this.s1); this.s2 = this.s1 + 2; }
            static s3 = (log.push('s3:' + this.s2), this.s2 + 3);
        }
        class Sub extends Base {
            subField = this.baseField + 5;
            constructor() {
                super();
                log.push('ctor:' + this.subField);
            }
        }
        const a = new Sub();
        const b = new Sub();
        console.log(a.k1, b.k1, keyRuns, a.subField);
        console.log(Base.s1, Base.s2, Base.s3, Sub.s3);
        console.log(log.join(','));
    ";
    assert_eq!(out(src), "99 99 1 15\n1 3 6 6\ns1,blk1:1,s3:3,ctor:15,ctor:15");
}

#[test]
fn classes_private_members_and_brands() {
    let src = "
        class Counter {
            #count = 0;
            static #instances = 0;
            constructor(start) {
                this.#count = start;
                Counter.#incInstances();
            }
            #bump(n) { this.#count += n; return this.#count; }
            get #doubled() { return this.#count * 2; }
            set #doubled(v) { this.#count = v / 2; }
            inc() { this.#count++; return this.#bump(1); }
            setDouble(v) { this.#doubled = v; return this.#doubled; }
            static #incInstances() { Counter.#instances++; }
            static total() { return Counter.#instances; }
            static isCounter(o) { return #count in o; }
        }
        const c1 = new Counter(10);
        const c2 = new Counter(1);
        console.log(c1.inc(), c1.setDouble(40), Counter.total());
        console.log(Counter.isCounter(c1), Counter.isCounter({}), Object.keys(c1).length);
        // Brand isolation across two evaluations of the same class expression.
        function makeBox() { return class { #v = 5; read(o) { return o.#v; } }; }
        const B1 = makeBox(), B2 = makeBox();
        const x1 = new B1(), x2 = new B2();
        let caught = '';
        try { x1.read(x2); } catch (e) { caught = e.name; }
        console.log(x1.read(x1), caught);
    ";
    assert_eq!(out(src), "12 40 2\ntrue false 0\n5 TypeError");
}

#[test]
fn regexp_matching_and_string_methods() {
    let src = r#"
        // Basic test, exec, flags, lastIndex, sticky, case-insensitive, multiline, dotAll
        const r = /(\w+)=(\d+)/g;
        const pairs = [];
        let m;
        while ((m = r.exec('a=1 b=22 c=333')) !== null) {
            pairs.push(m[1] + ':' + m[2] + '@' + m.index);
        }
        console.log(pairs.join(' '), r.lastIndex);
        console.log(/hello/i.test('HeLLo'), /^bar/m.test('foo\nbar'), /a.b/.test('a\nb'), /a.b/s.test('a\nb'));

        // Lazy quantifiers, backreferences, named groups, lookahead & lookbehind
        console.log('<b>x</b><b>y</b>'.match(/<b>.*?<\/b>/g).join('|'));
        const nm = '2026-12-07'.match(/(?<y>\d{4})-(?<m>\d{2})-(?<d>\d{2})/);
        console.log(nm.groups.y, nm.groups.m, nm.groups.d);
        console.log(/(a+)\1/.test('aaaa'), /(?<w>\w+)-\k<w>/.test('hi-hi'), /(?<w>\w+)-\k<w>/.test('hi-yo'));
        console.log('foo1 bar2 foo3'.match(/foo(?=\d)/g).length, 'a1 b2'.match(/(?<=[a-z])\d/g).join(','));
        console.log('foo1 bar2'.match(/(?<!foo)\d/g).join(','));

        // Sticky flag
        const sy = /\d+/y;
        sy.lastIndex = 2;
        console.log(sy.exec('ab12cd')[0], sy.lastIndex, sy.exec('ab12cd'));

        // String.prototype.replace / replaceAll / split / search / matchAll
        console.log('John Smith'.replace(/(\w+)\s(\w+)/, '$2, $1'));
        console.log('2026-12'.replace(/(?<y>\d+)-(?<m>\d+)/, '$<m>/$<y>'));
        console.log('a1b22c333'.replace(/\d+/g, (m, off) => '[' + m + '@' + off + ']'));
        console.log('a1b2c'.split(/(\d)/).join('|'));
        console.log('hello world'.search(/wor/));
        const all = [...'x1 y2'.matchAll(/([a-z])(\d)/g)].map(x => x[1] + x[2]);
        console.log(all.join(','), Object.prototype.toString.call(/a/), new RegExp('ab', 'gi').toString());
    "#;
    assert_eq!(
        out(src),
        "a:1@0 b:22@4 c:333@9 0\ntrue true false true\n<b>x</b>|<b>y</b>\n2026 12 07\ntrue true false\n2 1,2\n2\n12 4 null\nSmith, John\n12/2026\na[1@1]b[22@3]c[333@6]\na|1|b|2|c\n6\nx1,y2 [object RegExp] /ab/gi"
    );
    assert!(err("new RegExp('[unterminated')").starts_with("SyntaxError"));
    assert!(err("new RegExp('a', 'gg')").starts_with("SyntaxError"));
    assert!(err("'abc'.replaceAll(/a/, 'x')").starts_with("TypeError"));
    assert!(err("'abc'.matchAll(/a/)").starts_with("TypeError"));
}

#[test]
fn promises_and_microtask_ordering() {
    let src = "
        const log = [];
        log.push('sync1');
        const chain = Promise.resolve(10)
            .then(v => { log.push('t1:' + v); return v * 2; })
            .then(v => { log.push('t2:' + v); throw 'boom'; })
            .catch(e => { log.push('catch:' + e); return 99; })
            .finally(() => { log.push('fin'); })
            .then(v => log.push('end:' + v));
        queueMicrotask(() => log.push('micro'));
        log.push('sync2');
        const pAll = Promise.all([Promise.resolve(1), 2, new Promise(r => r(3))])
            .then(a => log.push('all:' + a.join(',')));
        const pSet = Promise.allSettled([Promise.resolve('ok'), Promise.reject('no')])
            .then(a => log.push('settled:' + a.map(x => x.status + '=' + (x.value ?? x.reason)).join('|')));
        const pRace = Promise.race([Promise.resolve('fast'), new Promise(() => {})])
            .then(v => log.push('race:' + v));
        const pAny = Promise.any([Promise.reject('e1'), Promise.resolve('win'), Promise.reject('e2')])
            .then(v => log.push('any:' + v));
        const pAnyE = Promise.any([Promise.reject('a'), Promise.reject('b')])
            .catch(e => log.push('anyErr:' + e.name + ':' + e.errors.join(',')));
        const { promise, resolve } = Promise.withResolvers();
        const pWr = promise.then(v => log.push('wr:' + v));
        resolve('yes');
        Promise.all([chain, pAll, pSet, pRace, pAny, pAnyE, pWr]).then(() => console.log(log.join(';')));
    ";
    let res = out(src);
    assert!(res.starts_with("sync1;sync2;t1:10;micro;"), "{res}");
    assert!(res.contains("t2:20;"), "{res}");
    assert!(res.contains("catch:boom;"), "{res}");
    assert!(res.contains("fin;"), "{res}");
    assert!(res.contains("end:99"), "{res}");
    assert!(res.contains("all:1,2,3"), "{res}");
    assert!(res.contains("settled:fulfilled=ok|rejected=no"), "{res}");
    assert!(res.contains("race:fast"), "{res}");
    assert!(res.contains("any:win"), "{res}");
    assert!(res.contains("anyErr:AggregateError:a,b"), "{res}");
    assert!(res.contains("wr:yes"), "{res}");
}

#[test]
fn generators_yield_and_delegation() {
    let src = "
        function* range(n) {
            for (let i = 0; i < n; i++) yield i * i;
        }
        console.log([...range(5)].join(','));

        // Two-way communication via .next(val)
        function* accum() {
            let total = 0;
            while (true) {
                const add = yield total;
                if (add === null) return total;
                total += add;
            }
        }
        const g = accum();
        console.log(g.next().value, g.next(10).value, g.next(5).value, g.next(null).value, g.next().done);

        // yield* delegation with return value and .next forwarding
        function* inner() {
            const x = yield 'a';
            yield 'b:' + x;
            return 42;
        }
        function* outer() {
            const r = yield* inner();
            yield 'ret:' + r;
            yield* [1, 2];
        }
        const o = outer();
        console.log(o.next().value, o.next('hi').value, o.next().value, o.next().value, o.next().value, o.next().done);

        // generator.throw caught inside try/catch, and generator.return
        function* catcher() {
            try {
                yield 1;
                yield 2;
            } catch (e) {
                yield 'caught:' + e;
            }
        }
        const c = catcher();
        console.log(c.next().value, c.throw('oops').value, c.next().done);
        const r2 = range(10);
        console.log(r2.next().value, r2.return(99).value, r2.next().done);
    ";
    assert_eq!(
        out(src),
        "0,1,4,9,16\n0 10 15 15 true\na b:hi ret:42 1 2 true\n1 caught:oops true\n0 99 true"
    );
    assert!(err("function* g() {} new g();").starts_with("TypeError"));
}

#[test]
fn async_await_and_error_handling() {
    let src = "
        const trace = [];
        async function doubleLater(x) {
            trace.push('enter:' + x);
            const v = await Promise.resolve(x);
            const plain = await 1;
            return v * 2 + plain - 1;
        }
        async function failing() {
            await Promise.resolve();
            throw new Error('bad');
        }
        class Service {
            async compute(n) {
                const a = await doubleLater(n);
                let recovered = '';
                try {
                    await failing();
                } catch (e) {
                    recovered = e.message;
                } finally {
                    trace.push('finally');
                }
                return a + ':' + recovered;
            }
        }
        const svc = new Service();
        const p = svc.compute(21);
        trace.push('after-call');
        p.then(res => console.log(res + ' | ' + trace.join(',')));
    ";
    assert_eq!(out(src), "42:bad | enter:21,after-call,finally");
    assert!(err("async function f() {} new f();").starts_with("TypeError"));
}

#[test]
fn symbols_well_known_hooks_and_tagged_templates() {
    let src = r#"
        const s1 = Symbol('a'), s2 = Symbol('a');
        console.log(typeof s1, s1 === s2, s1.description, String(s1), Symbol.for('k') === Symbol.for('k'), Symbol.keyFor(Symbol.for('k')), Symbol.keyFor(s1));

        // Symbol-keyed properties, `in`, `delete`, Object.getOwnPropertySymbols
        const obj = { [s1]: 10, a: 1 };
        obj[s2] = 20;
        console.log(obj[s1], obj[s2], s1 in obj, Object.keys(obj).length, Object.getOwnPropertySymbols(obj).length);
        delete obj[s2];
        console.log(s2 in obj);

        // Custom [Symbol.iterator]
        const range = {
            from: 1, to: 4,
            [Symbol.iterator]() {
                let cur = this.from, end = this.to;
                return { next() { return cur <= end ? { value: cur++, done: false } : { value: undefined, done: true }; } };
            }
        };
        console.log([...range].join(','));

        // [Symbol.toPrimitive], [Symbol.hasInstance], [Symbol.toStringTag]
        const box = {
            [Symbol.toPrimitive](hint) { return hint === 'number' ? 7 : 'box'; },
            [Symbol.toStringTag]: 'CustomBox',
        };
        console.log(+box, `${box}`, Object.prototype.toString.call(box));

        class Even { static [Symbol.hasInstance](x) { return typeof x === 'number' && x % 2 === 0; } }
        console.log(4 instanceof Even, 5 instanceof Even);

        // Tagged template literals with cooked + raw + method receiver
        const fmt = {
            prefix: '>>',
            tag(strings, ...vals) {
                return this.prefix + strings.raw[0] + '|' + strings[0].length + '|' + vals.join('+');
            }
        };
        console.log(fmt.tag`a\nb${10}c${20}`);
    "#;
    assert_eq!(
        out(src),
        "symbol false a Symbol(a) true k undefined\n10 20 true 1 2\nfalse\n1,2,3,4\n7 box [object CustomBox]\ntrue false\n>>a\\nb|3|10+20"
    );
    assert!(err("new Symbol()").starts_with("TypeError"));
    assert!(err("'' + Symbol()").starts_with("TypeError"));
    assert!(err("+Symbol()").starts_with("TypeError"));
}

#[test]
fn map_set_weakmap_weakset() {
    let src = "
        const k = { id: 1 };
        const m = new Map([['a', 1], [NaN, 2], [k, 3]]);
        m.set(-0, 'zero').set(NaN, 22);
        console.log(m.size, m.get(NaN), m.get(0), m.get(k), m.has('a'));
        console.log([...m.keys()].length, [...m].map(([x, y]) => String(x) + '=' + y).join(';'));
        m.delete('a');
        console.log(m.size, Object.prototype.toString.call(m));

        const g = Map.groupBy([1, 2, 3, 4], n => n % 2 === 0 ? 'even' : 'odd');
        console.log(g.get('even').join(','), g.get('odd').join(','));

        const s = new Set([1, 2, 2, NaN, NaN, -0, 0]);
        s.add(3);
        console.log(s.size, s.has(NaN), s.has(0), [...s].join(','));

        const wm = new WeakMap([[k, 'secret']]);
        const ws = new WeakSet([k]);
        console.log(wm.get(k), wm.has(k), wm.get(42), ws.has(k), ws.has(null));
        wm.delete(k); ws.delete(k);
        console.log(wm.has(k), ws.has(k));
    ";
    assert_eq!(
        out(src),
        "4 22 zero 3 true\n4 a=1;NaN=22;[object Object]=3;0=zero\n3 [object Map]\n2,4 1,3\n5 true true 1,2,NaN,0,3\nsecret true undefined true false\nfalse false"
    );
    assert!(err("new WeakMap().set('str', 1)").starts_with("TypeError"));
    assert!(err("new WeakSet().add(123)").starts_with("TypeError"));
}

#[test]
fn date_utc_iso_parse_and_getters_setters() {
    let src = "
        const d = new Date('2026-12-07T15:30:45.123Z');
        console.log(d.toISOString(), d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds());
        const d2 = new Date(Date.UTC(2024, 1, 29, 0, 0, 0));
        console.log(d2.toISOString(), d2.toUTCString());
        const off = new Date('2026-12-07T18:30:00+05:30');
        console.log(off.toISOString());
        d.setUTCFullYear(2030, 0, 1);
        console.log(d.toISOString(), JSON.stringify({ d }), Date.now() > 1700000000000);
        const bad = new Date('not-a-date');
        console.log(Number.isNaN(bad.getTime()), bad.toJSON(), bad.toString());
    ";
    assert_eq!(
        out(src),
        "2026-12-07T15:30:45.123Z 2026 11 7 1 15 30 45 123\n2024-02-29T00:00:00.000Z Thu, 29 Feb 2024 00:00:00 GMT\n2026-12-07T13:00:00.000Z\n2030-01-01T15:30:45.123Z {\"d\":\"2030-01-01T15:30:45.123Z\"} true\ntrue null Invalid Date"
    );
    assert!(err("new Date(NaN).toISOString()").starts_with("RangeError"));
}

#[test]
fn gc_reclaims_cycles_closures_and_weak_collections() {
    let mut vm = Vm::new();
    let src = "
        // Keep a live closure and WeakMap key across heavy allocation churn.
        let keep = { tag: 'alive' };
        const wm = new WeakMap();
        const ws = new WeakSet();
        wm.set(keep, { secret: 777 });
        ws.add(keep);

        let sum = 0;
        for (let i = 0; i < 60000; i++) {
            // Cyclic garbage + temporary WeakMap/WeakSet entries + temporary closure contexts.
            const a = { n: i };
            const b = { ref: a };
            a.ref = b;
            wm.set(a, { tmp: i });
            ws.add(b);
            sum += a.n;
        }
        console.log(sum, keep.tag, wm.get(keep).secret, ws.has(keep));
    ";
    vm.eval(src).unwrap();
    vm.collect_garbage();
    assert_eq!(vm.console.join("\n"), "1799970000 alive 777 true");
    assert!(vm.heap.gc_collections >= 2, "expected multiple GC cycles, got {}", vm.heap.gc_collections);
    assert!(vm.heap.gc_freed_objects > 100_000, "expected >100k freed objects, got {}", vm.heap.gc_freed_objects);
    assert!(vm.heap.live_objects < 2_000, "expected low live object count, got {}", vm.heap.live_objects);

    // Host root pinning and release.
    let h = vm.new_host_object(42, None);
    vm.add_host_root(h);
    vm.collect_garbage();
    assert!(vm.heap.is_live(h));
    assert_eq!(vm.host_id(h), Some(42));
    vm.remove_host_root(h);
    vm.collect_garbage();
    assert!(!vm.heap.is_live(h));
}

#[test]
fn eval_function_constructor_and_uri_globals() {
    let res = out(
        r#"
        console.log(eval("2 + 3 * 4"), eval(99));
        let caught = "";
        try { eval("function ( {"); } catch (e) { caught = e.name; }
        console.log(caught);

        const mul = new Function("a", "b = 3", "return a * b;");
        console.log(mul(6), mul(6, 7));
        const sum = Function("a, b", "return a + b;");
        console.log(sum(10, 15));

        let inj = "";
        try { new Function("a) { return 1; } (function(b", "return 2;"); } catch (e) { inj = e.name; }
        console.log(inj);

        const u = "https://example.com/a b?q=hi&x=1#é";
        console.log(decodeURI(encodeURI(u)) === u);
        const c = "a=1&b=hello world/é";
        console.log(encodeURIComponent(c).includes("%26"), decodeURIComponent(encodeURIComponent(c)) === c);
        let uriErr = "";
        try { decodeURIComponent("%ZZ"); } catch (e) { uriErr = e.name; }
        console.log(uriErr);
        "#,
    );
    assert_eq!(res, "14 99\nSyntaxError\n18 42\n25\nSyntaxError\ntrue\ntrue true\nURIError");
}

#[test]
fn bigint_arithmetic_bitwise_comparisons_and_errors() {
    let res = out(
        r#"
        const big = 2n ** 128n;
        console.log(big.toString());
        console.log((big / 1000000000000000000000000000000n).toString(), (-7n / 2n).toString(), (-7n % 2n).toString());
        console.log((0xffn & 0x0fn).toString(16), (1n << 70n) >> 68n, (~0n).toString(), (-5n >> 1n).toString());
        console.log(typeof 1n, 1n == 1, 1n === 1, 1n < 1.5, 2n > 1.5, 9007199254740993n > 9007199254740992);
        console.log(BigInt("0xff").toString(), BigInt(42).toString(), Number(42n));
        console.log(BigInt.asIntN(8, 255n).toString(), BigInt.asUintN(8, -1n).toString());
        let x = 10n;
        const prev = x++;
        const next = ++x;
        console.log(prev.toString(), next.toString(), x.toString());

        const errs = [];
        for (const fn of [
            () => 1n + 1,
            () => +1n,
            () => 1n >>> 1n,
            () => 1n / 0n,
            () => 2n ** -1n,
            () => BigInt(1.5),
            () => new BigInt(1),
            () => JSON.stringify({ a: 1n }),
        ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
        }
        console.log(errs.join(","));
        "#,
    );
    assert_eq!(
        res,
        "340282366920938463463374607431768211456\n340282366 -3 -1\nf 4n -1 -3\nbigint true false true true true\n255 42 42\n-1 255\n10 12 12\nTypeError,TypeError,TypeError,RangeError,RangeError,RangeError,TypeError,TypeError"
    );
}

#[test]
fn array_buffer_dataview_and_typed_arrays() {
    let res = out(
        r#"
        const buf = new ArrayBuffer(16);
        const dv = new DataView(buf);
        dv.setUint32(0, 0x12345678, false);
        dv.setFloat64(8, 3.25, true);
        console.log(dv.getUint8(0).toString(16), dv.getUint32(0, false).toString(16), dv.getFloat64(8, true));
        console.log(ArrayBuffer.isView(dv), ArrayBuffer.isView(buf));

        const u8 = new Uint8Array(buf, 0, 4);
        console.log(u8[0].toString(16), u8[3].toString(16), ArrayBuffer.isView(u8));
        const sub = u8.subarray(1, 3);
        sub[0] = 0xaa;
        console.log(u8[1].toString(16), u8.slice(1, 3)[0].toString(16));

        const clamped = new Uint8ClampedArray([-10, 2.5, 3.5, 300]);
        console.log([...clamped].join(","));

        const nums = new Int32Array([10, 2, -5, 100, 1]);
        nums.sort();
        console.log(nums.join(","), nums.map(x => x * 2).reduce((a, b) => a + b, 0));

        const bi = new BigInt64Array([1n, -2n, (1n << 62n)]);
        console.log(bi.length, bi[1].toString(), bi.reduce((a, b) => a + b, 0n).toString());

        const b2 = buf.transfer(8);
        console.log(buf.detached, buf.byteLength, b2.byteLength, new Uint8Array(b2)[0].toString(16));
        "#,
    );
    assert_eq!(
        res,
        "12 12345678 3.25\ntrue false\n12 78 true\naa aa\n0,2,4,255\n-5,1,2,10,100 216\n3 -2 4611686018427387903\ntrue 0 8 12"
    );
}

#[test]
fn proxy_revocable_and_reflect_traps() {
    let res = out(
        r#"
        const log = [];
        const target = { a: 1, b: 2 };
        const p = new Proxy(target, {
            get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
            set(t, k, v, r) { log.push("set:" + String(k) + "=" + v); return Reflect.set(t, k, v, r); },
            has(t, k) { log.push("has:" + String(k)); return Reflect.has(t, k); },
            deleteProperty(t, k) { log.push("del:" + String(k)); return Reflect.deleteProperty(t, k); },
            ownKeys(t) { log.push("keys"); return Reflect.ownKeys(t); },
        });
        p.c = p.a + 9;
        const hasB = "b" in p;
        delete p.b;
        const ks = Object.keys(p);
        console.log(hasB, ks.join(","), p.c);
        console.log(log.join("|"));

        // Function apply & construct traps
        class Base { constructor(x) { this.x = x; } }
        const PBase = new Proxy(Base, {
            construct(T, args, nt) {
                const inst = Reflect.construct(T, [args[0] * 10], nt);
                inst.proxied = true;
                return inst;
            }
        });
        const inst = new PBase(7);
        console.log(inst.x, inst.proxied, inst instanceof Base);

        const pfn = new Proxy((a, b) => a + b, {
            apply(t, thisArg, args) { return Reflect.apply(t, thisArg, args) * 2; }
        });
        console.log(pfn(3, 4));

        // Revocable proxy
        const { proxy, revoke } = Proxy.revocable({ k: 42 }, {});
        console.log(proxy.k);
        revoke();
        let revErr = "";
        try { proxy.k; } catch (e) { revErr = e.name; }
        console.log(revErr);

        // Reflect.get with custom receiver
        const obj = { _v: 5, get v() { return this._v * 2; } };
        console.log(Reflect.get(obj, "v", { _v: 21 }));
        const trapProto = { inherited: 1 };
        const pForIn = new Proxy({ a: 1, hidden: 2 }, {
            ownKeys() { return ["a", "hidden"]; },
            getOwnPropertyDescriptor(t, k) {
                return k === "a" ? { value: t[k], enumerable: true, configurable: true } : { value: t[k], enumerable: false, configurable: true };
            },
            getPrototypeOf() { return trapProto; },
        });
        const forInOut = [];
        for (const k in pForIn) forInOut.push(k);
        console.log(forInOut.join(","));
        "#,
    );
    assert_eq!(
        res,
        "true a,c 10\nget:a|set:c=10|has:b|del:b|keys|get:c\n70 true true\n14\n42\nTypeError\n42\na,inherited"
    );
}

#[test]
fn async_generators_and_for_await_of() {
    let res = out(
        r#"
        async function* gen(n) {
            for (let i = 1; i <= n; i++) {
                const doubled = await Promise.resolve(i * 2);
                yield doubled;
            }
            return 99;
        }
        async function main() {
            const got = [];
            for await (const v of gen(4)) {
                got.push(v);
            }
            console.log("gen:" + got.join(","));

            const syncPromises = [Promise.resolve("a"), "b", Promise.resolve("c")];
            const got2 = [];
            for await (const s of syncPromises) {
                got2.push(s);
            }
            console.log("sync:" + got2.join(","));

            const g = gen(2);
            const r1 = await g.next();
            const r2 = await g.return(55);
            const r3 = await g.next();
            console.log(r1.value, r1.done, r2.value, r2.done, r3.done);
        }
        main();
        "#,
    );
    assert_eq!(res, "gen:2,4,6,8\nsync:a,b,c\n2 false 55 true true");
}

#[test]
fn es_modules_live_bindings_reexports_meta_and_dynamic_import() {
    let mut vm = Vm::new();
    vm.register_module(
        "/app/lib/counter.js",
        r#"
        export let count = 0;
        export function inc(by = 1) { count += by; return count; }
        export default "counter-default";
        export const metaUrl = import.meta.url;
        "#,
    );
    vm.register_module(
        "/app/lib/barrel.js",
        r#"
        export * from "./counter.js";
        export { default as counterName, count as currentCount } from "./counter.js";
        export * as ns from "./counter.js";
        "#,
    );
    vm.register_module(
        "/app/lazy.js",
        r#"
        export const answer = 42;
        "#,
    );
    let entry_ns = vm
        .eval_module(
            "/app/main.js",
            r#"
            import def, { count, inc, metaUrl } from "./lib/counter.js";
            import { counterName, currentCount, ns } from "./lib/barrel.js";

            const before = [def, counterName, count, currentCount, ns.count].join("|");
            inc(5);
            inc(2);
            const after = [count, currentCount, ns.count].join("|");

            let roErr = "";
            try { count = 100; } catch (e) { roErr = e.name; }

            export const summary = `${before} => ${after} (${roErr}) [${metaUrl}]`;
            export const myUrl = import.meta.url;

            globalThis.__dyn = "";
            (async () => {
                const mod = await import("./lazy.js");
                let miss = "";
                try { await import("./does-not-exist.js"); } catch (e) { miss = e.name; }
                globalThis.__dyn = mod.answer + ":" + miss;
            })();
            "#,
        )
        .unwrap();

    // Verify GC keeps evaluated module namespaces and live bindings alive.
    vm.collect_garbage();
    let summary = vm.get(&Value::Object(entry_ns), "summary").unwrap();
    let my_url = vm.get(&Value::Object(entry_ns), "myUrl").unwrap();
    let g = vm.global;
    let dyn_out = vm.get(&Value::Object(g), "__dyn").unwrap();

    assert_eq!(
        vm.display(&summary),
        "counter-default|counter-default|0|0|0 => 7|7|7 (TypeError) [/app/lib/counter.js]"
    );
    assert_eq!(vm.display(&my_url), "/app/main.js");
    assert_eq!(vm.display(&dyn_out), "42:TypeError");
}

#[test]
fn host_fn_closure_memory_cap_and_redos_protection() {
    use std::cell::RefCell;
    use std::rc::Rc;

    // 1. Closure-capturing HostFn (zero unsafe)
    let mut vm = Vm::new();
    let counter = Rc::new(RefCell::new(0i64));
    let c2 = Rc::clone(&counter);
    let g = vm.global;
    vm.define_host_fn(g, "addCount", 1, move |vm, _this, args, _nt| {
        let n = args.first().map(|v| vm.to_number(v)).transpose()?.unwrap_or(1.0) as i64;
        *c2.borrow_mut() += n;
        Ok(Value::Number(*c2.borrow() as f64))
    });
    let res = vm.eval("addCount(10) + addCount(32)").unwrap();
    assert_eq!(vm.display(&res), "52");
    assert_eq!(*counter.borrow(), 42);

    // 2. Heap memory cap stops runaway allocation with RangeError
    let mut bounded = Vm::new();
    bounded.max_live_objects = 5_000;
    let err = bounded
        .eval("const a = []; for (let i = 0; i < 50000; i++) a.push({ i }); a.length")
        .unwrap_err();
    assert!(err.contains("Memory limit exceeded"), "expected memory limit error, got: {err}");

    // 3. RegExp ReDoS step budget prevents catastrophic backtracking hang
    let start = std::time::Instant::now();
    // Without backreferences the linear-time engine takes over and gives the exact answer.
    let redos = vm.eval("try { /(a+)+b/.test('a'.repeat(35) + '!') } catch (e) { e.name + ': ' + e.message }").unwrap();
    assert_eq!(vm.display(&redos), "false");
    let caps = vm.eval("/((a+)+)b/.exec('a'.repeat(5000) + 'b')[2].length").unwrap();
    assert_eq!(vm.display(&caps), "5000");
    // With a backreference only the backtracker can run: it ends with a catchable
    // error instead of a silent (possibly wrong) "no match".
    let redos = vm.eval("try { /(a+)+\\1b/.test('a'.repeat(35) + '!') } catch (e) { e.name + ': ' + e.message }").unwrap();
    assert_eq!(vm.display(&redos), "RangeError: Maximum regular expression backtracking exceeded");
    // Ordinary patterns are unaffected.
    let ok = vm.eval("/(a+)+b/.test('aaab')").unwrap();
    assert_eq!(vm.display(&ok), "true");
    assert!(start.elapsed().as_secs_f64() < 2.0, "ReDoS took too long: {:?}", start.elapsed());
}

#[test]
fn object_rest_with_computed_keys() {
    let mut vm = Vm::new();
    let r = vm
        .eval(
            "let n = 0; const k = 'b'; \
             const { a, [k]: bee, ['c' + (++n)]: c1, ...rest } = { a: 1, b: 2, c1: 3, d: 4, e: 5 }; \
             [a, bee, c1, Object.keys(rest).join(), n].join('|')",
        )
        .unwrap();
    assert_eq!(vm.display(&r), "1|2|3|d,e|1");
}

#[test]
fn symbol_keys_work_with_has_own_property() {
    assert_eq!(val("var s = Symbol('k'); var o = {}; o[s] = 1; [o.hasOwnProperty(s), Object.prototype.propertyIsEnumerable.call(o, s)].join()"), "true,true");
}

#[test]
fn array_mutators_work_on_array_likes() {
    assert_eq!(val("var o = {length: 0}; Array.prototype.push.call(o, 'a', 'b'); Array.prototype.reverse.call(o); [o.length, o[0], o[1]].join()"), "2,b,a");
    assert_eq!(val("var o = {0: 3, 1: 1, 2: 2, length: 3}; Array.prototype.sort.call(o); [o[0], o[1], o[2]].join()"), "1,2,3");
}

#[test]
fn calling_a_non_function_names_the_callee() {
    assert!(err("var a = {b: {}}; a.b.c()").contains("a.b.c is not a function"));
    assert!(err("var x = 1; x()").contains("x is not a function"));
}

#[test]
fn number_precision_and_exponential() {
    assert_eq!(val("[(123.456).toPrecision(4), (0.00001234).toPrecision(2), (123456).toPrecision(2), (1e21).toExponential(), (123.456).toExponential(2)].join(' ')"), "123.5 0.000012 1.2e+5 1e+21 1.23e+2");
}

#[test]
fn prelude_built_ins_exist_and_are_not_enumerable() {
    assert_eq!(val("var n = 0; for (var k in []) n++; for (var k in {}) n++; for (var k in '') n++; n"), "0");
    assert_eq!(val("[1,2,3].with(1, 9).toSorted().toReversed().join()"), "9,3,1");
    assert_eq!(val("[...new Set([1,2]).union(new Set([2,3]))].join()"), "1,2,3");
    assert_eq!(val("[1,2,3,4].values().map(x => x * 2).filter(x => x > 2).toArray().join()"), "4,6,8");
    assert_eq!(val("Object.getOwnPropertyDescriptors({a: 1}).a.writable"), "true");
    assert_eq!(val("new Date(0).toString()"), "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)");
    assert_eq!(val("(1234567.891).toLocaleString()"), "1,234,567.891");
    assert_eq!(val("new Intl.NumberFormat('en-US', {style: 'currency', currency: 'USD'}).format(12.5)"), "$12.50");
    assert_eq!(val("escape('a b') + unescape('%41')"), "a%20bA");
}

#[test]
fn function_declarations_can_reassign_their_own_name() {
    // Babel's `_extends` / `_typeof` helpers rely on this.
    assert_eq!(val("(function () { 'use strict'; function r() { return r = function () { return 'b'; }, 'a'; } return r() + r(); })()"), "ab");
    assert_eq!(val("(function () { function r() { r = 1; return 0; } r(); return r; })()"), "1");
    // A named function expression's own name stays immutable.
    assert_eq!(val("(function () { var f = function r() { r = 5; return typeof r; }; return f(); })()"), "function");
    assert_eq!(err("(function () { 'use strict'; var f = function r() { r = 5; }; f(); })()"), "TypeError: Assignment to constant variable 'r'.");
}

#[test]
fn errors_carry_a_stack_with_function_names_and_lines() {
    let s = val("function foo() {\n  null.x;\n}\nfunction bar() { foo(); }\nvar s; try { bar(); } catch (e) { s = e.stack; } s");
    assert!(s.starts_with("TypeError: "), "{s}");
    assert!(s.contains("at foo (<anonymous>:2:3)"), "{s}");
    assert!(s.contains("at bar (<anonymous>:4:18)"), "{s}");
    assert_eq!(val("typeof new Error('x').stack"), "string");
    assert_eq!(val("Object.keys(new Error('x')).length"), "0");
    assert_eq!(val("var o = {}; Error.captureStackTrace(o); typeof o.stack"), "string");
}

#[test]
fn define_property_and_reflect_semantics() {
    assert_eq!(
        val(r#"
            function F() {}
            Object.defineProperty(F, 'prototype', { value: { tag: 9 } });
            const inst = new F();
            const o = {};
            Object.defineProperty(o, 'x', { value: 42, writable: true, configurable: false });
            Object.defineProperty(o, 'x', { writable: false });
            o.x = 99;
            Object.defineProperty(o, 'n', { value: NaN, writable: false, configurable: false });
            Object.defineProperty(o, 'n', { value: NaN });
            Object.defineProperty(o, 'z', { value: -0, writable: false, configurable: false });
            [
                inst.tag,
                o.x,
                Reflect.defineProperty(o, 'n', { value: NaN }),
                Reflect.defineProperty(o, 'n', { value: 1 }),
                Reflect.defineProperty(o, 'z', { value: -0 }),
                Reflect.defineProperty(o, 'z', { value: +0 })
            ].join(',')
        "#),
        "9,42,true,false,true,false"
    );
}

#[test]
fn intl_constructors_work_without_new() {
    assert_eq!(
        val(r#"
            const nf = Intl.NumberFormat('en-US');
            const nfNew = new Intl.NumberFormat('en-US');
            const dtf = Intl.DateTimeFormat('en-US');
            const col = Intl.Collator('en');
            [
                nf.format(1234.5) === nfNew.format(1234.5),
                nf.format(1234.5),
                typeof dtf.format(new Date(0)),
                col.compare('a', 'b') < 0,
                col.compare('b', 'a') > 0
            ].join('|')
        "#),
        "true|1,234.5|string|true|true"
    );
}

#[test]
fn string_ropes_concat_slice_eq_and_host_boundary() {
    let mut vm = Vm::new();
    let g = vm.global;
    vm.define_host_fn(g, "echoRope", 1, |vm, _this, args, _nt| {
        let s = vm.to_string(&args[0])?;
        Ok(Value::String(s))
    });
    let res = vm.eval(r#"
        let s = '';
        for (let i = 0; i < 200000; i++) {
            s += (i & 1) ? 'ab' : 'cd';
        }
        const expected = 'cdab'.repeat(100000);
        const a = 'x'.repeat(50);
        const b = 'y'.repeat(50);
        const tpl = `${a}-${b}`;
        let small = '';
        for (let i = 0; i < 2000; i++) small += 'z';
        const echoed = echoRope(small);
        [
            s.length,
            s.slice(0, 4),
            s.slice(399996),
            s === expected,
            tpl.length,
            tpl[50],
            echoed.length,
            echoed === 'z'.repeat(2000)
        ].join(',')
    "#).expect("rope eval");
    assert_eq!(vm.display(&res), "400000,cdab,cdab,true,101,-,2000,true");
}

#[test]
fn polymorphic_ic_with_statement_and_unscopables() {
    assert_eq!(
        val(r#"
            function readSum(o) { return o.x + (o.y || 0); }
            const shapes = [
                { x: 1 },
                { a: 0, x: 2 },
                { b: 0, c: 0, x: 3, y: 4 },
                { d: 0, x: 5 },
                { e: 0, f: 0, x: 6, y: 1 }
            ];
            let sum = 0;
            for (let i = 0; i < 50; i++) {
                sum += readSum(shapes[i % shapes.length]);
            }
            const protoObj = { inherited: 10 };
            const childObj = Object.create(protoObj);
            childObj.own = 20;
            sum += readSum({ x: childObj.inherited, y: childObj.own });

            let x = 100;
            const scopeObj = {
                x: 999,
                y: 7,
                a: 1,
                [Symbol.unscopables]: { x: true }
            };
            let withRes = 0;
            with (scopeObj) {
                withRes = x + y;
                a = 8;
            }
            `${sum}|${withRes}|${scopeObj.a}`
        "#),
        "250|107|8"
    );
}

#[test]
fn regexp_bounded_wildcard_on_large_css_input() {
    assert_eq!(
        val(r#"
            const pad = '.a{color:red;margin:0;padding:0}'.repeat(1600);
            const css = pad + '#target{display:block;visibility:hidden;opacity:1}';
            const m = css.match(/.{0,80}visibility.{0,80}/g);
            [css.length > 50000, m ? m.length : 0, m ? m[0].includes('visibility:hidden') : false].join(',')
        "#),
        "true,1,true"
    );
}

#[test]
fn bigint_small_i64_boundaries_and_shifts() {
    assert_eq!(
        val(r#"
            const max64 = 9223372036854775807n;
            const min64 = -9223372036854775808n;
            [
                (max64 + 1n).toString(),
                (min64 - 1n).toString(),
                (1n << 62n).toString(),
                (1n << 63n).toString(),
                (1n << 64n).toString(),
                (-min64).toString(),
                max64 < (max64 + 1n),
                (max64 + 1n) > max64,
                0n === -0n,
                ((max64 + 1n) - 1n) === max64
            ].join(',')
        "#),
        "9223372036854775808,-9223372036854775809,4611686018427387904,9223372036854775808,18446744073709551616,9223372036854775808,true,true,true,true"
    );
}

#[test]
fn reentrant_getter_and_proxy_throw_range_error_instead_of_stack_overflow() {
    assert_eq!(
        val(r#"
            const results = [];
            const o = {};
            Object.defineProperty(o, 'x', { get() { return o.x; } });
            try { o.x; } catch (e) { results.push(e.name); }

            let p;
            p = new Proxy({}, { get(_t, k) { return Reflect.get(p, k); } });
            try { p.a; } catch (e) { results.push(e.name); }

            function f() { return f.call(null); }
            try { f(); } catch (e) { results.push(e.name); }
            results.join(',')
        "#),
        "RangeError,RangeError,RangeError"
    );
}

#[test]
fn huge_sparse_writes_raise_range_error_instead_of_aborting() {
    // Huge indices and lengths switch the array to sparse storage (no tens of gigabytes
    // allocated); only lengths past 2^32 - 1 are RangeErrors. Expected values from Node.
    assert_eq!(
        val(r#"
            var r = [];
            try { var a = []; a[2147483648] = 1; r.push(a.length); } catch (e) { r.push(e instanceof RangeError); }
            try { var b = []; b.length = 4294967295; r.push(b.length); } catch (e) { r.push(e instanceof RangeError); }
            try { r.push(new Array(4294967295).length); } catch (e) { r.push(e instanceof RangeError); }
            try { Array.prototype.slice.call({ length: 4294967296 }, 0); r.push('no'); } catch (e) { r.push(e instanceof RangeError); }
            try { Array.prototype.map.call({ length: 1e10 }, function (x) { return x; }); r.push('no'); } catch (e) { r.push(e instanceof RangeError); }
            try { var d = []; d.length = 4294967296; r.push('no'); } catch (e) { r.push(e instanceof RangeError); }
            var c = []; c[5] = 1;
            r.push(c.length);
            r.join(',')
        "#),
        "2147483649,4294967295,4294967295,true,true,true,6"
    );
}

#[test]
fn native_loops_over_huge_array_likes_respect_the_budget() {
    let mut vm = Vm::new();
    vm.budget = 2_000_000;
    let e = vm.eval("Array.prototype.indexOf.call({ length: 2 ** 53 - 1 }, 'x')").unwrap_err();
    assert!(e.contains("ran too long"), "got: {e}");
}

#[test]
fn module_importing_itself_resolves_to_the_cached_module() {
    // `./a.js` importing `./a.js` used to resolve to `././a.js`, load itself again and
    // recurse until the Rust stack overflowed.
    assert_eq!(priti12::vm::resolve_module_specifier(Some("./a.js"), "./a.js").as_ref(), "./a.js");
    assert_eq!(priti12::vm::resolve_module_specifier(Some("./x/../b/a.js"), "../c.js").as_ref(), "./c.js");
    assert_eq!(priti12::vm::resolve_module_specifier(Some("https://h.com/p/q/a.js"), "../b.js").as_ref(), "https://h.com/p/b.js");
}

#[test]
fn error_stacks_carry_columns() {
    let mut vm = Vm::new();
    let v = vm.eval("function f() { return new Error('x').stack; }\nvar s = f(); s").unwrap();
    let s = vm.display(&v);
    assert!(s.contains("at f (<anonymous>:1:"), "stack without a column: {s}");
}

/// A setter on the prototype that adds a *different* own property must not be cached as
/// "assigning `key` adds slot N": the cached path would skip the setter and write the value
/// into the other property (Lit reactive properties on archive.org did exactly this).
#[test]
fn setter_adding_other_property_is_not_cached_as_transition() {
    let src = r#"
        var P = {};
        var k = Symbol();
        Object.defineProperty(P, 'flag', {
            get() { return this[k]; },
            set(v) { this[k] = v; (this.changed ?? (this.changed = new Set)).add('flag'); },
        });
        function make() { var o = Object.create(P); o.a = 1; o.flag = false; return o; }
        var r = [];
        for (var i = 0; i < 4; i++) { var o = make(); r.push(typeof o.changed + ':' + o.flag); }
        r.join(' ');
    "#;
    assert_eq!(val(src), "object:false object:false object:false object:false");
}

#[test]
fn iterator_helpers_live_on_iterator_prototype_only() {
    let src = r#"
        var IP = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
        [IP === Iterator.prototype, IP !== Object.prototype, typeof ({}).forEach,
         [1, 2, 3].values().map(x => x * 2).toArray().join()].join(' ');
    "#;
    assert_eq!(val(src), "true true undefined 2,4,6");
}

#[test]
fn unhandled_rejection_is_reported_once_queue_drains() {
    let mut vm = Vm::new();
    vm.eval("Promise.reject(new TypeError('lost')); Promise.reject(1).catch(() => {});").unwrap();
    vm.run_jobs().unwrap();
    let reasons: Vec<String> = vm.unhandled_rejections.clone().iter().map(|v| vm.describe_error(v)).collect();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(reasons[0].contains("lost"));
}

/// GetTemplateObject: one frozen strings object per call site, reused on every evaluation.
#[test]
fn tagged_template_strings_are_cached_per_site_and_frozen() {
    let src = r#"
        function tag(s) { return s; }
        function f(x) { return tag`a${x}b`; }
        var a = f(1), b = f(2), g = s => s;
        [a === b, Object.isFrozen(a), Object.isFrozen(a.raw), Object.keys(a).join(),
         g`q` !== g`q`, a.raw.join('|')].join(' ');
    "#;
    assert_eq!(val(src), "true true true 0,1 true a|b");
}

#[test]
fn es2025_promise_try_error_is_error_and_regexp_escape() {
    let mut vm = Vm::new();
    vm.eval(
        r#"
        globalThis.__out = [];
        __out.push(Error.isError(new Error('x')), Error.isError(new TypeError('y')), Error.isError({}), Error.isError(null));
        const esc = RegExp.escape('a.b+c(1)?');
        __out.push(new RegExp('^' + esc + '$').test('a.b+c(1)?'), new RegExp('^' + esc + '$').test('axbxc1'));
        Promise.try((a, b) => a + b, 20, 22).then(v => __out.push('try:' + v));
        Promise.try(() => { throw new RangeError('boom'); }).catch(e => __out.push('err:' + Error.isError(e) + ':' + e.message));
        "#,
    ).unwrap();
    vm.run_jobs().unwrap();
    let out = vm.eval("__out.join(' ')").unwrap();
    let res = vm.display(&out);
    assert_eq!(res, "true true false false true false try:42 err:true:boom");
}

#[test]
fn es2023_change_array_by_copy_and_bottom_loop_ops() {
    let mut vm = Vm::new();
    let out = vm.eval(
        r#"
        const orig = [3, 1, , 2];
        const rev = orig.toReversed();
        const sorted = orig.toSorted((a, b) => (a ?? 99) - (b ?? 99));
        const spliced = orig.toSpliced(1, 2, 8, 9);
        const swapped = orig.with(-1, 42);
        let errName = '';
        try { orig.with(10, 0); } catch (e) { errName = e.name; }
        let sum = 0, j = 1;
        while (j <= 5) { sum += j; j++; }
        [
            orig.join('|'),
            rev.map(x => String(x)).join(','),
            sorted.map(x => String(x)).join(','),
            spliced.join(','),
            swapped.map(x => String(x)).join(','),
            errName,
            sum
        ].join(';')
        "#,
    ).unwrap();
    assert_eq!(
        vm.display(&out),
        "3|1||2;2,undefined,1,3;1,2,3,undefined;3,8,9,2;3,1,undefined,42;RangeError;15"
    );
}

#[test]
fn computed_member_call_preserves_this_and_callee_order() {
    let mut vm = Vm::new();
    let out = vm.eval(
        r#"
        const fns = [
            function(x) { return this.length + ':' + x; },
            function(x) { return (this[0] ? 'fn0' : 'no') + ':' + x * 2; },
        ];
        let acc = [];
        for (let i = 0; i < fns.length; i++) {
            acc.push(fns[i](10 + i));
        }
        acc.join('|')
        "#,
    ).unwrap();
    assert_eq!(vm.display(&out), "2:10|fn0:22");
}

#[test]
fn template_object_literals_and_set_prop_pop_preserve_semantics() {
    let mut vm = Vm::new();
    let out = vm.eval(
        r#"
        const objs = [];
        for (let i = 0; i < 4; i++) {
            const o = { a: i, b: i * 2, fn() {}, sh: i + 10 };
            const t = { a: i, b: i + 1, c: { d: i * 3 } };
            t.a += 5;
            t.b = 99;
            const dup = { x: 1, x: 2 };
            const protoObj = { __proto__: { inherited: 7 }, own: 3 };
            objs.push(t.a + ':' + t.b + ':' + t.c.d + ':' + dup.x + ':' + protoObj.inherited + ':' + protoObj.own + ':' + o.fn.name);
        }
        objs[0] + '|' + objs[3]
        "#,
    ).unwrap();
    assert_eq!(vm.display(&out), "5:99:0:2:7:3:fn|8:99:9:2:7:3:fn");
}

#[test]
fn pure_leaf_stateless_and_ascii_json_fast_paths_preserve_edge_cases() {
    let mut vm = Vm::new();
    let out = vm.eval(
        r#"
        const nums = [1, 2, 3, 4, 5, 6];
        const s1 = nums.map(x => x * 2).filter(x => x % 3 === 0).reduce((a, b) => a + b, 0);
        const mixed = [1, NaN, '2', -0, , 3];
        const s2 = mixed.map(x => x + 1).map(v => Number.isNaN(v) ? 'N' : String(v)).join(',');
        const str = 'alpha beta gamma alpha';
        const s3 = [
            str.indexOf('beta', 2),
            str.lastIndexOf('alpha'),
            str.startsWith('alpha'),
            str.endsWith('alpha'),
            str.split(' ').join('-').toUpperCase(),
            str.replaceAll('alpha', 'A')
        ].join('|');
        const parsed = JSON.parse('{"a":1,"a":2,"b":"x","c":[true,null]}');
        const s4 = parsed.a + ':' + parsed.b + ':' + parsed.c.length;
        s1 + '#' + s2 + '#' + s3 + '#' + s4
        "#,
    ).unwrap();
    assert_eq!(
        vm.display(&out),
        "18#2,N,21,1,,4#6|17|true|true|ALPHA-BETA-GAMMA-ALPHA|A beta gamma A#2:x:2"
    );
}

/// The `sort` fast path for `(a, b) => a - b` must keep recognising the comparator whatever
/// parameter prologue the compiler emits; a missed match silently makes numeric sorts ~3x slower.
#[test]
fn numeric_comparators_are_recognised_for_the_sort_fast_path() {
    fn sign_of(src: &str) -> Option<i8> {
        let program = priti12::parse_script(src).expect("parse");
        let code = priti12::compiler::compile_script(&program).expect("compile");
        code.functions[0].numeric_comparator_sign()
    }
    assert_eq!(sign_of("(x, y) => x - y"), Some(1));
    assert_eq!(sign_of("(x, y) => y - x"), Some(-1));
    assert_eq!(sign_of("function c(a, b) { return a - b; }"), Some(1));
    assert_eq!(sign_of("function c(a, b) { return b - a; }"), Some(-1));
    assert_eq!(sign_of("(x, y) => x + y"), None);
    assert_eq!(sign_of("(x, y) => x.v - y.v"), None);
    assert_eq!(sign_of("(y, x) => x - y"), Some(-1));
}

/// `f.apply(x, arguments)` skips the arguments object when `apply` is the intrinsic one; every
/// case here (overridden `apply`, non-callable targets, shadowed or captured `arguments`,
/// bound and native targets, generators) must behave exactly as with a real arguments object.
/// Expected output taken from Node.
#[test]
fn apply_with_arguments_matches_a_real_arguments_object() {
    let src = r#"var out = [];
function log(x) { out.push(String(x)); }
function sum() { var s = 0; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s + ":" + arguments.length; }
function w1() { return sum.apply(null, arguments); }
log(w1(1, 2, 3)); log(w1()); log(w1(5));
// this binding
var o = { k: 10, m: function () { return this.k + arguments.length; } };
function w2() { return o.m.apply(o, arguments); }
log(w2(1, 2));
// strict
function w3() { "use strict"; return (function () { return this; }).apply(undefined, arguments); }
log(w3(1));
// params reassigned: arguments unmapped here (strict)
function w4(a) { "use strict"; a = 99; return sum.apply(null, arguments); }
log(w4(1, 2));
// apply overridden on a function
function fake() {}
fake.apply = function (t, a) { return "fake:" + t + ":" + Object.prototype.toString.call(a) + ":" + a.length + ":" + a[0]; };
function w5() { return fake.apply("T", arguments); }
log(w5(7, 8));
// non-callable target
function w6() { try { return Function.prototype.apply.apply(5, arguments); } catch (e) { return e.constructor.name; } }
log(w6(1));
var nf = { apply: Function.prototype.apply };
function w7() { try { return nf.apply(null, arguments); } catch (e) { return e.constructor.name; } }
log(w7(1));
// constructor pattern (Class.create)
var Class = { create: function () { return function () { this.initialize.apply(this, arguments); }; } };
var P = Class.create(); P.prototype = { initialize: function (x, y) { this.x = x; this.y = y; } };
var p = new P(3, 4); log(p.x + p.y);
// arguments used elsewhere too -> normal path
function w8() { var a = arguments; return sum.apply(null, arguments) + "|" + a.length; }
log(w8(1, 2));
// arrow capturing arguments
function w9() { var f = () => arguments.length; return sum.apply(null, arguments) + "|" + f(); }
log(w9(4, 4, 4));
// apply via call chain receiver getter
var cnt = 0; var holder = { get fn() { cnt++; return sum; } };
function w10() { return holder.fn.apply(null, arguments) + "|" + cnt; }
log(w10(2, 3));
// extra args to apply is not this pattern
function w11() { return sum.apply(null, arguments, 1); }
log(w11(1, 1));
// shadowed arguments variable
function w12() { var arguments = [9, 9]; return sum.apply(null, arguments); }
log(w12(1));
function w13() { { let q = 1; } return sum.apply(null, arguments); }
log(w13(1, 2, 3, 4));
// error stack name / missing apply
var noApply = {};
function w14() { try { return noApply.apply(null, arguments); } catch (e) { return e.constructor.name; } }
log(w14());
// bound function target
var bsum = sum.bind(null, 100);
function w15() { return bsum.apply(null, arguments); }
log(w15(1));
// sloppy this coercion
function w16() { return (function () { return typeof this; }).apply(null, arguments); }
log(w16());
// native target
function w17() { return Math.max.apply(Math, arguments); }
log(w17(3, 9, 2));
// generator
function* g() { yield sum.apply(null, arguments); }
log(g(5, 6).next().value);
// async
async function af() { return sum.apply(null, arguments); }
out.join(" ");
"#;
    assert_eq!(val(src), "6:3 0:0 5:1 12 undefined 3:2 fake:T:[object Arguments]:2:7 TypeError TypeError 7 3:2|2 12:3|3 5:2|1 2:2 18:2 10:4 TypeError 101:2 object 9 11:2");
}

/// `this.x = local`, `return;` and implicit returns run as single fused instructions; the
/// fused forms must keep `this` checks, setters, frozen objects and derived constructors.
#[test]
fn fused_this_store_and_return_undefined_keep_semantics() {
    let src = r#"
        var out = [];
        function P(a, b) { this.a = a; this.b = b; }
        var p = new P(1, 2); out.push(p.a + p.b);
        function S(v) { this.v = v; }
        Object.defineProperty(S.prototype, "v", { set(x) { this.w = x * 10; }, configurable: true });
        out.push(new S(4).w, Object.keys(new S(4)).join());
        function F(v) { "use strict"; Object.freeze(this); try { this.v = v; } catch (e) { return e.name; } }
        out.push(F.call({}, 1));
        class B { constructor() { this.k = 1; } }
        class D extends B { constructor(x) { try { this.q = x; } catch (e) { out.push(e.name); } super(); this.q = x; } }
        out.push(new D(7).q);
        function r1() { return; } function r2() {} function* g() { return; }
        out.push(r1(), r2(), JSON.stringify(g().next()));
        async function af() { return; }
        out.push(af() instanceof Promise);
        out.join(" ");
    "#;
    assert_eq!(val(src), "3 40 w TypeError ReferenceError 7   {\"done\":true} true");
}

/// Promise-driven code (callbacks, no loops) only runs inside the job queue. The queue
/// must reclaim garbage between jobs, or a long chain runs out of memory although almost
/// nothing it allocates stays alive.
#[test]
fn promise_jobs_collect_garbage_between_jobs() {
    let mut vm = Vm::new();
    vm.max_live_objects = 60_000;
    let src = r#"
        var done = 0;
        function step(n) {
          if (n === 0) { done++; return; }
          Promise.resolve({ a: [n, n + 1], b: { c: n } }).then(function () { step(n - 1); });
        }
        for (var i = 0; i < 20; i++) step(2000);
        "started"
    "#;
    assert_eq!(vm.eval(src).map(|v| vm.display(&v)), Ok("started".to_string()));
    let r = vm.eval("done").map(|v| vm.display(&v));
    assert_eq!(r, Ok("20".to_string()));
}

/// Numbers past 2^53 from parseInt, Number() and literals are rounded correctly (nearest,
/// ties to even), not accumulated digit by digit.
#[test]
fn long_integer_strings_round_correctly() {
    let src = r#"
        [parseInt("ffff000000000000", 16), parseInt("18446462598732840000"), parseInt("123456789012345678901234567890"),
         Number("0x200000000000011"), 0x200000000000011, 0o20000000000000000041, 0b100000000000000000000000000000000000000000000000000011,
         parseInt("1fffffffffffff8", 16), parseInt("20000000000003", 16), parseInt("-0x10", 16), parseInt("777", 8), parseInt("zz", 36)].join(" ")
    "#;
    assert_eq!(
        val(src),
        "18446462598732840000 18446462598732840000 1.2345678901234568e+29 144115188075855900 144115188075855900 288230376151711800 9007199254740996 144115188075855870 9007199254740996 -16 511 1295"
    );
}

/// RegExp.lastMatch, $1..$9, leftContext and friends (the legacy RegExp statics every
/// browser has): updated by each match of a plain RegExp, unreadable after a subclass's.
#[test]
fn legacy_regexp_statics() {
    let src = r#"
        var o = [];
        o.push(RegExp.lastMatch === "", RegExp.input === "");
        /(\d+)-(\w+)/.test("ab 12-cd ef");
        o.push(RegExp.lastMatch, RegExp.$1, RegExp.$2, RegExp.$3 === "", RegExp.lastParen, RegExp.leftContext, RegExp.rightContext, RegExp["$_"]);
        "héllo wörld".replace(/ö(r)/, "x"); o.push(RegExp.leftContext, RegExp.rightContext, RegExp.$1);
        "a,b;c".split(/([,;])/); o.push(RegExp.lastMatch);
        /zz/.exec("abc"); o.push(RegExp.lastMatch);
        RegExp.input = 42; o.push(typeof RegExp.input);
        try { Object.getOwnPropertyDescriptor(RegExp, "lastMatch").get.call({}); } catch (e) { o.push(e.name); }
        class R extends RegExp {}
        new R("b").exec("abc");
        try { RegExp.lastMatch; } catch (e) { o.push("sub:" + e.name); }
        /c/.exec("abc"); o.push(RegExp.lastMatch);
        o.push(Object.keys(RegExp).length);
        var line = "10 print x"; /^[0-9]+/.test(line); o.push(+RegExp.lastMatch, RegExp.rightContext);
        o.join("|")
    "#;
    assert_eq!(val(src), "true|true|12-cd|12|cd|true|cd|ab | ef|ab 12-cd ef|héllo w|ld|r|;|;|string|TypeError|sub:TypeError|c|0|10| print x");
}

/// A pattern anchored with a leading `^` is tried at the start only; the tokenizer loop
/// that matches /^token/ against the rest of the source must stay linear and correct.
#[test]
fn anchored_patterns_only_match_at_the_start() {
    let src = r#"
        var o = [];
        o.push(/^ab/.test("xab"), /^ab/.test("abx"), /^a|b/.test("xb"), /^(a|b)c/.test("bc"), /^b/m.test("a\nb"));
        var g = /^a/g; g.lastIndex = 1; o.push(g.test("aa"), g.lastIndex);
        var y = /^a/y; y.lastIndex = 1; o.push(y.test("aa"));
        o.push("aXbX".replace(/^X|b/g, "-"), "xxx".split(/^x/).length, JSON.stringify("ab".match(/^(?:a)(b)/)));
        var src = "", n = 0; for (var i = 0; i < 4000; i++) src += "ident" + i + " = 42;\n";
        var s = src, tok;
        while (s.length) {
          if (tok = s.match(/^[a-z]+[0-9]*/)) n++;
          else if (tok = s.match(/^\s+/)) {}
          else if (tok = s.match(/^[0-9]+/)) n++;
          else tok = s.match(/^[=;]/);
          s = s.slice(tok[0].length);
        }
        o.push(n);
        o.join(" ")
    "#;
    assert_eq!(val(src), "false true true true true false 0 false aX-X 2 [\"ab\",\"b\"] 8000");
}

/// console.assert/count/time exist (frameworks and benchmarks call them) and never throw.
#[test]
fn console_namespace_methods() {
    let mut vm = Vm::new();
    let src = r#"
        console.assert(1 === 1, "no"); console.assert(false, "bad", 2); console.assert(0);
        console.count(); console.count("k"); console.count(); console.countReset(); console.count();
        console.time("t"); console.timeLog("nope"); console.timeEnd("t"); console.group("g"); console.groupEnd(); console.table([1]);
        typeof console.dir + typeof console.trace + typeof console.clear
    "#;
    let r = vm.eval(src).map(|v| vm.display(&v));
    assert_eq!(r, Ok("functionfunctionfunction".to_string()));
    let lines = vm.console.join("\n");
    assert!(lines.starts_with("Assertion failed: bad 2\nAssertion failed\ndefault: 1\nk: 1\ndefault: 2\ndefault: 1\nTimer 'nope' does not exist\nt: "), "{lines}");
}

/// Annex B.3.3 in eval code: block functions update the caller's var (or param), are not
/// hoisted when a `var` would clash with a lexical binding, and never in strict eval.
#[test]
fn annex_b_block_functions_in_eval() {
    let src = r#"
        var o = [];
        (function (f) { eval('o.push(typeof f); { function f() {} } o.push(typeof f);'); })(1);
        (function () { eval('{ function g() { return 1 } } o.push(typeof g);'); })();
        (function () { let h = 5; eval('{ function h() {} }'); o.push(h); })();
        (function () { eval('{ let k = 1; { function k() {} } } o.push(typeof k);'); })();
        (function () { 'use strict'; eval('{ function s() {} }'); o.push(typeof s); })();
        (0, eval)('{ function ig() { return "in"; } } function ig() { return "out"; }');
        o.push(ig());
        (function (p) { { function p() {} } o.push(typeof p); })(2);
        (function () { { function arguments() {} } o.push(typeof arguments); })();
        { function d() { return 1 } function d() { return 2 } }
        o.push(d());
        o.join(" ")
    "#;
    assert_eq!(val(src), "number function function 5 undefined undefined in number object 2");
}

/// `f() = v` calls `f` and throws a ReferenceError before evaluating `v` (sloppy code).
#[test]
fn call_expression_assignment_target_throws_at_runtime() {
    let src = r#"
        var calls = [];
        function f() { calls.push("f"); return {}; }
        function g() { calls.push("g"); return 1; }
        var r = [];
        try { f() = g(); } catch (e) { r.push(e.name); }
        try { f() += g(); } catch (e) { r.push(e.name); }
        try { f()++; } catch (e) { r.push(e.name); }
        try { for (f() of [1]) {} } catch (e) { r.push(e.name); }
        try { eval("f() &&= 1"); } catch (e) { r.push(e.name); }
        r.join(",") + " " + calls.join("")
    "#;
    assert_eq!(val(src), "ReferenceError,ReferenceError,ReferenceError,ReferenceError,SyntaxError ffff");
}

/// Global `var`s are not deletable, indirect-eval `var`s are, and indirect-eval
/// `let`/`const` stay local to that eval.
#[test]
fn global_var_bindings_and_indirect_eval_scoping() {
    let src = r#"
        var gv = 1;
        var a = Object.getOwnPropertyDescriptor(globalThis, "gv").configurable;
        (0, eval)("var ev = 2; let el = 3;");
        var b = Object.getOwnPropertyDescriptor(globalThis, "ev").configurable;
        [a, b, delete globalThis.gv, typeof gv, delete globalThis.ev, typeof ev, typeof el].join(" ")
    "#;
    assert_eq!(val(src), "false true false number true undefined undefined");
}

/// escape/unescape: ToString (Symbol throws), round trip, and no effect on RegExp statics.
#[test]
fn escape_unescape() {
    let src = r#"
        /zz/.test("azzb");
        var r = [escape("a b+é€"), unescape("%u20AC%41%zz%4"), unescape(escape("xሴ y"))];
        try { escape(Symbol()); } catch (e) { r.push(e.name); }
        r.push(RegExp.lastMatch);
        r.join("|")
    "#;
    assert_eq!(val(src), "a%20b+%E9%u20AC|€A%zz%4|x\u{1234} y|TypeError|zz");
}

#[test]
fn outer_direct_eval_with_nested_closures() {
    // A direct eval in an outer function must still see and update the locals of that
    // function, while nested closures (which have no eval of their own) keep plain locals.
    let src = r#"
        function outer() {
            var a = 1;
            function inner(x, y) { var t = x * y; return t + a; }
            var mk = function (k) { return function () { return k + a; }; };
            eval("a = 10; var b = 5;");
            var g = mk(2);
            return [inner(3, 4), g(), b, eval("typeof t")].join(",");
        }
        function deep() {
            var hidden = 7;
            function mid() { var z = 3; return eval("z + hidden"); }
            return mid();
        }
        outer() + "|" + deep()
    "#;
    assert_eq!(val(src), "22,12,5,undefined|10");
}

#[test]
fn frameless_element_reader_falls_back_correctly() {
    // Tiny `this[r][c]` / `a[i]` readers run without a frame only for plain dense-array
    // reads; holes, prototype elements, strings, objects and odd keys take the normal path.
    let src = r#"
        class M extends Array { get(r, c) { return this[r][c]; } }
        function g(a, i) { return a[i]; }
        const m = new M(); m.push([1, , 3]);
        Array.prototype[1] = "proto";
        const r = [m.get(0, 0), m.get(0, 1), m.get(0, 5), m.get(0, "2"), m.get.call("ab", 0, 0),
                   g({ 0: 9 }, 0), g([7], -0), g([7], 0.5), g(new Proxy([4], {}), 0)];
        delete Array.prototype[1];
        let t = 0; for (let i = 0; i < 1000; i++) t += g(m[0], 0) + m.get(0, 2);
        r.push(t);
        try { m.get(5, 0); } catch (e) { r.push(e.name); }
        r.join(",")
    "#;
    assert_eq!(val(src), "1,proto,,3,a,9,7,,4,4000,TypeError");
}


#[test]
fn absent_property_cache_invalidates() {
    // Reads of a missing property are cached per site; adding the key anywhere on the chain,
    // swapping a prototype, or reading through a proxy must all be seen.
    let src = r#"
class A { constructor() { this.x = 1; } }
class B extends A {}
const read = (o) => o.isThing;
const out = [];
const b = new B(); const c = new B();
for (let i = 0; i < 3; i++) out.push(read(b));
A.prototype.isThing = "onA";            // proto gains it
out.push(read(c));
delete A.prototype.isThing;
out.push(read(c));
Object.prototype.isThing = "onObj";     // top of chain gains it
out.push(read(b));
delete Object.prototype.isThing;
out.push(read(b));
Object.defineProperty(B.prototype, "isThing", { get() { return "getter"; }, configurable: true });
out.push(read(b));
delete B.prototype.isThing;
out.push(read(b));
Object.setPrototypeOf(B.prototype, { isThing: "newproto" });
out.push(read(b));
const n1 = Object.create(null), n2 = Object.create(null);
for (let i = 0; i < 3; i++) out.push(read(n1));
out.push(read(new Proxy(n2, { get: () => "trap" })));
const plain = {}; for (let i = 0; i < 3; i++) out.push(read(plain));
out.push(read(new Proxy({}, { get: () => "trap2" })));
const arr = []; for (let i = 0; i < 3; i++) out.push(read(arr));
Array.prototype.isThing = "arr"; out.push(read(arr)); delete Array.prototype.isThing;
function f() {} for (let i = 0; i < 3; i++) out.push(read(f));
Function.prototype.isThing = "fn"; out.push(read(f)); delete Function.prototype.isThing;
const d = { y: 1 }; for (let i = 0; i < 3; i++) out.push(read(d)); d.isThing = "own"; out.push(read(d));
out.join(",")
    "#;
    assert_eq!(val(src), ",,,onA,,onObj,,getter,,newproto,,,,trap,,,,trap2,,,,arr,,,,fn,,,,own");
}

#[test]
fn for_in_own_and_inherited_keys() {
    let src = r#"
        function P() { this.a = 1; }
        P.prototype.inh = 2;
        const o = new P(); o.b = 3; o[1] = 4; o[0] = 5;
        const r = []; for (const k in o) r.push(k);
        const q = { x: 1, y: 2 }; Object.defineProperty(q, "h", { value: 1, enumerable: false });
        const r2 = []; for (const k in q) r2.push(k);
        const s = Object.create({ shadow: 1, z: 2 }); Object.defineProperty(s, "shadow", { value: 0, enumerable: false });
        const r3 = []; for (const k in s) r3.push(k);
        const r4 = []; for (const k in [7, , 9]) r4.push(k);
        const r5 = []; for (const k in "ab") r5.push(k);
        [r, r2, r3, r4, r5].map(a => a.join("")).join("|")
    "#;
    assert_eq!(val(src), "01abinh|xy|z|02|01");
}

#[test]
fn objects_with_many_properties() {
    let src = r#"
function mk(n, pre) { var o = {}; for (var i = 0; i < n; i++) o[pre + i] = i; return o; }
var out = [];
var a = mk(130, "k"), b = mk(130, "k");
out.push(a.k0 + a.k129 + b.k128, Object.keys(a).length, Object.keys(a)[129]);
function rd(o) { return o.k5 + o.k129; }
var s = 0; for (var i = 0; i < 50; i++) s += rd(i % 2 ? a : b);
out.push(s);
var c = mk(300, "z"); out.push(c.z299, Object.keys(c).length, c.z1000);
var d = mk(200, "q"); delete d.q150; out.push(d.q150, d.q199, Object.keys(d).length, "q150" in d);
var e = mk(140, "w"); Object.defineProperty(e, "w135", { value: 7, writable: false });
e.w135 = 9; out.push(e.w135, Object.getOwnPropertyDescriptor(e, "w135").writable, e.w139);
var f = mk(170, "p"); Object.freeze(f); f.p1 = 100; out.push(f.p1, Object.isFrozen(f));
var g = mk(129, "r"); g.r0 = "x"; g.extra = 1; out.push(g.r0, g.extra, JSON.stringify(g).length);
var keys = []; for (var k in mk(135, "f")) keys.push(k); out.push(keys.length, keys[134]);
var h = Object.assign({}, mk(150, "y")); out.push(h.y149, Object.keys(h).length);
out.join(",");
    "#;
    assert_eq!(val(src), "257,130,k129,6700,299,300,,,199,199,false,7,false,139,1,true,x,1,1212,135,f134,149,150");
}

#[test]
fn many_big_objects_past_shape_budget() {
    // Enough distinct 250-key objects to use up the budget for big shapes; later ones
    // fall back to dictionary mode and must read and enumerate the same way.
    let src = r#"
        let ok = 0;
        for (let j = 0; j < 60; j++) {
            const o = {};
            for (let i = 0; i < 250; i++) o["p" + j + "_" + i] = i * j;
            if (o["p" + j + "_249"] === 249 * j && Object.keys(o).length === 250 && Object.keys(o)[200] === "p" + j + "_200") ok++;
        }
        ok
    "#;
    assert_eq!(val(src), "60");
}

#[test]
fn number_property_cache_invalidates() {
    let src = r#"
var out = [];
function rd(x) { return x.isVector4; }
function m(x) { return x.toFixed(1); }
for (var i = 0; i < 5; i++) { out.push(rd(i)); out.push(m(i + 0.25)); }
Number.prototype.isVector4 = "np";
out.push(rd(3));
delete Number.prototype.isVector4;
out.push(rd(3));
Object.prototype.isVector4 = "op";
out.push(rd(3));
delete Object.prototype.isVector4;
Object.defineProperty(Number.prototype, "isVector4", { get: function () { return typeof this + this; }, configurable: true });
out.push(rd(7), rd(8));
delete Number.prototype.isVector4;
out.push(rd(1));
var old = Number.prototype.toFixed;
Number.prototype.toFixed = function () { return "mine"; };
out.push(m(2));
Number.prototype.toFixed = old;
out.push(m(2));
function c(x) { return x.constructor === Number; }
out.push(c(1), c(2.5));
var nb = new Number(4); out.push(rd(nb), m(nb));
out.join(",");
    "#;
    assert_eq!(val(src), ",0.3,,1.3,,2.3,,3.3,,4.3,np,,op,object7,object8,,mine,2.0,true,true,,4.0");
}

#[test]
fn to_fixed_rounds_exact_ties_up() {
    let src = r#"[(0.25).toFixed(1),(1.25).toFixed(1),(2.5).toFixed(0),(1.005).toFixed(2),(1.45).toFixed(1),(0.125).toFixed(2),(8.345).toFixed(2),(1e21).toFixed(2),(-0.25).toFixed(1),(-0.0001).toFixed(2),(9.5).toFixed(0),(99.95).toFixed(1),(0.5).toFixed(0),(-1.5).toFixed(0),(123.456).toFixed(10),(0).toFixed(2),(-0).toFixed(1),(1e-10).toFixed(3),(999.995).toFixed(2),(0.000001).toFixed(100).length,(5e-324).toFixed(2),(4.35).toFixed(1),(1.0000000000000002).toFixed(20),(2**52+0.5).toFixed(0),(0.0625).toFixed(3),(10.5).toFixed(0)].join()"#;
    assert_eq!(val(src), "0.3,1.3,3,1.00,1.4,0.13,8.35,1e+21,-0.3,-0.00,10,100.0,1,-2,123.4560000000,0.00,0.0,0.000,1000.00,102,0.00,4.3,1.00000000000000022204,4503599627370496,0.063,11");
}

#[test]
fn repeated_slices_of_long_strings() {
    let src = r#"
var out = [];
var a = "abcdefghij".repeat(10);
var s = a; var n = 0; while (s.length > 0) { s = s.slice(7); n++; } out.push(n);
var u = "héllo wörld ✓ ".repeat(8) + "end";
var t = u; var parts = []; while (t.length > 3) { t = t.slice(5); parts.push(t.length, t.charCodeAt(0), t.indexOf("✓")); }
out.push(parts.join(":"));
var e = "😀ab😀cd".repeat(12);
var x = e.slice(1); out.push(x.length, x.slice(1).length, x.slice(1).codePointAt(0), /😀/u.test(x.slice(2)));
var y = e.slice(3, 60); out.push(y.length, y.slice(2, 40).length, y.slice(2, 40) === e.slice(5, 43));
var m = ("x".repeat(60) + "é").slice(10); out.push(m.length, m.slice(49), /^x+é$/.test(m), m.match(/é/).index);
var big = "a".repeat(100) + "b"; var r = big.slice(50); out.push(r.length, r.search(/b/), r.slice(-1), r.substring(10, 12));
out.join(",");
    "#;
    assert_eq!(val(src), "15,110:32:7:105:100:2:100:233:11:95:119:6:90:32:1:85:108:10:80:246:5:75:10003:0:70:108:9:65:114:4:60:32:13:55:111:8:50:108:3:45:104:12:40:32:7:35:100:2:30:233:11:25:119:6:20:32:1:15:108:10:10:246:5:5:10003:0:0:NaN:-1,95,94,97,true,57,38,true,51,xé,true,50,51,50,b,aa");
}

#[test]
fn private_fields_methods_and_accessors() {
    let src = r#"
var out = [];
class A { #x = 1; #y; static #s = 5; constructor(v) { this.#y = v; }
  get x() { return this.#x; } bump() { this.#x += 10; return ++this.#y; }
  #m() { return "m" + this.#x; } callM() { return this.#m(); }
  get #acc() { return this.#y * 2; } set #acc(v) { this.#y = v / 2; }
  useAcc(v) { var a = this.#acc; this.#acc = v; return a + ":" + this.#acc; }
  static s() { return A.#s++; } static has(o) { return #x in o; }
  static peek(o) { return o.#x; } }
class B { #x = "bx"; static peek(o) { return o.#x; } static has(o) { return #x in o; } }
var a = new A(3), b = new B();
out.push(a.x, a.bump(), a.x, a.callM(), a.useAcc(40), A.s(), A.s(), A.has(a), A.has(b), B.has(a), B.peek(b));
try { A.peek(b); } catch (e) { out.push(e.constructor.name); }
try { B.peek(a); } catch (e) { out.push(e.constructor.name); }
try { A.peek({}); } catch (e) { out.push(e.constructor.name); }
class Base { constructor(o) { return o; } }
class Stamp extends Base { #tag = "t"; static get(o) { return o.#tag; } }
var plain = {}; new Stamp(plain); out.push(Stamp.get(plain));
try { new Stamp(plain); } catch (e) { out.push(e.constructor.name); }
class C extends A { #x = "cx"; cx() { return this.#x; } }
var c = new C(1); out.push(c.cx(), c.x, A.has(c));
class D { #a = 0; #b = 0; #c = 0; #d = 0; #e = 0; run() { for (var i = 0; i < 1000; i++) { this.#a += i; this.#e = this.#a + this.#d; } return this.#e; } }
out.push(new D().run());
class RO { get #g() { return 1; } tryset() { try { this.#g = 2; } catch (e) { return e.constructor.name; } } }
out.push(new RO().tryset());
class WO { set #w(v) {} tryget() { try { return this.#w; } catch (e) { return e.constructor.name; } } }
out.push(new WO().tryget());
class M { #m() {} trywrite() { try { this.#m = 1; } catch (e) { return e.constructor.name; } } }
out.push(new M().trywrite());
var objs = []; for (var i = 0; i < 3; i++) { objs.push(new (class { #v = i; get v() { return this.#v; } })()); }
out.push(objs.map(o => o.v).join(""));
out.join(",");
    "#;
    assert_eq!(val(src), "1,4,11,m11,8:40,5,6,true,false,false,bx,TypeError,TypeError,TypeError,t,TypeError,cx,1,true,499500,TypeError,TypeError,TypeError,012");
}

#[test]
fn private_methods_shared_and_names_checked_early() {
    let src = r#"
var r = [];
class S { #m() { return 1; } get m() { return this.#m; } }
r.push(new S().m === new S().m);
class H { #v = 1; static #sm() { return "s"; } static call() { return H.#sm(); } }
r.push(H.call());
try { eval("class X { #a; #a; }"); } catch (e) { r.push(e.constructor.name); }
try { eval("class X { get #a() {} get #a() {} }"); } catch (e) { r.push(e.constructor.name); }
try { eval("class X { get #a() {} set #a(v) {} }"); r.push("ok"); } catch (e) { r.push(e.constructor.name); }
try { eval("class X { static get #a() {} set #a(v) {} }"); } catch (e) { r.push(e.constructor.name); }
try { eval("class X extends (o => o.#p) { #p; }"); } catch (e) { r.push(e.constructor.name); }
class Sup { hi() { return "hi"; } }
class Sub extends Sup { #m() { return super.hi(); } go() { return this.#m(); } }
r.push(new Sub().go());
r.join(",");
    "#;
    assert_eq!(val(src), "true,s,SyntaxError,SyntaxError,ok,SyntaxError,SyntaxError,hi");
}

#[test]
fn mapped_arguments_alias_parameters() {
    let src = r#"
var out = [];
function f(a){ a=2; return arguments[0] }
function g(a){ arguments[0]=3; return a }
function h(a,b){ var c = function(){ return a }; arguments[0]=7; b=9; return [c(), arguments[1], arguments.length].join('/') }
function d(a){ delete arguments[0]; arguments[0]=5; return a }
function e(a){ Object.defineProperty(arguments,'0',{value:4, writable:false}); a=6; return [a, arguments[0]].join('/') }
function x(a,a){ a=8; return [arguments[0],arguments[1]].join('/') }
function y(a,b){ b=1; return [arguments.length, arguments[1]].join('/') }
function z(a){ "use strict"; a=2; return arguments[0] }
function w(a){ Object.freeze(arguments); a=3; return [a, arguments[0]].join('/') }
function v(a){ Object.defineProperty(arguments,'0',{configurable:false}); a=2; return [arguments[0], Object.getOwnPropertyDescriptor(arguments,'0').value].join('/') }
function u(a){ var s=[].slice.call(arguments); a=5; return [s[0], [].slice.call(arguments)[0]].join('/') }
function t(a){ Object.defineProperty(arguments,'0',{get(){return 11}}); a=12; return [a, arguments[0]].join('/') }
function* gen(a){ a=4; yield arguments[0] }
function r(a, ...rest){ arguments[0]=1; return a }
function q(a=0){ arguments[0]=1; return a }
out.push(f(1), g(1), h(1,2), d(1), e(1), x(1,2), y(1), z(1), w(1), v(1), u(1), t(1), gen(1).next().value, r(3), q(3));
out.join(' ')
"#;
    assert_eq!(val(src), "2 3 7/9/2 1 6/4 1/8 1/ 1 3/1 2/2 1/5 12/11 4 3 3");
}

#[test]
fn early_errors_for_statement_positions_and_names() {
    let cases = [
        "if (1) async function f() {}",
        "if (1) function* g() {}",
        "while (0) l: function f() {}",
        "for (;;) a: b: function f() {}",
        "l: async function f() {}",
        "l: function* g() {}",
        "[...x,] = [1]",
        "for ([...x,] in {}) ;",
        "try {} catch (e) { let e; }",
        "try {} catch (e) { function e() {} }",
        "try {} catch ([x, x]) {}",
        "0_1",
        "function eval() { 'use strict'; }",
        "(function arguments() { 'use strict'; })",
        "class A { static 'constructor' = 1 }",
    ];
    let mut out = Vec::new();
    for c in cases {
        let src = format!("try {{ eval({c:?}); 'ok' }} catch (e) {{ e.constructor.name }}");
        out.push(val(&src));
    }
    assert!(out.iter().all(|r| r == "SyntaxError"), "{out:?}");
    let ok = "try { eval('l: function f() {} try {} catch (e) { var e; } var \\u0524\\u0800x = 1; 0.0_1') } catch (e) { e.constructor.name }";
    assert_eq!(val(ok), "0.01");
}

#[test]
fn compound_assignment_converts_key_once() {
    let src = r#"
var n = 0, k = { toString() { n++; return "a"; } }, o = { a: 1 };
o[k] += 1; o[k]++; o[k] ||= 5; o[k] &&= 7; o[k] ??= 9;
var a = [1, 2, 3]; for (var i = 0; i < 3; i++) a[i] *= 2;
var t;
try { var base = null; base[{ toString() { throw 1; } }] += 1; } catch (e) { t = e instanceof TypeError; }
[n, o.a, a.join(), t].join(" ")
"#;
    assert_eq!(val(src), "5 7 2,4,6 true");
}

#[test]
fn promise_species_and_then_lookups_see_changes() {
    // SpeciesConstructor and the resolve-time `then` lookup read inherited properties through
    // a shape cache; own properties, patched prototypes and replaced @@species must still win.
    let src = r#"var log=[];
class P2 extends Promise {}
var a = P2.resolve(1).then(x=>x); log.push(a instanceof P2);
var p = Promise.resolve(1); p.constructor = P2; log.push(p.then(x=>x) instanceof P2);
var q = Promise.resolve(1); log.push(q.then(x=>x) instanceof P2);
Promise.prototype.constructor = P2; log.push(Promise.resolve(2).then(x=>x) instanceof P2);
Promise.prototype.constructor = Promise;
Object.defineProperty(Promise.prototype, "constructor", {get(){ log.push("getter"); return Promise; }, configurable:true});
Promise.resolve(3).then(x=>x);
Object.defineProperty(Promise.prototype, "constructor", {value: Promise, writable:true, configurable:true});
var saved = Object.getOwnPropertyDescriptor(Promise, Symbol.species);
Object.defineProperty(Promise, Symbol.species, {get(){ log.push("species"); return P2; }, configurable:true});
log.push(Promise.resolve(4).then(x=>x) instanceof P2);
Object.defineProperty(Promise, Symbol.species, saved);
log.push(Promise.resolve(5).then(x=>x) instanceof P2);
var arr=[1,2,3]; log.push(arr.map(x=>x).constructor===Array);
log.join(" ");
"#;
    assert_eq!(val(src), "true true false true getter species true false true");
    let src = r#"var log=[];
var p = Promise.resolve(1);
Object.defineProperty(p, "then", {value: function(r){ log.push("own then"); r(5); }});
Promise.resolve().then(()=>p).then(v=>log.push("v"+v));
var q = Promise.resolve(2);
var saved = Promise.prototype.then;
Promise.prototype.then = function(a,b){ log.push("patched"); return saved.call(this,a,b); };
Promise.resolve().then(()=>q).then(v=>log.push("w"+v));
Promise.resolve().then(()=>{Promise.prototype.then = saved;});
Promise.resolve().then(()=>0).then(()=>0).then(()=>0).then(()=>0).then(()=>0).then(()=>0).then(()=>0).then(()=>{ console.log(log.join(" ")); });
"#;
    assert_eq!(out(src), "patched patched patched patched patched patched patched patched patched patched patched own then patched v5 w2");
}


#[test]
fn array_hole_and_append_writes_respect_spec() {
    // Writes into holes and at `length` take a fast path; prototype setters, read-only
    // inherited indices, proxies on the chain, a read-only length and non-extensible
    // arrays must still behave as a full [[Set]] (expected values from Node).
    let src = r#"var r=[];
var a=new Array(3); a[0]=1; a[3]=4; r.push(a.length, a.join());
var log="";
Object.defineProperty(Array.prototype,"1",{set(v){log+="AP"+v},configurable:true});
var b=new Array(3); b[1]=9; r.push(1 in b, log);
var c=[]; c[0]=1; c[1]=2; r.push(c.length, 1 in c, log);
delete Array.prototype[1];
Object.defineProperty(Object.prototype,"2",{value:7,writable:false,configurable:true});
var d=new Array(4); d[2]=5; r.push(d[2], d.hasOwnProperty(2));
var e=[1,2]; e[2]=3; r.push(e.hasOwnProperty(2));
delete Object.prototype[2];
var f=[1]; Object.defineProperty(f,"length",{writable:false}); f[1]=2; r.push(f.length, 1 in f);
var g=[1,,3]; Object.setPrototypeOf(g,new Proxy([], {set(t,k,v){log+="PX"+k; return true}})); g[1]=2; r.push(1 in g, log);
class M extends Array{}; var m=new M(); m[0]=1; m[1]=2; r.push(m.length, m instanceof M);
var h=[]; for (var i=0;i<5;i++) h[i]=i*i; r.push(h.join());
var t=[1,,3]; Object.preventExtensions(t); t[3]=1; t[1]=1; r.push(t.length, 1 in t);
r.join(" | ")"#;
    assert_eq!(
        val(src),
        "4 | 1,,,4 | true | AP9 | 1 | true | AP9AP2 | 7 | false | false | 1 | false | false | AP9AP2PX1 | 2 | true | 0,1,4,9,16 | 3 | false"
    );
    let src = r#"var r=[];
var a=[,1]; Object.preventExtensions(a); a[0]=5; r.push(0 in a, a[0]);
(function(){"use strict"; var a=[,1]; Object.preventExtensions(a); try{a[0]=5; r.push("nothrow", 0 in a)}catch(e){r.push(e.constructor.name)}})();
var s=[,1]; Object.seal(s); s[0]=5; r.push(0 in s);
r.join(" ")"#;
    assert_eq!(val(src), "false  TypeError false");
}

#[test]
fn element_reader_calls_fall_back_on_anything_unusual() {
    // `get(r, c) { return this[r][c] }` runs without a frame only for dense, in-range,
    // integer reads; holes, fractions, NaN, strings, proxies and prototype getters fall
    // back to the ordinary call (expected values from Node).
    let src = r#"class M extends Array { get(r,c){ return this[r][c]; } }
function g(a,i){ return a[i]; } function h(a){ return a[0]; } function k(a,i,j){return a[i][j][0]}
var m=new M(); m.push([1,2],[3,,5]);
var r=[m.get(0,1), m.get(1,1), m.get(1,2), m.get(-0,0)];
for (var q of [0.5,NaN,2,5]) { try { r.push(m.get(q,0)) } catch(e){ r.push(q+e.constructor.name) } }
r.push(g([7,8],1), g([7,8]), g("ab",1), h([{x:1}]).x, k([[["z"]]],0,0), g([1,2], "1"), g(new Proxy([4],{}),0));
Object.defineProperty(Array.prototype, 1, {get(){return "proto"}, configurable:true});
r.push(m.get(1,1)); delete Array.prototype[1];
var s=0; for (var i=0;i<100000;i++) s+=m.get(i&1,0); r.push(s);
r.join(" ")"#;
    assert_eq!(val(src), "2  5 1 0.5TypeError NaNTypeError 2TypeError 5TypeError 8  b 1 z 2 4 proto 200000");
}
