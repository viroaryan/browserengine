# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 123.4 | 105.7 | 74.8 | 53.4 | 1.17× | ✓ |
| 02_loop_math | 281.8 | 287.7 | 111.1 | 24.3 | 0.98× | ✓ |
| 03_object_alloc | 508.2 | 168.2 | 61.1 | 4.7 | 3.02× | ✓ |
| 04_array_hof | 598.2 | 114.5 | 61.3 | 41.2 | 5.23× | ✓ |
| 05_string_build | 1189.3 | 36.6 | 47.2 | 37.7 | 32.51× | ✓ |
| 06_prototype_calls | 496.6 | 240.8 | 83.4 | 42.4 | 2.06× | ✓ |
| 07_closures | 312.0 | 222.6 | 46.1 | 6.2 | 1.40× | ✓ |
| 08_json | 671.4 | 66.7 | 34.0 | 34.8 | 10.07× | ✓ |
| 09_regex | 417.1 | 31.3 | 10.4 | 6.3 | 13.34× | ✓ |
| 10_sort | 831.1 | 125.6 | 158.4 | 114.6 | 6.62× | ✓ |
| 11_map_set | 139.9 | 89.2 | 29.6 | 22.9 | 1.57× | ✓ |
| 12_classes | 128.5 | 88.1 | 23.2 | 3.6 | 1.46× | ✓ |
| 13_typed_array | 227.4 | 59.1 | 47.6 | 7.7 | 3.85× | ✓ |
| 14_nbody | 445.2 | 330.0 | 127.0 | 38.0 | 1.35× | ✓ |
| 15_string_ops | 761.1 | 27.6 | 19.9 | 20.5 | 27.54× | ✓ |
| 16_try_catch | — | 66.0 | 101.0 | 120.8 | — | ✓ |
| 17_destructuring | 1654.7 | 418.1 | 177.8 | 60.6 | 3.96× | ✓ |
| 18_generators | 464.0 | 250.2 | 69.9 | 19.2 | 1.85× | ✓ |
| 19_poly_props | 252.5 | 205.0 | 64.6 | 5.8 | 1.23× | ✓ |
| 20_sieve | 1066.7 | 206.6 | 168.4 | 15.4 | 5.16× | ✓ |
| 21_matrix | 178.4 | 87.8 | 40.8 | 5.9 | 2.03× | ✓ |
| 22_bigint | 1.0 | 1.8 | 0.4 | 0.5 | 0.56× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 3.13× Boa's speed, 0.46× V8-jitless's speed, and 0.155× full V8's speed (values above 1 mean priti12 is faster).
