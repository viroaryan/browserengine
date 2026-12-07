# priti12: handoff for the next developer or AI

Last updated: 2026-12-07.

The user's language is Hinglish. The user wants **their own JS engine** (priti12), and the long-term aim is to replace Boa completely. Never suggest V8, SpiderMonkey, QuickJS or Boa as the answer. Read `docs/plans/own-js-engine.md` first for the overall plan; this file says exactly where work stopped and what comes next.

---

## 0. Rules (from the user and the repo)

- The workspace lint `unsafe_code = "forbid"` applies: **no `unsafe`**.
- Commit or push **only when the user asks**. Commit messages end with:
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`
- Use honest wording: don't call something "done" unless tests show it.
- Shell gotcha: Python heredocs and sed through bash break `'\n'`, `'\t'` and `\\` literals. **Make exact edits to Rust or JS string literals with the Edit tool.**
- Some files have CRLF endings; use `\r?\n` in regexes.
- Build and test: `cargo test -p priti12`.
- Benchmark: `cargo run --release -p nirvana_js --example run_compare -- <dir-of-.js>`
- Disassemble: `cargo run -q -p priti12 --example disasm -- "<js>"`
- Time a script: `cargo run -q --release -p priti12 --example time -- "<js>"`

---

## 1. Current state (stage 2: bytecode + interpreter, about 90% done, **not committed yet**)

Everything below is uncommitted on `main`; `git status` shows the files. The last commit is 8aed702 (the parser stage).

### Files in `crates/priti12/src`

| File | What it does |
|---|---|
| `lexer.rs`, `parser.rs`, `ast.rs`, `token.rs`, `span.rs` | Stage 1, the full ES2023+ parser. It parses at about 12–15 MB/s, about 7× Boa. |
| `numconv.rs` | Number↔string conversion following the spec: `number_to_string`, radix, `parse_int`, `parse_float`, `to_int32` and so on. |
| `value.rs` | `enum Value { Undefined, Null, Bool, Number, String(Rc<str>), Object(ObjRef), Empty }`. `Empty` is the TDZ or array-hole marker and is never visible to scripts. |
| `heap.rs` | Arena heap: `ObjRef(u32)` and `CtxRef(u32)` index into Vecs. Also `PropertyMap` (ordered, with a hash index), `ObjectKind`, `IterState` and `Context`. **There is no GC yet; memory only grows.** |
| `bytecode.rs` | The stack-machine `enum Op`, and `FunctionCode`, which includes `global_ic: Vec<Cell<u64>>` inline caches. |
| `compiler.rs` | AST → bytecode. Scopes, contexts for captured variables, TDZ, control flow with `finally` inlining, destructuring, optional chaining, spread, labels and switch. |
| `vm.rs` | The interpreter: `Vm::eval(src) -> Result<Value, String>`. It also holds the object model (get/set/accessors/proto chain), conversions, operators, iterators, the budget and deadline, and the global inline cache. |
| `builtins.rs` | Object, Function.prototype (call, apply, bind), Array (about 30 methods), String (about 30 methods), Number, Boolean, Math, JSON (parse and stringify), Error types, console and the global functions. |

### Tests (all green)

- `tests/parser_test.rs`: 16 tests.
- `tests/vm_test.rs`: 16 real-program tests covering closures, let capture per iteration, try/finally with break and return, destructuring, JSON, optional chaining, the budget, a sieve and memoised fib.
- `numconv` unit tests.

### Benchmark against Boa (release build, `run_compare`)

All six give the same result in both engines.

| Benchmark | Boa ms | priti12 ms | Speed vs Boa |
|---|---|---|---|
| fib(25) | 68 | 56 | 1.2× |
| loop arithmetic, 3M iterations | 431 | ~320 (after the fixes below) | ~1.3× |
| object churn | 514 | 392 | 1.3× |
| array map/filter/reduce | 273 | 146 | 1.9× |
| string building | 469 | 288 | 1.6× |
| method calls | 469 | 276 | 1.7× |

Real-site scripts (40 dumped from real sites): **29/40 compile**. The rest fail for three reasons:
- classes: 4;
- regular expressions: 4;
- async functions: 3.

### Things not finished in stage 2 (do these first)

1. **Interpreter dispatch is slow, at about 5.6 ns per op.** An empty `for (let i...)` loop of 30M iterations takes about 1.2 s; the target is under 0.3 s. From the assembly I checked (`cargo rustc --release -p priti12 --lib -- --emit asm`):
   - `step_loop` has a stack frame of about 3.8 KB.
   - Every op reloads `code`, `ip` and other values from spilled stack slots.
   - Every op also increments and decrements the `Rc` refcount on the local `code` clone.

   Fixes, in priority order:
   - a) Move the rarely used, heavy op arms (anything with `format!`, error paths, DefineGetter, ObjectRest, CreateArguments and so on) into separate `#[inline(never)] fn op_xxx(&mut self, ...)` functions, so the hot loop stays small and LLVM can keep `ip`, `base` and the stack pointer in registers.
   - b) Make sure `code` is a borrowed `&FunctionCode` or a raw index into a `Vec<Rc<FunctionCode>>`, not an `Rc` clone that is touched every op.
   - c) Add superinstructions: `LoadLocal+Const+Lt+JumpIfFalse` becomes `JumpIfLocalNotLtConst(slot, k, target)`, plus `LoadLocal; GetProp` and similar.
   - d) Avoid `Value` drop glue on the hot path where the type is already known to be a Number.

   Already done:
   - TDZ elision: `Binding::ready` and `Resolved::Local(_, _, ready)`.
   - `Op::UpdateLocal` for `i++`.
   - Budget checks only on back-edges and calls (the `backedge!` macro in `vm.rs`).
   - The global variable inline cache (`global_ic_load`, `global_ic_store`, `global_ic_fill`).
2. Remove the unused field warning: `GlobalLex.name` in `vm.rs`. Either use it or delete it.
3. Update the status table in `docs/plans/own-js-engine.md`. Note that stage 2 uses a **stack-based** bytecode, not the register-based one the plan described.
4. Ask the user before committing. A suggested message: `feat(priti12): bytecode compiler, interpreter and core built-ins`.

---

## 2. Stage 3: the complete language and a fast object model

The goal is that **every real-site script compiles and runs**. At present the compiler returns `unsupported(...)` for these features (search `compiler.rs` for `unsupported(`):

1. **Classes.** This includes `extends`, `super()`, `super.x`, static members, getters and setters, fields (public and `#private`), static blocks and `new.target`.
   - Constructors need a `derived` flag: `this` stays in the TDZ until `super()` is called.
   - Add `ObjectKind::Closure` fields: `home_object` (for `super`) and `class_fields`.
2. **Generators and async/await.**
   - Recommended design: a suspendable frame. A `Generator` object owns a saved `Frame` (locals, stack slice, ip and handlers).
   - New ops: `Yield`, `Await`, `GeneratorResume`.
   - Async is built on a generator plus promise jobs.
   - Needs a **microtask (job) queue** inside the `Vm`, plus a `Vm::run_jobs()` method.
3. **Promise:** `then`, `catch`, `finally`, `all`, `allSettled`, `race`, `any`, `resolve`, `reject`.
4. **RegExp.** Write our own backtracking engine in a new `regexp.rs`:
   - syntax: classes, quantifiers including lazy ones, groups (named and non-capturing), lookahead and lookbehind, backreferences;
   - flags: `u`, `y`, `s`, `i`, `m`, `g`;
   - string methods that take a regex: `match`, `matchAll`, `replace` with a regex and `$1`, `split` with a regex, `search`.
   - The parser already lexes regex literals.
5. **Symbol.** Includes `Symbol.iterator`, `Symbol.asyncIterator`, `Symbol.toPrimitive` and `Symbol.hasInstance`.
   - This needs `Value::Symbol` and a `PropertyKey` enum to replace `Rc<str>` keys.
   - Iterators must then go through `Symbol.iterator`; the current `get_iterator` uses a `next` heuristic.
6. Map, Set, WeakMap, WeakSet, Date, BigInt, tagged templates, getters on classes, `with`, labelled function declarations and ES modules (`import` and `export`, with `parse_module` already present).
7. **Fast object model**, stage 3 of `own-js-engine.md`:
   - hidden classes or shapes instead of a `PropertyMap` per object;
   - inline caches on `GetProp` and `SetProp`, cached as (shape, slot) in `FunctionCode`, in the same way as `global_ic`;
   - a dense or elements fast path for arrays, which partly exists already;
   - interned strings, so property names compare by pointer.

How to check stage 3:
- Run `run_compare` on the dumped scripts. The target is **40/40 compile**, and then that they run without errors when DOM stubs are provided.
- Start running the **test262** suite: write a small harness in `crates/priti12/examples/test262.rs` and track the pass percentage.

---

## 3. Stage 4: garbage collector and switching Nirvana from Boa to priti12

1. **GC** (`heap.rs`): a precise mark-sweep collector, because everything is an index.
   - Roots: the VM stack, frames (`this`, args, callee, ctx), `global`, the realm, `global_lex`, constants in live `FunctionCode`, pending jobs, and handles held by the host (Nirvana DOM wrappers).
   - Free-list reuse of `objects` and `contexts` slots, with a generation counter in `ObjRef` to catch stale handles.
   - Trigger: allocation count since the last GC.
   - **Watch for** natives that hold `Value`s in Rust locals across `vm.call`. They must be rooted, for example with a `vm.scope()` handle stack, or by collecting only at safe points such as back-edges and calls in the interpreter loop.
2. **Switch-over in `crates/nirvana_js`.** Today it uses Boa:
   - `runtime.rs`, `dom_binding.rs`, `dom/`, `webapi/`, `timers.rs`, `events.rs`, `net.rs`, `storage.rs`, `module_loader.rs`, `console.rs` and `budget.rs`.
   - `runtime.rs` already has `priti12_probe()`. With `NIRVANA_PRITI12=1` it logs whether priti12 parses each page script.
   - Steps:
     - a) Define a small engine trait (eval, call, object creation, native functions, property get and set) that `runtime.rs` can call. This is stage 0 of the plan.
     - b) Port DOM bindings from Boa's `NativeFunction` and `JsObject` to priti12's `NativeFn` and `ObjRef`. Host objects need an `ObjectKind::Host(u32)` variant pointing at the DOM node id.
     - c) Timers, fetch and events need the job queue from stage 3, plus a host event loop that calls `vm.run_jobs()`.
     - d) Run the page harness (`./target/release/nirvana-harness.exe run --label X --reuse-reference`) with both engines. The score must not drop. The current Boa baseline is **44.0/100**.
     - e) Remove `boa_engine`, `boa_gc` and `boa_wintertc` from `crates/nirvana_js/Cargo.toml`. This is the disk and size win the user wants.
3. **Speed** (stage 7 of the plan), only after correctness:
   - a register-based bytecode or a threaded dispatch;
   - property ICs;
   - later, a baseline JIT. Without `unsafe` that is hard, so keep it for the far future.

---

## 4. Wider browser roadmap (outside priti12)

These are the user's longer-term phases for the browser:
- Phase 1: text, fonts, layout correctness through WPT, and a bigger harness.
- Phase 2: the JS engine. This is priti12, which this document covers.
- Phase 3: architecture and networking: process separation, an HTTP cache, HTTP/2 and HTTP/3, and a better cookie and storage model.

Still open from Phase 1: **baseline alignment of inline boxes** (the real fix for icon-font lines).

Phone and app rules:
- Don't drive the phone while the user is using it.
- Restore the search engine setting to BRAVE after any test.
- The user prefers light colours.

---

## 5. Suggested first hour for the next session

1. Run `cargo test -p priti12`. All tests should be green.
2. Do the dispatch refactor (§1, item 1a/b). Re-run the `time` example on `function f(){for (let i = 0; i < 30000000; i++) {}} f()`; the target is under 400 ms.
3. Fix the `GlobalLex.name` warning, update `own-js-engine.md`, and ask the user to commit.
4. Start stage 3 with **classes**, then **regex**, then **async/generators**. Those three are the whole of the real-site compile gap.
