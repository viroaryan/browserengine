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

  function send(method, url, headers, body, credentials, mode, cb) {
    var id = start(method, url, headers, body, credentials, mode);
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

  function utf8(s) {
    return typeof TextEncoder !== 'undefined' ? new TextEncoder().encode(s) : Uint8Array.from(unescape(encodeURIComponent(s)), function (c) { return c.charCodeAt(0); });
  }

  function blobBytes(b) {
    if (b._u8) return new Uint8Array(b._u8);
    return utf8(b._text == null ? '' : String(b._text));
  }

  // The bytes of a multipart/form-data body (RFC 7578) and its boundary.
  function multipart(form) {
    var boundary = '----NirvanaFormBoundary';
    var alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
    for (var i = 0; i < 16; i++) boundary += alphabet.charAt(Math.floor(Math.random() * alphabet.length));
    var chunks = [];
    var esc = function (s) { return String(s).replace(/\r/g, '%0D').replace(/\n/g, '%0A').replace(/"/g, '%22'); };
    form.forEach(function (value, name) {
      var isBlob = typeof g.Blob !== 'undefined' && value instanceof g.Blob;
      var head = '--' + boundary + '\r\nContent-Disposition: form-data; name="' + esc(name) + '"';
      if (isBlob) {
        var fname = value.name !== undefined ? value.name : 'blob';
        head += '; filename="' + esc(fname) + '"\r\nContent-Type: ' + (value.type || 'application/octet-stream');
      }
      chunks.push(utf8(head + '\r\n\r\n'));
      chunks.push(isBlob ? blobBytes(value) : utf8(String(value).replace(/\r?\n|\r/g, '\r\n')));
      chunks.push(utf8('\r\n'));
    });
    chunks.push(utf8('--' + boundary + '--\r\n'));
    var len = 0;
    chunks.forEach(function (c) { len += c.length; });
    var out = new Uint8Array(len), at = 0;
    chunks.forEach(function (c) { out.set(c, at); at += c.length; });
    return { bytes: out, boundary: boundary };
  }

  // A request body as the network layer takes it: a string, or a Uint8Array for binary
  // data and multipart forms, which must reach the server byte for byte.
  function requestBody(body, headers) {
    if (body == null) return null;
    if (typeof FormData !== 'undefined' && body instanceof FormData) {
      var m = multipart(body);
      if (headers && !headers.has('content-type')) headers.set('content-type', 'multipart/form-data; boundary=' + m.boundary);
      return m.bytes;
    }
    if (body instanceof ArrayBuffer) return new Uint8Array(body.slice(0));
    if (ArrayBuffer.isView(body)) return new Uint8Array(body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength));
    if (typeof Blob !== 'undefined' && body instanceof Blob) {
      if (headers && !headers.has('content-type') && body.type) headers.set('content-type', body.type);
      return blobBytes(body);
    }
    return bodyToString(body, headers);
  }

  // Reads a byte stream to its end; every chunk must be a Uint8Array.
  function readStreamBytes(stream) {
    var reader = stream.getReader();
    var parts = [];
    var total = 0;
    function step() {
      return reader.read().then(function (r) {
        if (r.done) {
          var out = new Uint8Array(total);
          var at = 0;
          for (var i = 0; i < parts.length; i++) { out.set(parts[i], at); at += parts[i].byteLength; }
          return out.buffer;
        }
        if (!(r.value instanceof Uint8Array)) {
          var err = new TypeError('Response body chunks must be Uint8Array');
          reader.cancel(err);
          throw err;
        }
        parts.push(r.value);
        total += r.value.byteLength;
        return step();
      });
    }
    return step();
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
      // A ReadableStream body is read when the body is consumed.
      this._fromStream = typeof g.ReadableStream === 'function' && body instanceof g.ReadableStream;
      if (this._fromStream) {
        this._bodyStream = body;
        this._text = null;
        return;
      }
      if (init._bin) this._bin = init._bin;
      else if (body instanceof ArrayBuffer) this._bin = body;
      else if (body != null && ArrayBuffer.isView(body)) this._bin = body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength);
      else if (typeof Blob !== 'undefined' && body instanceof Blob && body._u8) this._bin = body._u8.slice().buffer;
      // Binary bodies (including network responses that carry only `_bin`) decode lazily.
      this._text = this._bin ? null : (body == null ? '' : bodyToString(body, null));
    }
    get _textValue() {
      if (this._text === null) this._text = new TextDecoder().decode(new Uint8Array(this._bin));
      return this._text;
    }
    _consume() {
      if (this.bodyUsed || this._streamDisturbed || (this._bodyStream && this._bodyStream.locked)) return Promise.reject(new TypeError('Body has already been consumed.'));
      this.bodyUsed = true;
      this._streamDisturbed = true;
      if (this._fromStream) {
        return readStreamBytes(this._bodyStream).then(function (b) { return new TextDecoder().decode(new Uint8Array(b)); });
      }
      return Promise.resolve(this._textValue);
    }
    text() { return this._consume(); }
    json() { return this._consume().then(function (t) { return JSON.parse(t); }); }
    _bytes() {
      if (this.bodyUsed || this._streamDisturbed || (this._bodyStream && this._bodyStream.locked)) return Promise.reject(new TypeError('Body has already been consumed.'));
      this.bodyUsed = true;
      this._streamDisturbed = true;
      if (this._fromStream) return readStreamBytes(this._bodyStream);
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
      if (this._fromStream) {
        var branches = this._bodyStream.tee();
        this._bodyStream = branches[0];
        return new Response(branches[1], { status: this.status, statusText: this.statusText, headers: new Headers(this.headers), url: this.url });
      }
      return new Response(this._hasBody ? (this._bin ? this._bin.slice(0) : this._text) : null, { status: this.status, statusText: this.statusText, headers: new Headers(this.headers), url: this.url });
    }
    get body() {
      if (this._fromStream) return this._bodyStream;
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
      if (init.body !== undefined) this._body = requestBody(init.body, this.headers);
      if (init.credentials) this.credentials = init.credentials;
      if (init.signal) this.signal = init.signal;
      this.mode = init.mode || 'cors';
      this.cache = init.cache || 'default';
      this.redirect = init.redirect || 'follow';
      this.referrer = 'about:client';
    }
    clone() { return new Request(this); }
    text() {
      var b = this._body;
      return Promise.resolve(b instanceof Uint8Array ? new TextDecoder().decode(b) : (b || ''));
    }
    json() { return this.text().then(JSON.parse); }
    arrayBuffer() {
      var b = this._body;
      return Promise.resolve(b instanceof Uint8Array ? b.slice().buffer : utf8(b || '').buffer);
    }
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
      // data: URLs answer with their own bytes; any method but GET is a network error.
      if (req.url && /^data:/i.test(req.url)) {
        var d = req.method === 'GET' && typeof g.__nirvanaDataUrl === 'function' ? g.__nirvanaDataUrl(req.url) : null;
        Promise.resolve().then(function () {
          if (!d) { reject(new TypeError('Failed to fetch: invalid data URL')); return; }
          resolve(new Response(d.bin ? null : d.body, { status: 200, headers: d.headers, url: req.url, _bin: d.bin || null, type: 'basic' }));
        });
        return;
      }
      var settled = false;
      var id;
      try {
        id = send(req.method, req.url, req.headers._pairs(), req._body, req.credentials, req.mode, function (resp, err) {
          if (settled) return;
          settled = true;
          if (err || !resp) { reject(new TypeError('Failed to fetch' + (err ? ': ' + err : ''))); return; }
          var r = new Response(resp.bin ? null : resp.body, { status: resp.status, headers: resp.headers, url: resp.type === 'opaque' ? '' : (resp.url || req.url), _bin: resp.bin || null, type: resp.type });
          if (resp.type === 'opaque') { r.ok = false; r.statusText = ''; }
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

  // Shared by XMLHttpRequest and its `upload` object: listeners, `on<type>` handlers
  // and ProgressEvent-shaped events.
  function addListener(t, fn, opts) {
    if (typeof fn !== 'function' && !(fn && typeof fn.handleEvent === 'function')) return;
    var l = this._listeners[t] = this._listeners[t] || [];
    for (var i = 0; i < l.length; i++) if (l[i].fn === fn) return;
    l.push({ fn: fn, once: !!(opts && typeof opts === 'object' && opts.once) });
  }
  function removeListener(t, fn) {
    var l = this._listeners[t]; if (!l) return;
    for (var i = 0; i < l.length; i++) if (l[i].fn === fn) { l.splice(i, 1); return; }
  }
  function fireProgress(t, extra) {
    var ev = { type: t, target: this, currentTarget: this, lengthComputable: false, loaded: 0, total: 0, bubbles: false, cancelable: false, defaultPrevented: false };
    if (extra) Object.assign(ev, extra);
    try {
      if (typeof g.ProgressEvent === 'function') {
        var pe = new g.ProgressEvent(t, ev);
        Object.defineProperty(pe, 'target', { value: this, configurable: true });
        Object.defineProperty(pe, 'currentTarget', { value: this, configurable: true });
        ev = pe;
      }
    } catch (e) {}
    var h = this['on' + t];
    try { if (typeof h === 'function') h.call(this, ev); } catch (e) { if (g.console) console.error(e); }
    var l = (this._listeners[t] || []).slice();
    for (var i = 0; i < l.length; i++) {
      if (l[i].once) removeListener.call(this, t, l[i].fn);
      try {
        if (typeof l[i].fn === 'function') l[i].fn.call(this, ev); else l[i].fn.handleEvent(ev);
      } catch (e) { if (g.console) console.error(e); }
    }
  }
  // `xhr.upload` (XHR §4.5.6): progress of the request body, fired only when a listener
  // was registered before send() (the "upload listener flag").
  // `responseXML` / `responseType = 'document'` (XHR §4.6.7): XML types parse as XML;
  // HTML only for responseType 'document'.
  function parseDocument(text, ctype, allowHtml) {
    var mime = String(ctype || '').split(';')[0].trim().toLowerCase();
    var xml = mime === 'text/xml' || mime === 'application/xml' || /\+xml$/.test(mime);
    var html = mime === 'text/html';
    if (!(xml || (html && allowHtml)) || typeof g.DOMParser !== 'function') return null;
    try { return new g.DOMParser().parseFromString(text, html ? 'text/html' : mime); } catch (e) { return null; }
  }

  function XMLHttpRequestUpload() { this._listeners = {}; }
  var UP = XMLHttpRequestUpload.prototype;
  UP.addEventListener = addListener;
  UP.removeEventListener = removeListener;
  UP._fire = fireProgress;
  UP._hasListeners = function () {
    for (var k in this._listeners) if (this._listeners[k].length) return true;
    return ['onloadstart', 'onprogress', 'onload', 'onloadend', 'onerror', 'onabort', 'ontimeout'].some(function (n) { return typeof this[n] === 'function'; }, this);
  };
  function bodySize(payload) {
    if (payload == null) return 0;
    if (typeof payload === 'string') return typeof TextEncoder === 'function' ? new TextEncoder().encode(payload).length : payload.length;
    if (payload.byteLength !== undefined) return payload.byteLength;
    return 0;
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
    this.upload = new XMLHttpRequestUpload();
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
  XP.addEventListener = addListener;
  XP.removeEventListener = removeListener;
  XP._fire = fireProgress;
  // The upload's events when the request ends before its body went out.
  XP._uploadFails = function (kind) {
    if (!this._uploading) return;
    this._uploading = false;
    this.upload._fire(kind, { lengthComputable: false, loaded: 0, total: 0 });
    this.upload._fire('loadend', { lengthComputable: false, loaded: 0, total: 0 });
  };
  XP.open = function (method, url, async) {
    this._sync = arguments.length > 2 && !async;
    this._method = String(method || 'GET').toUpperCase();
    this._url = String(url);
    this._headers = [];
    this._aborted = false;
    this.readyState = 1;
    this._fire('readystatechange');
  };
  XP.setRequestHeader = function (k, v) { this._headers.push([String(k), String(v)]); };
  // overrideMimeType(mime) (XHR §4.6.4): the response is treated as that type (for
  // responseXML and blobs), and a charset in it decodes responseText, as in the
  // classic binary trick 'text/plain; charset=x-user-defined'.
  XP.overrideMimeType = function (mime) {
    if (this.readyState === 3 || this.readyState === 4) throw new g.DOMException("Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.", 'InvalidStateError');
    var m = String(mime).trim();
    this._override = /^[^\s\/;]+\/[^\s\/;]+/.test(m) ? m : 'application/octet-stream';
  };
  function overriddenType(xhr) { return xhr._override || (xhr.getResponseHeader('content-type') || ''); }
  function overriddenText(xhr, resp) {
    var cs = xhr._override && /;\s*charset\s*=\s*"?([^";\s]+)/i.exec(xhr._override);
    if (!cs || typeof TextDecoder === 'undefined') return resp.text !== undefined ? resp.text : (resp.body || '');
    var bytes = resp.bin ? new Uint8Array(resp.bin) : new TextEncoder().encode(resp.body || '');
    try { return new TextDecoder(cs[1]).decode(bytes); } catch (e) { return resp.body || ''; }
  }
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
      this._fire('readystatechange');
      this._uploadFails('abort');
      this._fire('abort'); this._fire('loadend');
    }
    this.readyState = 0;
  };
  XP.send = function (body) {
    if (this.readyState !== 1) throw new Error('InvalidStateError: open() must be called first');
    var self = this;
    var headers = new Headers(this._headers);
    var payload = (this._method === 'GET' || this._method === 'HEAD') ? null : requestBody(body, headers);
    var cred = this.withCredentials ? 'include' : 'same-origin';
    this._fire('loadstart');
    this._uploadTotal = bodySize(payload);
    this._uploading = payload != null && !this._sync && this.upload._hasListeners();
    if (this._uploading) this.upload._fire('loadstart', { lengthComputable: true, loaded: 0, total: this._uploadTotal });
    var timer = null;
    try {
      var settle = function (resp, err) {
        if (timer) clearTimeout(timer);
        if (self._aborted) return;
        if (err || !resp) {
          self.readyState = 4; self.status = 0;
          self._fire('readystatechange');
          self._uploadFails('error');
          self._fire('error'); self._fire('loadend');
          return;
        }
        // The response began, so the whole body went out.
        if (self._uploading) {
          self._uploading = false;
          var up = { lengthComputable: true, loaded: self._uploadTotal, total: self._uploadTotal };
          self.upload._fire('progress', up);
          self.upload._fire('load', up);
          self.upload._fire('loadend', up);
        }
        self.status = resp.status;
        self.statusText = STATUS_TEXT[resp.status] || '';
        self.responseURL = resp.url || self._url;
        self._respHeaders = resp.headers || [];
        self.readyState = 2; self._fire('readystatechange');
        self.readyState = 3; self._fire('readystatechange');
        self.responseText = overriddenText(self, resp);
        if (self.responseType === 'json') {
          try { self.response = JSON.parse(self.responseText); } catch (e) { self.response = null; }
        } else if (self.responseType === 'document') {
          self.response = parseDocument(self.responseText, overriddenType(self), true);
        } else if (self.responseType === 'arraybuffer') {
          self.response = resp.bin ? resp.bin : new TextEncoder().encode(self.responseText).buffer;
        } else if (self.responseType === 'blob') {
          self.response = new Blob([resp.bin ? resp.bin : self.responseText], { type: overriddenType(self) });
        } else {
          self.response = self.responseText;
        }
        self.responseXML = self.responseType === 'document' ? self.response
          : self.responseType === '' ? parseDocument(self.responseText, overriddenType(self), false) : null;
        self.readyState = 4;
        var size = resp.bin ? resp.bin.byteLength : self.responseText.length;
        self._fire('readystatechange');
        self._fire('progress', { lengthComputable: true, loaded: size, total: size });
        self._fire('load', { lengthComputable: true, loaded: size, total: size });
        self._fire('loadend', { lengthComputable: true, loaded: size, total: size });
      };
      // blob: URLs (URL.createObjectURL) answer from the blob itself, as fetch() does.
      if (this._url && String(this._url).indexOf('blob:') === 0) {
        var blob = typeof g.__nirvanaBlobFor === 'function' ? g.__nirvanaBlobFor(String(this._url)) : null;
        var blobResp = null;
        if (blob && (this._method === 'GET' || this._method === 'HEAD')) {
          var u8 = blobBytes(blob);
          blobResp = { status: 200, url: String(this._url), headers: [['content-type', blob.type || 'application/octet-stream'], ['content-length', String(u8.length)]],
            body: this._method === 'HEAD' ? '' : new TextDecoder().decode(u8), bin: this._method === 'HEAD' ? null : u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength) };
        }
        if (this._sync) { settle(blobResp, blobResp ? null : 'blob URL not found'); if (!blobResp) throw new DOMException("Failed to execute 'send' on 'XMLHttpRequest': blob URL not found", 'NetworkError'); return; }
        setTimeout(function () { settle(blobResp, blobResp ? null : 'blob URL not found'); }, 0);
        return;
      }
      // data: URLs answer with their own bytes, as in browsers.
      if (this._url && /^data:/i.test(String(this._url))) {
        var dataResp = this._method === 'GET' && typeof g.__nirvanaDataUrl === 'function' ? g.__nirvanaDataUrl(String(this._url)) : null;
        if (this._sync) { settle(dataResp, dataResp ? null : 'invalid data URL'); if (!dataResp) throw new DOMException("Failed to execute 'send' on 'XMLHttpRequest': invalid data URL", 'NetworkError'); return; }
        setTimeout(function () { settle(dataResp, dataResp ? null : 'invalid data URL'); }, 0);
        return;
      }
      if (this._sync && typeof g.__nirvanaHttpSync === 'function') {
        // A synchronous request: send() returns only once the response is in.
        var resp = null, failure = null;
        try { resp = g.__nirvanaHttpSync(this._method, this._url, headers._pairs(), payload, cred, 'cors'); }
        catch (err) { failure = err; }
        settle(resp, failure);
        if (failure) throw new DOMException('Failed to execute \'send\' on \'XMLHttpRequest\': ' + String(failure && failure.message || failure), 'NetworkError');
        return;
      }
      this._id = send(this._method, this._url, headers._pairs(), payload, cred, 'cors', settle);
    } catch (e) {
      if (this._sync) throw e;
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
        self._fire('readystatechange');
        self._uploadFails('timeout');
        self._fire('timeout'); self._fire('loadend');
      }, this.timeout);
    }
  };

  g.Headers = Headers;
  g.Request = Request;
  g.Response = Response;
  g.fetch = fetch;
  g.XMLHttpRequest = XMLHttpRequest;
  g.XMLHttpRequestUpload = XMLHttpRequestUpload;
  if (typeof g.navigator === 'object' && g.navigator) {
    try {
      g.navigator.sendBeacon = function (url, data) {
        try { send('POST', String(url), [], data == null ? null : requestBody(data, null), 'same-origin', 'no-cors', function () {}); return true; }
        catch (e) { return false; }
      };
    } catch (e) {}
  }
})();
