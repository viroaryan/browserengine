// fetch(), Headers, Request, Response and XMLHttpRequest on top of the native
// __nirvanaHttpStart(method, url, headers, body, credentials) -> id bridge.
// The host calls __nirvanaHttpDone(id, response|null, error|null) when a request settles.
(function () {
  var g = globalThis;
  var start = g.__nirvanaHttpStart;
  var waiting = {};

  Object.defineProperty(g, '__nirvanaHttpDone', {
    value: function (id, resp, err) {
      var cb = waiting[id];
      delete waiting[id];
      if (cb) { try { cb(resp, err); } catch (e) { if (g.console) console.error(e); } }
    },
    enumerable: false
  });

  function send(method, url, headers, body, credentials, cb) {
    var id = start(method, url, headers, body, credentials);
    waiting[id] = cb;
    return id;
  }

  var STATUS_TEXT = { 200: 'OK', 201: 'Created', 204: 'No Content', 301: 'Moved Permanently',
    302: 'Found', 304: 'Not Modified', 400: 'Bad Request', 401: 'Unauthorized', 403: 'Forbidden',
    404: 'Not Found', 429: 'Too Many Requests', 500: 'Internal Server Error', 502: 'Bad Gateway',
    503: 'Service Unavailable' };

  class Headers {
    constructor(init) {
      this._map = new Map();
      if (!init) return;
      if (init instanceof Headers) { init.forEach((v, k) => this.append(k, v)); }
      else if (Array.isArray(init)) { init.forEach((p) => this.append(p[0], p[1])); }
      else if (typeof init === 'object') { Object.keys(init).forEach((k) => this.append(k, init[k])); }
    }
    append(k, v) {
      k = String(k).toLowerCase(); v = String(v);
      this._map.set(k, this._map.has(k) ? this._map.get(k) + ', ' + v : v);
    }
    set(k, v) { this._map.set(String(k).toLowerCase(), String(v)); }
    get(k) { k = String(k).toLowerCase(); return this._map.has(k) ? this._map.get(k) : null; }
    has(k) { return this._map.has(String(k).toLowerCase()); }
    delete(k) { this._map.delete(String(k).toLowerCase()); }
    forEach(fn, thisArg) { this._map.forEach((v, k) => fn.call(thisArg, v, k, this)); }
    entries() { return this._map.entries(); }
    keys() { return this._map.keys(); }
    values() { return this._map.values(); }
    [Symbol.iterator]() { return this._map.entries(); }
    _pairs() { var out = []; this._map.forEach((v, k) => out.push([k, v])); return out; }
  }

  function bodyToString(body, headers) {
    if (body == null) return null;
    if (typeof body === 'string') {
      if (headers && !headers.has('content-type')) headers.set('content-type', 'text/plain;charset=UTF-8');
      return body;
    }
    if (typeof URLSearchParams !== 'undefined' && body instanceof URLSearchParams) {
      if (headers && !headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8');
      return body.toString();
    }
    if (typeof FormData !== 'undefined' && body instanceof FormData) {
      var parts = [];
      body.forEach(function (v, k) { parts.push(encodeURIComponent(k) + '=' + encodeURIComponent(v)); });
      if (headers && !headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8');
      return parts.join('&');
    }
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
      var bytes = new Uint8Array(body.buffer || body, body.byteOffset || 0, body.byteLength);
      if (typeof TextDecoder !== 'undefined') return new TextDecoder().decode(bytes);
      return String.fromCharCode.apply(null, bytes);
    }
    if (typeof Blob !== 'undefined' && body instanceof Blob) return body._text;
    return String(body);
  }

  class Response {
    constructor(body, init) {
      init = init || {};
      this.status = init.status === undefined ? 200 : init.status;
      this.statusText = init.statusText || STATUS_TEXT[this.status] || '';
      this.headers = init.headers instanceof Headers ? init.headers : new Headers(init.headers);
      this.ok = this.status >= 200 && this.status < 300;
      this.url = init.url || '';
      this.redirected = !!init.redirected;
      this.type = init.type || 'basic';
      this.bodyUsed = false;
      this._streamDisturbed = false;
      this._hasBody = body != null || init._bin != null;
      this._bodyStream = null;
      this._bin = null;
      if (init._bin) this._bin = init._bin;
      else if (body instanceof ArrayBuffer) this._bin = body;
      else if (body != null && ArrayBuffer.isView(body)) this._bin = body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength);
      else if (typeof Blob !== 'undefined' && body instanceof Blob && body._u8) this._bin = body._u8.slice().buffer;
      this._text = body == null ? '' : (this._bin ? null : bodyToString(body, null));
    }
    get _textValue() {
      if (this._text === null) this._text = new TextDecoder().decode(new Uint8Array(this._bin));
      return this._text;
    }
    _consume() {
      if (this.bodyUsed || this._streamDisturbed || (this._bodyStream && this._bodyStream.locked)) return Promise.reject(new TypeError('Body has already been consumed.'));
      this.bodyUsed = true;
      this._streamDisturbed = true;
      return Promise.resolve(this._textValue);
    }
    text() { return this._consume(); }
    json() { return this._consume().then(function (t) { return JSON.parse(t); }); }
    _bytes() {
      if (this.bodyUsed || this._streamDisturbed || (this._bodyStream && this._bodyStream.locked)) return Promise.reject(new TypeError('Body has already been consumed.'));
      this.bodyUsed = true;
      this._streamDisturbed = true;
      if (this._bin) return Promise.resolve(this._bin.slice(0));
      return Promise.resolve(new TextEncoder().encode(this._text || '').buffer);
    }
    arrayBuffer() { return this._bytes(); }
    bytes() { return this._bytes().then(function (b) { return new Uint8Array(b); }); }
    blob() {
      var type = this.headers.get('content-type') || '';
      return this._bytes().then(function (b) { return new Blob([b], { type: type }); });
    }
    formData() { return Promise.reject(new TypeError('formData() is not supported')); }
    clone() {
      if (this.bodyUsed || this._streamDisturbed || (this._bodyStream && this._bodyStream.locked)) throw new TypeError('Response body is already used');
      return new Response(this._hasBody ? (this._bin ? this._bin.slice(0) : this._text) : null, { status: this.status, statusText: this.statusText, headers: new Headers(this.headers), url: this.url });
    }
    get body() {
      if (!this._hasBody || typeof g.ReadableStream !== 'function') return null;
      if (!this._bodyStream) {
        var self = this;
        this._bodyStream = new g.ReadableStream({
          pull: function (controller) {
            if (self._streamDisturbed) {
              try { controller.close(); } catch (_e) {}
              return;
            }
            self._streamDisturbed = true;
            self.bodyUsed = true;
            var chunk = self._bin
              ? new Uint8Array(self._bin.slice(0))
              : new TextEncoder().encode(self._text || '');
            if (chunk.byteLength > 0) controller.enqueue(chunk);
            controller.close();
          },
          cancel: function () {
            self._streamDisturbed = true;
            self.bodyUsed = true;
          }
        }, { highWaterMark: 0 });
      }
      return this._bodyStream;
    }
    static json(data, init) {
      var h = new Headers(init && init.headers); h.set('content-type', 'application/json');
      return new Response(JSON.stringify(data), Object.assign({}, init, { headers: h }));
    }
    static error() { var r = new Response(null, { status: 0 }); r.type = 'error'; return r; }
    static redirect(url, status) { return new Response(null, { status: status || 302, headers: { location: url } }); }
  }

  class Request {
    constructor(input, init) {
      init = init || {};
      if (input instanceof Request) {
        this.url = input.url; this.method = input.method; this.headers = new Headers(input.headers);
        this._body = input._body; this.credentials = input.credentials; this.signal = input.signal;
      } else {
        this.url = String(input && input.href !== undefined ? input.href : input);
        this.method = 'GET'; this.headers = new Headers(); this._body = null;
        this.credentials = 'same-origin'; this.signal = null;
      }
      if (init.method) this.method = String(init.method).toUpperCase();
      if (init.headers) this.headers = new Headers(init.headers);
      if (init.body !== undefined) this._body = bodyToString(init.body, this.headers);
      if (init.credentials) this.credentials = init.credentials;
      if (init.signal) this.signal = init.signal;
      this.mode = init.mode || 'cors';
      this.cache = init.cache || 'default';
      this.redirect = init.redirect || 'follow';
      this.referrer = 'about:client';
    }
    clone() { return new Request(this); }
    text() { return Promise.resolve(this._body || ''); }
    json() { return this.text().then(JSON.parse); }
  }

  function abortError() {
    try { return new DOMException('The operation was aborted.', 'AbortError'); }
    catch (e) { var err = new Error('The operation was aborted.'); err.name = 'AbortError'; return err; }
  }

  function fetch(input, init) {
    return new Promise(function (resolve, reject) {
      var req;
      try { req = new Request(input, init); } catch (e) { reject(e); return; }
      var signal = req.signal;
      if (signal && signal.aborted) { reject(abortError()); return; }
      if (req.url && req.url.indexOf('blob:') === 0) {
        var b = typeof g.__nirvanaBlobFor === 'function' ? g.__nirvanaBlobFor(req.url) : null;
        if (!b) { reject(new TypeError('Failed to fetch: blob URL not found')); return; }
        Promise.resolve().then(function () {
          var ct = b.type || 'application/octet-stream';
          resolve(new Response(b, { status: 200, headers: { 'content-type': ct }, url: req.url }));
        });
        return;
      }
      var settled = false;
      var id;
      try {
        id = send(req.method, req.url, req.headers._pairs(), req._body, req.credentials, function (resp, err) {
          if (settled) return;
          settled = true;
          if (err || !resp) { reject(new TypeError('Failed to fetch' + (err ? ': ' + err : ''))); return; }
          var r = new Response(resp.bin ? null : resp.body, { status: resp.status, headers: resp.headers, url: resp.url || req.url, _bin: resp.bin || null });
          r.redirected = !!resp.url && resp.url !== req.url;
          resolve(r);
        });
      } catch (e) { reject(e); return; }
      if (signal && typeof signal.addEventListener === 'function') {
        signal.addEventListener('abort', function () {
          if (settled) return;
          settled = true; delete waiting[id]; reject(abortError());
        });
      }
    });
  }

  function XMLHttpRequest() {
    this.readyState = 0;
    this.status = 0;
    this.statusText = '';
    this.responseText = '';
    this.response = '';
    this.responseType = '';
    this.responseURL = '';
    this.responseXML = null;
    this.timeout = 0;
    this.withCredentials = false;
    this.upload = { addEventListener: function () {}, removeEventListener: function () {} };
    this._listeners = {};
    this._headers = [];
    this._respHeaders = [];
    this._id = 0;
    this._aborted = false;
  }
  XMLHttpRequest.UNSENT = 0; XMLHttpRequest.OPENED = 1; XMLHttpRequest.HEADERS_RECEIVED = 2;
  XMLHttpRequest.LOADING = 3; XMLHttpRequest.DONE = 4;
  var XP = XMLHttpRequest.prototype;
  XP.UNSENT = 0; XP.OPENED = 1; XP.HEADERS_RECEIVED = 2; XP.LOADING = 3; XP.DONE = 4;
  XP.addEventListener = function (t, fn) { (this._listeners[t] = this._listeners[t] || []).push(fn); };
  XP.removeEventListener = function (t, fn) {
    var l = this._listeners[t]; if (!l) return;
    var i = l.indexOf(fn); if (i >= 0) l.splice(i, 1);
  };
  XP._fire = function (t, extra) {
    var ev = { type: t, target: this, currentTarget: this, lengthComputable: false, loaded: 0, total: 0 };
    if (extra) Object.assign(ev, extra);
    var h = this['on' + t];
    try { if (typeof h === 'function') h.call(this, ev); } catch (e) { if (g.console) console.error(e); }
    var l = (this._listeners[t] || []).slice();
    for (var i = 0; i < l.length; i++) {
      try { l[i].call(this, ev); } catch (e) { if (g.console) console.error(e); }
    }
  };
  XP.open = function (method, url, async) {
    this._method = String(method || 'GET').toUpperCase();
    this._url = String(url);
    this._headers = [];
    this._aborted = false;
    this.readyState = 1;
    this._fire('readystatechange');
  };
  XP.setRequestHeader = function (k, v) { this._headers.push([String(k), String(v)]); };
  XP.overrideMimeType = function () {};
  XP.getResponseHeader = function (k) {
    k = String(k).toLowerCase();
    var vals = this._respHeaders.filter(function (p) { return p[0] === k; }).map(function (p) { return p[1]; });
    return vals.length ? vals.join(', ') : null;
  };
  XP.getAllResponseHeaders = function () {
    return this._respHeaders.map(function (p) { return p[0] + ': ' + p[1]; }).join('\r\n') + (this._respHeaders.length ? '\r\n' : '');
  };
  XP.abort = function () {
    if (this._id) delete waiting[this._id];
    this._aborted = true;
    if (this.readyState > 0 && this.readyState < 4) {
      this.readyState = 4; this.status = 0;
      this._fire('readystatechange'); this._fire('abort'); this._fire('loadend');
    }
    this.readyState = 0;
  };
  XP.send = function (body) {
    if (this.readyState !== 1) throw new Error('InvalidStateError: open() must be called first');
    var self = this;
    var headers = new Headers(this._headers);
    var payload = (this._method === 'GET' || this._method === 'HEAD') ? null : bodyToString(body, headers);
    var cred = this.withCredentials ? 'include' : 'same-origin';
    this._fire('loadstart');
    var timer = null;
    try {
      this._id = send(this._method, this._url, headers._pairs(), payload, cred, function (resp, err) {
        if (timer) clearTimeout(timer);
        if (self._aborted) return;
        if (err || !resp) {
          self.readyState = 4; self.status = 0;
          self._fire('readystatechange'); self._fire('error'); self._fire('loadend');
          return;
        }
        self.status = resp.status;
        self.statusText = STATUS_TEXT[resp.status] || '';
        self.responseURL = resp.url || self._url;
        self._respHeaders = resp.headers || [];
        self.readyState = 2; self._fire('readystatechange');
        self.readyState = 3; self._fire('readystatechange');
        self.responseText = resp.body || '';
        if (self.responseType === 'json') {
          try { self.response = JSON.parse(self.responseText); } catch (e) { self.response = null; }
        } else if (self.responseType === 'document') {
          self.response = null;
        } else if (self.responseType === 'arraybuffer') {
          self.response = resp.bin ? resp.bin : new TextEncoder().encode(self.responseText).buffer;
        } else if (self.responseType === 'blob') {
          self.response = new Blob([resp.bin ? resp.bin : self.responseText], { type: self.getResponseHeader ? (self.getResponseHeader('content-type') || '') : '' });
        } else {
          self.response = self.responseText;
        }
        self.readyState = 4;
        var size = resp.bin ? resp.bin.byteLength : self.responseText.length;
        self._fire('readystatechange');
        self._fire('progress', { lengthComputable: true, loaded: size, total: size });
        self._fire('load', { lengthComputable: true, loaded: size, total: size });
        self._fire('loadend', { lengthComputable: true, loaded: size, total: size });
      });
    } catch (e) {
      this.readyState = 4; this.status = 0;
      var s = this;
      setTimeout(function () { s._fire('readystatechange'); s._fire('error'); s._fire('loadend'); }, 0);
      return;
    }
    if (this.timeout > 0) {
      timer = setTimeout(function () {
        if (self.readyState === 4) return;
        delete waiting[self._id];
        self._aborted = true;
        self.readyState = 4; self.status = 0;
        self._fire('readystatechange'); self._fire('timeout'); self._fire('loadend');
      }, this.timeout);
    }
  };

  g.Headers = Headers;
  g.Request = Request;
  g.Response = Response;
  g.fetch = fetch;
  g.XMLHttpRequest = XMLHttpRequest;
  if (typeof g.navigator === 'object' && g.navigator) {
    try {
      g.navigator.sendBeacon = function (url, data) {
        try { send('POST', String(url), [], data == null ? null : bodyToString(data, null), 'same-origin', function () {}); return true; }
        catch (e) { return false; }
      };
    } catch (e) {}
  }
})();
