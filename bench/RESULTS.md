# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 202.9 | 96.1 | 69.8 | 39.4 | 2.11× | ✓ |
| 02_loop_math | 375.2 | 274.1 | 76.6 | 18.8 | 1.37× | ✓ |
| 03_object_alloc | 661.7 | 158.2 | 33.2 | 3.5 | 4.18× | ✓ |
| 04_array_hof | 727.5 | 309.4 | 46.8 | 23.2 | 2.35× | ✓ |
| 05_string_build | 1150.3 | 35.5 | 36.9 | 26.4 | 32.40× | ✓ |
| 06_prototype_calls | 651.8 | 227.5 | 71.3 | 28.8 | 2.87× | ✓ |
| 07_closures | 358.1 | 191.7 | 35.5 | 4.3 | 1.87× | ✓ |
| 08_json | 726.5 | 76.6 | 12.7 | 12.7 | 9.49× | ✓ |
| 09_regex | 433.2 | 147.5 | 9.9 | 3.1 | 2.94× | ✓ |
| 10_sort | 1014.5 | 507.9 | 130.2 | 88.6 | 2.00× | ✓ |
| 11_map_set | 186.9 | 130.1 | 32.2 | 22.8 | 1.44× | ✓ |
| 12_classes | 186.0 | 80.3 | 17.5 | 2.7 | 2.32× | ✓ |
| 13_typed_array | 213.7 | 86.1 | 38.9 | 5.3 | 2.48× | ✓ |
| 14_nbody | 677.0 | 241.7 | 127.1 | 25.7 | 2.80× | ✓ |
| 15_string_ops | 547.5 | 61.6 | 11.3 | 12.3 | 8.88× | ✓ |
| 16_try_catch | — | 65.9 | 70.1 | 62.7 | — | ✓ |
| 17_destructuring | 2211.2 | 428.2 | 158.0 | 43.7 | 5.16× | ✓ |
| 18_generators | 576.6 | 289.4 | 53.1 | 14.0 | 1.99× | ✓ |
| 19_poly_props | 421.7 | 139.5 | 39.9 | 4.8 | 3.02× | ✓ |
| 20_sieve | 1294.4 | 321.2 | 147.6 | 12.8 | 4.03× | ✓ |
| 21_matrix | 183.0 | 87.8 | 28.9 | 4.5 | 2.08× | ✓ |
| 22_bigint | 1.2 | 2.2 | 0.3 | 0.3 | 0.53× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 2.96× Boa's speed, 0.27× V8-jitless's speed, and 0.083× full V8's speed (values above 1 mean priti12 is faster).
