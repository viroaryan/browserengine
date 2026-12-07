function run() { let seed = 42; const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
  let s = 0; for (let r = 0; r < 5; r++) { const a = []; for (let i = 0; i < 50000; i++) a.push(rnd());
    a.sort((x, y) => x - y); s += a[100] + a[49000]; } return Math.round(s * 1e6); }
run();
