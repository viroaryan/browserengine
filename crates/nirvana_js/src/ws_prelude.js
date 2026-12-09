// The page-facing `WebSocket` class over the engine's RFC 6455 bridge.
//
// Frames cross to Rust through four natives:
//   __nirvanaWsOpen(url, protocols[]) -> id        (throws when policy refuses)
//   __nirvanaWsSend(id, kind, data)                kind 0 = text, 1 = base64 binary
//   __nirvanaWsClose(id, code, reason)
//   __nirvanaWsBuffered(id) -> bytes not yet written
// The host pump delivers queued socket events as JSON to `__nirvanaWsEvents`.
(function () {
  var g = globalThis;
  if (typeof g.WebSocket !== 'undefined') return;
  if (typeof __nirvanaWsOpen !== 'function') return;

  // Live sockets by id; entries are removed when their close event arrives.
  var live = {};

  function utf8ToB64(u8) {
    var s = '', CH = 0x8000;
    for (var i = 0; i < u8.length; i += CH) {
      s += String.fromCharCode.apply(null, u8.subarray(i, Math.min(i + CH, u8.length)));
    }
    return btoa(s);
  }

  function b64ToU8(b64) {
    var s = atob(b64), u8 = new Uint8Array(s.length);
    for (var i = 0; i < s.length; i++) u8[i] = s.charCodeAt(i);
    return u8;
  }

  function invalidState(msg) {
    if (typeof g.DOMException === 'function') return new g.DOMException(msg, 'InvalidStateError');
    return new TypeError(msg);
  }

  g.__nirvanaWsEvents = function (json) {
    var evs;
    try { evs = JSON.parse(json); } catch (e) { return; }
    for (var i = 0; i < evs.length; i++) {
      var ev = evs[i], ws = live[ev.id];
      if (!ws) continue;
      if (ev.type === 'open') {
        ws.readyState = 1;
        ws.protocol = ev.protocol || '';
        ws._dispatch('open', {});
      } else if (ev.type === 'message') {
        var data;
        if (ev.b64 != null) {
          var u8 = b64ToU8(ev.b64);
          data = ws.binaryType === 'arraybuffer' || typeof g.Blob !== 'function'
            ? u8.buffer : new g.Blob([u8], { type: '' });
        } else {
          data = ev.data;
        }
        ws._dispatch('message', { data: data, origin: ws.url });
      } else if (ev.type === 'close') {
        ws.readyState = 3;
        delete live[ev.id];
        ws._dispatch('close', { code: ev.code || 1006, reason: ev.reason || '', wasClean: !!ev.clean });
      } else if (ev.type === 'error') {
        ws._dispatch('error', { message: ev.message || 'WebSocket error' });
      }
    }
  };

  function WebSocket(url, protocols) {
    if (!(this instanceof WebSocket)) throw new TypeError("Constructor WebSocket requires 'new'");
    url = String(url);
    if (!/^wss?:\/\//i.test(url)) {
      throw new SyntaxError("Failed to construct 'WebSocket': the URL '" + url + "' is invalid");
    }
    this.url = url;
    this.readyState = 0; // CONNECTING
    this.bufferedAmount = 0;
    this.binaryType = 'blob';
    this.protocol = '';
    this.extensions = '';
    this._id = null;
    this._ls = {};
    var self = this;
    var id;
    try {
      id = __nirvanaWsOpen(url, protocols == null ? [] : (Array.isArray(protocols) ? protocols : [String(protocols)]));
    } catch (e) {
      // The network or policy refused the handshake: error then close, asynchronously,
      // exactly as if the server had said no.
      setTimeout(function () {
        self._dispatch('error', { message: String((e && e.message) || e) });
        self.readyState = 3;
        self._dispatch('close', { code: 1006, reason: '', wasClean: false });
      }, 0);
      return;
    }
    this._id = id;
    live[id] = this;
  }

  WebSocket.prototype._dispatch = function (type, init) {
    var ev = { type: type, target: this };
    for (var k in init) ev[k] = init[k];
    var fns = (this._ls[type] || []).slice();
    for (var i = 0; i < fns.length; i++) {
      try { fns[i].call(this, ev); } catch (e) { /* listener errors stay isolated */ }
    }
    var on = this['on' + type];
    if (typeof on === 'function') {
      try { on.call(this, ev); } catch (e) { /* ditto */ }
    }
  };

  WebSocket.prototype.addEventListener = function (t, fn) {
    if (typeof fn !== 'function') return;
    var key = String(t);
    (this._ls[key] = this._ls[key] || []).push(fn);
  };
  WebSocket.prototype.removeEventListener = function (t, fn) {
    var a = this._ls[String(t)] || [], i = a.indexOf(fn);
    if (i >= 0) a.splice(i, 1);
  };
  WebSocket.prototype.dispatchEvent = function (ev) {
    this._dispatch((ev && ev.type) || 'message', ev || {});
    return true;
  };

  WebSocket.prototype.send = function (data) {
    if (this.readyState !== 1) throw invalidState('WebSocket is already in CLOSING or CLOSED state');
    if (typeof data === 'string') {
      __nirvanaWsSend(this._id, 0, data);
      return;
    }
    var u8 = null;
    if (data instanceof ArrayBuffer) u8 = new Uint8Array(data);
    else if (ArrayBuffer.isView(data)) u8 = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    else if (data && data._u8) u8 = data._u8; // Blob
    if (u8 == null) {
      var s = String(data);
      __nirvanaWsSend(this._id, 0, s);
      return;
    }
    __nirvanaWsSend(this._id, 1, utf8ToB64(u8));
  };

  WebSocket.prototype.close = function (code, reason) {
    if (this.readyState === 2 || this.readyState === 3) return;
    code = code == null ? 1000 : (code | 0);
    if (code !== 1000 && !(code >= 3000 && code <= 4999)) {
      throw invalidState('invalid WebSocket close code');
    }
    this.readyState = 2;
    __nirvanaWsClose(this._id, code, String(reason == null ? '' : reason));
  };

  // `bufferedAmount` tracks bytes queued but not yet written, as in a real browser.
  try {
    Object.defineProperty(WebSocket.prototype, 'bufferedAmount', {
      get: function () {
        if (this.readyState !== 1 || this._id == null || typeof __nirvanaWsBuffered !== 'function') return 0;
        return __nirvanaWsBuffered(this._id) | 0;
      },
      configurable: true,
    });
  } catch (e) { /* property stays a plain field */ }

  WebSocket.CONNECTING = 0;
  WebSocket.OPEN = 1;
  WebSocket.CLOSING = 2;
  WebSocket.CLOSED = 3;
  WebSocket.prototype.CONNECTING = 0;
  WebSocket.prototype.OPEN = 1;
  WebSocket.prototype.CLOSING = 2;
  WebSocket.prototype.CLOSED = 3;

  g.WebSocket = WebSocket;
})();
