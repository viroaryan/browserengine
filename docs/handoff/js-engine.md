# JS engine (`priti12`) handoff

Owner: the JS engine thread. `HANDOFF.md` at the repo root belongs to the browser thread;
this file holds the JS engine's status.

## How to test a round

- test262 (all four dirs), built from `crates/priti12/examples/test262.rs`:
  `target/release/examples/test262 -v <test262>/test/{language,built-ins,intl402,annexB}`.
  Compare the `FAIL` list with the previous round's; a new failure blocks the push.
  Also run `language` with `PRITI12_JIT=0` (interpreter-only paths).
- Real libraries against Node:
  `node tools/realworld/run.mjs <realjs>/pkg target/release/examples/realworld`
  (19 cases; every one must print the same output as Node).
- Speed: wall-clock times on a shared machine move by 10% or more between runs, so
  compare instruction counts: `valgrind --tool=callgrind target/release/examples/realworld <bundle>.js`.
- `cargo clippy --release -p priti12 --all-targets` must be clean (CI fails on warnings).
- Never run `cargo fmt -p priti12` (the crate is not rustfmt-formatted; it would rewrite every file).

## Round 35 (Dec 31 2026): call overhead and property reads

Instruction counts under callgrind (Round 34 build vs Round 35 build, same machine):

| Case | Round 34 | Round 35 | Change |
|---|---|---|---|
| acorn parsing jQuery | 7.55G | 6.11G | -19% |
| babel transform | 10.63G | 10.16G | -4% |
| typescript transpile | 4.39G | 4.30G | -2% |
| marked | 2.39G | 2.31G | -4% |
| react-ssr | 832M | 809M | -3% |
| d3-data | 448M | 430M | -4% |

What changed:

1. **Methods on big prototypes are cached.** An object with more than 256 properties
   (acorn's `Parser.prototype` has 264) is stored as a dictionary, and the property
   inline cache skipped dictionary holders, so every `this.next()` took the slow lookup
   (about 19% of acorn's time). New cache kind `PROP_IC_PROTO_DICT` (bytecode.rs) keeps
   the holder and the entry's index in its property map. It is valid while
   `heap.proto_epoch` holds: any insert or delete on an object used as a prototype moves
   the epoch, and so does every GC.
2. **String methods are cached** like number methods (`STR_PSEUDO_SHAPE`):
   `s.charCodeAt`, `s.slice`, ... no longer walk `String.prototype` each time.
3. **Call arguments stay on the stack.** `Op::Call` to a plain script function that the
   JIT passed over (not async, generator, class constructor or element-reader) builds a
   frame whose arguments are the values the caller pushed (`Frame::stack_argc`), so
   nothing is moved into a `Vec` and back. `Vm::frame_args` reads them either way;
   returning or throwing truncates to `Vm::frame_pop_to`. Generator and async frames
   always own their arguments (they are saved off the stack when they suspend).
4. **`this` setup skipped when unused.** A sloppy-mode function called with a primitive
   or `undefined` `this` no longer boxes it or looks up the global object unless its code
   reads `this` (`FunctionCode::reads_this`, computed once from the bytecode; arrow
   functions inside count as readers).
5. **`forEach`/`map` callbacks** reuse a pooled buffer instead of a 64-slot array of
   `Option<Val>` per call (~17% fewer instructions per callback).
6. **Bound functions**: `f.bind(obj)` with no bound arguments passes the call's argument
   list through unchanged; chains up to 4 deep walk without a temporary vector.
7. **Case-insensitive RegExp compile**: closing a small character set (a literal letter,
   a short class) over case now follows each character's case orbit by binary search
   instead of scanning the whole 2,800-entry fold table per letter. The languages thread
   measured this at ~6% of a page load (the built-in JS files compile `/i` patterns).
   A test checks the new path gives the same set as the full scan for every code point.

Tests: `tests/round35_calls_and_props_test.rs` (15 cases, expected values from Node),
plus `regexp::charset::close_tests`.

Next ideas, measured but not done:
- `Frame` is ~150 bytes and `push_frame` ~105 instructions; shrinking it (move rare
  fields like `home`, `new_target`, `this_cell`, `construct` behind one box) would help
  every call.
- Parser: `TokenKind` holds `String`s, cloned on every `peek` and checkpoint (~37M
  instructions in babel); `Rc<str>` would remove the copies.
- `Intl.Segmenter` computes all segments up front; making it lazy would help
  `segment(...)[Symbol.iterator]` on long strings.
