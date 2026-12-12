// Runs the JavaScript workloads of JetStream 3 (https://github.com/WebKit/JetStream,
// BSD licence) on priti12, V8 with --jitless and full V8 (Node). Each benchmark runs in a
// fresh process and is scored the way JetStream scores it: First, Worst and Average
// iteration scores (5000 / ms), their geometric mean per benchmark, and the geometric
// mean over all benchmarks.
//
// The benchmark list, files and iteration counts are read from the suite's own
// JetStreamDriver.js. Benchmarks that need the shell's file preloading, compressed
// inputs, WebAssembly, workers or Intl are skipped and listed as such; Octane has its
// own runner (tools/octane/run.mjs).
//
// usage: node run.mjs <jetstream dir> <priti12 runfile binary> [--iters=N] [--engines=p,j,v]
//                     [--det] [name ...]
// --iters=N caps every benchmark's iteration count (the default keeps the suite's own).
// --det only writes the generated scripts and prints their paths (for profiling).
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdtempSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import vm from 'node:vm';

const [dir, runfile, ...rest] = process.argv.slice(2);
if (!dir || !runfile) {
  console.error('usage: node run.mjs <jetstream dir> <runfile> [--iters=N] [--engines=p,j,v] [--det] [name ...]');
  process.exit(2);
}
const opt = (k) => rest.find((a) => a.startsWith(`--${k}=`))?.split('=')[1];
const iterCap = opt('iters') ? Number(opt('iters')) : 0;
const engines = (opt('engines') || 'p,j,v').split(',');
const det = rest.includes('--det');
const only = rest.filter((a) => !a.startsWith('--'));

// Read the benchmark definitions by evaluating the driver up to the point where it starts
// running anything, with just enough of a shell around it.
function loadBenchmarks() {
  const lines = readFileSync(join(dir, 'JetStreamDriver.js'), 'utf8').split('\n');
  const stop = lines.findIndex((l) => l.startsWith('let benchmarks = [];'));
  const src = lines.slice(0, stop < 0 ? lines.length : stop).join('\n') + '\n;globalThis.__B = BENCHMARKS;';
  const params = { testIterationCountMap: {}, testWorstCaseCountMap: {}, prefetchResources: false, testList: [] };
  const quiet = { log() {}, warn() {}, error() {}, assert() {} };
  const ctx = { console: quiet, JetStreamParams: new Proxy(params, { get: (t, k) => t[k] }), isInBrowser: false, isD8: false, isSpiderMonkey: false, load() {}, performance };
  ctx.globalThis = ctx;
  vm.createContext(ctx);
  vm.runInContext(src, ctx, { filename: 'JetStreamDriver.js' });
  const out = [];
  for (const b of ctx.__B) {
    for (const x of b.benchmarks || [b]) {
      out.push({
        name: x.name, kind: x.constructor.name, files: x._files || [], iterations: x.iterations,
        worst: x.worstCaseCount ?? 0, random: !!x._deterministicRandom, browserTest: !!x._exposeBrowserTest,
        preload: (x._preloadEntries || []).length, tags: [...(b.tags || [])].concat([...(x.tags || [])]),
      });
    }
  }
  return out;
}

function skipReason(b) {
  const t = new Set(b.tags);
  if (!t.has('default') || !t.has('js')) return 'not a default JS benchmark';
  if (t.has('octane')) return 'Octane (own runner)';
  if (b.kind !== 'DefaultBenchmark' && b.kind !== 'AsyncBenchmark') return `${b.kind} harness`;
  if (b.preload) return 'needs preloaded files';
  if (b.files.some((f) => f.endsWith('.z'))) return 'compressed input';
  if (t.has('workertests')) return 'workers';
  return null;
}

const PRELUDE = `
var __out = [];
var print = function (s) { __out.push(String(s)); };
if (typeof console === 'undefined') globalThis.console = { log: print, warn: print, error: print, info: print, debug: print, assert() {} };
if (typeof performance === 'undefined') globalThis.performance = { now: function () { return Date.now(); } };
performance.mark = performance.mark || function (name) { return { name: name }; };
performance.measure = performance.measure || function () {};
if (typeof self === 'undefined') globalThis.self = globalThis;
if (typeof top === 'undefined') globalThis.top = globalThis;
globalThis.JetStream = { preload: {}, resources: {}, isInBrowser: false, isD8: false };
`;
const RANDOM = `
(function () {
  var initialSeed = 49734321, seed = initialSeed;
  Math.random = function () {
    seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffffffff;
    seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffffffff;
    seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffffffff;
    seed = ((seed + 0xd3a2646c) ^ (seed << 9)) & 0xffffffff;
    seed = ((seed + 0xfd7046c5) + (seed << 3)) & 0xffffffff;
    seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffffffff;
    return (seed >>> 0) / 0x100000000;
  };
  Math.random.__resetSeed = function () { seed = initialSeed; };
})();
`;

function driver(b, n) {
  const reset = b.random ? 'Math.random.__resetSeed();' : '';
  const body = (aw) => `
    var benchmark = new Benchmark({ iterationCount: ${n} });
    ${aw ? 'if (benchmark.init) await benchmark.init();' : ''}
    for (var i = 0; i < ${n}; i++) {
      if (benchmark.prepareForNextIteration) ${aw ? 'await ' : ''}benchmark.prepareForNextIteration();
      ${reset}
      var start = performance.now();
      ${aw ? 'await ' : ''}benchmark.runIteration(i);
      __res.push(Math.max(1, performance.now() - start));
    }
    if (benchmark.validate) benchmark.validate(${n});`;
  if (b.kind === 'AsyncBenchmark') {
    return `
var __res = [], __final = 'ERROR never finished';
(async function () { ${body(true)} })().then(
  function () { __final = 'RESULT ' + JSON.stringify(__res); },
  function (e) { __final = 'ERROR ' + e + (e && e.stack ? ' ' + String(e.stack).split('\\n')[1] : ''); });
globalThis.__jsAfter = function () { return __final; };
'PENDING'
`;
  }
  return `
var __res = [];
(function () {
  try { ${body(false)} return 'RESULT ' + JSON.stringify(__res); }
  catch (e) { return 'ERROR ' + e + (e && e.stack ? ' ' + String(e.stack).split('\\n')[1] : ''); }
})()
`;
}

// Node runs a file as a module, where top-level declarations are not globals as in a shell;
// run it as a classic script, let its promise jobs finish, then print what it reported.
const NODE_EVAL = `const f = process.argv[1], vm = require('vm'), fs = require('fs');
// UMD bundles would export to CommonJS instead of making globals, as they do in a shell.
delete globalThis.module; delete globalThis.exports; delete globalThis.require;
let r = vm.runInThisContext(fs.readFileSync(f, 'utf8'), { filename: f });
setTimeout(() => { if (typeof globalThis.__jsAfter === 'function') r = globalThis.__jsAfter(); console.log(r); }, 0);`;

function run(cmd, args) {
  try {
    return execFileSync(cmd, args, { encoding: 'utf8', maxBuffer: 1 << 26, timeout: 1200000, stdio: ['ignore', 'pipe', 'pipe'] });
  } catch (e) {
    return 'ERROR crashed ' + String(e.stderr || e.message).split('\n').filter(Boolean).slice(-1)[0];
  }
}

const mean = (xs) => xs.reduce((a, x) => a + x, 0) / xs.length;
const geomean = (xs) => Math.exp(xs.reduce((a, x) => a + Math.log(x), 0) / xs.length);
const toScore = (ms) => 5000 / Math.max(ms, 1);

// JetStream's DefaultBenchmark scoring: the first iteration, the mean of the worst few of
// the rest, and the mean of the rest.
function scoreOf(out, b, n) {
  const lines = out.trim().split('\n');
  const m = lines.find((l) => l.startsWith('RESULT ')) ;
  if (!m) return (lines.find((l) => l.startsWith('ERROR')) || 'no result: ' + lines.slice(-1)[0] || '').slice(0, 110);
  const times = JSON.parse(m.slice(7));
  const subs = [toScore(times[0])];
  const restT = times.slice(1).sort((a, x) => x - a);
  const worst = Math.min(b.worst, Math.max(0, restT.length - 1));
  if (worst > 0) subs.push(toScore(mean(restT.slice(0, worst))));
  if (restT.length) subs.push(toScore(mean(restT)));
  return geomean(subs);
}

const all = loadBenchmarks();
const tmp = mkdtempSync(join(tmpdir(), 'jetstream-'));
const rows = [];
const skipped = [];
for (const b of all) {
  if (only.length && !only.includes(b.name)) continue;
  const why = only.length ? null : skipReason(b);
  if (why) { skipped.push(`${b.name} (${why})`); continue; }
  const n = iterCap ? Math.min(iterCap, b.iterations) : b.iterations;
  const parts = [PRELUDE, b.random ? RANDOM : '', ...b.files.map((f) => readFileSync(join(dir, f), 'utf8')), driver(b, n)];
  const file = join(tmp, b.name + '.js');
  writeFileSync(file, parts.join('\n;\n'));
  if (det) { console.log(file); continue; }
  const row = { name: b.name, iterations: n };
  if (engines.includes('p')) row.priti12 = scoreOf(run(runfile, [file]), b, n);
  if (engines.includes('j')) row.v8_jitless = scoreOf(run(process.execPath, ['--jitless', '-e', NODE_EVAL, file]), b, n);
  if (engines.includes('v')) row.v8 = scoreOf(run(process.execPath, ['-e', NODE_EVAL, file]), b, n);
  rows.push(row);
  const f = (x) => (typeof x === 'number' ? x.toFixed(2) : String(x)).padStart(9);
  console.log(`${b.name.padEnd(30)} priti12 ${f(row.priti12)}   v8-jitless ${f(row.v8_jitless)}   v8 ${f(row.v8)}`);
}
if (det) process.exit(0);
const geo = (k) => {
  const xs = rows.map((r) => r[k]).filter((x) => typeof x === 'number');
  if (!xs.length) return 'n/a';
  return geomean(xs).toFixed(2) + (xs.length < rows.length ? ` (${rows.length - xs.length} failed)` : '');
};
console.log(`\nJetStream JS score (geomean of ${rows.length})  priti12 ${geo('priti12')}   v8-jitless ${geo('v8_jitless')}   v8 ${geo('v8')}`);
if (skipped.length) console.log(`skipped: ${skipped.join(', ')}`);
writeFileSync(join(tmp, 'results.json'), JSON.stringify(rows, null, 1));
console.log('results: ' + join(tmp, 'results.json'));
