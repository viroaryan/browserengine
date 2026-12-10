# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 164.4 | 81.3 | 55.6 | 47.8 | 2.02× | ✓ |
| 02_loop_math | 315.8 | 232.5 | 72.9 | 18.5 | 1.36× | ✓ |
| 03_object_alloc | 596.5 | 144.3 | 33.2 | 3.5 | 4.13× | ✓ |
| 04_array_hof | 782.7 | 270.0 | 42.9 | 22.8 | 2.90× | ✓ |
| 05_string_build | 1136.4 | 26.7 | 29.8 | 22.7 | 42.56× | ✓ |
| 06_prototype_calls | 670.5 | 228.0 | 57.6 | 34.6 | 2.94× | ✓ |
| 07_closures | 400.9 | 160.8 | 31.4 | 4.2 | 2.49× | ✓ |
| 08_json | 707.9 | 67.3 | 13.8 | 12.6 | 10.52× | ✓ |
| 09_regex | 395.2 | 38.6 | 8.6 | 3.5 | 10.24× | ✓ |
| 10_sort | 1054.6 | 73.8 | 122.2 | 80.0 | 14.29× | ✓ |
| 11_map_set | 192.3 | 111.0 | 27.6 | 19.0 | 1.73× | ✓ |
| 12_classes | 213.9 | 66.1 | 17.4 | 2.3 | 3.24× | ✓ |
| 13_typed_array | 238.4 | 39.9 | 35.7 | 4.7 | 5.97× | ✓ |
| 14_nbody | 643.9 | 204.3 | 100.8 | 26.2 | 3.15× | ✓ |
| 15_string_ops | 542.4 | 52.5 | 11.8 | 12.1 | 10.33× | ✓ |
| 16_try_catch | — | 60.5 | 68.9 | 63.3 | — | ✓ |
| 17_destructuring | 2009.5 | 397.0 | 149.9 | 40.5 | 5.06× | ✓ |
| 18_generators | 568.7 | 235.9 | 55.8 | 13.7 | 2.41× | ✓ |
| 19_poly_props | 390.0 | 138.1 | 39.1 | 4.5 | 2.82× | ✓ |
| 20_sieve | 1045.7 | 172.5 | 115.5 | 11.1 | 6.06× | ✓ |
| 21_matrix | 199.4 | 78.9 | 27.9 | 3.9 | 2.53× | ✓ |
| 22_bigint | 0.9 | 1.1 | 0.3 | 0.4 | 0.85× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is **4.11×** Boa's speed, **0.35×** V8-jitless's speed, and **0.12×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `10_sort` (73.8 ms vs 80.1 ms) and `16_try_catch` (60.5 ms vs 63.3 ms).
