# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 164.4 | 78.2 | 55.6 | 47.8 | 2.10× | ✓ |
| 02_loop_math | 315.8 | 224.6 | 72.9 | 18.5 | 1.41× | ✓ |
| 03_object_alloc | 596.6 | 132.7 | 33.2 | 3.5 | 4.50× | ✓ |
| 04_array_hof | 782.7 | 272.1 | 42.9 | 22.8 | 2.88× | ✓ |
| 05_string_build | 1136.4 | 32.8 | 29.8 | 22.7 | 34.62× | ✓ |
| 06_prototype_calls | 670.5 | 234.3 | 57.6 | 34.6 | 2.86× | ✓ |
| 07_closures | 400.9 | 164.0 | 31.4 | 4.2 | 2.44× | ✓ |
| 08_json | 707.9 | 79.0 | 13.8 | 12.6 | 8.96× | ✓ |
| 09_regex | 395.2 | 39.2 | 8.6 | 3.5 | 10.08× | ✓ |
| 10_sort | 1054.6 | 542.4 | 122.2 | 80.1 | 1.94× | ✓ |
| 11_map_set | 192.3 | 117.1 | 27.6 | 19.0 | 1.64× | ✓ |
| 12_classes | 214.0 | 71.5 | 17.4 | 2.3 | 2.99× | ✓ |
| 13_typed_array | 238.4 | 46.6 | 35.7 | 4.7 | 5.11× | ✓ |
| 14_nbody | 643.9 | 203.9 | 100.8 | 26.2 | 3.16× | ✓ |
| 15_string_ops | 542.4 | 65.2 | 11.7 | 12.1 | 8.31× | ✓ |
| 16_try_catch | — | 71.5 | 68.9 | 63.3 | — | ✓ |
| 17_destructuring | 2009.5 | 365.7 | 149.9 | 40.5 | 5.49× | ✓ |
| 18_generators | 568.7 | 225.3 | 55.8 | 13.7 | 2.52× | ✓ |
| 19_poly_props | 390.0 | 151.5 | 39.1 | 4.5 | 2.57× | ✓ |
| 20_sieve | 1045.7 | 237.8 | 115.5 | 11.1 | 4.40× | ✓ |
| 21_matrix | 199.4 | 75.5 | 27.9 | 3.9 | 2.64× | ✓ |
| 22_bigint | 0.9 | 3.6 | 0.3 | 0.4 | 0.26× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 3.36× Boa's speed, 0.29× V8-jitless's speed, and 0.095× full V8's speed (values above 1 mean priti12 is faster).
