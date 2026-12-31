// EventSource (HTML §9.2) over the engine's streaming reader (`sse.rs`).
//
// `__nirvanaSseOpen(url, withCredentials)` starts the connection on a background thread;
// the host pump delivers open / message / error / closed events as JSON to
// `__nirvanaSseEvents`.
(function () {
  var g = globalThis;
  if (typeof __nirvanaSseOpen !== 'function') return;

  var live = {};

  function makeEvent(type, init) {
    var ev = null;
    try {
      if (type !== 'open' && type !== 'error' && typeof g.MessageEvent === 'function') ev = new g.MessageEvent(type, init);
      else if (typeof g.Event === 'function') ev = new g.Event(type);
    } catch (e) { ev = null; }
    if (!ev) ev = { type: type };
    for (var k in init) {
      if (!(k in ev)) { try { ev[k] = init[k]; } catch (e) { /* read-only */ } }
    }
    return ev;
  }

  g.__nirvanaSseEvents = function (json) {
    var evs;
    try { evs = JSON.parse(json); } catch (e) { return; }
    for (var i = 0; i < evs.length; i++) {
      var ev = evs[i], es = live[ev.id];
      if (!es) continue;
      if (es.readyState === 2) { delete live[ev.id]; continue; }
      if (ev.type === 'open') {
        es.readyState = 1;
        es._dispatch(makeEvent('open', {}));
      } else if (ev.type === 'message') {
        es._dispatch(makeEvent(ev.kind || 'message', { data: ev.data, origin: es._origin, lastEventId: ev.lastId || '' }));
      } else if (ev.type === 'error') {
        // The connection dropped; the engine reconnects after the retry time.
        es.readyState = 0;
        es._dispatch(makeEvent('error', {}));
      } else if (ev.type === 'closed') {
        es.readyState = 2;
        delete live[ev.id];
        es._dispatch(makeEvent('error', {}));
      }
    }
  };

  function EventSource(url, init) {
    if (!(this instanceof EventSource)) throw new TypeError("Failed to construct 'EventSource': Please use the 'new' operator");
    if (arguments.length < 1) throw new TypeError("Failed to construct 'EventSource': 1 argument required");
    var creds = !!(init && init.withCredentials);
    var opened;
    try {
      opened = __nirvanaSseOpen(String(url), creds);
    } catch (e) {
      var msg = String((e && e.message) || e);
      if (/invalid|not http/.test(msg) && typeof g.DOMException === 'function') throw new g.DOMException(msg, 'SyntaxError');
      // Refused by policy: the source fails asynchronously, as if the network said no.
      this.url = String(url); this.withCredentials = creds; this.readyState = 2; this._ls = {};
      var self = this;
      setTimeout(function () { self._dispatch(makeEvent('error', {})); }, 0);
      return;
    }
    this._id = opened[0];
    this.url = opened[1];
    this.withCredentials = creds;
    this.readyState = 0;
    this._ls = {};
    try { this._origin = new g.URL(this.url).origin; } catch (e) { this._origin = ''; }
    live[this._id] = this;
  }

  EventSource.prototype._dispatch = function (ev) {
    try { Object.defineProperty(ev, 'target', { value: this, configurable: true }); } catch (e) { /* keep */ }
    try { Object.defineProperty(ev, 'currentTarget', { value: this, configurable: true }); } catch (e) { /* keep */ }
    var fns = (this._ls[ev.type] || []).slice();
    for (var i = 0; i < fns.length; i++) {
      try {
        var f = fns[i];
        if (typeof f === 'function') f.call(this, ev);
        else if (f && typeof f.handleEvent === 'function') f.handleEvent(ev);
      } catch (e) { if (typeof g.reportError === 'function') g.reportError(e); }
    }
    var on = this['on' + ev.type];
    if (typeof on === 'function') {
      try { on.call(this, ev); } catch (e) { if (typeof g.reportError === 'function') g.reportError(e); }
    }
  };
  EventSource.prototype.addEventListener = function (t, fn) {
    if (fn == null) return;
    var a = this._ls[String(t)] = this._ls[String(t)] || [];
    if (a.indexOf(fn) < 0) a.push(fn);
  };
  EventSource.prototype.removeEventListener = function (t, fn) {
    var a = this._ls[String(t)] || [], i = a.indexOf(fn);
    if (i >= 0) a.splice(i, 1);
  };
  EventSource.prototype.dispatchEvent = function (ev) { this._dispatch(ev); return true; };
  EventSource.prototype.close = function () {
    if (this.readyState === 2) return;
    this.readyState = 2;
    if (this._id != null) {
      delete live[this._id];
      __nirvanaSseClose(this._id);
    }
  };
  EventSource.CONNECTING = 0; EventSource.OPEN = 1; EventSource.CLOSED = 2;
  EventSource.prototype.CONNECTING = 0; EventSource.prototype.OPEN = 1; EventSource.prototype.CLOSED = 2;
  g.EventSource = EventSource;
})();
