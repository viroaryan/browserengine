use super::a64::A64;
use super::masm::{Cond, F, FOp, IOp, Masm};
use super::x64::X64;

/// One instruction (or short fixed sequence) per macro-assembler method, emitted alone.
fn cases<M: Masm + Default>() -> Vec<(&'static str, Vec<u8>)> {
    fn one<M: Masm + Default>(f: impl FnOnce(&mut M)) -> Vec<u8> {
        let mut m = M::default();
        f(&mut m);
        m.finish()
    }
    vec![
        ("prologue", one::<M>(|m| m.prologue(1))),
        ("exit", one::<M>(|m| m.exit(0x301))),
        ("ld_f0_3", one::<M>(|m| m.ld(F::F0, 3))),
        ("ld_f2_300", one::<M>(|m| m.ld(F::F2, 300))),
        ("st_f1_7", one::<M>(|m| m.st(7, F::F1))),
        ("ld_imm_f1", one::<M>(|m| m.ld_imm(F::F1, 1.5))),
        ("fadd", one::<M>(|m| m.fbin(FOp::Add, F::F0, F::F1))),
        ("fsub", one::<M>(|m| m.fbin(FOp::Sub, F::F1, F::F2))),
        ("fmul", one::<M>(|m| m.fbin(FOp::Mul, F::F0, F::F2))),
        ("fdiv", one::<M>(|m| m.fbin(FOp::Div, F::F2, F::F0))),
        ("fneg", one::<M>(|m| m.fneg(F::F1))),
        ("call_f2", one::<M>(|m| m.call_f2(0x1122_3344_5566))),
        ("to_int32", one::<M>(|m| m.to_int32(0x1122_3344_5566))),
        ("spill", one::<M>(|m| m.spill_i0(2))),
        ("unspill", one::<M>(|m| m.unspill_i0(2))),
        ("mov_i1_i0", one::<M>(|m| m.mov_i1_i0())),
        ("and", one::<M>(|m| m.ibin(IOp::And))),
        ("or", one::<M>(|m| m.ibin(IOp::Or))),
        ("xor", one::<M>(|m| m.ibin(IOp::Xor))),
        ("shl", one::<M>(|m| m.ibin(IOp::Shl))),
        ("sar", one::<M>(|m| m.ibin(IOp::Sar))),
        ("shr", one::<M>(|m| m.ibin(IOp::Shr))),
        ("not", one::<M>(|m| m.inot())),
        ("i2f_signed", one::<M>(|m| m.i0_to_f0(true))),
        ("i2f_unsigned", one::<M>(|m| m.i0_to_f0(false))),
        ("budget_tick", one::<M>(|m| m.budget_tick(0x203))),
        ("jmp_back", one::<M>(|m| {
            let l = m.new_label();
            m.bind(l);
            m.jmp(l)
        })),
        ("dispatch", one::<M>(|m| {
            let l = m.new_label();
            m.bind(l);
            m.dispatch_resume(5, l)
        })),
        ("lt_true", one::<M>(|m| {
            let l = m.new_label();
            m.bind(l);
            m.br_cmp(F::F0, F::F1, Cond::Lt, true, l)
        })),
        ("eq_true", one::<M>(|m| {
            let l = m.new_label();
            m.bind(l);
            m.br_cmp(F::F0, F::F1, Cond::Eq, true, l)
        })),
        ("truthy", one::<M>(|m| {
            let l = m.new_label();
            m.bind(l);
            m.br_f0_truthiness(true, l)
        })),
    ]
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore]
fn dump_encodings() {
    for (n, b) in cases::<X64>() {
        println!("x64 {n}: {}", hex(&b));
    }
    for (n, b) in cases::<A64>() {
        println!("a64 {n}: {}", hex(&b));
    }
}

/// Expected bytes, each checked against LLVM's disassembler (`llvm-mc --disassemble`,
/// triples `x86_64` and `aarch64`) when the back ends were written.
const X64_EXPECTED: &[(&str, &str)] = &[
        ("prologue", "53 41 54 48 83 ec 08 48 89 fb 4c 8b a3 08 00 00 00"),
        ("exit", "b8 01 03 00 00 48 83 c4 08 41 5c 5b c3"),
        ("ld_f0_3", "f2 0f 10 83 18 00 00 00"),
        ("ld_f2_300", "f2 0f 10 93 60 09 00 00"),
        ("st_f1_7", "f2 0f 11 8b 38 00 00 00"),
        ("ld_imm_f1", "48 b8 00 00 00 00 00 00 f8 3f 66 48 0f 6e c8"),
        ("fadd", "f2 0f 58 c1"),
        ("fsub", "f2 0f 5c ca"),
        ("fmul", "f2 0f 59 c2"),
        ("fdiv", "f2 0f 5e d0"),
        ("fneg", "48 b8 00 00 00 00 00 00 00 80 66 48 0f 6e d8 66 0f 57 cb"),
        ("call_f2", "48 b8 66 55 44 33 22 11 00 00 ff d0"),
        ("to_int32", "f2 48 0f 2c c0 48 b9 00 00 00 00 00 00 00 80 48 39 c8 75 0c 48 b8 66 55 44 33 22 11 00 00 ff d0"),
        ("spill", "48 89 83 10 00 00 00"),
        ("unspill", "48 8b 83 10 00 00 00"),
        ("mov_i1_i0", "89 c1"),
        ("and", "21 c8"),
        ("or", "09 c8"),
        ("xor", "31 c8"),
        ("shl", "d3 e0"),
        ("sar", "d3 f8"),
        ("shr", "d3 e8"),
        ("not", "f7 d0"),
        ("i2f_signed", "f2 0f 2a c0"),
        ("i2f_unsigned", "89 c0 f2 48 0f 2a c0"),
        ("budget_tick", "49 ff cc 75 0d b8 03 02 00 00 48 83 c4 08 41 5c 5b c3"),
        ("jmp_back", "e9 fb ff ff ff"),
        ("dispatch", "81 fe 05 00 00 00 0f 84 f4 ff ff ff"),
        ("lt_true", "66 0f 2e c8 0f 87 f6 ff ff ff"),
        ("eq_true", "66 0f 2e c1 7a 06 0f 84 f4 ff ff ff"),
        ("truthy", "66 0f 57 db 66 0f 2e c3 0f 85 f2 ff ff ff"),
];

const A64_EXPECTED: &[(&str, &str)] = &[
        ("prologue", "fd 7b be a9 fd 03 00 91 f3 53 01 a9 f3 03 00 aa 74 06 40 f9"),
        ("exit", "20 60 80 52 f3 53 41 a9 fd 7b c2 a8 c0 03 5f d6"),
        ("ld_f0_3", "60 0e 40 fd"),
        ("ld_f2_300", "62 b2 44 fd"),
        ("st_f1_7", "61 1e 00 fd"),
        ("ld_imm_f1", "09 ff e7 d2 21 01 67 9e"),
        ("fadd", "00 28 61 1e"),
        ("fsub", "21 38 62 1e"),
        ("fmul", "00 08 62 1e"),
        ("fdiv", "42 18 60 1e"),
        ("fneg", "21 40 61 1e"),
        ("call_f2", "c9 ac 8a d2 89 68 a6 f2 49 24 c2 f2 20 01 3f d6"),
        ("to_int32", "00 00 78 9e e9 ff 9f d2 e9 ff bf f2 e9 ff df f2 e9 ff ef f2 1f 00 09 eb 80 00 00 54 09 00 f0 d2 1f 00 09 eb a1 00 00 54 c9 ac 8a d2 89 68 a6 f2 49 24 c2 f2 20 01 3f d6"),
        ("spill", "60 0a 00 f9"),
        ("unspill", "60 0a 40 f9"),
        ("mov_i1_i0", "e1 03 00 2a"),
        ("and", "00 00 01 0a"),
        ("or", "00 00 01 2a"),
        ("xor", "00 00 01 4a"),
        ("shl", "00 20 c1 1a"),
        ("sar", "00 28 c1 1a"),
        ("shr", "00 24 c1 1a"),
        ("not", "e0 03 20 2a"),
        ("i2f_signed", "00 00 62 1e"),
        ("i2f_unsigned", "00 00 63 1e"),
        ("budget_tick", "94 06 00 f1 a1 00 00 54 60 40 80 52 f3 53 41 a9 fd 7b c2 a8 c0 03 5f d6"),
        ("jmp_back", "00 00 00 14"),
        ("dispatch", "3f 14 00 71 e0 ff ff 54"),
        ("lt_true", "00 20 61 1e e4 ff ff 54"),
        ("eq_true", "00 20 61 1e e0 ff ff 54"),
        ("truthy", "08 20 60 1e 60 00 00 54 46 00 00 54 fd ff ff 17"),
];

fn check(got: Vec<(&'static str, Vec<u8>)>, want: &[(&str, &str)]) {
    assert_eq!(got.len(), want.len());
    for ((n, b), (wn, wb)) in got.iter().zip(want) {
        assert_eq!(n, wn);
        assert_eq!(hex(b), *wb, "encoding of {n}");
    }
}

#[test]
fn x64_encodings_match_llvm() {
    check(cases::<X64>(), X64_EXPECTED);
}

#[test]
fn a64_encodings_match_llvm() {
    check(cases::<A64>(), A64_EXPECTED);
}

// ---------------------------------------------------------------------------
// Running compiled code (only where the JIT is supported).

fn run_js(src: &str, jit: bool) -> String {
    super::set_enabled(Some(jit));
    let mut vm = crate::Vm::new();
    let out = match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => format!("ERROR {e}"),
    };
    super::set_enabled(None);
    out
}

/// Formats results so `-0`, `NaN` and the type all count.
const HARNESS: &str = r#"
var out = [];
var args = [[1, 2, 3], [0, -0, NaN], [2147483647, -1, 0.5], [1e300, -1e300, 7], [3.7, -2.2, 100], [-5, 4294967295, -2147483648]];
for (var k = 0; k < args.length; k++) {
  var r = f(args[k][0], args[k][1], args[k][2]);
  out.push(Object.is(r, -0) ? "-0" : typeof r + ":" + String(r));
}
var r1 = f(1);
out.push(typeof r1 + ":" + String(r1));
out.join(",")
"#;

fn same_both_ways(src: &str) -> bool {
    let full = format!("{src}\n{HARNESS}");
    let before = super::compiled_count();
    let off = run_js(&full, false);
    let on = run_js(&full, true);
    assert_eq!(off, on, "JIT and interpreter differ on:\n{src}");
    assert!(!off.starts_with("ERROR"), "{off}\n{src}");
    super::compiled_count() > before
}

#[test]
fn hand_written_functions_match_interpreter() {
    if !super::exec_mem::SUPPORTED {
        return;
    }
    let cases = [
        "function f(a, b, c) { return a + b * c; }",
        "function f(a, b, c) { return a % b; }",
        "function f(a, b, c) { return a ** b; }",
        "function f(a, b, c) { return -a * 0; }",
        "function f(a, b, c) { return a / b; }",
        "function f(a, b, c) { return (a | 0) + (b >>> 0) + (c >> 1) + (a << b) + (b ^ c) + ~a + (a & 0xff); }",
        "function f(a, b, c) { return a >>> b; }",
        "function f(a, b, c) { return a < b; }",
        "function f(a, b, c) { return a == b || b != c; }",
        "function f(a, b, c) { return !(a <= b) && c >= a; }",
        "function f(a, b, c) { return a === b; }",
        "function f(a, b, c) { return (a > b) === (b > c); }",
        "function f(a, b, c) { return (a > b) + (b > c); }",
        "function f(a, b, c) { let s = 0; for (let i = 0; i < 1000; i++) { s += i * a; } return s; }",
        "function f(a, b, c) { let s = 0, i = 0; while (i < 700) { i++; if (i % 3 == 0) continue; s -= i; } return s; }",
        "function f(a, b, c) { let s = 0; for (let i = 0; i < 300; i++) for (let j = 0; j < 300; j++) s = (s + i * j) % 1000003; return s; }",
        "function f(a, b, c) { let t = 0; let x = 27; while (x > 1) { if (x % 2 == 0) x = x / 2; else x = 3 * x + 1; t++; } return t; }",
        "function f(a, b, c) { let s = 0; do { s += 1.5; } while (s < 1000); return s; }",
        "function f(a, b, c) { let r = a > 0 ? a : -a; return r; }",
        "function f(a, b, c) { let x = a; x++; ++x; x--; return x--; }",
        "function f(a, b, c) { let x = 1; for (let i = 0; i < 40; i++) x = x * 3 % 65537; return x; }",
        "function f(a, b, c) { var u; return u; }",
        "function f(a, b, c) { let s = 0; for (let i = 0; i < 2000; i++) { if (i == 1000) return s; s += i; } return -1; }",
        "function f(a, b, c) { let s = 0; for (let i = 0; i < 50; i++) { let t = i * 2; s += t; } return s; }",
        "function f(a, b, c) { return a !== a; }",
        "function f(a, b, c) { return +a + -b; }",
        "function f(a, b, c) { let p = 1; for (let i = 1; i <= 25; i++) p *= i; return p; }",
    ];
    let mut compiled = 0;
    for c in cases {
        if same_both_ways(c) {
            compiled += 1;
        }
    }
    assert!(compiled >= cases.len() - 2, "only {compiled} of {} compiled", cases.len());
}

/// A small random generator (xorshift), so the fuzz test needs no dependencies.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

const VARS: &[&str] = &["x", "y", "z", "s"];
const LEAVES: &[&str] = &[
    "x", "y", "z", "s", "i", "a", "b", "c", "0", "-0", "1", "-1", "2", "0.5", "3", "7", "31", "32", "1e300", "-1e-300", "NaN",
    "Infinity", "-Infinity", "2147483647", "2147483648", "-2147483649", "4294967296",
];
const BIN: &[&str] = &["+", "-", "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>"];
const CMP: &[&str] = &["<", "<=", ">", ">=", "==", "!=", "===", "!=="];

fn leaf(r: &mut Rng) -> String {
    let l = r.pick(LEAVES);
    if l.starts_with('-') { format!("({l})") } else { l.to_string() }
}

fn expr(r: &mut Rng, d: u32) -> String {
    if d == 0 {
        return leaf(r);
    }
    match r.below(8) {
        7 => {
            let v = r.pick(VARS);
            let op = r.pick(&["++", "--"]);
            if r.below(2) == 0 { format!("({v}{op})") } else { format!("({op}{v})") }
        }
        0 | 1 => leaf(r),
        2 => format!("({}({}))", r.pick(&["-", "~", "+"]), expr(r, d - 1)),
        3 => format!("({} ? {} : {})", cond(r, d - 1), expr(r, d - 1), expr(r, d - 1)),
        _ => format!("({} {} {})", expr(r, d - 1), r.pick(BIN), expr(r, d - 1)),
    }
}

fn cond(r: &mut Rng, d: u32) -> String {
    match r.below(if d == 0 { 2 } else { 4 }) {
        0 => format!("({} {} {})", expr(r, d), r.pick(CMP), expr(r, d)),
        1 => format!("!({})", expr(r, d)),
        2 => format!("({} && {})", cond(r, d - 1), cond(r, d - 1)),
        _ => format!("({} || {})", cond(r, d - 1), cond(r, d - 1)),
    }
}

fn stmt(r: &mut Rng, d: u32) -> String {
    let v = r.pick(VARS);
    match r.below(if d == 0 { 5 } else { 7 }) {
        0 => format!("{v} = {};", expr(r, 3)),
        1 => format!("{v} += {};", expr(r, 2)),
        2 => format!("{v} -= {};", expr(r, 2)),
        3 => format!("{v}{};", r.pick(&["++", "--"])),
        4 => format!("{v} = ({v} * {}) % 1000;", expr(r, 1)),
        5 => format!("if ({}) {{ {} }} else {{ {} }}", cond(r, 2), stmt(r, d - 1), stmt(r, d - 1)),
        _ => format!("for (let j = 0; j < {}; j++) {{ {} }}", r.below(300), stmt(r, d - 1)),
    }
}

fn program(r: &mut Rng) -> String {
    let n = r.below(120);
    let body: Vec<String> = (0..1 + r.below(4)).map(|_| stmt(r, 2)).collect();
    let ret = match r.below(4) {
        0 => cond(r, 1),
        1 => String::new(),
        _ => expr(r, 3),
    };
    format!(
        "function f(a, b, c) {{\n  let x = a, y = b, z = c, s = 0, i = 0;\n  for (i = 0; i < {n}; i++) {{\n    {}\n  }}\n  return {ret};\n}}",
        body.join("\n    ")
    )
}

#[test]
fn random_functions_match_interpreter() {
    if !super::exec_mem::SUPPORTED {
        return;
    }
    let count = if cfg!(debug_assertions) { 100 } else if std::env::var_os("PRITI12_JIT_FUZZ_SHOW").is_some() { 60 } else { 1200 };
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut compiled = 0;
    let mut shown = 0;
    for _ in 0..count {
        let p = program(&mut r);
        if same_both_ways(&p) {
            compiled += 1;
        } else if shown < 6 && std::env::var_os("PRITI12_JIT_FUZZ_SHOW").is_some() {
            shown += 1;
            let program = crate::parser::parse_script(&p).expect("parses");
            let script = crate::compiler::compile_script(&program).expect("compiles");
            let code = &script.functions[0];
            let _ = super::analyze::analyze(code);
            let at = super::analyze::last_reject_ip();
            println!("not compiled (stopped at {at:?} {:?}):\n{p}\n{:?}", at.map(|i| code.code[i]), code.code);
        }
    }
    println!("{compiled} of {count} random programs compiled, all matched the interpreter");
    // The generator is built so that most programs are within tier 1.
    assert!(compiled * 2 > count, "only {compiled} of {count} programs compiled");
}

#[test]
fn budget_stops_a_compiled_infinite_loop() {
    if !super::exec_mem::SUPPORTED {
        return;
    }
    super::set_enabled(Some(true));
    let mut vm = crate::Vm::new();
    vm.budget = 200_000;
    let before = super::compiled_count();
    let r = vm.eval("function spin(n) { let s = 0; while (true) { s += n; } return s; } spin(1)");
    super::set_enabled(None);
    assert!(super::compiled_count() > before, "spin was not compiled");
    let e = r.expect_err("an endless loop must be stopped");
    assert!(e.contains("ran too long"), "{e}");
}

#[test]
fn rejects_functions_outside_tier_1() {
    for src in [
        "function f(o) { return o.x; }",
        "function f(a) { return a + 'x'; }",
        "function f(a) { return g(a); }",
        "function f(a) { try { return a; } catch (e) { return 0; } }",
        "function f(a) { return arguments.length; }",
        "function f(a) { return this; }",
        "function f(a) { let k = () => a; return k; }",
        "function f(a) { return a > 1 ? true : 2; }",
        "function* f(a) { return a; }",
    ] {
        let program = crate::parser::parse_script(src).expect(src);
        let script = crate::compiler::compile_script(&program).expect(src);
        let code = &script.functions[0];
        assert!(super::analyze::analyze(code).is_none(), "{src} must not be compiled");
    }
}

#[test]
fn self_recursion_and_mod_const_match_interpreter() {
    if !super::exec_mem::SUPPORTED {
        return;
    }
    let cases = [
        ("function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(20)", true),
        ("function sum(n) { return n <= 0 ? 0 : n + sum(n - 1); } sum(200)", true),
        ("function fact(n) { return n <= 1 ? 1 : n * fact(n - 1); } fact(12)", true),
        (
            "var g = function self(n) { return n <= 1 ? 1 : n + self(n - 1); }; g(40)",
            true,
        ),
        (
            "function f(n) { return n <= 0 ? 0 : n + f(n - 1); } var a = f(10); var orig = f; f = function(x) { return x * 10; }; a + orig(5)",
            false,
        ),
        (
            "function m(x) { return (x % 1) + ',' + (x % 7) + ',' + (x % 1000003) + ',' + (x % 2147483647); }\nfunction k(x) { return x % 1000003; }\nfunction k1(x) { return x % 1; }\nfunction kmax(x) { return x % 2147483647; }\n[0, -0, 1, -1, 7, -7, 15, -15, 1.5, -1.5, 4294967295, 4294967296, 5000000000, 9007199254740991, NaN, Infinity, -Infinity].map(x => [Object.is(k(x), -0) ? '-0' : k(x), Object.is(k1(x), -0) ? '-0' : k1(x), Object.is(kmax(x), -0) ? '-0' : kmax(x)].join('/')).join('|')",
            true,
        ),
    ];
    for (src, must_compile) in cases {
        let before = super::compiled_count();
        let off = run_js(src, false);
        let on = run_js(src, true);
        assert_eq!(off, on, "JIT and interpreter differ on:\n{src}");
        assert!(!off.starts_with("ERROR"), "{off}\n{src}");
        if must_compile {
            assert!(super::compiled_count() > before, "expected JIT compile for:\n{src}");
        }
    }

    // Infinite recursion must still deopt and throw RangeError just like the interpreter.
    let inf = "function inf(n) { return inf(n + 1); } try { inf(0); 'ok' } catch (e) { e.name }";
    assert_eq!(run_js(inf, false), "RangeError");
    assert_eq!(run_js(inf, true), "RangeError");
}

#[test]
fn osr_typed_array_loops_match_interpreter() {
    if !super::exec_mem::SUPPORTED {
        return;
    }
    let cases = [
        // Nested sieve over Uint8Array (both inner and outer loops compile via OSR).
        r#"function sieve(n) {
            const a = new Uint8Array(n + 1); let c = 0;
            for (let i = 2; i <= n; i++) { if (a[i]) continue; c++; for (let j = i * 2; j <= n; j += i) a[j] = 1; }
            return c;
        } sieve(5000)"#,
        // Float64Array init + nested dot product.
        r#"function dot(n) {
            const a = new Float64Array(n), b = new Float64Array(n);
            for (let i = 0; i < n; i++) { a[i] = i * 0.5; b[i] = (n - i) * 0.25; }
            let s = 0; for (let r = 0; r < 4; r++) for (let i = 0; i < n; i++) s += a[i] * b[i];
            return Math.round(s);
        } dot(2000)"#,
        // Int32Array, Uint32Array, Float32Array + wrapping/overflow values (NaN, Inf, >2^31).
        r#"function kinds() {
            const i32 = new Int32Array(600), u32 = new Uint32Array(600), f32 = new Float32Array(600), u8 = new Uint8Array(600);
            for (let i = 0; i < 600; i++) {
                i32[i] = i * 10000000 - 3000000000;
                u32[i] = i * 10000000;
                f32[i] = i * 0.3333333;
                u8[i] = i * 7 + (i === 500 ? NaN : i === 501 ? Infinity : 0);
            }
            let s = 0;
            for (let i = 0; i < 600; i++) s += i32[i] + u32[i] + f32[i] + u8[i];
            return Math.round(s);
        } kinds()"#,
        // Out-of-bounds read/write and negative/fractional index must deopt cleanly with exact JS semantics.
        r#"function oob() {
            const a = new Uint8Array(400);
            for (let i = 0; i < 400; i++) a[i] = i;
            let hits = 0, undefs = 0;
            for (let i = -2; i < 405; i++) {
                a[i] = (i * 3) & 255;
                if (a[i] === undefined) undefs++; else hits += a[i];
            }
            return hits + ':' + undefs;
        } oob()"#,
        // Aliased views onto the same ArrayBuffer.
        r#"function alias() {
            const buf = new ArrayBuffer(2048);
            const a = new Uint8Array(buf, 0, 1024);
            const b = new Uint8Array(buf, 16, 1000);
            for (let i = 0; i < 1000; i++) { a[i] = i & 255; b[i] = (a[i] + 5) & 255; }
            let s = 0; for (let i = 0; i < 1000; i++) s += a[i] + b[i];
            return s;
        } alias()"#,
        // Early return inside OSR loop.
        r#"function find() {
            const a = new Int32Array(1000);
            for (let i = 0; i < 1000; i++) a[i] = i * i;
            for (let i = 0; i < 1000; i++) { if (a[i] === 490000) return i; }
            return -1;
        } find()"#,
    ];
    for src in cases {
        let before = super::compiled_count();
        let off = run_js(src, false);
        let on = run_js(src, true);
        assert_eq!(off, on, "OSR JIT and interpreter differ on:\n{src}");
        assert!(!off.starts_with("ERROR"), "{off}\n{src}");
        assert!(super::compiled_count() > before, "expected OSR compile for:\n{src}");
    }
}
