# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 128.3 | 104.5 | 75.5 | 54.7 | 1.23× | ✓ |
| 02_loop_math | 271.9 | 293.3 | 105.7 | 24.2 | 0.93× | ✓ |
| 03_object_alloc | 491.5 | 161.7 | 60.6 | 4.6 | 3.04× | ✓ |
| 04_array_hof | 614.4 | 115.2 | 63.1 | 34.6 | 5.33× | ✓ |
| 05_string_build | 1326.1 | 36.8 | 46.5 | 38.2 | 36.03× | ✓ |
| 06_prototype_calls | 514.1 | 249.2 | 83.5 | 41.4 | 2.06× | ✓ |
| 07_closures | 312.8 | 223.1 | 44.5 | 6.0 | 1.40× | ✓ |
| 08_json | 632.1 | 69.1 | 36.5 | 30.8 | 9.15× | ✓ |
| 09_regex | 415.1 | 99.1 | 11.0 | 6.2 | 4.19× | ✓ |
| 10_sort | 811.4 | 126.6 | 166.7 | 123.0 | 6.41× | ✓ |
| 11_map_set | 152.9 | 91.1 | 32.0 | 22.5 | 1.68× | ✓ |
| 12_classes | 142.6 | 86.2 | 23.4 | 4.2 | 1.65× | ✓ |
| 13_typed_array | 226.2 | 55.3 | 45.9 | 7.6 | 4.09× | ✓ |
| 14_nbody | 448.6 | 332.3 | 128.2 | 39.5 | 1.35× | ✓ |
| 15_string_ops | 780.3 | 27.4 | 20.3 | 20.0 | 28.44× | ✓ |
| 16_try_catch | — | 61.3 | 96.3 | 116.5 | — | ✓ |
| 17_destructuring | 1627.2 | 406.9 | 173.2 | 60.5 | 4.00× | ✓ |
| 18_generators | 460.0 | 247.8 | 70.3 | 19.9 | 1.86× | ✓ |
| 19_poly_props | 276.1 | 202.2 | 64.4 | 5.6 | 1.37× | ✓ |
| 20_sieve | 1094.0 | 210.8 | 170.0 | 16.0 | 5.19× | ✓ |
| 21_matrix | 183.5 | 88.9 | 46.9 | 6.4 | 2.06× | ✓ |
| 22_bigint | 1.4 | 2.7 | 0.4 | 0.4 | 0.50× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 3.01× Boa's speed, 0.43× V8-jitless's speed, and 0.142× full V8's speed (values above 1 mean priti12 is faster).
