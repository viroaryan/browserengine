function run() { let t = 0; for (let i = 0; i < 200000; i++) { const o = { a: i, b: [i, i + 1, i + 2], c: { d: i } };
    const { a, b: [x, , z], c: { d }, ...rest } = o; const arr = [a, x, z, d, ...[1, 2]]; t += arr.length + a + z + Object.keys(rest).length; } return t; }
run();
