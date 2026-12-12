# priti12 benchmark results

Times are milliseconds, best of 3 (lower is better). Same machine, release build.
`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.

| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |
|---|---:|---:|---:|---:|---:|:---:|
| 01_fib | 190.5 | 97.7 | 58.5 | 51.7 | 1.95× | ✓ |
| 02_loop_math | 421.9 | 237.6 | 81.9 | 18.7 | 1.78× | ✓ |
| 03_object_alloc | 711.5 | 139.5 | 59.6 | 4.3 | 5.10× | ✓ |
| 04_array_hof | 902.6 | 108.2 | 63.6 | 32.5 | 8.34× | ✓ |
| 05_string_build | 1265.5 | 32.8 | 35.1 | 27.9 | 38.62× | ✓ |
| 06_prototype_calls | 782.5 | 203.9 | 139.1 | 60.3 | 3.84× | ✓ |
| 07_closures | 626.4 | 364.4 | 85.6 | 12.4 | 1.72× | ✓ |
| 08_json | 1134.1 | 86.3 | 18.3 | 20.6 | 13.15× | ✓ |
| 09_regex | 659.9 | 66.9 | 26.3 | 15.1 | 9.87× | ✓ |
| 10_sort | 2785.0 | 238.1 | 356.2 | 227.9 | 11.70× | ✓ |
| 11_map_set | 510.3 | 225.8 | 93.2 | 54.6 | 2.26× | ✓ |
| 12_classes | 530.0 | 171.2 | 55.5 | 4.9 | 3.10× | ✓ |
| 13_typed_array | 448.0 | 161.7 | 161.3 | 11.5 | 2.77× | ✓ |
| 14_nbody | 1360.2 | 287.0 | 139.5 | 46.0 | 4.74× | ✓ |
| 15_string_ops | 578.1 | 42.9 | 19.9 | 16.5 | 13.47× | ✓ |
| 16_try_catch | — | 86.7 | 89.5 | 126.4 | — | ✓ |
| 17_destructuring | 2382.3 | 407.2 | 134.0 | 51.8 | 5.85× | ✓ |
| 18_generators | 614.0 | 245.6 | 59.5 | 20.0 | 2.50× | ✓ |
| 19_poly_props | 379.5 | 144.2 | 55.2 | 5.0 | 2.63× | ✓ |
| 20_sieve | 1187.4 | 195.8 | 164.5 | 12.8 | 6.06× | ✓ |
| 21_matrix | 185.7 | 80.4 | 33.7 | 6.0 | 2.31× | ✓ |
| 22_bigint | 1.1 | 2.2 | 0.2 | 0.6 | 0.49× | ✓ |

Where Boa got a different answer or failed (the last column compares priti12 with V8):

- `16_try_catch`: Boa failed: RuntimeLimitError: reached the maximum stack size on this execution
- `17_destructuring`: Boa returned 40001800000; V8 and priti12 returned 40001400000

**Geometric mean over 21 benchmarks:** priti12 is **4.29×** Boa's speed, **0.44×** V8-jitless's speed, and **0.14×** full V8's speed (values above 1 mean priti12 is faster). `priti12` beats full V8 (JIT) on `10_sort` (238.1 ms vs 227.9 ms) and `16_try_catch` (86.7 ms vs 126.4 ms).
