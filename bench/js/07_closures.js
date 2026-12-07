function makeCounter() { let c = 0; return { inc() { c++; return c; }, get() { return c; } }; }
function run() { let total = 0; for (let i = 0; i < 20000; i++) { const k = makeCounter(); for (let j = 0; j < 50; j++) k.inc(); total += k.get(); } return total; }
run();
