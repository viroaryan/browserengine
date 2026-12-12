# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 213.5 | 98.4 | 76.1 | 52.0 | 2.17× | ✓ |
| 02_loop_math | 401.3 | 236.7 | 81.2 | 19.6 | 1.70× | ✓ |
| 03_object_alloc | 691.5 | 154.7 | 34.9 | 3.8 | 4.47× | ✓ |
| 04_array_hof | 744.7 | 91.2 | 54.9 | 24.9 | 8.17× | ✓ |
| 05_string_build | 1273.0 | 29.1 | 38.4 | 28.2 | 43.78× | ✓ |
| 06_prototype_calls | 619.7 | 225.2 | 80.8 | 39.4 | 2.75× | ✓ |
| 07_closures | 451.5 | 203.6 | 44.5 | 4.7 | 2.22× | ✓ |
| 08_json | 741.0 | 70.6 | 13.7 | 14.1 | 10.50× | ✓ |
| 09_regex | 403.4 | 42.6 | 9.8 | 5.2 | 9.48× | ✓ |
| 10_sort | 1051.0 | 89.5 | 164.3 | 106.5 | 11.74× | ✓ |
| 11_map_set | 225.6 | 96.0 | 32.9 | 23.0 | 2.35× | ✓ |
| 12_classes | 217.1 | 84.2 | 18.7 | 2.8 | 2.58× | ✓ |
| 13_typed_array | 277.4 | 49.1 | 39.2 | 6.2 | 5.65× | ✓ |
| 14_nbody | 651.3 | 236.0 | 132.8 | 48.2 | 2.76× | ✓ |
| 15_string_ops | 557.9 | 38.1 | 12.4 | 12.2 | 14.64× | ✓ |
| 16_try_catch | — | 63.8 | 77.2 | 72.8 | — | ✓ |
| 17_destructuring | 2267.8 | 428.1 | 264.7 | 56.9 | 5.30× | ✓ |
| 18_generators | 609.3 | 261.4 | 96.9 | 24.7 | 2.33× | ✓ |
| 19_poly_props | 392.8 | 145.6 | 52.6 | 5.3 | 2.70× | ✓ |
| 20_sieve | 1298.0 | 166.6 | 128.3 | 12.8 | 7.79× | ✓ |
| 21_matrix | 236.5 | 79.0 | 29.8 | 6.2 | 3.00× | ✓ |
| 22_bigint | 1.2 | 2.3 | 0.5 | 0.6 | 0.52× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is **4.33×** Boa's speed, **0.43×** V8-jitless's speed, and **0.14×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `10_sort` (89.5 ms vs 106.5 ms) and `16_try_catch` (63.8 ms vs 72.8 ms).
