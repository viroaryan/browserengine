function run() { const objs = [{ a: 1, x: 1 }, { b: 2, x: 2 }, { c: 3, x: 3 }, { d: 4, x: 4 }];
  let s = 0; for (let i = 0; i < 2000000; i++) s += objs[i & 3].x; return s; }
run();
