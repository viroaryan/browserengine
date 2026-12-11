// Real-world library tests: runs each case in Node and in priti12 and compares results.
//   node tools/realworld/run.mjs <pkg-dir> <engine-binary> [case-name-filter]
// <pkg-dir> holds the npm packages unpacked as <name>-<version>/package/.
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { spawnSync } from 'node:child_process';
import { cases } from './cases.mjs';

const [pkgDir, engine, filter] = process.argv.slice(2);
const here = path.dirname(new URL(import.meta.url).pathname);
const outDir = path.join(path.dirname(pkgDir), 'out');
fs.mkdirSync(outDir, { recursive: true });
const shim = fs.readFileSync(path.join(here, 'shim.js'), 'utf8');

function build(c) {
  let src = shim + '\n';
  let texts = 0;
  for (const f of c.files) {
    const file = typeof f === 'string' ? { path: f } : f;
    const code = fs.readFileSync(path.join(pkgDir, file.path), 'utf8');
    if (file.asText) {
      src += `;globalThis.__text${texts++} = ${JSON.stringify(code)};\n`;
    } else if (file.cjs) {
      src += `;(function(){var module={exports:{}};var exports=module.exports;\n${code}\n;globalThis[${JSON.stringify(file.cjs)}]=module.exports;})();\n`;
    } else {
      src += `;${code}\n`;
    }
  }
  src += `;try {\n${c.test}\n} catch (e) { globalThis.__result = 'THREW ' + (e && e.stack || e); }\n`;
  return src;
}

async function runNode(src) {
  const ctx = vm.createContext({});
  const t0 = performance.now();
  try {
    vm.runInContext(src, ctx, { timeout: 120000 });
    for (let i = 0; i < 100000; i++) {
      await new Promise((r) => setImmediate(r));
      if (!vm.runInContext("typeof __runTimer === 'function' && __runTimer()", ctx)) {
        await new Promise((r) => setImmediate(r));
        break;
      }
    }
    return { out: String(vm.runInContext('String(globalThis.__result)', ctx)), ms: performance.now() - t0 };
  } catch (e) {
    return { out: 'ERROR ' + e, ms: performance.now() - t0 };
  }
}

function runEngine(file) {
  const r = spawnSync(engine, [file], { encoding: 'utf8', timeout: 300000, maxBuffer: 1 << 28 });
  const m = /time_ms=(\d+)/.exec(r.stderr || '');
  let out = (r.stdout || '').replace(/\n$/, '');
  if (r.error) out = 'ERROR ' + r.error.message;
  else if (r.status !== 0) out = `CRASH status=${r.status} signal=${r.signal} ${(r.stderr || '').slice(-400)}`;
  return { out, ms: m ? +m[1] : NaN };
}

const results = [];
for (const c of cases) {
  if (filter && !c.name.includes(filter)) continue;
  const src = build(c);
  const file = path.join(outDir, c.name + '.js');
  fs.writeFileSync(file, src);
  const n = await runNode(src);
  const e = runEngine(file);
  const ok = n.out === e.out && !n.out.startsWith('ERROR') && !n.out.startsWith('THREW');
  results.push({ name: c.name, ok, nodeMs: Math.round(n.ms), engineMs: e.ms, node: n.out.slice(0, 300), engine: e.out.slice(0, 600) });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${c.name.padEnd(28)} node ${String(Math.round(n.ms)).padStart(6)} ms   priti12 ${String(e.ms).padStart(6)} ms`);
  if (!ok) {
    console.log('   node:    ' + n.out.slice(0, 300).replace(/\n/g, '\\n'));
    console.log('   priti12: ' + e.out.slice(0, 600).replace(/\n/g, '\\n'));
  }
}
const passed = results.filter((r) => r.ok).length;
console.log(`\nrealworld: ${passed}/${results.length} cases match Node`);
fs.writeFileSync(path.join(outDir, 'summary.json'), JSON.stringify(results, null, 2));
