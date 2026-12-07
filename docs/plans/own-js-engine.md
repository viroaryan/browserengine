# priti12: Nirvana's own JavaScript engine

Decision (December 2026): Nirvana will run on its own JavaScript engine, **priti12**
(`crates/priti12`). No V8, no SpiderMonkey. The goal is an engine as capable as V8 and
SpiderMonkey and then beyond them. Boa stays only as a bridge: pages keep working on
Boa while priti12 is built next to it, and Boa is removed completely once priti12
beats it on the measurements below.

## Status

| Stage | State |
|---|---|
| 1. Lexer and parser | **Working.** Full ES2025 grammar plus Annex B, modules, decorators. Parses 133 of 134 scripts from 8 big sites (the last one fixed since); 7× faster than Boa's parser on the same 5.4 MB of real scripts (12.3 vs 1.8 MB/s). |
| 2. Bytecode and interpreter | **Working (stack-based bytecode).** Compiles and runs ES scripts with closures, per-iteration `let` capture, `try`/`finally` inlining, destructuring, optional chaining, spread, core built-ins, budget/deadline interrupts, global ICs, and fused loop superinstructions. 30M empty `for` loop in ~204–262 ms. Note: uses a compact **stack-based** bytecode rather than the register-based design originally sketched below. |
| 3. Complete language + fast object model | **Working (core + web built-ins + Shapes/ICs).** ES2023+ classes (`extends`, `super`, fields, `#private`, static blocks, `new.target`), pure-Rust backtracking RegExp engine (`g/i/m/s/u/y`, named groups, backrefs, lookahead/lookbehind + `String` regex methods), `Promise` + microtask job queue (`Vm::run_jobs()`), Generators (`yield` / `yield*` / `.throw` / `.return`), `async`/`await`, **`async function*` + `for await (... of ...)`**, `Symbol` (`iterator`/`asyncIterator`/`toPrimitive`/`hasInstance`/`toStringTag`/`for`/`keyFor`), `Map`/`Set`/`WeakMap`/`WeakSet`, `Date`, tagged templates, **`eval` + `new Function` + URI globals (`encodeURI`/`decodeURI`/`encodeURIComponent`/`decodeURIComponent`/`URIError`)**, **pure-Rust `BigInt`** (arbitrary precision, bitwise, cross-type comparisons, `asIntN`/`asUintN`), **`ArrayBuffer` + `DataView` + all 11 `TypedArray`s** (including `BigInt64Array`/`BigUint64Array`/`Uint8ClampedArray`), **`Proxy` + `Proxy.revocable` + all 13 `Reflect` traps**, **ES Modules** (`import`/`export`/`export default`/`export *`/live bindings/`import.meta`/dynamic `import()`), **Shapes (hidden classes)**, and **monomorphic `GetProp`/`SetProp`/`DefineField`/prototype inline caches**. Beats Boa on all 6/6 benchmarks (`1.1×`–`3.2×`). Compiles `dom_prelude.js` and `canvas_prelude.js` cleanly. |
| 4. Garbage collector | **Working (precise mark-sweep).** Safe-point mark-sweep collector over `Heap` objects and contexts with free-list slot reuse, adaptive thresholds, `WeakMap` ephemeron fixpoint + `WeakSet` pruning, `ObjectKind::Host(u32)` handles, and explicit host roots (`add_host_root`/`remove_host_root`). Verified reclaiming >100k cyclic objects/closures in stress tests. |
| 0. Engine seam | **Started (`nirvana_js::engine`).** Unified `JsEngine` trait implemented by both `BoaEngine` and `Priti12Engine` with `NIRVANA_JS_ENGINE=own|priti12` selector and dual-engine parity test suite. Next: port `nirvana_js` DOM/timer/fetch bindings onto `JsEngine` and run the 26-site harness on `priti12`. |

Measuring on real pages: run the harness with `NIRVANA_PRITI12=1` to parse every page
script with priti12 as well and log the result; add `NIRVANA_PRITI12_DUMP=<dir>` to
save the scripts, then `cargo run --release -p priti12 --example parse_bench -- <dir>`
or `cargo run --release -p nirvana_js --example parse_compare -- <dir>` (against Boa).

## Where we start

- Boa is used from 12 files, about 5,200 lines, all in `crates/nirvana_js`
  (DOM bindings, timers, events, fetch, modules, the sandbox).
- Pages need far more than the language: the DOM preludes (`dom_prelude.js`,
  `canvas_prelude.js`) are plain JS and will run unchanged on any correct engine.

## How we know it is getting better

Every stage has a number that must go up before the next stage starts.

| Measure | What it says |
|---|---|
| test262 pass rate | language correctness (the official ECMAScript test suite) |
| harness score with the new engine | real pages still render |
| time to run each harness page's scripts | speed against Boa |
| peak memory per page | whether it fits on a phone |

## Stages

### 0. A seam between Nirvana and the engine
Put every engine call `nirvana_js` makes behind one Rust interface (values, objects,
native functions, property definitions, `eval`, the job queue, modules, errors).
Boa implements it first. Nothing else changes, and from then on the engine can be
swapped with a flag (`NIRVANA_JS_ENGINE=own`).

### 1. Parser
New crate `priti12`. Hand-written lexer and parser producing an AST for the full
current ECMAScript grammar: ASI, regex/divide ambiguity, template literals, classes,
destructuring, async/generators, modules, Annex B web quirks.
Gate: test262 parser tests (pass and early-error cases) above 95%.

### 2. Bytecode compiler and interpreter
Scope analysis (resolve every variable to a register, a closure slot or a global at
compile time), a compact register-based bytecode, and an interpreter loop.
Exceptions, `finally`, generators and `async` all run on resumable frames, so there
is no recursion on the Rust stack for JS calls. A per-run instruction budget and a
wall-clock interrupt are built in from day one (Boa lacks the second).
Gate: the language sections of test262 above 70%, and `example.com`,
`info.cern.ch` and Hacker News render the same as with Boa.

### 3. Fast object model
NaN-boxed values, hidden classes (shapes) with inline caches on property access,
dense array storage, interned strings and ropes for concatenation.
Gate: page scripts run at least 2× faster than on Boa across the harness.

### 4. Garbage collector
Precise collector with handles that Rust code roots explicitly. Mark-sweep first,
then generational and incremental, so a GC pause never blocks scrolling.
Gate: no leaks across 50 navigations in a row; pause under 5 ms on the phone.

### 5. Built-in library
Object, Function, Array, String, Number, BigInt, Math, JSON, Symbol, Map/Set,
WeakMap/WeakRef, Promise, Proxy/Reflect, typed arrays and ArrayBuffer, Date,
Error types, iterators, and a basic Intl. Our own regular-expression engine
(backtracking, with Unicode sets and lookbehind).
Gate: test262 overall above Boa's pass rate.

### 6. Switch over
Run the whole harness on both engines. When the new engine scores at least as well
as Boa on every site and passes more of test262, it becomes the default and Boa is
removed.

### 7. Speed
Profile real sites first. Then a baseline compiler to native ARM64 code for hot
functions (Android) and x86-64 (desktop harness), and later an optimising tier.

## What makes this realistic

- One stage at a time, each ending in a number we can check, never a big switch.
- test262 is the referee for correctness; the harness is the referee for real pages.
- The DOM, CSS and rendering work carries on in parallel; nothing waits for the engine.
