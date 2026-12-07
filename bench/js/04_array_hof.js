function run() { const a = []; for (let i = 0; i < 300000; i++) a.push(i);
  let s = 0; for (let r = 0; r < 3; r++) s += a.map(x => x * 2).filter(x => x % 3 === 0).reduce((p, x) => p + x, 0); return s; }
run();
