function run() { const n = 90; const A = [], B = [];
  for (let i = 0; i < n; i++) { A.push([]); B.push([]); for (let j = 0; j < n; j++) { A[i].push((i + j) % 7); B[i].push((i * j) % 5); } }
  const C = []; for (let i = 0; i < n; i++) { const row = []; for (let j = 0; j < n; j++) { let s = 0; for (let k = 0; k < n; k++) s += A[i][k] * B[k][j]; row.push(s); } C.push(row); }
  let t = 0; for (const row of C) for (const v of row) t += v; return t; }
run();
