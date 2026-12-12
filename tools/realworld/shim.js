// Minimal host environment shared by Node (vm.runInNewContext) and priti12 for the
// real-world library tests: browser-style globals and virtual timers.
var window = globalThis, self = globalThis;
(function () {
  var timers = [], seq = 0, now = 0;
  globalThis.setTimeout = function (fn, ms) {
    var args = Array.prototype.slice.call(arguments, 2);
    var id = ++seq;
    timers.push({ id: id, at: now + (+ms || 0), seq: id, fn: fn, args: args });
    return id;
  };
  globalThis.setInterval = function (fn, ms) {
    var id = ++seq;
    var t = { id: id, at: now + Math.max(1, +ms || 0), seq: id, args: [] };
    t.fn = function () { t.at = now + Math.max(1, +ms || 0); t.seq = ++seq; timers.push(t); fn(); };
    timers.push(t);
    return id;
  };
  globalThis.clearTimeout = globalThis.clearInterval = function (id) {
    timers = timers.filter(function (t) { return t.id !== id; });
  };
  globalThis.setImmediate = function (fn) { return globalThis.setTimeout(fn, 0); };
  globalThis.__runTimer = function () {
    if (!timers.length) return false;
    timers.sort(function (a, b) { return a.at - b.at || a.seq - b.seq; });
    var t = timers.shift();
    now = Math.max(now, t.at);
    t.fn.apply(undefined, t.args);
    return true;
  };
  var logs = [];
  globalThis.console = {
    log: function () { logs.push(Array.prototype.join.call(arguments, ' ')); },
    warn: function () {}, error: function () {}, info: function () {}, debug: function () {}
  };
  globalThis.__logs = logs;
})();
