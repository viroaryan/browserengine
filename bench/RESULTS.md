# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 204.9 | 86.8 | 72.6 | 39.7 | 2.36× | ✓ |
| 02_loop_math | 310.9 | 227.1 | 71.6 | 19.1 | 1.37× | ✓ |
| 03_object_alloc | 715.1 | 160.6 | 33.9 | 3.5 | 4.45× | ✓ |
| 04_array_hof | 781.8 | 281.6 | 42.6 | 26.0 | 2.78× | ✓ |
| 05_string_build | 1037.7 | 32.5 | 29.5 | 23.8 | 31.90× | ✓ |
| 06_prototype_calls | 616.2 | 252.3 | 65.5 | 32.9 | 2.44× | ✓ |
| 07_closures | 473.3 | 196.5 | 32.6 | 4.9 | 2.41× | ✓ |
| 08_json | 744.3 | 74.8 | 14.0 | 14.8 | 9.95× | ✓ |
| 09_regex | 423.0 | 47.6 | 10.5 | 4.8 | 8.89× | ✓ |
| 10_sort | 936.5 | 536.1 | 126.5 | 87.5 | 1.75× | ✓ |
| 11_map_set | 170.0 | 122.3 | 27.4 | 20.3 | 1.39× | ✓ |
| 12_classes | 190.2 | 68.6 | 15.5 | 2.7 | 2.77× | ✓ |
| 13_typed_array | 244.0 | 40.6 | 34.1 | 4.5 | 6.00× | ✓ |
| 14_nbody | 551.5 | 211.9 | 101.4 | 24.7 | 2.60× | ✓ |
| 15_string_ops | 542.4 | 69.2 | 13.0 | 11.3 | 7.84× | ✓ |
| 16_try_catch | — | 66.5 | 69.2 | 63.7 | — | ✓ |
| 17_destructuring | 2056.0 | 409.6 | 137.0 | 40.9 | 5.02× | ✓ |
| 18_generators | 556.1 | 253.1 | 55.0 | 14.6 | 2.20× | ✓ |
| 19_poly_props | 400.1 | 151.4 | 49.9 | 4.7 | 2.64× | ✓ |
| 20_sieve | 1158.6 | 238.5 | 125.0 | 11.2 | 4.86× | ✓ |
| 21_matrix | 234.9 | 75.3 | 28.1 | 4.2 | 3.12× | ✓ |
| 22_bigint | 1.2 | 2.3 | 0.2 | 0.3 | 0.51× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 3.37× Boa's speed, 0.29× V8-jitless's speed, and 0.096× full V8's speed (values above 1 mean priti12 is faster).
