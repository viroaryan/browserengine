# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 219.7 | 100.5 | 82.3 | 67.0 | 2.19× | ✓ |
| 02_loop_math | 468.9 | 268.5 | 73.0 | 19.5 | 1.75× | ✓ |
| 03_object_alloc | 793.8 | 233.1 | 35.5 | 3.7 | 3.41× | ✓ |
| 04_array_hof | 894.5 | 396.4 | 47.2 | 24.2 | 2.26× | ✓ |
| 05_string_build | 1221.0 | 1025.3 | 41.0 | 32.9 | 1.19× | ✓ |
| 06_prototype_calls | 702.6 | 271.0 | 62.1 | 31.6 | 2.59× | ✓ |
| 07_closures | 458.2 | 195.0 | 40.5 | 4.6 | 2.35× | ✓ |
| 08_json | 753.4 | 208.4 | 14.3 | 13.6 | 3.61× | ✓ |
| 09_regex | 414.8 | 158.2 | 9.5 | 4.0 | 2.62× | ✓ |
| 10_sort | 1171.3 | 653.1 | 135.8 | 83.8 | 1.79× | ✓ |
| 11_map_set | 176.4 | 167.3 | 29.2 | 21.2 | 1.05× | ✓ |
| 12_classes | 222.4 | 82.7 | 18.6 | 2.8 | 2.69× | ✓ |
| 13_typed_array | 268.2 | 103.2 | 45.0 | 5.0 | 2.60× | ✓ |
| 14_nbody | 671.2 | 238.3 | 108.9 | 27.2 | 2.82× | ✓ |
| 15_string_ops | 550.2 | 75.8 | 11.4 | 12.8 | 7.25× | ✓ |
| 16_try_catch | — | 62.5 | 77.1 | 61.7 | — | ✓ |
| 17_destructuring | 2216.5 | 427.2 | 149.7 | 43.3 | 5.19× | ✓ |
| 18_generators | 590.4 | 497.3 | 63.2 | 15.1 | 1.19× | ✓ |
| 19_poly_props | 437.7 | 234.3 | 42.4 | 4.8 | 1.87× | ✓ |
| 20_sieve | 1369.2 | 387.2 | 145.6 | 12.3 | 3.54× | ✓ |
| 21_matrix | 269.7 | 98.4 | 33.1 | 3.7 | 2.74× | ✓ |
| 22_bigint | 1.3 | 1.7 | 0.2 | 0.3 | 0.74× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 2.31× Boa's speed, 0.19× V8-jitless's speed, and 0.063× full V8's speed (values above 1 mean priti12 is faster).
