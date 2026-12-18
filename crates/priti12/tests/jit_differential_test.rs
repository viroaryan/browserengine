//! Differential stress test for the JIT tiers.
//!
//! Generates random numeric programs (hot loops over ints, doubles, `-0`, NaN, 2^31
//! boundaries, bit operations, Math calls and branches) and runs each one three times: in the
//! interpreter only, with the baseline JIT, and with the optimizing Tier-2 JIT. All three
//! must print exactly the same result. Any difference is a miscompile.
//!
//! The generator is seeded and deterministic, so a failure names a seed that reproduces it:
//! `PRITI12_DIFF_SEED=<seed> cargo test -p priti12 --test jit_differential_test`.
//! `PRITI12_DIFF_CASES=<n>` runs more programs (the default keeps the suite under a minute).

use priti12::Vm;

/// SplitMix64: tiny, deterministic, good enough to drive a program generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

const CONSTS: &[&str] = &[
    "0", "1", "2", "3", "7", "-1", "-0", "0.5", "-2.5", "1e9", "2147483647", "-2147483648", "4294967295",
    "2147483648", "0x7fff", "65536", "1e-7", "NaN", "Infinity", "-Infinity", "Number.MAX_SAFE_INTEGER",
];
const VARS: &[&str] = &["a", "b", "i", "s", "t"];
const BINOPS: &[&str] = &["+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>", ">>>"];
const CMPS: &[&str] = &["<", "<=", ">", ">=", "===", "!==", "==", "!="];

fn expr(r: &mut Rng, depth: u32) -> String {
    if depth == 0 || r.below(4) == 0 {
        return if r.below(3) == 0 { r.pick(CONSTS).to_string() } else { r.pick(VARS).to_string() };
    }
    match r.below(10) {
        0 => format!("({} ? {} : {})", cond(r, depth - 1), expr(r, depth - 1), expr(r, depth - 1)),
        1 => format!("(-{})", expr(r, depth - 1)),
        2 => format!("(~{})", expr(r, depth - 1)),
        3 => format!("Math.{}({})", r.pick(&["floor", "ceil", "abs", "round", "trunc", "sign"]), expr(r, depth - 1)),
        4 => format!("Math.{}({}, {})", r.pick(&["min", "max", "imul"]), expr(r, depth - 1), expr(r, depth - 1)),
        5 => format!("(({}) & 7)", expr(r, depth - 1)),
        6 => format!("({} | 0)", expr(r, depth - 1)),
        _ => format!("({} {} {})", expr(r, depth - 1), r.pick(BINOPS), expr(r, depth - 1)),
    }
}

fn cond(r: &mut Rng, depth: u32) -> String {
    match r.below(4) {
        0 => format!("({} && {})", cond(r, depth.saturating_sub(1)), cond(r, depth.saturating_sub(1))),
        1 => format!("!({})", cond(r, depth.saturating_sub(1))),
        _ => format!("({} {} {})", expr(r, depth), r.pick(CMPS), expr(r, depth)),
    }
}

fn stmt(r: &mut Rng, depth: u32) -> String {
    match r.below(8) {
        0 => format!("if ({}) {{ {} }} else {{ {} }}", cond(r, 2), stmt(r, depth.saturating_sub(1)), stmt(r, depth.saturating_sub(1))),
        1 => format!("t = (t * 31 + {}) | 0;", expr(r, 2)),
        2 if depth > 0 => format!("for (let j = 0; j < 3; j++) {{ t = (t + {}) | 0; }}", expr(r, 2)),
        3 => format!("t = {};", expr(r, 3)),
        4 => format!("s += {};", expr(r, 3)),
        5 => format!("s = ({}) | 0;", expr(r, 3)),
        6 => "if (s !== s) s = 0;".to_string(),
        _ => format!("s = s {} {};", r.pick(&["+", "-", "^", "|"]), expr(r, 2)),
    }
}

/// One program: the same pure numeric body as two hot functions (one returns `s`, the
/// other `t`), called with many argument pairs. Pure arithmetic on locals is exactly
/// what the JIT tiers compile, so these programs run as native code.
fn program(seed: u64) -> String {
    let mut r = Rng(seed);
    let body: Vec<String> = (0..2 + r.below(4)).map(|_| stmt(&mut r, 2)).collect();
    let iters = 20 + r.below(60);
    let body = body.join(" ");
    format!(
        "function f(a, b) {{
           let s = 0, t = 1;
           for (let i = 0; i < {iters}; i++) {{ {body} }}
           return s;
         }}
         function g(a, b) {{
           let s = 0, t = 1;
           for (let i = 0; i < {iters}; i++) {{ {body} }}
           return t;
         }}
         var out = [];
         for (var k = 0; k < 400; k++) {{
           var x = k - 200, y = (k * 7919) % 97 - 40;
           out.push(Object.is(f(x, y), -0) ? '-0' : String(f(x, y)), String(g(x, y)));
         }}
         out.push(String(f(0.5, -0)), String(f(NaN, Infinity)), String(g(-2147483648, 2147483647)));
         out.join(';')"
    )
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Interp,
    Tier1,
    Tier2,
}

fn run(src: String, mode: Mode) -> String {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            match mode {
                Mode::Interp => priti12::jit::set_enabled(Some(false)),
                Mode::Tier1 => {
                    priti12::jit::set_enabled(Some(true));
                    priti12::jit::tier2::runtime::set_tier2_enabled(Some(false));
                }
                Mode::Tier2 => {
                    priti12::jit::set_enabled(Some(true));
                    priti12::jit::tier2::runtime::set_tier2_enabled(Some(true));
                }
            }
            let mut vm = Vm::new();
            vm.budget = 50_000_000;
            match vm.eval(&src) {
                Ok(v) => vm.display(&v),
                Err(e) => format!("ERROR {e}"),
            }
        })
        .expect("spawn")
        .join()
        .unwrap_or_else(|_| "PANIC".to_string())
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

#[test]
fn jit_tiers_agree_with_the_interpreter_on_random_programs() {
    let seeds: Vec<u64> = match env_u64("PRITI12_DIFF_SEED") {
        Some(s) => vec![s],
        None => (0..env_u64("PRITI12_DIFF_CASES").unwrap_or(150)).map(|i| 0xC0FFEE + i * 7_777).collect(),
    };
    let mut failures = Vec::new();
    for seed in seeds {
        let src = program(seed);
        let want = run(src.clone(), Mode::Interp);
        assert!(!want.starts_with("PANIC"), "interpreter panicked on seed {seed}:\n{src}");
        for mode in [Mode::Tier1, Mode::Tier2] {
            let got = run(src.clone(), mode);
            if got != want {
                let at = want.chars().zip(got.chars()).take_while(|(a, b)| a == b).count();
                let ctx = |s: &str| s.chars().skip(at.saturating_sub(40)).take(120).collect::<String>();
                failures.push(format!(
                    "seed {seed} {mode:?} differs at char {at}\n  interp: …{}\n  {mode:?}: …{}\n{src}",
                    ctx(&want),
                    ctx(&got)
                ));
                break;
            }
        }
        if failures.len() >= 3 {
            break;
        }
    }
    assert!(failures.is_empty(), "{} JIT miscompile(s):\n\n{}", failures.len(), failures.join("\n\n"));
}

#[test]
fn the_generated_programs_actually_reach_the_jit() {
    // Guards the test above: if the hot loops stopped being compiled, it would pass vacuously.
    if !priti12::jit::exec_mem::SUPPORTED {
        return;
    }
    let reached = (0..40u64)
        .filter(|i| {
            let src = program(0xC0FFEE + i * 7_777);
            std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    priti12::jit::set_enabled(Some(true));
                    let before = priti12::jit::compiled_count();
                    let mut vm = Vm::new();
                    let _ = vm.eval(&src);
                    priti12::jit::compiled_count() > before
                })
                .unwrap()
                .join()
                .unwrap()
        })
        .count();
    assert!(reached >= 30, "only {reached} of 40 generated programs were JIT-compiled");
}

#[test]
fn loops_that_pause_for_the_budget_resume_with_their_state() {
    // Each loop runs past one budget slice (16,384 back edges), so the compiled code pauses
    // and resumes. A resume used to re-enter the loop header before the back edge's phi
    // moves ran: `for (i < a.length) a[i] = i` over a typed array then never finished.
    let programs = [
        "function g(){var a=new Uint8Array(100000); for (var i=0;i<a.length;i++) a[i]=i; return a[99999]+a[40000]} g()",
        "function g(d,s){var dv=new Uint8Array(d), sv=new Uint8Array(s); for (var i=0;i<sv.length;i++) dv[i]=sv[i]+1; return dv[sv.length-1]} g(new ArrayBuffer(70000), new ArrayBuffer(70000))",
        "function g(){var a=0,b=1; for (var i=0;i<50000;i++){var t=(a+b)%1000003; a=b; b=t;} return a+':'+b} g()",
        "function g(){var x=new Float64Array(40000), s=0; for (var i=0;i<x.length;i++){x[i]=i*0.5;} for (var j=x.length-1;j>=0;j--) s+=x[j]; return s} g()",
        "function g(){var n=0, i=0; do { n=(n*31+i)|0; i++; } while (i<60000); return n} g()",
        "function g(){var s=0; for (var i=0;i<300;i++) for (var j=0;j<300;j++) s=(s+i*j)%65521; return s} g()",
    ];
    for src in programs {
        let interp = run(src.to_string(), Mode::Interp);
        assert!(!interp.starts_with("ERROR") && interp != "PANIC", "{src}: {interp}");
        assert_eq!(run(src.to_string(), Mode::Tier1), interp, "tier 1: {src}");
        assert_eq!(run(src.to_string(), Mode::Tier2), interp, "tier 2: {src}");
    }
}
