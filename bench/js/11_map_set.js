function run() { const m = new Map(); const st = new Set();
  for (let i = 0; i < 200000; i++) { m.set('k' + (i % 5000), i); st.add(i % 7919); }
  let s = 0; for (const [k, v] of m) s += v; for (const v of st) s += v; return s + m.size + st.size; }
run();
