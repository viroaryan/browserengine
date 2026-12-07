// Runs one benchmark file in a fresh V8 context, best of 3: prints {"ms":..,"result":".."}.
const vm = require('vm');
const fs = require('fs');
const src = fs.readFileSync(process.argv[2], 'utf8');
let best = Infinity, result = '';
for (let r = 0; r < 3; r++) {
  const ctx = vm.createContext({});
  const t = process.hrtime.bigint();
  const v = vm.runInContext(src, ctx);
  const ms = Number(process.hrtime.bigint() - t) / 1e6;
  if (ms < best) best = ms;
  result = String(v);
}
console.log(JSON.stringify({ ms: best, result }));
