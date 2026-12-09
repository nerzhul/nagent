'use strict';

var MAX_BUFFER_CHARS = 500;

function voiceHttpUrl(path) {
  const vc = window.__voiceConfig;
  if (vc && vc.httpUrl) return vc.httpUrl.replace(/\/+$/, "") + path;
  return path;
}

function voiceAuthHeaders() {
  const vc = window.__voiceConfig;
  if (vc && vc.token) return { Authorization: "Bearer " + vc.token };
  return {};
}

function findBoundary(buffer) {
  var sent = /[.!?]+[\s\u00a0]+/.exec(buffer);
  if (sent) {
    return { idx: sent.index + sent[0].length, kind: 'sentence' };
  }
  var para = /\n\n+/.exec(buffer);
  if (para) {
    return { idx: para.index + para[0].length, kind: 'paragraph' };
  }

  var newline = /\n(?=[A-ZÀ-ÖØ-Ý\d«»"'(\[])/u.exec(buffer);
  if (newline) {
    return { idx: newline.index + 1, kind: 'newline-caps' };
  }
  return null;
}

  function decodeWav(audioCtx, arrayBuffer) {
    var view = new DataView(arrayBuffer);

    if (view.getUint32(0, true) !== 0x46464952  ) {
      throw new Error('decodeWav: missing RIFF magic');
    }
    if (view.getUint32(8, true) !== 0x45564157  ) {
      throw new Error('decodeWav: missing WAVE magic');
    }

    var offset = 12;
    var fmt = null;
    var dataOffset = -1;
    var dataLen = 0;
    while (offset + 8 <= view.byteLength) {
      var chunkId = view.getUint32(offset, true);
      var chunkSize = view.getUint32(offset + 4, true);
      var chunkBody = offset + 8;
      if (chunkId === 0x20746d66  ) {
        fmt = {
          format: view.getUint16(chunkBody, true),
          channels: view.getUint16(chunkBody + 2, true),
          sampleRate: view.getUint32(chunkBody + 4, true),
          bitsPerSample: view.getUint16(chunkBody + 14, true),
        };
      } else if (chunkId === 0x61746164  ) {
        dataOffset = chunkBody;
        dataLen = chunkSize;
        break;
      }

      offset = chunkBody + chunkSize + (chunkSize & 1);
    }
    if (!fmt) throw new Error('decodeWav: missing fmt chunk');
    if (dataOffset < 0) throw new Error('decodeWav: missing data chunk');
    if (fmt.format !== 1) {
      throw new Error('decodeWav: only PCM (format=1) supported, got ' + fmt.format);
    }
    if (fmt.channels !== 1) {
      throw new Error('decodeWav: only mono supported, got ' + fmt.channels);
    }
    if (fmt.bitsPerSample !== 16) {
      throw new Error('decodeWav: only 16-bit supported, got ' + fmt.bitsPerSample);
    }
    var n = dataLen / 2;
    var buf = audioCtx.createBuffer(1, n, fmt.sampleRate);
    var channel = buf.getChannelData(0);
    for (var i = 0; i < n; i++) {
      var sample = view.getInt16(dataOffset + i * 2, true);
      channel[i] = sample / 32768;
    }
    return Promise.resolve(buf);
  }

function splitSentence(buffer) {
  if (!buffer) return { rest: '', phrase: null };
  var boundary = findBoundary(buffer);
  if (boundary) {
    return {
      phrase: buffer.slice(0, boundary.idx),
      rest: buffer.slice(boundary.idx),
      kind: boundary.kind,
    };
  }
  if (buffer.length >= MAX_BUFFER_CHARS) {
    return { phrase: buffer, rest: '' };
  }
  return { rest: buffer, phrase: null };
}

function phraseForTts(phrase) {
  return phrase.replace(/\s+/g, ' ').trim();
}

  function TtsPlayer(settings) {
    this._settings = settings; 
    this._buffer = '';
    this._inflight = null; 

    this._audioCtx = null;
    this._scheduledEnd = 0; 
    this._activeSource = null;
    this._playPromise = null;
    this._stopped = false;

    this._nextIdx = 0;
    this._nextToPlay = 0;
    this._pending = new Map(); 
    this._inflights = new Map(); 

    this._streamVersion = 0;
  }

  TtsPlayer.prototype._ensureContext = function () {
    if (this._audioCtx) return this._audioCtx;

    if (typeof AudioContext === 'undefined') {
      throw new Error('Web Audio API is not available in this browser');
    }
    this._audioCtx = new AudioContext();
    return this._audioCtx;
  };

  TtsPlayer.prototype._voiceFor = function () {
    return this._settings.voiceResolver
      ? this._settings.voiceResolver()
      : this._settings.voice;
  };

  TtsPlayer.prototype.feed = function (delta) {
    if (!delta) return;
    this._buffer += delta;
    var split;
    while ((split = splitSentence(this._buffer)).phrase) {
      this._buffer = split.rest;
      this._enqueue(split.phrase);
    }
  };

  TtsPlayer.prototype.flush = function () {
    var tail = this._buffer;
    this._buffer = '';
    if (tail.trim()) this._enqueue(tail);
  };

  TtsPlayer.prototype._enqueue = function (phrase) {
    if (this._stopped) return;

    phrase = phraseForTts(phrase);
    if (!phrase) return;
    var self = this;
    var idx = this._nextIdx++;

    var version = this._streamVersion;
    var ctrl = new AbortController();
    this._inflights.set(idx, ctrl);
    var body = {
      input: phrase,
      voice: this._voiceFor(),
      speed: this._settings.speed,
    };
    fetch(voiceHttpUrl(this._settings.endpoint || '/v1/audio/speech'), {
      method: 'POST',

      headers: { 'Content-Type': 'application/json', ...voiceAuthHeaders(), ...window.nagentAuth?.csrfHeaders() },
      body: JSON.stringify(body),
      signal: ctrl.signal,
    })
      .then(function (resp) {
        if (!resp.ok) {
          console.warn('TTS HTTP', resp.status, resp.statusText);
          return null;
        }
        return resp.arrayBuffer();
      })
      .then(function (buf) {
        if (!buf) return null;
        return decodeWav(self._ensureContext(), buf);
      })
      .then(function (audioBuf) {
        if (!audioBuf) return;

        if (self._streamVersion !== version) return;
        self._playReady(idx, audioBuf);
      })
      .catch(function (err) {
        if (err && err.name === 'AbortError') return;
        console.warn('TTS fetch failed:', err);
      })
      .finally(function () {
        self._inflights.delete(idx);
      });
  };

  TtsPlayer.prototype._playReady = function (idx, audioBuf) {
    if (this._stopped) return;
    if (idx === this._nextToPlay) {
      this._schedule(audioBuf);
      this._nextToPlay++;

      while (this._pending.has(this._nextToPlay)) {
        var next = this._pending.get(this._nextToPlay);
        this._pending.delete(this._nextToPlay);
        this._schedule(next);
        this._nextToPlay++;
      }
    } else if (idx > this._nextToPlay) {
      this._pending.set(idx, audioBuf);
    }
  };

  TtsPlayer.prototype._schedule = function (audioBuf) {
    var ctx = this._audioCtx;
    if (!ctx) return;
    var src = ctx.createBufferSource();
    src.buffer = audioBuf;
    src.connect(ctx.destination);

    var playAt = Math.max(ctx.currentTime, this._scheduledEnd);
    src.start(playAt);
    this._scheduledEnd = playAt + audioBuf.duration;

    this._activeSource = src;
    src.onended = function () {
      if (self._activeSource === src) self._activeSource = null;
    };
    var self = this;
  };

  TtsPlayer.prototype.stopAll = function () {
    this._stopped = true;

    this._streamVersion++;
    this._buffer = '';

    this._inflights.forEach(function (ctrl) {
      try { ctrl.abort(); } catch (_) {}
    });
    this._inflights.clear();
    this._pending.clear();
    if (this._activeSource) {
      try {
        this._activeSource.stop();
      } catch (_) {}
      this._activeSource = null;
    }
    this._scheduledEnd = 0;

    this._nextIdx = 0;
    this._nextToPlay = 0;

    this._stopped = false;
  };

  TtsPlayer.prototype.decodeExternal = function (arrayBuffer) {
    return decodeWav(this._ensureContext(), arrayBuffer);
  };

  TtsPlayer.prototype.schedule = function (audioBuf) {
    this._schedule(audioBuf);
  };

  TtsPlayer.prototype.activeSource = function () {
    return this._activeSource;
  };

  TtsPlayer.prototype.speak = function (text, opts) {
    var self = this;
    opts = opts || {};

    text = phraseForTts(text);
    if (!text) return Promise.reject(new Error("speak: empty text"));
    this.stopAll();
    return new Promise(function (resolve, reject) {
      Promise.resolve().then(function () {
        var ctrl = new AbortController();
        self._inflight = ctrl;
        var body = {
          input: text,
          voice: opts.voice || self._settings.voice,
          speed: opts.speed != null ? opts.speed : self._settings.speed,
        };
        fetch(voiceHttpUrl(self._settings.endpoint || "/v1/audio/speech"), {
          method: "POST",

          headers: { "Content-Type": "application/json", ...voiceAuthHeaders(), ...window.nagentAuth?.csrfHeaders() },
          body: JSON.stringify(body),
          signal: ctrl.signal,
        })
          .then(function (resp) {
            if (!resp.ok) {
              return Promise.reject(
                new Error("HTTP " + resp.status + " " + resp.statusText)
              );
            }
            return resp.arrayBuffer();
          })
          .then(function (buf) {
            return decodeWav(self._ensureContext(), buf);
          })
          .then(function (audioBuf) {
            if (self._stopped) {
              return null;
            }
            return new Promise(function (res) {
              self._schedule(audioBuf);

              var onEnd = function () {
                if (typeof opts.onEnd === "function") opts.onEnd();
                res(null);
              };

              var src = self.activeSource();
              if (src) src.onended = onEnd;
              else onEnd(); 
            });
          })
          .then(function () {
            resolve();
          })
          .catch(function (err) {
            if (err && err.name === "AbortError") {
              resolve();
              return;
            }
            reject(err);
          })
          .finally(function () {
            if (self._inflight === ctrl) self._inflight = null;
          });
      });
    });
  };

  function create(settings) {
    return new TtsPlayer(settings || {});
  }

  export const NagentTts = {
    create,
    voiceHttpUrl,
    voiceAuthHeaders,
    _splitSentence: splitSentence,
    _decodeWav: decodeWav,
    _phraseForTts: phraseForTts,
  };
