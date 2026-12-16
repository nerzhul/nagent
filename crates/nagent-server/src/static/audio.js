const INACTIVITY_TIMEOUT_MS = 5_000;
const INACTIVITY_SPEECH_THRESHOLD = 0.4;
const INACTIVITY_TICK_MS = 1_000;

let sharedVad = null;
let sharedVadPromise = null;
let vadBundlePromise = null;
let activeRecorder = null;
const allRecorders = new Set();

function loadVendorScript(src) {
  return new Promise((resolve, reject) => {
    const el = document.createElement("script");
    el.src = src;
    el.onload = () => resolve();
    el.onerror = () => reject(new Error("vendor script load failed: " + src));
    document.head.appendChild(el);
  });
}

function loadVadBundle() {
  if (!vadBundlePromise) {
    vadBundlePromise = loadVendorScript("/static/vendor/ort/ort.min.js")
      .then(() => loadVendorScript("/static/vendor/vad/bundle.min.js"))
      .then(() => globalThis.vad);
  }
  return vadBundlePromise;
}

function ensureVad() {
  if (sharedVad) return Promise.resolve(sharedVad);
  if (sharedVadPromise) return sharedVadPromise;
  const VAD_DIST = "/static/vendor/vad/";
  sharedVadPromise = loadVadBundle()
    .then(({ MicVAD }) =>
      MicVAD.new({
        model: "v6",
        baseAssetPath: VAD_DIST,
        onnxWASMBasePath: VAD_DIST,
        onFrameProcessed: (probs, frame) => {
          const rec = activeRecorder;
          if (!rec) return;
          const prob =
            typeof probs === "number"
              ? probs
              : (probs && (probs.isSpeech || probs.speechProb || 0)) || 0;
          rec.scope.setProb(prob);
          rec.scope.push(frame);
          rec.scope.scheduleDraw();
          if (rec.recording && prob >= INACTIVITY_SPEECH_THRESHOLD) {
            rec.lastSpeechAt = performance.now();
          }
        },
        onSpeechStart: () => { },
        onSpeechEnd: (audioFloat32) => {
          const rec = activeRecorder;
          if (!rec) return;
          rec.pendingAudioTs.push(performance.now());
          rec._sendFrame(encodeAudioFrame(audioFloat32));
        },
        positiveSpeechThreshold: 0.6,
        negativeSpeechThreshold: 0.4,
        minSpeechFrames: 6,
        preSpeechPadFrames: 1,
        postSpeechPadFrames: 3,
        ortConfig: (ort) => {
          ort.env.logLevel = "error";
          ort.env.wasm.proxy = false;
          ort.env.wasm.numThreads = 1;
        },
      }),
    )
    .then((v) => {
      sharedVad = v;
      sharedVadPromise = null;
      return v;
    });
  return sharedVadPromise;
}

const Tag = Object.freeze({
  Audio: 0x01,
  StartSession: 0x10,
  StopSession: 0x11,
  Config: 0x12,
  PartialTranscript: 0x20,
  FinalTranscript: 0x21,
  Error: 0x30,
  BackendInfo: 0x31,
});

function writeVarint(out, n) {
  while (n >= 0x80) {
    out.push((n & 0x7f) | 0x80);
    n = Math.floor(n / 2 ** 7);
  }
  out.push(n & 0x7f);
}

function readVarint(view, state) {
  let result = 0n;
  let shift = 0n;
  let bytes = 0;
  while (true) {
    if (state.offset >= view.byteLength) throw new Error("truncated varint");
    const b = view.getUint8(state.offset++);
    result |= BigInt(b & 0x7f) << shift;
    bytes++;
    if ((b & 0x80) === 0) break;
    shift += 7n;
    if (bytes >= 10) throw new Error("varint too long");
  }
  return Number(result);
}

function writeString(out, s) {
  const bytes = new TextEncoder().encode(s);
  writeVarint(out, bytes.length);
  for (const b of bytes) out.push(b);
}

function readString(view, state) {
  const len = readVarint(view, state);
  const start = state.offset;
  const end = start + len;
  if (end > view.byteLength) throw new Error("truncated string");
  state.offset = end;
  return new TextDecoder("utf-8").decode(new Uint8Array(view.buffer, start, len));
}

function writeBool(out, v) { out.push(v ? 1 : 0); }
function readBool(view, state) { return view.getUint8(state.offset++) !== 0; }

function writeOptionString(out, opt) {
  if (opt == null) { out.push(0); return; }
  out.push(1);
  writeString(out, opt);
}

function readOptionString(view, state) {
  return readBool(view, state) ? readString(view, state) : null;
}

function writeVecF32(out, arr) {
  writeVarint(out, arr.length);
  const view = new DataView(new ArrayBuffer(arr.length * 4));
  for (let i = 0; i < arr.length; i++) view.setFloat32(i * 4, arr[i], true);
  for (let i = 0; i < arr.length * 4; i++) out.push(view.getUint8(i));
}

function writeSegment(out, seg) {
  writeString(out, seg.text);
  writeVarint(out, seg.t0_ms);
  writeVarint(out, seg.t1_ms);
  const fbuf = new ArrayBuffer(4);
  new DataView(fbuf).setFloat32(0, seg.no_speech_prob, true);
  for (let i = 0; i < 4; i++) out.push(new Uint8Array(fbuf)[i]);
}

function readSegment(view, state) {
  const text = readString(view, state);
  const t0 = readVarint(view, state);
  const t1 = readVarint(view, state);
  if (state.offset + 4 > view.byteLength) throw new Error("truncated segment f32");
  const no_speech_prob = view.getFloat32(state.offset, true);
  state.offset += 4;
  return { text, t0_ms: t0, t1_ms: t1, no_speech_prob };
}

function encodeStart(lang, sampleRate) {
  const buf = [Tag.StartSession];
  writeOptionString(buf, lang);
  writeVarint(buf, sampleRate);
  return new Uint8Array(buf);
}

function encodeStop() {
  return new Uint8Array([Tag.StopSession]);
}

function encodeConfig(language, translate) {
  const buf = [Tag.Config];
  writeOptionString(buf, language);
  writeBool(buf, translate);
  return new Uint8Array(buf);
}

function encodeAudioFrame(samples) {
  const buf = [Tag.Audio];
  writeVecF32(buf, samples);
  return new Uint8Array(buf);
}

function decodePayload(tag, view, state) {
  switch (tag) {
    case Tag.FinalTranscript: {
      const text = readString(view, state);
      const segCount = readVarint(view, state);
      const segments = [];
      for (let i = 0; i < segCount; i++) segments.push(readSegment(view, state));
      const lang = readString(view, state);
      return { kind: "final", text, segments, lang };
    }
    case Tag.PartialTranscript: {
      const text = readString(view, state);
      readVarint(view, state);
      readVarint(view, state);
      const lang = readString(view, state);
      return { kind: "partial", text, lang };
    }
    case Tag.Error: {
      const code = readVarint(view, state);
      const message = readString(view, state);
      return { kind: "error", code, message };
    }
    case Tag.BackendInfo: {
      const model_id = readString(view, state);
      const gpu_backend = readString(view, state);
      return { kind: "backend", model_id, gpu_backend };
    }
    default:
      return { kind: "unknown", tag };
  }
}

const SCOPE_SAMPLES = 2048;

function createScope(canvasEl, levelEl) {
  const ring = new Float32Array(SCOPE_SAMPLES);
  let write = 0;
  let filled = 0;
  let lastProb = 0;
  let rafId = 0;
  let gain = 1;
  let peakEnv = 0;
  const PEAK_ATTACK = 0.4;
  const PEAK_DECAY = 0.05;
  const MAX_GAIN = 24;
  const TARGET_FILL = 0.76;
    let cssW = 0;
  let cssH = 0;
  let ctx = null;

  function push(frame) {
    if (!frame || frame.length === 0) return;
    for (let i = 0; i < frame.length; i++) {
      ring[write] = frame[i];
      write = (write + 1) % SCOPE_SAMPLES;
    }
    filled = Math.min(SCOPE_SAMPLES, filled + frame.length);
  }

  function reset() {
    ring.fill(0);
    write = 0;
    filled = 0;
    lastProb = 0;
    gain = 1;
    peakEnv = 0;
    if (levelEl) levelEl.dataset.speaking = "false";
    draw();
  }

  function resizeIfNeeded() {
    if (!canvasEl) return;
    const cssWNow = canvasEl.clientWidth;
    const cssHNow = canvasEl.clientHeight;
    if (cssWNow === 0 || cssHNow === 0) return;
    if (cssWNow === cssW && cssHNow === cssH && canvasEl.height !== 0) return;
    cssW = cssWNow;
    cssH = cssHNow;
    const dpr = globalThis.devicePixelRatio || 1;
    canvasEl.width = Math.max(1, Math.floor(cssW * dpr));
    canvasEl.height = Math.max(1, Math.floor(cssH * dpr));
    if (ctx) ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  function draw() {
    rafId = 0;
    if (!canvasEl) return;
    resizeIfNeeded();
    const cssH = canvasEl.clientHeight;
    const cssWNow = canvasEl.clientWidth;
    if (!ctx) ctx = canvasEl.getContext("2d");
    ctx.clearRect(0, 0, cssWNow, cssH);

    const mid = cssH / 2;
    const accent = getCss("--accent");
    const ok = getCss("--ok");
    const border = getCss("--border");
    const speaking = lastProb >= 0.5;
    const stroke = speaking ? ok : accent;

    ctx.strokeStyle = border;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, mid);
    ctx.lineTo(cssWNow, mid);
    ctx.stroke();

    const n = Math.min(filled, SCOPE_SAMPLES);
    if (n > 0) {
      let peak = 0;
      for (let i = 0; i < n; i++) {
        const idx = (write - n + i + SCOPE_SAMPLES) % SCOPE_SAMPLES;
        const a = ring[idx] < 0 ? -ring[idx] : ring[idx];
        if (a > peak) peak = a;
      }
      if (peak > peakEnv) {
        peakEnv = peakEnv + (peak - peakEnv) * PEAK_ATTACK;
      } else {
        peakEnv = peakEnv + (peak - peakEnv) * PEAK_DECAY;
      }
      if (peakEnv > 0.005) {
        const target = Math.min(MAX_GAIN, (mid * TARGET_FILL) / peakEnv);
        gain = gain + (target - gain) * 0.2;
      }

      ctx.strokeStyle = stroke;
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      const step = cssWNow / Math.max(1, n - 1);
      for (let i = 0; i < n; i++) {
        const idx = (write - n + i + SCOPE_SAMPLES) % SCOPE_SAMPLES;
        const y = mid - ring[idx] * (mid - 2) * gain;
        const x = i * step;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();
    }

    if (levelEl) {
      const pct = Math.max(0, Math.min(1, lastProb));
      const bar = levelEl.querySelector(".bar");
      if (bar) bar.style.width = `${(pct * 100).toFixed(1)}%`;
      levelEl.dataset.speaking = speaking ? "true" : "false";
    }
  }

  function scheduleDraw() {
    if (rafId !== 0) return;
    rafId = requestAnimationFrame(draw);
  }

  function setProb(p) { lastProb = p; }

  function ensureReady() {
    cssW = 0;
    cssH = 0;
    draw();
  }

  if (ctx === null && canvasEl) ctx = canvasEl.getContext("2d");
  reset();

  return { push, reset, scheduleDraw, setProb, ensureReady };
}

function getCss(name) {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim() || "#58a6ff";
}

export class AudioCapture {
  constructor(cfg) {
    this.cfg = cfg;
    this.ws = null;
    this.recording = false;
    this.vadReady = false;
    this.scope = createScope(cfg.canvasEl, cfg.levelEl);
    this.pendingAudioTs = [];
    this.hiddenObserver = null;

    this._aborted = false;

    this._clickGeneration = 0;

    this.inactivityCheckEl = cfg.inactivityCheckEl || null;
    this.inactivityPaused = false;
    this.lastSpeechAt = 0;
    this.inactivityTimerId = 0;

    this._setGraphVisible(false);

    cfg.buttonEl.addEventListener("click", () => this._onButtonClick());
    if (cfg.langSelectEl) {
      cfg.langSelectEl.addEventListener("change", () => this._sendConfig());
    }
    if (cfg.translateCheckEl) {
      cfg.translateCheckEl.addEventListener("change", () => this._sendConfig());
    }
    if (cfg.containerEl) {
      this.hiddenObserver = new MutationObserver(() => {
        if (cfg.containerEl.hidden) this._stop();
      });
      this.hiddenObserver.observe(cfg.containerEl, {
        attributes: true,
        attributeFilter: ["hidden"],
      });
    }

    this.scope.reset();

    if (cfg.canvasEl) {
      globalThis.addEventListener("resize", () => this.scope.scheduleDraw());
    }

    allRecorders.add(this);
  }

  _setGraphVisible(visible) {
    const el = this.cfg.graphEl;
    if (!el) return;
    el.classList.toggle("is-hidden", !visible);
    if (visible) {
      this.scope.ensureReady?.();
    }
  }

  _isInactivityEnabled() {
    return !this.inactivityCheckEl || !!this.inactivityCheckEl.checked;
  }

  _scheduleInactivityCheck() {
    if (this.inactivityTimerId !== 0) return;
    this.inactivityTimerId = setTimeout(
      () => this._onInactivityTick(),
      INACTIVITY_TICK_MS,
    );
  }

  _cancelInactivityCheck() {
    if (this.inactivityTimerId !== 0) {
      clearTimeout(this.inactivityTimerId);
      this.inactivityTimerId = 0;
    }
  }

  _onInactivityTick() {
    this.inactivityTimerId = 0;
    if (!this.recording) return;
    const silentForMs = performance.now() - this.lastSpeechAt;

    if (this._isInactivityEnabled()
      && !this.inactivityPaused
      && this.pendingAudioTs.length === 0
      && silentForMs >= INACTIVITY_TIMEOUT_MS) {
      this._stop();

      this.setStatus("auto-stopped (no speech)", "idle");
      return;
    }
    this._scheduleInactivityCheck();
  }

  setInactivityPaused(paused) {
    this.inactivityPaused = !!paused;
  }

  setButtonLabel(label, dataState) {
    const hook = globalThis.__nagentRecordButtons;
    if (hook) {
      hook.set(this.cfg.buttonEl, label, dataState);
      return;
    }
    this.cfg.buttonEl.dataset.state = dataState;

    if (this.cfg.buttonEl.childElementCount === 0) {
      this.cfg.buttonEl.textContent = label;
    }
  }

  setStatus(text, cls) {
    if (this.cfg.statusEl) {
      this.cfg.statusEl.textContent = text;
      this.cfg.statusEl.className = "status " + cls;
    }
    this.cfg.onStatusChange?.(text, cls);
  }

  async _onButtonClick() {
    if (this.recording) {
      this._stop();
      return;
    }

    const myGen = ++this._clickGeneration;

    for (const other of allRecorders) {
      if (other !== this) other._stop();
    }

    this._aborted = false;
    this.cfg.buttonEl.disabled = true;
    this.setButtonLabel("Loading…", "loading");
    this._setGraphVisible(true);
    try {
      this.setStatus("Loading speech model…", "loading");
      await this._ensureVad();

      if (myGen !== this._clickGeneration) return;
      if (this._aborted) return;
      await this._connect();
      if (myGen !== this._clickGeneration) return;
      if (this._aborted) return;

      if (activeRecorder && activeRecorder !== this) return;

      activeRecorder = this;
      sharedVad.start();
      this.recording = true;

      this.lastSpeechAt = performance.now();
      this._scheduleInactivityCheck();
      this.setButtonLabel("Stop", "recording");
      this.setStatus("recording", "recording");
    } catch (e) {
      if (this._aborted) return;
      if (myGen !== this._clickGeneration) return;
      this.setStatus(`error: ${e?.message || e}`, "error");
      console.error(e);
      this.setButtonLabel("Record", "idle");
      this._setGraphVisible(false);
    } finally {
      this.cfg.buttonEl.disabled = false;
    }
  }

  _stop() {
    this._aborted = true;

    this._clickGeneration++;

    if (activeRecorder === this) activeRecorder = null;
    this._cancelInactivityCheck();
    try { sharedVad?.pause(); } catch { }
    try {
      if (this.ws && this.ws.readyState === WebSocket.OPEN) {
        this.ws.send(encodeStop());
      }
    } catch { }
    try { this.ws?.close(); } catch { }
    this.recording = false;
    this.pendingAudioTs.length = 0;
    this.setButtonLabel("Record", "idle");
    this.setStatus("idle", "idle");
    this.scope.reset();
    this._setGraphVisible(false);
  }

  stop() {
    this._stop();
  }

  async toggle() {
    if (this.recording) {
      this._stop();
      return;
    }
    await this._onButtonClick();
  }

  isRecording() {
    return this.recording;
  }

  async _ensureVad() {
    if (this.vadReady) return;
    await ensureVad();
    this.vadReady = true;
  }

  _wsUrl() {
    const vc = window.__voiceConfig;
    if (vc && vc.wsUrl && vc.token) {
      return `${vc.wsUrl}?token=${encodeURIComponent(vc.token)}`;
    }
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    return `${proto}//${location.host}/ws`;
  }

  async _connect() {
    return new Promise((resolve, reject) => {
      this.setStatus("connecting", "connecting");
      const ws = new WebSocket(this._wsUrl());
      ws.binaryType = "arraybuffer";
      ws.addEventListener("open", () => {
        ws.send(encodeStart(this._currentLang(), 16000));
      });
      ws.addEventListener("message", (ev) => this._onWsMessage(ev.data, resolve));
      ws.addEventListener("close", () => this._onWsClose());
      ws.addEventListener("error", () => reject(new Error("ws error")));
      this.ws = ws;
    });
  }

  _sendFrame(bytes) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(bytes);
    }
  }

  _sendConfig() {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(encodeConfig(this._currentLang(), this._currentTranslate()));
    }
  }

  _currentLang() {
    if (!this.cfg.langSelectEl) return null;
    return this.cfg.langSelectEl.value || null;
  }

  _currentTranslate() {
    return !!this.cfg.translateCheckEl?.checked;
  }

  _onWsMessage(data, onBackendInfo) {
    if (!(data instanceof ArrayBuffer)) return;
    const view = new DataView(data);
    const tag = view.getUint8(0);
    const payloadView = new DataView(
      data, 1, data.byteLength - 1,
    );
    const s = { offset: 0 };
    let p;
    try {
      p = decodePayload(tag, payloadView, s);
    } catch (e) {
      this.cfg.onError?.(0, `client decode error: ${e.message}`);
      return;
    }
    if (p.kind === "backend") {
      if (this.cfg.backendInfoEl) {
        this.cfg.backendInfoEl.textContent = `model=${p.model_id} backend=${p.gpu_backend}`;
      }
      this.cfg.onBackendInfo?.(p.model_id, p.gpu_backend);
      onBackendInfo?.();
    } else if (p.kind === "final") {
      const sentAt = this.pendingAudioTs.shift();
      const latencyMs = typeof sentAt === "number" ? performance.now() - sentAt : undefined;
      this.cfg.onFinalTranscript?.(p.text, p.lang, latencyMs, p.segments);
    } else if (p.kind === "partial") {
      this.cfg.onPartialTranscript?.(p.text, p.lang);
    } else if (p.kind === "error") {
      this.cfg.onError?.(p.code, p.message);
    }
  }

  _onWsClose() {
    this.ws = null;
    this.pendingAudioTs.length = 0;
    if (!this.recording) {
      this.setStatus("idle", "idle");
      this._setGraphVisible(false);
      return;
    }

    this.recording = false;
    try { sharedVad?.pause(); } catch { }
    this.setButtonLabel("Record", "idle");
    this.setStatus("disconnected", "error");
    this.scope.reset();
    this._setGraphVisible(false);
  }
}
