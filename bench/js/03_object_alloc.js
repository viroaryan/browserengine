function run() { let t = 0; for (let i = 0; i < 500000; i++) { const o = { a: i, b: i * 2, c: { d: i } }; t += o.a + o.b + o.c.d; } return t; }
run();
