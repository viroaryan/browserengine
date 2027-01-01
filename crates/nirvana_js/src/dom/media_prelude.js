// Media: HTMLMediaElement state, Media Source Extensions and blob: URLs.
//
// The engine draws a video's poster; playback happens in the platform player (ExoPlayer
// on Android). For MSE, SourceBuffer bytes go to the engine's MSE store
// (__nirvanaMse* natives), and the element carries `data-nirvana-mse="<id>"` so a tap can
// hand that store to the player. The player reports its clock back through
// __nirvanaMediaTick, which drives currentTime / timeupdate / playing / ended, so the
// page's own player keeps fetching segments as a real browser's would.
(function (g) {
  'use strict';
  var MP = g.HTMLMediaElement && g.HTMLMediaElement.prototype;
  if (!MP || g.__nirvanaMediaReady) return;
  Object.defineProperty(g, '__nirvanaMediaReady', { value: true });

  function def(o, k, v) { Object.defineProperty(o, k, { value: v, writable: true, configurable: true, enumerable: false }); }
  function acc(o, k, get, set) { Object.defineProperty(o, k, { get: get, set: set, configurable: true, enumerable: true }); }
  function later(fn) { setTimeout(fn, 0); }
  function domErr(name, msg) {
    try { return new g.DOMException(msg || name, name); } catch (e) { var x = new Error(msg || name); x.name = name; return x; }
  }
  function fire(target, type) {
    var ev;
    try { ev = new g.Event(type); } catch (e) { ev = { type: type, bubbles: false, cancelable: false, defaultPrevented: false }; }
    try { target.dispatchEvent(ev); } catch (e) { if (g.console) console.error(String(e)); }
  }

  // ---- TimeRanges --------------------------------------------------------------------
  function TimeRanges(flat) {
    var r = [];
    for (var i = 0; i + 1 < (flat ? flat.length : 0); i += 2) r.push([flat[i], flat[i + 1]]);
    def(this, '_r', r);
  }
  acc(TimeRanges.prototype, 'length', function () { return this._r.length; });
  def(TimeRanges.prototype, 'start', function (i) {
    if (i >= this._r.length || i < 0) throw domErr('IndexSizeError');
    return this._r[i][0];
  });
  def(TimeRanges.prototype, 'end', function (i) {
    if (i >= this._r.length || i < 0) throw domErr('IndexSizeError');
    return this._r[i][1];
  });
  g.TimeRanges = TimeRanges;
  function intersect(a, b) {
    var out = [];
    for (var i = 0; i < a.length; i++) for (var j = 0; j < b.length; j++) {
      var s = Math.max(a[i][0], b[j][0]), e = Math.min(a[i][1], b[j][1]);
      if (e > s) out.push(s, e);
    }
    return out;
  }
  function covers(r, t) { for (var i = 0; i < r.length; i++) if (r[i][0] <= t + 0.05 && t < r[i][1]) return true; return false; }

  // ---- codec support -----------------------------------------------------------------
  // Modern Android hardware/software decoders via Media3 ExoPlayer: H.264, HEVC/H.265,
  // VP8/VP9, AV1, AAC, Opus, Vorbis, FLAC, MP3, AC-3/E-AC-3, MPEG-TS, HLS, DASH.
  function parseType(type) {
    var s = String(type || '').trim(), semi = s.indexOf(';');
    var mime = (semi < 0 ? s : s.slice(0, semi)).trim().toLowerCase();
    var params = {}, rest = semi < 0 ? '' : s.slice(semi + 1);
    rest.replace(/([a-zA-Z-]+)\s*=\s*("([^"]*)"|[^;]*)/g, function (_, k, v, q) { params[k.toLowerCase()] = (q !== undefined ? q : v).trim(); return ''; });
    return { mime: mime, params: params, codecs: params.codecs ? params.codecs.split(',').map(function (c) { return c.trim().toLowerCase(); }).filter(Boolean) : [] };
  }
  var CODEC_OK = /^(avc1|avc3|hvc1|hev1|vp8|vp9|vp09|av01|theora|mp4v|mp4a|opus|vorbis|flac|mp3|ac-3|ec-3|alac|pcm)(\.|$)/;
  function codecsOk(t) {
    for (var i = 0; i < t.codecs.length; i++) if (!CODEC_OK.test(t.codecs[i])) return false;
    return true;
  }
  function boundsOk(p) {
    if (p.width && +p.width > 3840) return false;
    if (p.height && +p.height > 2160) return false;
    if (p.framerate && +p.framerate > 120) return false;
    if (p.bitrate && +p.bitrate > 120000000) return false;
    return true;
  }
  function mseType(type) {
    var t = parseType(type);
    if (!/^(video|audio)\/(mp4|webm|mp2t)$/.test(t.mime) && t.mime !== 'audio/mpeg' && t.mime !== 'audio/aac') return false;
    return codecsOk(t) && boundsOk(t.params);
  }
  def(MP, 'canPlayType', function (type) {
    var t = parseType(type);
    if (/mpegurl|vnd\.apple|ms-sstr/.test(t.mime) || t.mime === 'application/dash+xml') return 'maybe';
    if (!/^(video|audio)\/(mp4|webm|ogg|mpeg|aac|x-m4a|wav|flac|3gpp|quicktime|x-matroska|mp2t|x-flv)$/.test(t.mime)) return '';
    if (!t.codecs.length) return 'maybe';
    return codecsOk(t) ? 'probably' : '';
  });
  if (g.navigator && !g.navigator.mediaCapabilities) {
    g.navigator.mediaCapabilities = {
      decodingInfo: function (cfg) {
        cfg = cfg || {};
        var vOk = !cfg.video || (mseType(cfg.video.contentType || 'video/mp4') || MP.canPlayType.call({}, cfg.video.contentType || '') !== '');
        var aOk = !cfg.audio || (mseType(cfg.audio.contentType || 'audio/mp4') || MP.canPlayType.call({}, cfg.audio.contentType || '') !== '');
        var ok = !!(vOk && aOk);
        return Promise.resolve({ supported: ok, smooth: ok, powerEfficient: ok, configuration: cfg });
      },
      encodingInfo: function (cfg) {
        return Promise.resolve({ supported: false, smooth: false, powerEfficient: false, configuration: cfg || {} });
      }
    };
  }

  // ---- blob: URLs -------------------------------------------------------------------
  var blobs = new Map();
  var origURL = g.URL;
  function uuid() {
    var h = '0123456789abcdef', s = '';
    for (var i = 0; i < 32; i++) s += h[(Math.random() * 16) | 0];
    return s.slice(0, 8) + '-' + s.slice(8, 12) + '-4' + s.slice(13, 16) + '-a' + s.slice(17, 20) + '-' + s.slice(20);
  }
  if (origURL) {
    origURL.createObjectURL = function (obj) {
      var o = (g.location && g.location.origin && g.location.origin !== 'null') ? g.location.origin : 'null';
      var url = 'blob:' + o + '/' + uuid();
      blobs.set(url, obj);
      // Text blobs up to 4 MiB are also kept host-side, where workers and module
      // imports read their source. Both Blob shapes carry `_text`.
      var size = obj && (obj._u8 ? obj._u8.byteLength : obj.size);
      if (obj && typeof size === 'number' && size <= 4 * 1024 * 1024 && typeof g.__nirvanaBlobReg === 'function') {
        try {
          var text = obj._text;
          if (typeof text === 'string') g.__nirvanaBlobReg(url, text);
        } catch (_) {}
      }
      return url;
    };
    origURL.revokeObjectURL = function (url) {
      var s = String(url);
      blobs.delete(s);
      if (typeof g.__nirvanaBlobReg === 'function') g.__nirvanaBlobReg(s, null);
    };
  }
  def(g, '__nirvanaBlobFor', function (url) { return blobs.get(String(url)); });

  // ---- MediaSource / SourceBuffer ----------------------------------------------------
  var ET = g.EventTarget;
  function SourceBufferList() { def(this, '_l', []); }
  SourceBufferList.prototype = Object.create(ET.prototype);
  acc(SourceBufferList.prototype, 'length', function () { return this._l.length; });
  def(SourceBufferList.prototype, '_sync', function () {
    for (var i = 0; i < Math.max(this._l.length + 1, 8); i++) { if (i < this._l.length) this[i] = this._l[i]; else delete this[i]; }
  });
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(SourceBufferList.prototype, Symbol.iterator, function () { return this._l[Symbol.iterator](); });
  }
  g.SourceBufferList = SourceBufferList;

  function SourceBuffer(ms, track, mime) {
    def(this, '_ms', ms);
    def(this, '_track', track);
    def(this, '_ranges', []);
    this.mode = 'segments';
    this.updating = false;
    this.timestampOffset = 0;
    this.appendWindowStart = 0;
    this.appendWindowEnd = Infinity;
    this.audioTracks = [];
    this.videoTracks = [];
    this.textTracks = [];
    def(this, '_mime', mime);
  }
  SourceBuffer.prototype = Object.create(ET.prototype);
  acc(SourceBuffer.prototype, 'buffered', function () {
    var flat = [];
    this._ranges.forEach(function (r) { flat.push(r[0], r[1]); });
    return new TimeRanges(flat);
  });
  function setRanges(sb, flat) {
    var r = [];
    for (var i = 0; i + 1 < flat.length; i += 2) r.push([flat[i], flat[i + 1]]);
    sb._ranges = r;
  }
  function startUpdate(sb, work) {
    if (sb._removed) throw domErr('InvalidStateError', 'SourceBuffer removed');
    if (sb.updating) throw domErr('InvalidStateError', 'SourceBuffer is updating');
    var ms = sb._ms;
    if (ms.readyState === 'ended') { ms._state = 'open'; later(function () { fire(ms, 'sourceopen'); }); }
    sb.updating = true;
    fire(sb, 'updatestart');
    later(function () {
      var failed = false;
      try { work(); } catch (e) { failed = true; }
      sb.updating = false;
      if (failed) fire(sb, 'error');
      else fire(sb, 'update');
      fire(sb, 'updateend');
      if (ms._el) ms._el._mediaUpdate();
    });
  }
  def(SourceBuffer.prototype, 'appendBuffer', function (data) {
    var sb = this, ms = this._ms;
    if (data == null) throw new TypeError('appendBuffer needs data');
    var copy = ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice() : new Uint8Array(data).slice();
    startUpdate(this, function () {
      setRanges(sb, g.__nirvanaMseAppend(ms._id, sb._track, copy, +sb.timestampOffset || 0));
      ms._gotData = true;
    });
  });
  def(SourceBuffer.prototype, 'appendBufferAsync', function (data) {
    var sb = this;
    return new Promise(function (res, rej) {
      sb.addEventListener('updateend', function () { res(); }, { once: true });
      try { sb.appendBuffer(data); } catch (e) { rej(e); }
    });
  });
  def(SourceBuffer.prototype, 'remove', function (start, end) {
    var sb = this, ms = this._ms;
    if (!(end > start)) throw new TypeError('remove: end must be after start');
    startUpdate(this, function () { setRanges(sb, g.__nirvanaMseRemove(ms._id, sb._track, +start, +end)); });
  });
  def(SourceBuffer.prototype, 'abort', function () {
    if (this.updating) { this.updating = false; fire(this, 'abort'); fire(this, 'updateend'); }
    this.appendWindowStart = 0;
    this.appendWindowEnd = Infinity;
  });
  def(SourceBuffer.prototype, 'changeType', function (type) {
    if (!mseType(type)) throw domErr('NotSupportedError', 'Unsupported type ' + type);
    g.__nirvanaMseChangeType(this._ms._id, this._track, String(type));
    this._mime = String(type);
  });
  g.SourceBuffer = SourceBuffer;

  function MediaSource() {
    if (!(this instanceof MediaSource)) throw new TypeError("Constructor MediaSource requires 'new'");
    def(this, '_id', g.__nirvanaMseCreate());
    def(this, '_state', 'closed');
    def(this, '_duration', NaN);
    def(this, '_el', null);
    def(this, '_gotData', false);
    this.sourceBuffers = new SourceBufferList();
    this.activeSourceBuffers = this.sourceBuffers;
  }
  MediaSource.prototype = Object.create(ET.prototype);
  acc(MediaSource.prototype, 'readyState', function () { return this._state; });
  acc(MediaSource.prototype, 'duration', function () { return this._state === 'closed' ? NaN : this._duration; }, function (v) {
    v = +v;
    if (isNaN(v) || v < 0) throw new TypeError('Invalid duration');
    if (this._state !== 'open') throw domErr('InvalidStateError');
    this._duration = v;
    g.__nirvanaMseDuration(this._id, v);
    if (this._el) fire(this._el, 'durationchange');
  });
  def(MediaSource.prototype, 'addSourceBuffer', function (type) {
    if (!mseType(type)) throw domErr('NotSupportedError', 'Unsupported type ' + type);
    if (this._state !== 'open') throw domErr('InvalidStateError', 'MediaSource is not open');
    var t = g.__nirvanaMseAddTrack(this._id, String(type));
    if (t < 0) throw domErr('QuotaExceededError');
    var sb = new SourceBuffer(this, t, String(type));
    this.sourceBuffers._l.push(sb);
    this.sourceBuffers._sync();
    var list = this.sourceBuffers;
    later(function () { fire(list, 'addsourcebuffer'); });
    return sb;
  });
  def(MediaSource.prototype, 'removeSourceBuffer', function (sb) {
    var l = this.sourceBuffers._l, i = l.indexOf(sb);
    if (i < 0) throw domErr('NotFoundError');
    sb._removed = true;
    l.splice(i, 1);
    this.sourceBuffers._sync();
    fire(this.sourceBuffers, 'removesourcebuffer');
  });
  def(MediaSource.prototype, 'endOfStream', function (error) {
    if (this._state !== 'open') throw domErr('InvalidStateError');
    this._state = 'ended';
    if (!error) g.__nirvanaMseEnd(this._id);
    var self = this;
    later(function () { fire(self, 'sourceended'); if (self._el) self._el._mediaUpdate(); });
  });
  def(MediaSource.prototype, 'setLiveSeekableRange', function () {});
  def(MediaSource.prototype, 'clearLiveSeekableRange', function () {});
  def(MediaSource.prototype, '_ranges', function () {
    var l = this.sourceBuffers._l;
    if (!l.length) return [];
    var acc0 = l[0]._ranges;
    for (var i = 1; i < l.length; i++) {
      var flat = intersect(acc0, l[i]._ranges), r = [];
      for (var j = 0; j + 1 < flat.length; j += 2) r.push([flat[j], flat[j + 1]]);
      acc0 = r;
    }
    return acc0;
  });
  MediaSource.isTypeSupported = function (type) { return mseType(type); };
  MediaSource.canConstructInDedicatedWorker = false;
  g.MediaSource = MediaSource;
  if (!g.WebKitMediaSource) g.WebKitMediaSource = MediaSource;
  if (!g.ManagedMediaSource) g.ManagedMediaSource = MediaSource;

  // ---- HTMLMediaElement state --------------------------------------------------------
  var byMse = new Map();
  function st(el) {
    if (!el.__ms_st) def(el, '__ms_st', { paused: true, t: 0, rate: 1, ended: false, ms: null, seeking: false, volume: 1, muted: null, ready: 0, nativeTick: false, lastTick: 0, error: null, lastDuration: NaN });
    return el.__ms_st;
  }
  function detach(el) {
    var s = st(el);
    if (s.ms) {
      byMse.delete(s.ms._id);
      s.ms._el = null;
      s.ms._state = 'closed';
      g.__nirvanaMseClose(s.ms._id);
      s.ms = null;
      try { el.removeAttribute('data-nirvana-mse'); } catch (e) {}
    }
  }
  function attach(el, ms) {
    detach(el);
    var s = st(el);
    s.ms = ms;
    s.t = 0;
    s.ended = false;
    ms._el = el;
    byMse.set(ms._id, el);
    try { el.setAttribute('data-nirvana-mse', String(ms._id)); } catch (e) {}
    later(function () {
      if (ms._el !== el) return;
      ms._state = 'open';
      fire(ms, 'sourceopen');
      fire(el, 'loadstart');
    });
  }
  var srcDesc = Object.getOwnPropertyDescriptor(MP, 'src') || Object.getOwnPropertyDescriptor(g.HTMLElement.prototype, 'src') ||
    Object.getOwnPropertyDescriptor(g.Element.prototype, 'src');
  function srcGet() {
    var v = this.getAttribute('src');
    if (v == null) return '';
    if (v.indexOf('blob:') === 0) return v;
    var d = Object.getOwnPropertyDescriptor(g.Node.prototype, 'src') || srcDesc;
    return d && d.get && d.get !== srcGet ? d.get.call(this) : v;
  }
  def(srcGet, '__nirvanaKeep', true);
  acc(MP, 'src', srcGet, function (v) {
    v = String(v);
    var target = blobs.get(v);
    if (target instanceof MediaSource) attach(this, target);
    else detach(this);
    this.setAttribute('src', v);
    var s = st(this);
    s.t = 0; s.ended = false; s.ready = 0;
    var el = this;
    if (!(target instanceof MediaSource) && v) later(function () { fire(el, 'loadstart'); });
  });
  acc(MP, 'srcObject', function () { return st(this).ms || this.__srcObj || null; }, function (v) {
    if (v instanceof MediaSource) { this.setAttribute('src', ''); attach(this, v); }
    else { detach(this); def(this, '__srcObj', v); }
  });
  function bufferedOf(el) {
    var s = st(el);
    return s.ms ? s.ms._ranges() : [];
  }
  def(MP, '_mediaUpdate', function () {
    var s = st(this), r = bufferedOf(this), prev = s.ready;
    var hasMeta = s.ms ? s.ms._gotData : !!this.getAttribute('src');
    s.ready = !hasMeta ? 0 : covers(r, s.t) ? 4 : 1;
    if (prev < 1 && s.ready >= 1) { fire(this, 'loadedmetadata'); }
    // The implicit duration (buffered end, until the page sets one) grows with every
    // append: a real browser fires durationchange each time it moves.
    if (hasMeta) {
      var d = this.duration;
      if (d !== s.lastDuration) {
        s.lastDuration = d;
        if (!isNaN(d)) fire(this, 'durationchange');
      }
    }
    if (prev < 2 && s.ready >= 2) { fire(this, 'loadeddata'); fire(this, 'canplay'); fire(this, 'canplaythrough'); }
    if (s.seeking && s.ready >= 2) { s.seeking = false; fire(this, 'seeked'); }
    if (r.length) fire(this, 'progress');
  });
  acc(MP, 'buffered', function () {
    var flat = [];
    bufferedOf(this).forEach(function (x) { flat.push(x[0], x[1]); });
    return new TimeRanges(flat);
  });
  acc(MP, 'seekable', function () {
    var d = this.duration;
    return new TimeRanges(isFinite(d) && d > 0 ? [0, d] : (st(this).ms ? (function (r) { var f = []; r.forEach(function (x) { f.push(x[0], x[1]); }); return f; })(bufferedOf(this)) : []));
  });
  acc(MP, 'played', function () { return new TimeRanges([]); });
  acc(MP, 'paused', function () { return st(this).paused; });
  acc(MP, 'ended', function () { return st(this).ended; });
  acc(MP, 'seeking', function () { return st(this).seeking; });
  acc(MP, 'readyState', function () { return st(this).ready; });
  acc(MP, 'networkState', function () { return st(this).ms || this.getAttribute('src') ? 2 : 0; });
  acc(MP, 'error', function () { return st(this).error; });
  acc(MP, 'currentSrc', function () { return resourceUrl(this); });
  acc(MP, 'duration', function () {
    var s = st(this);
    if (s.ms) {
      var d = s.ms._duration;
      if (!isNaN(d)) return d;
      var r = bufferedOf(this);
      return r.length ? r[r.length - 1][1] : NaN;
    }
    var a = parseFloat(this.getAttribute('data-duration'));
    return isNaN(a) ? NaN : a;
  });
  acc(MP, 'currentTime', function () { return st(this).t; }, function (v) {
    var s = st(this), t = Math.max(0, +v || 0);
    s.t = t;
    s.ended = false;
    s.seeking = true;
    fire(this, 'seeking');
    fire(this, 'timeupdate');
    var el = this;
    later(function () { el._mediaUpdate(); });
  });
  def(MP, 'fastSeek', function (t) { this.currentTime = t; });
  acc(MP, 'playbackRate', function () { return st(this).rate; }, function (v) { st(this).rate = +v || 1; fire(this, 'ratechange'); });
  acc(MP, 'defaultPlaybackRate', function () { return 1; }, function () {});
  acc(MP, 'volume', function () { return st(this).volume; }, function (v) {
    v = +v;
    if (!(v >= 0 && v <= 1)) throw domErr('IndexSizeError');
    st(this).volume = v; fire(this, 'volumechange');
  });
  acc(MP, 'muted', function () { var m = st(this).muted; return m === null ? this.hasAttribute('muted') : m; }, function (v) { st(this).muted = !!v; fire(this, 'volumechange'); });
  acc(MP, 'preservesPitch', function () { return true; }, function () {});
  var pendingPlayedMedia = null;
  function describeMediaElement(el) {
    if (!el) return null;
    var mseAttr = el.getAttribute && el.getAttribute('data-nirvana-mse');
    var url = mseAttr ? ('mse:' + mseAttr) : ((el.getAttribute && (el.getAttribute('src') || el.getAttribute('data-src'))) || '');
    var sources = [];
    if (url && !mseAttr) sources.push({ src: url, type: '' });
    if (el.querySelectorAll) {
      var srcs = el.querySelectorAll('source');
      for (var i = 0; i < srcs.length; i++) {
        var s = srcs[i].getAttribute('src') || srcs[i].getAttribute('data-src') || '';
        if (s) {
          sources.push({ src: s, type: srcs[i].getAttribute('type') || '' });
          if (!url) url = s;
        }
      }
    }
    if (!url) return null;
    var tracks = [];
    if (el.querySelectorAll) {
      var trs = el.querySelectorAll('track');
      for (var j = 0; j < trs.length; j++) {
        var ts = trs[j].getAttribute('src') || '';
        if (ts) tracks.push({
          src: ts,
          lang: trs[j].getAttribute('srclang') || '',
          label: trs[j].getAttribute('label') || '',
          kind: (trs[j].getAttribute('kind') || 'subtitles').toLowerCase(),
          default: trs[j].hasAttribute('default')
        });
      }
    }
    var tag = String(el.tagName || 'video').toLowerCase();
    return {
      url: url,
      tag: tag,
      info: JSON.stringify({
        tag: tag,
        poster: (el.getAttribute && el.getAttribute('poster')) || '',
        title: (el.getAttribute && (el.getAttribute('title') || el.getAttribute('aria-label'))) || '',
        sources: sources,
        tracks: tracks
      })
    };
  }
  def(g, '__nirvanaTakePlayedMedia', function () {
    var m = pendingPlayedMedia;
    pendingPlayedMedia = null;
    return m ? JSON.stringify(m) : '';
  });
  def(MP, 'play', function () {
    var s = st(this), el = this;
    if (s.ended) { s.t = 0; s.ended = false; }
    s.userPaused = false;
    var desc = describeMediaElement(el);
    if (desc) pendingPlayedMedia = desc;
    if (s.paused) {
      s.paused = false;
      later(function () {
        fire(el, 'play');
        el._mediaUpdate();
        if (s.ready >= 3 || !s.ms) fire(el, 'playing');
        else fire(el, 'waiting');
      });
    }
    return Promise.resolve();
  });
  def(MP, 'pause', function () {
    var s = st(this), el = this;
    s.userPaused = true;
    if (!s.paused) { s.paused = true; later(function () { fire(el, 'timeupdate'); fire(el, 'pause'); }); }
  });
  // The media resource: the `src` attribute, else the first `<source>` child with one
  // (HTML's resource selection). Shaka Player and others attach a MediaSource this way:
  // `<source src="blob:...">` and `load()`, never through `video.src`.
  function resourceUrl(el) {
    var v = el.getAttribute('src');
    if (v != null) return v;
    var kids = el.children || [];
    for (var i = 0; i < kids.length; i++) {
      var k = kids[i];
      if (k.tagName === 'SOURCE' && k.getAttribute('src')) return k.getAttribute('src');
    }
    return '';
  }
  def(MP, 'load', function () {
    var s = st(this);
    detach(this);
    s.t = 0; s.paused = true; s.ended = false; s.ready = 0;
    var el = this, url = resourceUrl(this), target = url ? blobs.get(url) : null;
    if (target instanceof MediaSource) attach(this, target);
    later(function () { fire(el, 'emptied'); if (url && !(target instanceof MediaSource)) fire(el, 'loadstart'); });
  });
  var VP = g.HTMLVideoElement && g.HTMLVideoElement.prototype;
  if (VP) {
    def(VP, 'getVideoPlaybackQuality', function () {
      return { creationTime: g.performance ? performance.now() : 0, totalVideoFrames: Math.round(st(this).t * 30), droppedVideoFrames: 0, corruptedVideoFrames: 0 };
    });
    def(VP, 'requestVideoFrameCallback', function (cb) { return setTimeout(function () { cb(g.performance ? performance.now() : 0, {}); }, 33); });
    def(VP, 'cancelVideoFrameCallback', function (h) { clearTimeout(h); });
    acc(VP, 'videoWidth', function () { return parseInt(this.getAttribute('width'), 10) || (st(this).ready ? 1280 : 0); });
    acc(VP, 'videoHeight', function () { return parseInt(this.getAttribute('height'), 10) || (st(this).ready ? 720 : 0); });
    def(VP, 'requestPictureInPicture', function () { return Promise.reject(domErr('NotSupportedError')); });
    acc(VP, 'disablePictureInPicture', function () { return true; }, function () {});
  }

  // The platform player's clock: called by the app (evaluateJs) while it plays an MSE
  // stream (`id` = MediaSource id) or a plain `src` (`id` = -1, matched by `src`).
  def(g, '__nirvanaMediaTick', function (id, time, playing, ended, src) {
    var el = id >= 0 ? byMse.get(id) : null;
    if (!el && src) {
      // The app names the absolute address; the page may have written a relative one.
      var abs = function (u) {
        if (!u) return '';
        try { return new g.URL(String(u), (g.document && g.document.baseURI) || (g.location && g.location.href)).href; } catch (e) { return String(u); }
      };
      var want = abs(src);
      var all = g.document ? g.document.querySelectorAll('video,audio') : [];
      for (var i = 0; i < all.length && !el; i++) {
        var a = all[i], srcs = [a.getAttribute('src'), a.getAttribute('data-src')];
        var kids = a.querySelectorAll ? a.querySelectorAll('source') : [];
        for (var k = 0; k < kids.length; k++) srcs.push(kids[k].getAttribute('src'), kids[k].getAttribute('data-src'));
        for (var j = 0; j < srcs.length; j++) {
          if (srcs[j] && (srcs[j] === src || abs(srcs[j]) === want)) { el = a; break; }
        }
      }
    }
    if (!el) return false;
    var s = st(el);
    s.nativeTick = true;
    if (isFinite(time) && time >= 0) s.t = time;
    if (playing && s.paused) { s.paused = false; fire(el, 'play'); fire(el, 'playing'); }
    if (!playing && !s.paused && !ended) { s.paused = true; fire(el, 'pause'); }
    fire(el, 'timeupdate');
    if (ended && !s.ended) { s.ended = true; s.paused = true; fire(el, 'pause'); fire(el, 'ended'); }
    el._mediaUpdate();
    return true;
  });
  // The player asks the page for data at `time` (a seek or a restart after a gap).
  def(g, '__nirvanaMediaSeek', function (id, time) {
    var el = byMse.get(id);
    if (!el) return false;
    el.currentTime = time;
    return true;
  });
  // What the page wants from each <video>, for the app's inline players:
  // "nodeId,want,muted,time,loop;..." where want is 1 when it should be playing.
  // An untouched `autoplay muted` video wants to play, as in a real browser.
  def(g, '__nirvanaVideoStates', function () {
    var all = g.document ? g.document.querySelectorAll('video') : [], out = [];
    for (var i = 0; i < all.length && out.length < 64; i++) {
      var el = all[i];
      if (el.__nodeId === undefined) continue;
      var s = el.__ms_st, muted = !!el.muted;
      // `autoplay muted` still wants to play once the page has given it a source (a
      // MediaSource included), until the page pauses it.
      var auto = el.hasAttribute('autoplay') && muted;
      var want = s ? !s.ended && (!s.paused || (auto && !s.userPaused)) : auto;
      var t = s && isFinite(s.t) ? s.t : 0;
      out.push(el.__nodeId + ',' + (want ? 1 : 0) + ',' + (muted ? 1 : 0) + ',' + t.toFixed(3) + ',' + (el.hasAttribute('loop') ? 1 : 0));
    }
    return out.join(';');
  });
  def(g, '__nirvanaMediaPlay', function (id) {
    var el = byMse.get(id);
    if (el) { try { el.play(); } catch (e) {} }
    return !!el;
  });

  // ---- Text tracks (HTML §4.8.11.11) ---------------------------------------------------
  // Subtitles, captions, chapters and metadata for script: TextTrack, cue lists, VTTCue,
  // <track> elements loading WebVTT, and active cues that follow currentTime with
  // `enter` / `exit` / `cuechange`.
  function fireCancel(target, type) { fire(target, type); }
  function TextTrackCue() { throw new TypeError('Illegal constructor'); }
  TextTrackCue.prototype = Object.create(ET.prototype, { constructor: { value: TextTrackCue, writable: true, configurable: true } });
  g.TextTrackCue = TextTrackCue;
  function VTTCue(startTime, endTime, text) {
    if (!(this instanceof VTTCue)) throw new TypeError("Failed to construct 'VTTCue': Please use the 'new' operator.");
    if (arguments.length < 3) throw new TypeError("Failed to construct 'VTTCue': 3 arguments required.");
    def(this, '_track', null);
    this.id = '';
    this.startTime = +startTime;
    this.endTime = +endTime;
    this.pauseOnExit = false;
    this.text = String(text);
    this.vertical = ''; this.snapToLines = true; this.line = 'auto'; this.lineAlign = 'start';
    this.position = 'auto'; this.positionAlign = 'auto'; this.size = 100; this.align = 'center';
    this.region = null;
  }
  VTTCue.prototype = Object.create(TextTrackCue.prototype, { constructor: { value: VTTCue, writable: true, configurable: true } });
  acc(VTTCue.prototype, 'track', function () { return this._track; });
  def(VTTCue.prototype, 'getCueAsHTML', function () {
    var f = g.document.createDocumentFragment();
    var lines = String(this.text).replace(/<[^>]*>/g, '').split('\n');
    for (var i = 0; i < lines.length; i++) {
      if (i) f.appendChild(g.document.createElement('br'));
      f.appendChild(g.document.createTextNode(lines[i].replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&')));
    }
    return f;
  });
  g.VTTCue = VTTCue;

  function TextTrackCueList(list) { def(this, '_l', list); }
  acc(TextTrackCueList.prototype, 'length', function () { return this._l.length; });
  def(TextTrackCueList.prototype, 'item', function (i) { return this._l[i] || null; });
  def(TextTrackCueList.prototype, 'getCueById', function (id) {
    id = String(id);
    if (!id) return null;
    for (var i = 0; i < this._l.length; i++) if (this._l[i].id === id) return this._l[i];
    return null;
  });
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(TextTrackCueList.prototype, Symbol.iterator, function () { return this._l[Symbol.iterator](); });
  }
  function cueList(arr) {
    var l = new TextTrackCueList(arr);
    return typeof Proxy === 'function' ? new Proxy(l, {
      get: function (t, k) { return typeof k === 'string' && /^\d+$/.test(k) ? t._l[+k] : t[k]; }
    }) : l;
  }
  g.TextTrackCueList = TextTrackCueList;

  var TRACK_KINDS = ['subtitles', 'captions', 'descriptions', 'chapters', 'metadata'];
  function TextTrack() { throw new TypeError('Illegal constructor'); }
  TextTrack.prototype = Object.create(ET.prototype, { constructor: { value: TextTrack, writable: true, configurable: true } });
  function newTrack(media, kind, label, language, id, trackEl) {
    var t = Object.create(TextTrack.prototype);
    def(t, '_media', media);
    def(t, '_el', trackEl || null);
    def(t, '_cues', []);
    def(t, '_active', []);
    def(t, '_mode', 'disabled');
    def(t, '_kind', TRACK_KINDS.indexOf(kind) >= 0 ? kind : 'metadata');
    def(t, '_label', String(label || ''));
    def(t, '_language', String(language || ''));
    def(t, '_id', String(id || ''));
    return t;
  }
  acc(TextTrack.prototype, 'kind', function () { return this._kind; });
  acc(TextTrack.prototype, 'label', function () { return this._label; });
  acc(TextTrack.prototype, 'language', function () { return this._language; });
  acc(TextTrack.prototype, 'id', function () { return this._id; });
  acc(TextTrack.prototype, 'inBandMetadataTrackDispatchType', function () { return ''; });
  acc(TextTrack.prototype, 'mode', function () { return this._mode; }, function (v) {
    v = String(v);
    if (['disabled', 'hidden', 'showing'].indexOf(v) < 0 || v === this._mode) return;
    this._mode = v;
    if (v === 'disabled') this._active = [];
    if (this._el && v !== 'disabled') loadTrackElement(this._el);
    var list = this._media && tracksOf(this._media);
    if (list) later(function () { fire(list, 'change'); });
    if (this._media) updateCues(this._media);
  });
  acc(TextTrack.prototype, 'cues', function () { return this._mode === 'disabled' ? null : cueList(this._cues.slice()); });
  acc(TextTrack.prototype, 'activeCues', function () { return this._mode === 'disabled' ? null : cueList(this._active.slice()); });
  def(TextTrack.prototype, 'addCue', function (cue) {
    if (!(cue instanceof TextTrackCue)) throw new TypeError("Failed to execute 'addCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
    if (cue._track) cue._track.removeCue(cue);
    cue._track = this;
    this._cues.push(cue);
    this._cues.sort(function (a, b) { return a.startTime - b.startTime || b.endTime - a.endTime; });
    if (this._media) updateCues(this._media);
  });
  def(TextTrack.prototype, 'removeCue', function (cue) {
    var i = this._cues.indexOf(cue);
    if (i < 0) throw domErr('NotFoundError', "Failed to execute 'removeCue' on 'TextTrack': The specified cue is not listed in the TextTrack's list of cues.");
    this._cues.splice(i, 1);
    cue._track = null;
    var j = this._active.indexOf(cue);
    if (j >= 0) this._active.splice(j, 1);
  });
  g.TextTrack = TextTrack;

  function TextTrackList() { throw new TypeError('Illegal constructor'); }
  TextTrackList.prototype = Object.create(ET.prototype, { constructor: { value: TextTrackList, writable: true, configurable: true } });
  acc(TextTrackList.prototype, 'length', function () { return this._l.length; });
  def(TextTrackList.prototype, 'getTrackById', function (id) {
    for (var i = 0; i < this._l.length; i++) if (this._l[i].id === String(id)) return this._l[i];
    return null;
  });
  if (typeof Symbol !== 'undefined' && Symbol.iterator) {
    def(TextTrackList.prototype, Symbol.iterator, function () { return this._l[Symbol.iterator](); });
  }
  g.TextTrackList = TextTrackList;
  function syncIndexes(list) {
    for (var i = 0; i < Math.max(list._l.length + 1, 8); i++) {
      if (i < list._l.length) Object.defineProperty(list, i, { value: list._l[i], configurable: true, enumerable: true });
      else delete list[i];
    }
  }
  // The media element's list: its <track> children (in order), then addTextTrack()'s.
  function tracksOf(media) {
    var list = media.__textTracks;
    if (!list) {
      list = Object.create(TextTrackList.prototype);
      def(list, '_l', []);
      def(media, '__textTracks', list);
    }
    var kids = media.children ? Array.prototype.slice.call(media.children) : [];
    var fromEls = [];
    kids.forEach(function (c) { if (c.localName === 'track') fromEls.push(trackOf(c, media)); });
    var added = list._l.filter(function (t) { return !t._el; });
    var next = fromEls.concat(added);
    var changed = next.length !== list._l.length || next.some(function (t, i) { return t !== list._l[i]; });
    if (changed) {
      var fresh = next.filter(function (t) { return list._l.indexOf(t) < 0; });
      list._l = next;
      syncIndexes(list);
      fresh.forEach(function (t) { later(function () { var e; try { e = new g.Event('addtrack'); } catch (x) { e = { type: 'addtrack' }; } e.track = t; list.dispatchEvent(e); }); });
    }
    return list;
  }
  function trackOf(el, media) {
    if (el.__track) return el.__track;
    var kind = (el.getAttribute('kind') || 'subtitles').toLowerCase();
    if (TRACK_KINDS.indexOf(kind) < 0) kind = 'metadata';
    var t = newTrack(media, kind, el.getAttribute('label'), el.getAttribute('srclang'), el.id, el);
    def(el, '__track', t);
    def(el, '__readyState', 0);
    // A `default` track starts showing (subtitles/captions) or hidden (others).
    if (el.hasAttribute('default')) t.mode = kind === 'subtitles' || kind === 'captions' ? 'showing' : 'hidden';
    return t;
  }
  acc(MP, 'textTracks', function () { return tracksOf(this); });
  def(MP, 'addTextTrack', function (kind, label, language) {
    kind = String(kind);
    if (TRACK_KINDS.indexOf(kind) < 0) throw new TypeError("Failed to execute 'addTextTrack' on 'HTMLMediaElement': The provided value '" + kind + "' is not a valid enum value of type TextTrackKind.");
    var list = tracksOf(this);
    var t = newTrack(this, kind, label, language, '', null);
    t._mode = 'hidden';
    list._l.push(t);
    syncIndexes(list);
    later(function () { var e; try { e = new g.Event('addtrack'); } catch (x) { e = { type: 'addtrack' }; } e.track = t; list.dispatchEvent(e); });
    return t;
  });

  // <track>: src, kind, srclang, label, default, readyState, track.
  var TrackP = g.HTMLTrackElement && g.HTMLTrackElement.prototype;
  if (TrackP) {
    TrackP.NONE = 0; TrackP.LOADING = 1; TrackP.LOADED = 2; TrackP.ERROR = 3;
    g.HTMLTrackElement.NONE = 0; g.HTMLTrackElement.LOADING = 1; g.HTMLTrackElement.LOADED = 2; g.HTMLTrackElement.ERROR = 3;
    acc(TrackP, 'track', function () {
      var media = this.parentNode && /^(video|audio)$/.test(this.parentNode.localName || '') ? this.parentNode : null;
      if (media) { tracksOf(media); }
      return this.__track || trackOf(this, media);
    });
    acc(TrackP, 'readyState', function () { return this.__readyState || 0; });
    acc(TrackP, 'kind', function () {
      var k = (this.getAttribute('kind') || 'subtitles').toLowerCase();
      return TRACK_KINDS.indexOf(k) >= 0 ? k : 'metadata';
    }, function (v) { this.setAttribute('kind', v); });
    acc(TrackP, 'srclang', function () { return this.getAttribute('srclang') || ''; }, function (v) { this.setAttribute('srclang', v); });
    acc(TrackP, 'label', function () { return this.getAttribute('label') || ''; }, function (v) { this.setAttribute('label', v); });
    acc(TrackP, 'default', function () { return this.hasAttribute('default'); }, function (v) { if (v) this.setAttribute('default', ''); else this.removeAttribute('default'); });
  }

  // WebVTT (W3C WebVTT §6): the cue blocks of a file, with ids, timings, settings, text.
  function vttTime(s) {
    var m = /^(?:(\d+):)?(\d{2}):(\d{2})\.(\d{3})$/.exec(s.trim());
    if (!m) return NaN;
    return (+(m[1] || 0)) * 3600 + (+m[2]) * 60 + (+m[3]) + (+m[4]) / 1000;
  }
  function parseVtt(text) {
    text = String(text).replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n');
    if (!/^WEBVTT(?:[ \t\n]|$)/.test(text)) return null;
    var blocks = text.split(/\n{2,}/).slice(1), cues = [];
    blocks.forEach(function (b) {
      var lines = b.replace(/^\n+|\n+$/g, '').split('\n');
      if (!lines[0] || /^(NOTE|STYLE|REGION)(?:\s|$)/.test(lines[0])) return;
      var id = '';
      if (lines[0].indexOf('-->') < 0) { id = lines.shift(); }
      if (!lines.length || lines[0].indexOf('-->') < 0) return;
      var parts = lines.shift().split('-->');
      var start = vttTime(parts[0]);
      var rest = parts[1].trim().split(/[ \t]+/);
      var end = vttTime(rest.shift() || '');
      if (isNaN(start) || isNaN(end)) return;
      var cue = new VTTCue(start, end, lines.join('\n'));
      cue.id = id;
      rest.forEach(function (kv) {
        var i = kv.indexOf(':'); if (i < 1) return;
        var k = kv.slice(0, i), v = kv.slice(i + 1);
        if (k === 'align' && /^(start|center|end|left|right)$/.test(v)) cue.align = v;
        else if (k === 'vertical' && /^(rl|lr)$/.test(v)) cue.vertical = v;
        else if (k === 'line') { var n = parseFloat(v); if (!isNaN(n)) { cue.line = n; cue.snapToLines = !/%/.test(v); } }
        else if (k === 'position') { var p2 = parseFloat(v); if (!isNaN(p2)) cue.position = p2; }
        else if (k === 'size') { var z = parseFloat(v); if (!isNaN(z)) cue.size = z; }
      });
      cues.push(cue);
    });
    return cues;
  }
  def(g, '__nirvanaParseVtt', parseVtt);
  function loadTrackElement(el) {
    if (el.__loadStarted) return;
    def(el, '__loadStarted', true);
    var src = el.getAttribute('src');
    var track = el.__track;
    function fail() { el.__readyState = 3; fire(el, 'error'); }
    if (!src || typeof g.fetch !== 'function') { later(fail); return; }
    el.__readyState = 1;
    var media = el.parentNode;
    var cors = media && media.getAttribute && media.getAttribute('crossorigin');
    var opts = cors === null || cors === undefined ? {} : { mode: 'cors', credentials: cors === 'use-credentials' ? 'include' : 'same-origin' };
    g.fetch(new g.URL(src, g.location.href).href, opts).then(function (r) {
      if (!r.ok) throw new Error('status ' + r.status);
      return r.text();
    }).then(function (body) {
      var cues = parseVtt(body);
      if (!cues) return fail();
      cues.forEach(function (c) { track.addCue(c); });
      el.__readyState = 2;
      fire(el, 'load');
    }, fail);
  }
  // Active cues follow the playback position: `enter` / `exit` on cues, `cuechange` on
  // the track and its <track> element (HTML "time marches on", simplified to the
  // position at each timeupdate).
  function updateCues(media) {
    var list = media.__textTracks;
    if (!list) return;
    var t = media.currentTime;
    list._l.forEach(function (track) {
      if (track._mode === 'disabled') return;
      var now = track._cues.filter(function (c) { return c.startTime <= t && t < c.endTime; });
      var gone = track._active.filter(function (c) { return now.indexOf(c) < 0; });
      var came = now.filter(function (c) { return track._active.indexOf(c) < 0; });
      if (!gone.length && !came.length) return;
      track._active = now;
      gone.forEach(function (c) {
        fireCancel(c, 'exit');
        if (c.pauseOnExit && !media.paused) media.pause();
      });
      came.forEach(function (c) { fireCancel(c, 'enter'); });
      fire(track, 'cuechange');
      if (track._el) fire(track._el, 'cuechange');
    });
  }
  ['timeupdate', 'seeked', 'emptied'].forEach(function (type) {
    if (g.document && g.document.addEventListener) {
      g.document.addEventListener(type, function (e) {
        var el = e.target;
        if (el && el.__textTracks) updateCues(el);
      }, true);
    }
  });
})(globalThis);
