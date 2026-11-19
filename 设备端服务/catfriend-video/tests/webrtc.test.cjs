"use strict";

// node --test tests/webrtc.test.cjs — virtual browser/time, no packages or network.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const script = path.join(__dirname, "../static/webrtc.js");
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};
async function flush() { for (let i = 0; i < 40; i++) await Promise.resolve(); }
const status = (extra = {}) => ({
  mode: "webrtc", source: "rpicam", state: "streaming", healthy: true,
  width: 1280, height: 720, configured_fps: 30, measured_fps: 0,
  viewers: 1, last_error: null, bitrate_bps: 2000000, ...extra,
});

function harness({ hidden = false, gather = "complete", play, ignoreAbort = false,
  frameCallback = true, patchCode = 204, codecs } = {}) {
  let now = 0, nextId = 0;
  let statusValue = status();
  const timers = new Map(), peers = [], requests = [], elements = new Map();
  function target() {
    const listeners = new Map();
    return {
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type).add(fn);
      },
      removeEventListener(type, fn) { listeners.get(type)?.delete(fn); },
      dispatch(type, event = {}) {
        for (const fn of [...(listeners.get(type) || [])]) fn({ type, ...event });
      },
    };
  }
  const ids = ["stream", "updated-at", "test-label", "metric-source", "metric-state",
    "metric-resolution", "metric-fps", "metric-bitrate", "metric-viewers",
    "metric-target", "error-notice", "last-error", "connection-pill",
    "connection-label", "status-title", "status-detail", "view-title",
    "view-detail", "view-overlay", "loader", "viewport", "stream-label",
    "retry-button", "snapshot-button"];
  for (const id of ids) {
    const el = { ...target(), textContent: "", hidden: false, disabled: false,
      dataset: {}, setAttribute() {}, removeAttribute() {} };
    Object.defineProperty(el, "innerHTML", { set() { assert.fail("unsafe innerHTML"); } });
    elements.set(id, el);
  }
  const video = elements.get("stream");
  let frameFn = null;
  Object.assign(video, {
    srcObject: null, videoWidth: 1280, videoHeight: 720,
    play: () => play ? play.promise : Promise.resolve(),
    pause() {},
  });
  if (frameCallback) {
    video.requestVideoFrameCallback = (fn) => { frameFn = fn; return ++nextId; };
    video.cancelVideoFrameCallback = () => { frameFn = null; };
  }
  const downloads = [], drawings = [];
  const document = { ...target(), hidden,
    getElementById: (id) => {
      assert.ok(elements.has(id), `missing DOM mock ${id}`);
      return elements.get(id);
    },
    createElement: (tag) => tag === "canvas" ? {
      getContext: () => ({ drawImage: (...args) => drawings.push(args) }),
      toBlob: (fn) => fn(new Blob([], { type: "image/png" })),
    } : { click() { downloads.push(this.download); } },
  };
  const window = target(), navigator = { onLine: true };
  class Peer {
    constructor() {
      Object.assign(this, target());
      this.iceGatheringState = gather;
      this.connectionState = "new";
      this.iceConnectionState = "new";
      this.closed = false;
      this.frames = 0; this.bytes = 0; this.statsCalls = 0;
      peers.push(this);
    }
    addTransceiver(kind, options) {
      this.transceiver = { kind, options, setCodecPreferences: (c) => { this.codecs = c; } };
      return this.transceiver;
    }
    async createOffer() { return { type: "offer", sdp: "offer-before-gathering" }; }
    async setLocalDescription(value) { this.localDescription = { ...value, sdp: "complete-offer" }; }
    async setRemoteDescription(value) { this.answer = value; }
    close() { this.closed = true; }
    getStats() {
      this.statsCalls++;
      return this.statsPending ? this.statsPending.promise : Promise.resolve(new Map([
        ["inbound", { type: "inbound-rtp", kind: "video", framesDecoded: this.frames,
          bytesReceived: this.bytes, timestamp: now }],
      ]));
    }
    track() { this.ontrack?.({ track: { kind: "video" }, streams: [{}] }); }
    fail(state = "failed") { this.connectionState = state; this.onconnectionstatechange?.(); }
  }
  function schedule(fn, delay, interval = false) {
    const id = ++nextId;
    timers.set(id, { fn, at: now + delay, delay, interval });
    return id;
  }
  function fetch(url, options = {}) {
    const d = deferred();
    const req = { url, options, at: now,
      respond({ code = 201, location = "/api/whep/session-1", body = "answer",
        type = "application/sdp", json } = {}) {
        d.resolve({ status: code, ok: code >= 200 && code < 300,
          headers: { get: (key) => ({ location, "content-type": type })[key.toLowerCase()] },
          text: () => typeof body === "string" ? Promise.resolve(body) : body.promise,
          json: () => Promise.resolve(json === undefined ? status() : json) });
      },
    };
    requests.push(req);
    options.signal?.addEventListener("abort", () => {
      if (!ignoreAbort) d.reject(new Error("aborted"));
    });
    if (url === "/api/status") req.respond({ code: 200, json: statusValue });
    if (options.method === "DELETE") req.respond({ code: 204 });
    if (options.method === "PATCH" && patchCode !== null) req.respond({ code: patchCode });
    return d.promise;
  }
  vm.runInNewContext(fs.existsSync(script) ? fs.readFileSync(script, "utf8") : "", {
    document, window, navigator, fetch, AbortController, URL, Date,
    MediaStream: class { constructor(tracks) { this.tracks = tracks; } },
    RTCPeerConnection: Peer,
    RTCRtpReceiver: { getCapabilities: () => ({ codecs: codecs || [
      { mimeType: "video/VP8" }, { mimeType: "video/H264", sdpFmtpLine: "profile-level-id=42e01f" },
    ] }) },
    performance: { now: () => now },
    setTimeout: (fn, delay) => schedule(fn, delay),
    clearTimeout: (id) => timers.delete(id),
    setInterval: (fn, delay) => schedule(fn, delay, true),
    clearInterval: (id) => timers.delete(id),
  }, { filename: script });
  return {
    peers, requests, timers, document, window, navigator, video, downloads, drawings,
    el: (id) => elements.get(id),
    setStatus(value) { statusValue = value; },
    method: (method) => requests.filter((r) => r.options.method === method),
    async advance(ms) {
      const end = now + ms;
      for (let count = 0; ; count++) {
        assert.ok(count < 10000, "timer runaway");
        const due = [...timers].filter(([, t]) => t.at <= end)
          .sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
        if (!due) break;
        const [id, t] = due; now = t.at;
        if (t.interval) t.at += t.delay; else timers.delete(id);
        t.fn(); await flush();
      }
      now = end; await flush();
    },
    async visibility(value) {
      document.hidden = value; document.dispatch("visibilitychange"); await flush();
    },
    frame() { const fn = frameFn; frameFn = null; fn?.(now, { presentedFrames: 1 }); },
  };
}
async function negotiated(options) {
  const h = harness(options); await flush();
  assert.equal(h.method("POST").length, 1, "opens WHEP session");
  h.method("POST")[0].respond(); await flush();
  h.peers[0].track(); await flush();
  return h;
}

test("recvonly H264 nontrickle offer; answer and lease lifecycle; decoded frames gate good state", async () => {
  const h = await negotiated();
  const p = h.peers[0], post = h.method("POST")[0];
  assert.equal(p.transceiver.kind, "video");
  assert.equal(p.transceiver.options.direction, "recvonly");
  assert.deepEqual(Array.from(p.codecs, (c) => c.mimeType), ["video/H264"]);
  assert.equal(post.options.headers["Content-Type"], "application/sdp");
  assert.equal(post.options.body, "complete-offer");
  assert.equal(p.answer.type, "answer");
  assert.notEqual(h.el("connection-pill").dataset.tone, "good");
  for (let i = 0; i < 15; i++) { h.frame(); await h.advance(1000); }
  assert.equal(h.el("connection-pill").dataset.tone, "good");
  assert.equal(h.method("PATCH").length, 1);
  assert.equal(h.method("PATCH")[0].url, "/api/whep/session-1");
  assert.equal(h.method("PATCH")[0].options.body, undefined);
  await h.visibility(true);
  assert.equal(p.closed, true);
  assert.equal(h.video.srcObject, null);
  assert.equal(h.method("DELETE").length, 1);
  await h.advance(60000);
  assert.equal(h.method("PATCH").length, 1);
});

test("late successful POST is deleted without overwriting a resumed peer", async () => {
  const h = harness({ ignoreAbort: true }); await flush();
  const old = h.method("POST")[0];
  await h.visibility(true);
  assert.equal(old.options.signal.aborted, true);
  await h.visibility(false);
  h.method("POST")[1].respond({ location: "/api/whep/new" }); await flush();
  old.respond({ location: "/api/whep/old" }); await flush();
  assert.equal(h.method("DELETE").at(-1).url, "/api/whep/old");
  assert.equal(h.peers[1].closed, false);
  assert.equal(h.peers[1].answer.sdp, "answer");
  assert.equal(h.peers[0].answer, undefined);
});

test("late answer body cannot mutate the new generation; allocated session released immediately", async () => {
  const h = harness({ ignoreAbort: true }); await flush();
  const body = deferred();
  h.method("POST")[0].respond({ body, location: "/api/whep/old-body" }); await flush();
  await h.visibility(true);
  assert.equal(h.method("DELETE")[0].url, "/api/whep/old-body");
  await h.visibility(false);
  h.method("POST")[1].respond({ location: "/api/whep/new-body" }); await flush();
  body.resolve("stale answer"); await flush();
  assert.equal(h.peers[0].answer, undefined);
  assert.equal(h.peers[1].answer.sdp, "answer");
});

test("decoded frame stall at eight seconds retries even if bytes and server health progress", async () => {
  const h = await negotiated();
  h.frame();
  h.peers[0].bytes = 1000000;
  await h.advance(7999);
  assert.equal(h.peers[0].closed, false);
  await h.advance(1);
  assert.equal(h.peers[0].closed, true);
  assert.equal(h.el("snapshot-button").disabled, true);
  assert.notEqual(h.el("connection-pill").dataset.tone, "good");
  await h.advance(1000);
  assert.equal(h.peers.length, 2);
});

test("peer failed/disconnected uses capped retry; manual retry releases current session", async () => {
  const h = await negotiated();
  for (const delay of [1000, 2000, 5000, 10000, 10000]) {
    const count = h.peers.length;
    h.peers.at(-1).fail("disconnected"); await flush();
    await h.advance(delay - 1); assert.equal(h.peers.length, count);
    await h.advance(1); assert.equal(h.peers.length, count + 1);
    h.method("POST").at(-1).respond({ location: `/api/whep/session-${count + 1}` });
    await flush();
  }
  h.el("retry-button").dispatch("click"); await flush();
  assert.equal(h.peers.length, 7);
  assert.equal(h.method("DELETE").length, 6);
});

test("hidden initial page, pagehide and offline suspend; resume is idempotent", async () => {
  const h = harness({ hidden: true }); await flush();
  assert.equal(h.requests.length, 0);
  await h.visibility(false);
  h.method("POST")[0].respond(); await flush();
  h.window.dispatch("pagehide"); await flush();
  assert.equal(h.peers[0].closed, true);
  await h.advance(30000); assert.equal(h.peers.length, 1);
  h.window.dispatch("pageshow"); await flush();
  h.window.dispatch("pageshow"); await flush();
  assert.equal(h.peers.length, 2);
  h.navigator.onLine = false; h.window.dispatch("offline"); await flush();
  assert.equal(h.peers[1].closed, true);
  await h.advance(30000); assert.equal(h.peers.length, 2);
  h.navigator.onLine = true; h.window.dispatch("online"); await flush();
  assert.equal(h.peers.length, 3);
});

test("one stats call in flight per peer; late stats cannot mark a resumed peer good", async () => {
  const h = await negotiated({ frameCallback: false });
  const old = h.peers[0]; old.statsPending = deferred();
  await h.advance(6000);
  assert.equal(old.statsCalls, 1);
  await h.visibility(true); await h.visibility(false);
  h.method("POST")[1].respond({ location: "/api/whep/new-stats" }); await flush();
  old.statsPending.resolve(new Map([["in", { type: "inbound-rtp", kind: "video",
    framesDecoded: 100, bytesReceived: 1000000, timestamp: 6000 }]])); await flush();
  assert.notEqual(h.el("connection-pill").dataset.tone, "good");
  assert.equal(h.el("metric-fps").textContent, "—");
});

test("browser rates use decoded frames and received bytes, not configured/server FPS or target bitrate", async () => {
  const h = await negotiated({ frameCallback: false });
  h.peers[0].frames = 20; h.peers[0].bytes = 500000;
  await h.advance(2000);
  assert.equal(h.el("connection-pill").dataset.tone, "good");
  h.peers[0].frames = 40; h.peers[0].bytes = 1000000;
  await h.advance(2000);
  assert.equal(h.el("metric-fps").textContent, "10.0 fps");
  assert.equal(h.el("metric-bitrate").textContent, "2.00 Mbps");
  h.el("snapshot-button").dispatch("click"); await flush();
  assert.equal(h.drawings.length, 1);
  assert.equal(h.downloads.length, 1);
});

test("gathering timeout aborts and retries without POST; complete ICE event enables POST", async () => {
  const h = harness({ gather: "gathering" }); await flush();
  await h.advance(7999); assert.equal(h.method("POST").length, 0);
  await h.advance(1); assert.equal(h.peers[0].closed, true);
  await h.advance(1000);
  const p = h.peers[1]; p.iceGatheringState = "complete";
  p.dispatch("icegatheringstatechange"); await flush();
  assert.equal(h.method("POST").length, 1);
});

test("HTTP timeout cleans up even a late success; play timeout releases lease", async () => {
  const h = harness({ ignoreAbort: true }); await flush();
  const post = h.method("POST")[0];
  await h.advance(10000);
  assert.equal(post.options.signal.aborted, true);
  assert.equal(h.peers[0].closed, true);
  post.respond({ location: "/api/whep/timed-out" }); await flush();
  assert.equal(h.method("DELETE")[0].url, "/api/whep/timed-out");
  const play = deferred(), j = await negotiated({ play });
  for (let i = 0; i < 8; i++) { j.frame(); await j.advance(1000); }
  assert.equal(j.peers[0].closed, true);
  assert.equal(j.method("DELETE").length, 1);
  play.resolve(); await flush();
  assert.notEqual(j.el("connection-pill").dataset.tone, "good");
});

test("invalid answer is released; unsafe Location is not fetched; errors are text only", async () => {
  const h = harness(); await flush();
  h.method("POST")[0].respond({ type: "text/html" }); await flush();
  assert.equal(h.method("DELETE").length, 1);
  assert.equal(h.peers[0].closed, true);
  await h.advance(1000);
  h.method("POST")[1].respond({ location: "https://evil.test/api/whep/uuid" }); await flush();
  assert.equal(h.method("DELETE").length, 1);
  assert.equal(h.peers[1].closed, true);
});

test("lease failure retires peer and releases session; hanging PATCH is bounded", async () => {
  for (const patchCode of [410, null]) {
    const h = await negotiated({ patchCode });
    for (let i = 0; i < 15; i++) { h.frame(); await h.advance(1000); }
    assert.equal(h.method("PATCH").length, 1);
    const patch = h.method("PATCH")[0];
    if (patchCode === null) {
      assert.equal(h.peers[0].closed, false);
      for (let i = 0; i < 5; i++) { h.frame(); await h.advance(1000); }
      assert.equal(patch.options.signal.aborted, true);
    }
    assert.equal(h.peers[0].closed, true);
    assert.equal(h.method("DELETE").length, 1);
    await h.advance(1000);
    assert.equal(h.peers.length, 2);
  }
});

test("server health and literal errors remain separate from browser playback; invalid status recovers", async () => {
  const h = await negotiated();
  const error = '<img src=x onerror="alert(1)"><script>alert(1)</script>';
  h.setStatus(status({ healthy: false, state: "reconnecting", last_error: error }));
  h.frame(); await h.advance(2000);
  assert.equal(h.el("connection-pill").dataset.tone, "good");
  assert.equal(h.el("metric-state").textContent, "源重连中 · 未就绪");
  assert.equal(h.el("last-error").textContent, error);
  assert.equal(h.el("error-notice").hidden, false);
  h.setStatus(status({ width: "<svg>" }));
  h.frame(); await h.advance(2000);
  assert.equal(h.el("metric-state").textContent, "状态暂不可用");
  assert.equal(h.el("metric-resolution").textContent, "1280 × 720");
  assert.equal(h.el("connection-pill").dataset.tone, "good");
  h.setStatus(status({ source: "test_pattern" }));
  h.frame(); await h.advance(2000);
  assert.equal(h.el("error-notice").hidden, true);
  assert.equal(h.el("test-label").hidden, false);
  assert.equal(h.el("metric-state").textContent, "正在出帧 · 健康");
});

test("stale status JSON cannot overwrite resume metrics or clear its polling timeout", async () => {
  const h = await negotiated({ ignoreAbort: true });
  const oldBody = deferred();
  h.setStatus(oldBody.promise);
  await h.advance(2000);
  await h.visibility(true);
  const newBody = deferred();
  h.setStatus(newBody.promise);
  await h.visibility(false);
  const newest = h.requests.filter((r) => r.url === "/api/status").at(-1);
  oldBody.resolve(status({ width: 123, last_error: "old error" })); await flush();
  assert.equal(h.el("metric-resolution").textContent, "—");
  await h.advance(1800);
  assert.equal(newest.options.signal.aborted, true);
  newBody.resolve(status({ width: 999 })); await flush();
  assert.equal(h.el("metric-resolution").textContent, "—");
});

test("no supported H264 preference leaves defaults; absent decoded stats are unknown, not presented FPS", async () => {
  const h = await negotiated({ codecs: [{ mimeType: "video/VP8" }] });
  assert.equal(h.peers[0].codecs, undefined);
  h.peers[0].frames = undefined;
  for (let i = 0; i < 4; i++) { h.frame(); await h.advance(1000); }
  assert.equal(h.el("connection-pill").dataset.tone, "good");
  assert.equal(h.el("metric-fps").textContent, "—");
});

test("page loads its separate player and video; shared CSS still hides only empty MJPEG images", () => {
  const html = fs.readFileSync(path.join(__dirname, "../static/webrtc.html"), "utf8");
  const css = fs.readFileSync(path.join(__dirname, "../static/style.css"), "utf8");
  assert.match(html, /src="\/webrtc\.js"/);
  assert.match(html, /<video[^>]*autoplay[^>]*muted[^>]*playsinline/);
  assert.doesNotMatch(html, /snapshot\.jpg|src="\.\/player\.js"/);
  assert.match(css, /img#stream:not\(\[src\]\)/);
  assert.doesNotMatch(fs.readFileSync(script, "utf8"), /getUserMedia|innerHTML/);
});