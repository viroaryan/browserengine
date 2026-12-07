function* range(n) { for (let i = 0; i < n; i++) yield i; }
function* evens(it) { for (const x of it) if (x % 2 === 0) yield x; }
function run() { let s = 0; for (let r = 0; r < 5; r++) for (const v of evens(range(100000))) s += v; return s; }
run();
