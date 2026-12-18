// WHATWG Compression Streams: `CompressionStream` and `DecompressionStream`.
//
// Each stream owns one native codec (see compression.rs) and exposes the
// `readable` / `writable` pair of an internal `TransformStream`.  Chunks must
// be BufferSources backed by a non-shared ArrayBuffer; anything else errors
// both sides of the stream with a TypeError, as the spec asks.
(function () {
  'use strict';
  var g = globalThis;
  var zNew = g.__nirvanaZNew;
  var zPush = g.__nirvanaZPush;
  var zEnd = g.__nirvanaZEnd;
  var zDrop = g.__nirvanaZDrop;
  delete g.__nirvanaZNew;
  delete g.__nirvanaZPush;
  delete g.__nirvanaZEnd;
  delete g.__nirvanaZDrop;
  if (typeof zNew !== 'function' || typeof g.TransformStream !== 'function') return;

  var FORMATS = ['deflate', 'deflate-raw', 'gzip', 'brotli'];
  var pairs = new WeakMap();
  var abProto = g.ArrayBuffer.prototype;
  var sabProto = typeof g.SharedArrayBuffer === 'function' ? g.SharedArrayBuffer.prototype : null;
  var abByteLength = Object.getOwnPropertyDescriptor(abProto, 'byteLength').get;
  var isView = g.ArrayBuffer.isView;
  var tag = Object.prototype.toString;

  function isArrayBuffer(v) {
    if (v === null || typeof v !== 'object') return false;
    try { abByteLength.call(v); return true; } catch (e) { return false; }
  }

  function isShared(buffer) {
    return sabProto !== null && tag.call(buffer) === '[object SharedArrayBuffer]';
  }

  // The chunk itself when it is an acceptable BufferSource, otherwise a TypeError.
  function checkChunk(chunk) {
    if (isView(chunk)) {
      if (isShared(chunk.buffer)) throw new TypeError('chunk must not be backed by a SharedArrayBuffer');
      return chunk;
    }
    if (isArrayBuffer(chunk)) return chunk;
    throw new TypeError('chunk must be an ArrayBuffer or an ArrayBuffer view');
  }

  function checkFormat(format, what) {
    var f = String(format);
    if (FORMATS.indexOf(f) < 0) {
      throw new TypeError("Failed to construct '" + what + "': Unsupported compression format: '" + f + "'");
    }
    return f;
  }

  // Builds the TransformStream that drives one codec.
  function makePair(mode, format, what) {
    var id = zNew(mode, format);
    if (id === undefined) throw new TypeError(what + ': unsupported format ' + format);
    var live = true;
    var kind = mode === 'c' ? 'compression' : 'decompression';
    function release() {
      if (live) { live = false; zDrop(id); }
    }
    function deliver(result, controller) {
      var out = result[0];
      if (out.byteLength > 0) controller.enqueue(new Uint8Array(out));
      if (result[1] !== undefined) {
        live = false;
        var err = new TypeError(kind + ' failed: ' + result[1]);
        controller.error(err);
        throw err;
      }
    }
    return new g.TransformStream({
      transform: function (chunk, controller) {
        var buffer;
        try {
          buffer = checkChunk(chunk);
        } catch (e) {
          release();
          controller.error(e);
          throw e;
        }
        if (!live) throw new TypeError(kind + ' stream has already ended');
        deliver(zPush(id, buffer), controller);
      },
      flush: function (controller) {
        if (!live) return;
        live = false;
        deliver(zEnd(id), controller);
      },
      cancel: release
    });
  }

  function slot(self, cls) {
    var pair = (self !== null && typeof self === 'object') ? pairs.get(self) : undefined;
    if (pair === undefined || pair.cls !== cls) throw new TypeError('Illegal invocation');
    return pair.stream;
  }

  function defineClass(name, mode) {
    var cls = class {
      constructor(format) {
        if (new.target === undefined) throw new TypeError("Failed to construct '" + name + "': Please use the 'new' operator");
        if (arguments.length < 1) throw new TypeError("Failed to construct '" + name + "': 1 argument required, but only 0 present.");
        var f = checkFormat(format, name);
        pairs.set(this, { cls: cls, stream: makePair(mode, f, name) });
      }
    };
    var proto = cls.prototype;
    Object.defineProperty(proto, 'readable', {
      get: function readable() { return slot(this, cls).readable; },
      enumerable: true, configurable: true
    });
    Object.defineProperty(proto, 'writable', {
      get: function writable() { return slot(this, cls).writable; },
      enumerable: true, configurable: true
    });
    Object.defineProperty(proto, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(cls, 'name', { value: name, configurable: true });
    Object.defineProperty(g, name, { value: cls, writable: true, configurable: true, enumerable: false });
  }

  defineClass('CompressionStream', 'c');
  defineClass('DecompressionStream', 'd');
})();
