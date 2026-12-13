# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 768.7 | 18.7 | 273.1 | 202.4 | 41.06× | ✓ |
| 02_loop_math | 1631.1 | 222.5 | 358.5 | 77.8 | 7.33× | ✓ |
| 03_object_alloc | 3193.9 | 496.1 | 194.2 | 15.0 | 6.44× | ✓ |
| 04_array_hof | 2087.1 | 102.4 | 62.0 | 25.4 | 20.38× | ✓ |
| 05_string_build | 1103.9 | 32.8 | 33.0 | 29.4 | 33.69× | ✓ |
| 06_prototype_calls | 673.3 | 182.5 | 86.2 | 38.0 | 3.69× | ✓ |
| 07_closures | 442.9 | 165.4 | 45.7 | 5.3 | 2.68× | ✓ |
| 08_json | 753.3 | 58.8 | 13.0 | 13.9 | 12.82× | ✓ |
| 09_regex | 412.9 | 30.1 | 10.1 | 5.2 | 13.70× | ✓ |
| 10_sort | 1009.2 | 85.4 | 144.6 | 98.3 | 11.81× | ✓ |
| 11_map_set | 191.4 | 87.5 | 29.0 | 22.5 | 2.19× | ✓ |
| 12_classes | 211.5 | 65.0 | 20.4 | 3.5 | 3.25× | ✓ |
| 13_typed_array | 277.0 | 6.7 | 35.1 | 5.8 | 41.59× | ✓ |
| 14_nbody | 652.0 | 240.4 | 114.6 | 31.8 | 2.71× | ✓ |
| 15_string_ops | 568.0 | 39.8 | 15.7 | 12.7 | 14.29× | ✓ |
| 16_try_catch | — | 60.1 | 79.7 | 72.1 | — | ✓ |
| 17_destructuring | 2169.8 | 373.1 | 159.1 | 53.2 | 5.82× | ✓ |
| 18_generators | 619.5 | 253.3 | 65.7 | 18.7 | 2.45× | ✓ |
| 19_poly_props | 373.2 | 141.7 | 42.2 | 5.1 | 2.63× | ✓ |
| 20_sieve | 1249.1 | 50.2 | 139.6 | 12.8 | 24.88× | ✓ |
| 21_matrix | 212.2 | 78.7 | 30.9 | 5.4 | 2.70× | ✓ |
| 22_bigint | 1.0 | 2.5 | 0.7 | 0.5 | 0.38× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is **6.79×** Boa's speed, **0.64×** V8-jitless's speed, and **0.21×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `01_fib` (18.7 ms vs 202.4 ms), `10_sort` (85.4 ms vs 98.3 ms), `16_try_catch` (60.1 ms vs 72.1 ms).
