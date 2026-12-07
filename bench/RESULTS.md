# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 189.8 | 94.1 | 53.9 | 50.2 | 2.02× | ✓ |
| 02_loop_math | 387.2 | 272.4 | 81.2 | 18.9 | 1.42× | ✓ |
| 03_object_alloc | 710.3 | 231.5 | 41.6 | 3.6 | 3.07× | ✓ |
| 04_array_hof | 775.0 | 381.4 | 50.8 | 25.4 | 2.03× | ✓ |
| 05_string_build | 1090.5 | 903.5 | 37.3 | 32.6 | 1.21× | ✓ |
| 06_prototype_calls | 699.8 | 263.5 | 81.2 | 33.0 | 2.66× | ✓ |
| 07_closures | 490.8 | 202.2 | 36.3 | 4.8 | 2.43× | ✓ |
| 08_json | 819.8 | 218.9 | 14.1 | 15.8 | 3.75× | ✓ |
| 09_regex | 425.6 | 176.0 | 10.4 | 3.4 | 2.42× | ✓ |
| 10_sort | 1093.8 | 739.5 | 140.9 | 91.3 | 1.48× | ✓ |
| 11_map_set | 203.9 | 181.9 | 31.8 | 21.0 | 1.12× | ✓ |
| 12_classes | 218.5 | 96.9 | 17.0 | 3.0 | 2.25× | ✓ |
| 13_typed_array | 271.3 | 108.3 | 35.4 | 4.9 | 2.51× | ✓ |
| 14_nbody | 703.8 | 240.3 | 130.5 | 29.2 | 2.93× | ✓ |
| 15_string_ops | 567.3 | 73.3 | 11.8 | 12.1 | 7.74× | ✓ |
| 16_try_catch | — | 70.4 | 74.1 | 73.0 | — | ✓ |
| 17_destructuring | 2322.9 | 462.0 | 161.8 | 46.3 | 5.03× | ✓ |
| 18_generators | 614.6 | 507.6 | 61.6 | 17.4 | 1.21× | ✓ |
| 19_poly_props | 389.4 | 254.8 | 45.4 | 4.9 | 1.53× | ✓ |
| 20_sieve | 1262.0 | 410.8 | 140.1 | 12.4 | 3.07× | ✓ |
| 21_matrix | 230.7 | 107.5 | 31.3 | 4.7 | 2.15× | ✓ |
| 22_bigint | 1.3 | 2.4 | 0.4 | 0.2 | 0.55× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
    at risky (unknown at :1:45)
    at run (unknown at :2:91)
    at <main> (unknown at :3:4)
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is 2.14× Boa's speed, 0.19× V8-jitless's speed, and 0.060× full V8's speed (values above 1 mean priti12 is faster).
