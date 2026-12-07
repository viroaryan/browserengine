function run() { const n = 100000; const a = new Float64Array(n), b = new Float64Array(n);
  for (let i = 0; i < n; i++) { a[i] = i * 0.5; b[i] = (n - i) * 0.25; }
  let dot = 0; for (let r = 0; r < 10; r++) for (let i = 0; i < n; i++) dot += a[i] * b[i]; return Math.round(dot / 1e6); }
run();
