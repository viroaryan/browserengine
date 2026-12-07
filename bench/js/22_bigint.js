function run() { let a = 1n, b = 1n; for (let i = 0; i < 3000; i++) { const t = a + b; a = b; b = t; } return (b % 1000000007n).toString() + ':' + b.toString().length; }
run();
