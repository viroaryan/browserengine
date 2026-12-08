# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 151.8 | 88.4 | 65.1 | 52.7 | 1.72× | ✓ |
| 02_loop_math | 419.2 | 270.7 | 83.0 | 18.8 | 1.55× | ✓ |
| 03_object_alloc | 680.9 | 254.2 | 36.5 | 3.7 | 2.68× | ✓ |
| 04_array_hof | 748.4 | 296.7 | 42.5 | 22.7 | 2.52× | ✓ |
| 05_string_build | 1193.5 | 277.7 | 29.5 | 23.0 | 4.30× | ✓ |
| 06_prototype_calls | 664.8 | 227.7 | 61.2 | 29.2 | 2.92× | ✓ |
| 07_closures | 438.1 | 186.3 | 42.6 | 4.3 | 2.35× | ✓ |
| 08_json | 694.3 | 198.4 | 13.8 | 13.7 | 3.50× | ✓ |
| 09_regex | 388.5 | 134.9 | 9.5 | 3.8 | 2.88× | ✓ |
| 10_sort | 905.7 | 666.5 | 123.2 | 85.4 | 1.36× | ✓ |
| 11_map_set | 182.2 | 150.8 | 28.9 | 18.9 | 1.21× | ✓ |
| 12_classes | 210.0 | 73.3 | 15.7 | 2.6 | 2.86× | ✓ |
| 13_typed_array | 208.6 | 98.2 | 34.3 | 4.2 | 2.12× | ✓ |
| 14_nbody | 572.3 | 225.1 | 107.0 | 27.2 | 2.54× | ✓ |
| 15_string_ops | 542.1 | 77.5 | 11.4 | 11.7 | 7.00× | ✓ |
| 16_try_catch | — | 62.6 | 70.7 | 65.0 | — | ✓ |
| 17_destructuring | 1985.1 | 410.4 | 139.6 | 41.3 | 4.84× | ✓ |
| 18_generators | 541.8 | 446.3 | 54.7 | 13.8 | 1.21× | ✓ |
| 19_poly_props | 379.5 | 162.2 | 39.5 | 4.6 | 2.34× | ✓ |
| 20_sieve | 1037.3 | 349.8 | 117.1 | 12.0 | 2.97× | ✓ |
| 21_matrix | 174.7 | 94.2 | 28.1 | 3.9 | 1.85× | ✓ |
| 22_bigint | 1.4 | 2.5 | 0.3 | 0.2 | 0.58× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 2.31× Boa's speed, 0.20× V8-jitless's speed, and 0.065× full V8's speed (values above 1 mean priti12 is faster).
