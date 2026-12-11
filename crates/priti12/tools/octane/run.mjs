// Runs the Octane 2.0 suite (https://github.com/chromium/octane, BSD licence) on priti12,
// V8 with --jitless and full V8 (Node), each suite in a fresh process, and prints a
// table of scores (higher is better) plus the geometric mean.
//
// usage: node run.mjs <octane dir> <priti12 runfile binary> [--det] [suite ...]
// --det=N writes files that run each benchmark exactly N times with no timing, and only
// prints their paths: a fixed amount of work for instruction-count profiling and A/B
// comparisons, which wall-clock scores on a shared machine are too noisy for.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';

const SUITES = {
  Richards: ['richards.js'],
  DeltaBlue: ['deltablue.js'],
  Crypto: ['crypto.js'],
  RayTrace: ['raytrace.js'],
  EarleyBoyer: ['earley-boyer.js'],
  RegExp: ['regexp.js'],
  Splay: ['splay.js'],
  NavierStokes: ['navier-stokes.js'],
  PdfJS: ['pdfjs.js'],
  Mandreel: ['mandreel.js'],
  Gameboy: ['gbemu-part1.js', 'gbemu-part2.js'],
  CodeLoad: ['code-load.js'],
  Box2D: ['box2d.js'],
  zlib: ['zlib.js', 'zlib-data.js'],
  Typescript: ['typescript.js', 'typescript-input.js', 'typescript-compiler.js'],
};

const [dir, runfile, ...rest] = process.argv.slice(2);
const detArg = rest.find((a) => a.startsWith('--det='));
const det = detArg ? Number(detArg.slice(6)) : 0;
const only = rest.filter((a) => !a.startsWith('--det='));
const tmp = mkdtempSync(join(tmpdir(), 'octane-'));
// Shell globals the suites expect (zlib's Emscripten code reads files with read()).
const PRELUDE = `
var __out = [];
function print(s) { __out.push(String(s)); }
function read() { return ''; }
`;
const DET_DRIVER = `
BenchmarkSuite.suites.forEach(function (s) {
  s.benchmarks.forEach(function (b) {
    b.Setup();
    for (var i = 0; i < ${det}; i++) b.run();
    b.TearDown();
  });
});
'done'
`;
const DRIVER = `
BenchmarkSuite.config.doWarmup = undefined;
BenchmarkSuite.config.doDeterministic = undefined;
BenchmarkSuite.RunSuites({
  NotifyResult: function (n, r) { __out.push('RESULT ' + n + ' ' + r); },
  NotifyError: function (n, e) { __out.push('ERROR ' + n + ' ' + e); },
  NotifyScore: function (s) {},
});
__out.join('\\n')
`;

// Node runs a file as a module, where top-level declarations are not globals as in a
// shell; run it as a classic script instead and print what it returns.
const NODE_EVAL = "const f = process.argv[1]; console.log(require('vm').runInThisContext(require('fs').readFileSync(f, 'utf8'), { filename: f }))";

function run(cmd, args) {
  try {
    return execFileSync(cmd, args, { encoding: 'utf8', maxBuffer: 1 << 26, timeout: 600000, stdio: ['ignore', 'pipe', 'pipe'] });
  } catch (e) {
    return 'ERROR crashed ' + String(e.stderr || e.message).split('\n')[0];
  }
}

function score(out, name) {
  const m = out.match(new RegExp('RESULT ' + name + ' ([0-9.]+)'));
  if (m) return Number(m[1]);
  const e = out.match(/ERROR.*/);
  return e ? e[0].slice(0, 80) : 'no result';
}

const rows = [];
for (const [name, files] of Object.entries(SUITES)) {
  if (only.length && !only.includes(name)) continue;
  const src = [PRELUDE, readFileSync(join(dir, 'base.js'), 'utf8'), ...files.map((f) => readFileSync(join(dir, f), 'utf8')), det ? DET_DRIVER : DRIVER].join('\n;\n');
  const file = join(tmp, name + '.js');
  writeFileSync(file, src);
  if (det) {
    console.log(file);
    continue;
  }
  const p = score(run(runfile, [file]), name);
  const j = score(run(process.execPath, ['--jitless', '-e', NODE_EVAL, file]), name);
  const v = score(run(process.execPath, ['-e', NODE_EVAL, file]), name);
  rows.push({ name, priti12: p, v8_jitless: j, v8: v });
  console.log(`${name.padEnd(14)} priti12 ${String(p).padStart(8)}   v8-jitless ${String(j).padStart(8)}   v8 ${String(v).padStart(8)}`);
}
if (det) process.exit(0);
const geo = (k) => {
  const xs = rows.map((r) => r[k]).filter((x) => typeof x === 'number');
  return xs.length === rows.length ? Math.exp(xs.reduce((a, x) => a + Math.log(x), 0) / xs.length).toFixed(0) : 'n/a (some suites failed)';
};
console.log(`\nOctane score (geomean)  priti12 ${geo('priti12')}   v8-jitless ${geo('v8_jitless')}   v8 ${geo('v8')}`);
writeFileSync(join(tmp, 'results.json'), JSON.stringify(rows, null, 1));
console.log('results: ' + join(tmp, 'results.json'));
