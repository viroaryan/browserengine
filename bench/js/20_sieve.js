function run() { const n = 2000000; const sieve = new Uint8Array(n + 1); let c = 0;
  for (let i = 2; i <= n; i++) { if (sieve[i]) continue; c++; for (let j = i * 2; j <= n; j += i) sieve[j] = 1; } return c; }
run();
