# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 164.4 | 78.1 | 55.6 | 47.8 | 2.10× | ✓ |
| 02_loop_math | 315.8 | 224.5 | 72.9 | 18.5 | 1.41× | ✓ |
| 03_object_alloc | 596.5 | 137.1 | 33.2 | 3.5 | 4.35× | ✓ |
| 04_array_hof | 782.7 | 81.7 | 42.9 | 22.8 | 9.58× | ✓ |
| 05_string_build | 1136.4 | 26.4 | 29.8 | 22.7 | 43.04× | ✓ |
| 06_prototype_calls | 670.5 | 213.5 | 57.6 | 34.6 | 3.14× | ✓ |
| 07_closures | 400.9 | 175.7 | 31.4 | 4.2 | 2.28× | ✓ |
| 08_json | 707.9 | 62.5 | 13.8 | 12.6 | 11.33× | ✓ |
| 09_regex | 395.2 | 37.7 | 8.6 | 3.5 | 10.48× | ✓ |
| 10_sort | 1054.6 | 72.9 | 122.2 | 80.0 | 14.47× | ✓ |
| 11_map_set | 192.3 | 85.6 | 27.6 | 19.0 | 2.25× | ✓ |
| 12_classes | 213.9 | 72.1 | 17.4 | 2.3 | 2.97× | ✓ |
| 13_typed_array | 238.4 | 39.3 | 35.7 | 4.7 | 6.07× | ✓ |
| 14_nbody | 643.9 | 205.9 | 100.8 | 26.2 | 3.13× | ✓ |
| 15_string_ops | 542.4 | 24.3 | 11.8 | 12.1 | 22.32× | ✓ |
| 16_try_catch | — | 59.5 | 68.9 | 63.3 | — | ✓ |
| 17_destructuring | 2009.5 | 405.6 | 149.9 | 40.5 | 4.95× | ✓ |
| 18_generators | 568.7 | 233.7 | 55.8 | 13.7 | 2.43× | ✓ |
| 19_poly_props | 390.0 | 138.4 | 39.1 | 4.5 | 2.82× | ✓ |
| 20_sieve | 1045.7 | 170.6 | 115.5 | 11.1 | 6.13× | ✓ |
| 21_matrix | 199.4 | 74.3 | 27.9 | 3.9 | 2.68× | ✓ |
| 22_bigint | 0.9 | 1.0 | 0.3 | 0.4 | 0.93× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is **4.63×** Boa's speed, **0.40×** V8-jitless's speed, and **0.13×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `10_sort` (72.9 ms vs 80.0 ms) and `16_try_catch` (59.5 ms vs 63.3 ms).
