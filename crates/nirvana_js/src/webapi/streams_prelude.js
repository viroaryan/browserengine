// WHATWG Streams API (`ReadableStream`, `WritableStream`, `TransformStream`,
// queuing strategies, `TextEncoderStream`, `TextDecoderStream`).
(function () {
  var g = globalThis;
  if (typeof g.ReadableStream === 'function') return;

  function defer() {
    var resolve, reject;
    var promise = new Promise(function (res, rej) {
      resolve = res;
      reject = rej;
    });
    return { promise: promise, resolve: resolve, reject: reject };
  }

  function extractHighWaterMark(strategy, defaultHwm) {
    if (!strategy || strategy.highWaterMark === undefined) return defaultHwm;
    var hwm = Number(strategy.highWaterMark);
    if (hwm !== hwm || hwm < 0) throw new RangeError('Invalid highWaterMark');
    return hwm;
  }

  function extractSizeAlgorithm(strategy) {
    if (!strategy || strategy.size === undefined) return function () { return 1; };
    if (typeof strategy.size !== 'function') throw new TypeError('strategy.size must be a function');
    return strategy.size;
  }

  class CountQueuingStrategy {
    constructor(init) {
      if (!init || typeof init !== 'object' || init.highWaterMark === undefined) {
        throw new TypeError('CountQueuingStrategy requires highWaterMark');
      }
      this.highWaterMark = Number(init.highWaterMark);
    }
    size() { return 1; }
  }

  class ByteLengthQueuingStrategy {
    constructor(init) {
      if (!init || typeof init !== 'object' || init.highWaterMark === undefined) {
        throw new TypeError('ByteLengthQueuingStrategy requires highWaterMark');
      }
      this.highWaterMark = Number(init.highWaterMark);
    }
    size(chunk) { return chunk ? chunk.byteLength : 0; }
  }

  class ReadableStreamDefaultController {
    constructor(stream, underlyingSource, sizeAlgorithm, hwm) {
      this._stream = stream;
      this._source = underlyingSource || {};
      this._sizeAlgorithm = sizeAlgorithm;
      this._hwm = hwm;
      this._queue = [];
      this._queueTotalSize = 0;
      this._started = false;
      this._closeRequested = false;
      this._pullAgain = false;
      this._pulling = false;
    }

    get desiredSize() {
      var st = this._stream._state;
      if (st === 'errored') return null;
      if (st === 'closed') return 0;
      return this._hwm - this._queueTotalSize;
    }

    enqueue(chunk) {
      if (this._closeRequested || this._stream._state !== 'readable') {
        throw new TypeError('Cannot enqueue into a ' + this._stream._state + ' stream');
      }
      var s = this._stream;
      if (s._reader && s._reader._readRequests.length > 0) {
        var req = s._reader._readRequests.shift();
        req.resolve({ value: chunk, done: false });
      } else {
        var chunkSize = 1;
        try {
          chunkSize = Number(this._sizeAlgorithm(chunk));
          if (!(chunkSize >= 0) || chunkSize === Infinity) throw new RangeError('Invalid chunk size');
        } catch (e) {
          this.error(e);
          throw e;
        }
        this._queue.push({ value: chunk, size: chunkSize });
        this._queueTotalSize += chunkSize;
      }
      this._callPullIfNeeded();
    }

    close() {
      if (this._closeRequested || this._stream._state !== 'readable') {
        throw new TypeError('Cannot close stream');
      }
      this._closeRequested = true;
      if (this._queue.length === 0) {
        this._stream._close();
      }
    }

    error(e) {
      if (this._stream._state !== 'readable') return;
      this._queue = [];
      this._queueTotalSize = 0;
      this._stream._error(e);
    }

    _shouldCallPull() {
      if (this._stream._state !== 'readable' || this._closeRequested || !this._started) return false;
      var s = this._stream;
      var hasWaitingReaders = s._reader && s._reader._readRequests.length > 0;
      return hasWaitingReaders || (this._hwm - this._queueTotalSize) > 0;
    }

    _callPullIfNeeded() {
      if (!this._shouldCallPull()) return;
      if (this._pulling) {
        this._pullAgain = true;
        return;
      }
      var self = this;
      this._pulling = true;
      var p;
      try {
        p = typeof this._source.pull === 'function'
          ? Promise.resolve(this._source.pull(this))
          : Promise.resolve();
      } catch (e) {
        this._pulling = false;
        this.error(e);
        return;
      }
      p.then(
        function () {
          self._pulling = false;
          if (self._pullAgain) {
            self._pullAgain = false;
            self._callPullIfNeeded();
          }
        },
        function (err) {
          self._pulling = false;
          self.error(err);
        }
      );
    }
  }

  class ReadableStreamDefaultReader {
    constructor(stream) {
      if (!(stream instanceof ReadableStream)) {
        throw new TypeError('ReadableStreamDefaultReader requires a ReadableStream');
      }
      if (stream.locked) {
        throw new TypeError('ReadableStream is locked to another reader');
      }
      this._stream = stream;
      this._readRequests = [];
      this._closed = defer();
      stream._reader = this;
      if (stream._state === 'closed') {
        this._closed.resolve(undefined);
      } else if (stream._state === 'errored') {
        this._closed.reject(stream._storedError);
      }
    }

    get closed() { return this._closed.promise; }

    read() {
      var s = this._stream;
      if (!s) return Promise.reject(new TypeError('Reader is released'));
      var ctrl = s._controller;
      if (ctrl._queue.length > 0) {
        var entry = ctrl._queue.shift();
        ctrl._queueTotalSize = Math.max(0, ctrl._queueTotalSize - entry.size);
        if (ctrl._closeRequested && ctrl._queue.length === 0) {
          s._close();
        } else {
          ctrl._callPullIfNeeded();
        }
        return Promise.resolve({ value: entry.value, done: false });
      }
      if (s._state === 'closed') return Promise.resolve({ value: undefined, done: true });
      if (s._state === 'errored') return Promise.reject(s._storedError);
      var d = defer();
      this._readRequests.push(d);
      ctrl._callPullIfNeeded();
      return d.promise;
    }

    cancel(reason) {
      if (!this._stream) return Promise.reject(new TypeError('Reader is released'));
      return this._stream._cancel(reason);
    }

    releaseLock() {
      var s = this._stream;
      if (!s) return;
      for (var i = 0; i < this._readRequests.length; i++) {
        this._readRequests[i].reject(new TypeError('Reader was released'));
      }
      this._readRequests = [];
      if (s._state === 'readable') {
        this._closed.reject(new TypeError('Reader lock released'));
        this._closed.promise.catch(function () {});
      }
      s._reader = null;
      this._stream = null;
    }
  }

  class ReadableStream {
    constructor(underlyingSource, strategy) {
      this._state = 'readable';
      this._reader = null;
      this._storedError = undefined;
      this._disturbed = false;
      var src = underlyingSource || {};
      var sizeAlg = extractSizeAlgorithm(strategy);
      var hwm = extractHighWaterMark(strategy, 1);
      var ctrl = new ReadableStreamDefaultController(this, src, sizeAlg, hwm);
      this._controller = ctrl;

      var startResult;
      try {
        startResult = typeof src.start === 'function' ? src.start(ctrl) : undefined;
      } catch (e) {
        ctrl.error(e);
        return;
      }
      Promise.resolve(startResult).then(
        function () {
          ctrl._started = true;
          ctrl._callPullIfNeeded();
        },
        function (err) {
          ctrl.error(err);
        }
      );
    }

    get locked() { return this._reader !== null; }

    getReader(options) {
      if (options && options.mode !== undefined && options.mode !== 'byob') {
        throw new TypeError('Invalid reader mode: ' + options.mode);
      }
      return new ReadableStreamDefaultReader(this);
    }

    cancel(reason) {
      if (this.locked) return Promise.reject(new TypeError('Cannot cancel a locked stream'));
      return this._cancel(reason);
    }

    _cancel(reason) {
      this._disturbed = true;
      if (this._state === 'closed') return Promise.resolve(undefined);
      if (this._state === 'errored') return Promise.reject(this._storedError);
      this._controller._queue = [];
      this._controller._queueTotalSize = 0;
      this._close();
      var src = this._controller._source;
      if (typeof src.cancel === 'function') {
        try {
          return Promise.resolve(src.cancel(reason)).then(function () { return undefined; });
        } catch (e) {
          return Promise.reject(e);
        }
      }
      return Promise.resolve(undefined);
    }

    _close() {
      this._state = 'closed';
      var r = this._reader;
      if (r) {
        for (var i = 0; i < r._readRequests.length; i++) {
          r._readRequests[i].resolve({ value: undefined, done: true });
        }
        r._readRequests = [];
        r._closed.resolve(undefined);
      }
    }

    _error(e) {
      this._state = 'errored';
      this._storedError = e;
      var r = this._reader;
      if (r) {
        for (var i = 0; i < r._readRequests.length; i++) {
          r._readRequests[i].reject(e);
        }
        r._readRequests = [];
        r._closed.reject(e);
        r._closed.promise.catch(function () {});
      }
    }

    tee() {
      var reader = this.getReader();
      var c1, c2;
      var closed1 = false, closed2 = false;
      var cancelReason1, cancelReason2;
      var reading = false;
      var cancelDef = defer();

      function pullBoth() {
        if (reading) return Promise.resolve();
        reading = true;
        return reader.read().then(
          function (res) {
            reading = false;
            if (res.done) {
              if (!closed1) { closed1 = true; try { c1.close(); } catch (_) {} }
              if (!closed2) { closed2 = true; try { c2.close(); } catch (_) {} }
              cancelDef.resolve(undefined);
              return;
            }
            if (!closed1) c1.enqueue(res.value);
            if (!closed2) c2.enqueue(res.value);
          },
          function (err) {
            reading = false;
            c1.error(err);
            c2.error(err);
          }
        );
      }

      var s1 = new ReadableStream({
        start: function (c) { c1 = c; },
        pull: function () { return pullBoth(); },
        cancel: function (r) {
          closed1 = true; cancelReason1 = r;
          if (closed2) reader.cancel([cancelReason1, cancelReason2]).then(cancelDef.resolve, cancelDef.reject);
          return cancelDef.promise;
        }
      });
      var s2 = new ReadableStream({
        start: function (c) { c2 = c; },
        pull: function () { return pullBoth(); },
        cancel: function (r) {
          closed2 = true; cancelReason2 = r;
          if (closed1) reader.cancel([cancelReason1, cancelReason2]).then(cancelDef.resolve, cancelDef.reject);
          return cancelDef.promise;
        }
      });
      return [s1, s2];
    }

    pipeTo(destination, options) {
      if (!(destination instanceof WritableStream)) {
        return Promise.reject(new TypeError('pipeTo destination must be a WritableStream'));
      }
      if (this.locked || destination.locked) {
        return Promise.reject(new TypeError('Streams must not be locked for pipeTo'));
      }
      var opts = options || {};
      var preventClose = !!opts.preventClose;
      var preventAbort = !!opts.preventAbort;
      var preventCancel = !!opts.preventCancel;
      var signal = opts.signal;

      var reader = this.getReader();
      var writer = destination.getWriter();

      function cleanup() {
        try { reader.releaseLock(); } catch (_) {}
        try { writer.releaseLock(); } catch (_) {}
      }

      function pump() {
        if (signal && signal.aborted) {
          var reason = signal.reason || new Error('AbortError');
          var actions = [];
          if (!preventAbort) actions.push(writer.abort(reason));
          if (!preventCancel) actions.push(reader.cancel(reason));
          return Promise.all(actions).then(function () { cleanup(); throw reason; });
        }
        return reader.read().then(function (res) {
          if (res.done) {
            if (!preventClose) {
              return writer.close().then(cleanup, function (e) { cleanup(); throw e; });
            }
            cleanup();
            return undefined;
          }
          return writer.ready.then(function () {
            return writer.write(res.value);
          }).then(pump);
        }, function (readErr) {
          if (!preventAbort) {
            return writer.abort(readErr).then(function () { cleanup(); throw readErr; }, function () { cleanup(); throw readErr; });
          }
          cleanup();
          throw readErr;
        });
      }

      return pump().catch(function (err) {
        if (!preventCancel) {
          return reader.cancel(err).catch(function () {}).then(function () { cleanup(); throw err; });
        }
        cleanup();
        throw err;
      });
    }

    pipeThrough(transform, options) {
      if (!transform || typeof transform !== 'object' || !(transform.writable instanceof WritableStream)) {
        throw new TypeError('pipeThrough requires { writable, readable }');
      }
      this.pipeTo(transform.writable, options).catch(function () {});
      return transform.readable;
    }

    values(options) {
      var preventCancel = !!(options && options.preventCancel);
      var reader = this.getReader();
      return {
        next: function () {
          return reader.read().then(function (r) {
            if (r.done) reader.releaseLock();
            return r;
          }, function (e) {
            reader.releaseLock();
            throw e;
          });
        },
        return: function (val) {
          if (!preventCancel) {
            return reader.cancel(val).then(function () {
              reader.releaseLock();
              return { value: val, done: true };
            });
          }
          reader.releaseLock();
          return Promise.resolve({ value: val, done: true });
        },
        [Symbol.asyncIterator]: function () { return this; }
      };
    }

    [Symbol.asyncIterator](options) {
      return this.values(options);
    }

    static from(asyncIterable) {
      if (asyncIterable == null) throw new TypeError('Cannot convert null or undefined to ReadableStream');
      var asyncIterFn = asyncIterable[Symbol.asyncIterator];
      var syncIterFn = asyncIterable[Symbol.iterator];
      var it;
      if (typeof asyncIterFn === 'function') it = asyncIterFn.call(asyncIterable);
      else if (typeof syncIterFn === 'function') it = syncIterFn.call(asyncIterable);
      else throw new TypeError('ReadableStream.from argument is not iterable');

      return new ReadableStream({
        pull: function (controller) {
          return Promise.resolve(it.next()).then(function (step) {
            if (step.done) controller.close();
            else controller.enqueue(step.value);
          });
        },
        cancel: function (reason) {
          if (typeof it.return === 'function') return it.return(reason);
        }
      });
    }
  }

  class WritableStreamDefaultController {
    constructor(stream, sink) {
      this._stream = stream;
      this._sink = sink || {};
    }
    error(e) {
      if (this._stream._state === 'writable') {
        this._stream._error(e);
      }
    }
  }

  class WritableStreamDefaultWriter {
    constructor(stream) {
      if (!(stream instanceof WritableStream)) {
        throw new TypeError('WritableStreamDefaultWriter requires a WritableStream');
      }
      if (stream.locked) throw new TypeError('WritableStream is locked');
      this._stream = stream;
      stream._writer = this;
      this._ready = defer();
      this._closed = defer();
      if (stream._state === 'writable') {
        this._ready.resolve(undefined);
      } else if (stream._state === 'closed') {
        this._ready.resolve(undefined);
        this._closed.resolve(undefined);
      } else {
        this._ready.reject(stream._storedError);
        this._ready.promise.catch(function () {});
        this._closed.reject(stream._storedError);
        this._closed.promise.catch(function () {});
      }
    }

    get closed() { return this._closed.promise; }
    get ready() { return this._ready.promise; }
    get desiredSize() {
      if (!this._stream) throw new TypeError('Writer released');
      if (this._stream._state === 'errored' || this._stream._state === 'erroring') return null;
      if (this._stream._state === 'closed') return 0;
      return this._stream._hwm - this._stream._queueTotalSize;
    }

    write(chunk) {
      if (!this._stream) return Promise.reject(new TypeError('Writer released'));
      return this._stream._write(chunk);
    }

    close() {
      if (!this._stream) return Promise.reject(new TypeError('Writer released'));
      if (this._stream._closeRequested) return Promise.reject(new TypeError('Stream already closing'));
      return this._stream._close();
    }

    abort(reason) {
      if (!this._stream) return Promise.reject(new TypeError('Writer released'));
      return this._stream._abort(reason);
    }

    releaseLock() {
      if (!this._stream) return;
      this._stream._writer = null;
      this._stream = null;
    }
  }

  class WritableStream {
    constructor(underlyingSink, strategy) {
      this._state = 'writable';
      this._writer = null;
      this._storedError = undefined;
      this._closeRequested = false;
      this._sink = underlyingSink || {};
      this._sizeAlgorithm = extractSizeAlgorithm(strategy);
      this._hwm = extractHighWaterMark(strategy, 1);
      this._queueTotalSize = 0;
      this._controller = new WritableStreamDefaultController(this, this._sink);
      this._chain = Promise.resolve();
      if (typeof this._sink.start === 'function') {
        try {
          var st = this._sink.start(this._controller);
          this._chain = Promise.resolve(st).catch((err) => { this._error(err); throw err; });
        } catch (e) {
          this._error(e);
        }
      }
    }

    get locked() { return this._writer !== null; }

    getWriter() { return new WritableStreamDefaultWriter(this); }

    abort(reason) {
      if (this.locked) return Promise.reject(new TypeError('Cannot abort locked stream'));
      return this._abort(reason);
    }

    close() {
      if (this.locked) return Promise.reject(new TypeError('Cannot close locked stream'));
      if (this._closeRequested) return Promise.reject(new TypeError('Stream already closing'));
      return this._close();
    }

    _write(chunk) {
      if (this._state !== 'writable') return Promise.reject(this._storedError || new TypeError('Stream not writable'));
      if (this._closeRequested) return Promise.reject(new TypeError('Stream is closing'));
      var sink = this._sink;
      var ctrl = this._controller;
      var self = this;
      this._chain = this._chain.then(function () {
        if (self._state !== 'writable') throw self._storedError || new TypeError('Stream not writable');
        if (typeof sink.write === 'function') return sink.write(chunk, ctrl);
      }).catch(function (err) {
        self._error(err);
        throw err;
      });
      return this._chain;
    }

    _close() {
      if (this._state === 'closed') return Promise.resolve(undefined);
      if (this._state === 'errored') return Promise.reject(this._storedError);
      this._closeRequested = true;
      var sink = this._sink;
      var self = this;
      this._chain = this._chain.then(function () {
        if (typeof sink.close === 'function') return sink.close();
      }).then(function () {
        self._state = 'closed';
        if (self._writer) self._writer._closed.resolve(undefined);
      }, function (err) {
        self._error(err);
        throw err;
      });
      return this._chain;
    }

    _abort(reason) {
      if (this._state === 'closed') return Promise.resolve(undefined);
      this._state = 'errored';
      this._storedError = reason;
      if (this._writer) {
        this._writer._closed.reject(reason);
        this._writer._closed.promise.catch(function () {});
      }
      if (typeof this._sink.abort === 'function') {
        try {
          return Promise.resolve(this._sink.abort(reason)).then(function () { return undefined; });
        } catch (e) {
          return Promise.reject(e);
        }
      }
      return Promise.resolve(undefined);
    }

    _error(e) {
      this._state = 'errored';
      this._storedError = e;
      if (this._writer) {
        this._writer._closed.reject(e);
        this._writer._closed.promise.catch(function () {});
        this._writer._ready.reject(e);
        this._writer._ready.promise.catch(function () {});
      }
    }
  }

  class TransformStream {
    constructor(transformer, writableStrategy, readableStrategy) {
      var t = transformer || {};
      var readableController;
      var startPromise;
      var self = this;

      var controller = {
        get desiredSize() { return readableController.desiredSize; },
        enqueue: function (chunk) { readableController.enqueue(chunk); },
        error: function (reason) {
          readableController.error(reason);
          if (self.writable) self.writable._error(reason);
        },
        terminate: function () {
          readableController.close();
          if (self.writable) self.writable._abort(new TypeError('TransformStream terminated'));
        }
      };

      this.readable = new ReadableStream({
        start: function (c) {
          readableController = c;
          if (typeof t.start === 'function') {
            startPromise = Promise.resolve(t.start(controller));
            return startPromise;
          }
          startPromise = Promise.resolve();
        }
      }, readableStrategy);

      this.writable = new WritableStream({
        start: function () { return startPromise; },
        write: function (chunk) {
          if (typeof t.transform === 'function') {
            return t.transform(chunk, controller);
          }
          controller.enqueue(chunk);
        },
        close: function () {
          var p = typeof t.flush === 'function' ? Promise.resolve(t.flush(controller)) : Promise.resolve();
          return p.then(function () {
            if (readableController._stream._state === 'readable') {
              readableController.close();
            }
          });
        },
        abort: function (reason) {
          readableController.error(reason);
        }
      }, writableStrategy);
    }
  }

  class TextEncoderStream extends TransformStream {
    constructor() {
      var enc = new g.TextEncoder();
      super({
        transform: function (chunk, controller) {
          controller.enqueue(enc.encode(chunk == null ? '' : String(chunk)));
        }
      });
      this.encoding = 'utf-8';
    }
  }

  class TextDecoderStream extends TransformStream {
    constructor(label, options) {
      var dec = new g.TextDecoder(label, options);
      super({
        transform: function (chunk, controller) {
          var text = dec.decode(chunk, { stream: true });
          if (text) controller.enqueue(text);
        },
        flush: function (controller) {
          var tail = dec.decode(new Uint8Array(0), { stream: false });
          if (tail) controller.enqueue(tail);
        }
      });
      this.encoding = dec.encoding;
      this.fatal = !!dec.fatal;
      this.ignoreBOM = !!dec.ignoreBOM;
    }
  }

  g.CountQueuingStrategy = CountQueuingStrategy;
  g.ByteLengthQueuingStrategy = ByteLengthQueuingStrategy;
  g.ReadableStream = ReadableStream;
  g.ReadableStreamDefaultReader = ReadableStreamDefaultReader;
  g.ReadableStreamDefaultController = ReadableStreamDefaultController;
  g.WritableStream = WritableStream;
  g.WritableStreamDefaultWriter = WritableStreamDefaultWriter;
  g.WritableStreamDefaultController = WritableStreamDefaultController;
  g.TransformStream = TransformStream;
  g.TextEncoderStream = TextEncoderStream;
  g.TextDecoderStream = TextDecoderStream;
})();
