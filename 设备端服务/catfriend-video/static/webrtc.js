(() => {
  "use strict";

  const byId = (id) => document.getElementById(id);
  const video = byId("stream");
  const text = (id, value) => {
    const element = byId(id);
    if (element.textContent !== value) element.textContent = value;
  };
  const finite = (value) => typeof value === "number" && Number.isFinite(value) && value >= 0;
  const states = { starting: "启动中", streaming: "正在出帧", reconnecting: "源重连中", stopped: "已停止" };
  const backoff = [1000, 2000, 5000, 10000];
  let active = false, pageAway = false, generation = 0;
  let peer = null, statusScope = null, statusBusy = false;
  let pollTimer = null, clockTimer = null, retryTimer = null;
  let retryStep = 0, retryAt = 0, manualRetryAt = 0;
  let message = "", serverStatus = null, statusFailed = false;

  const available = () => !pageAway && !document.hidden && navigator.onLine;
  const current = (ctx) => active && peer === ctx && !ctx.closed && ctx.generation === generation;
  const scope = () => ({ controllers: new Set() });

  // Abort AND reject: a hung browser operation or late fetch must not hold a
  // generation open. Each request owns its timeout; old finally blocks cannot
  // clear a new generation's timers/controllers.
  async function bounded(owner, milliseconds, work) {
    const abort = new AbortController();
    owner.controllers.add(abort);
    let timer, onAbort;
    const cancelled = new Promise((resolve, reject) => {
      onAbort = () => reject(new Error("操作已取消或超时"));
      abort.signal.addEventListener("abort", onAbort, { once: true });
      timer = setTimeout(() => abort.abort(), milliseconds);
    });
    try {
      return await Promise.race([Promise.resolve().then(() => {
        if (abort.signal.aborted) throw new Error("操作已取消");
        return work(abort.signal);
      }), cancelled]);
    } finally {
      clearTimeout(timer);
      abort.signal.removeEventListener("abort", onAbort);
      owner.controllers.delete(abort);
    }
  }

  function abortAll(owner) {
    for (const controller of owner.controllers) controller.abort();
    owner.controllers.clear();
  }

  // Accept only the same-origin session path promised by the service. Never
  // forward DELETE/PATCH (or credentials) to an arbitrary answer Location.
  function sessionPath(response) {
    const location = response.headers.get("Location");
    if (typeof location !== "string" || !/^\/api\/whep\/[A-Za-z0-9_-]+$/.test(location)) {
      throw new Error("连接响应无效");
    }
    return location;
  }

  function release(url) {
    if (!url) return;
    // Keepalive permits best-effort release on pagehide. The server lease is
    // the fallback if the browser terminates before this request completes.
    bounded(scope(), 3000, (signal) => fetch(url, {
      method: "DELETE", signal, keepalive: true, cache: "no-store", redirect: "error",
    })).catch(() => {});
  }

  function closePeer(ctx) {
    if (!ctx || ctx.closed) return;
    ctx.closed = true;
    abortAll(ctx);
    clearInterval(ctx.statsTimer);
    clearInterval(ctx.leaseTimer);
    if (ctx.frameHandle !== null && video.cancelVideoFrameCallback) {
      video.cancelVideoFrameCallback(ctx.frameHandle);
    }
    ctx.pc.ontrack = ctx.pc.onconnectionstatechange = ctx.pc.oniceconnectionstatechange = null;
    ctx.pc.close();
    release(ctx.session);
    ctx.session = null;
    if (peer === ctx) {
      peer = null;
      video.pause();
      video.srcObject = null;
      text("metric-fps", "—");
      text("metric-bitrate", "—");
    }
  }

  function clearRetry() {
    clearTimeout(retryTimer);
    retryTimer = null;
    retryAt = 0;
  }

  function fail(ctx, detail = "画面连接中断，正在自动重试。") {
    if (!current(ctx)) return;
    closePeer(ctx);
    message = detail;
    if (active && retryTimer === null) {
      const delay = backoff[Math.min(retryStep++, backoff.length - 1)];
      retryAt = performance.now() + delay;
      retryTimer = setTimeout(() => {
        retryTimer = null;
        retryAt = 0;
        if (active && available()) startPeer();
      }, delay);
    }
    render();
  }

  function decoded(ctx) {
    if (!current(ctx)) return;
    ctx.hasFrame = true;
    ctx.progressAt = performance.now();
    if (ctx.firstFrameAt === null) ctx.firstFrameAt = ctx.progressAt;
    render();
  }

  function watchFrames(ctx) {
    if (!video.requestVideoFrameCallback || !current(ctx)) return;
    ctx.frameHandle = video.requestVideoFrameCallback(() => {
      if (!current(ctx)) return;
      decoded(ctx);
      watchFrames(ctx);
    });
  }

  async function collectStats(ctx) {
    if (!current(ctx) || ctx.statsBusy) return;
    ctx.statsBusy = true;
    try {
      // Do not race getStats and launch another call on timeout: only one may
      // be in flight for this peer. The independent frame watchdog retires it.
      const reports = await ctx.pc.getStats();
      if (!current(ctx)) return;
      let inbound = null;
      reports.forEach((report) => {
        if (report.type === "inbound-rtp" && !report.isRemote &&
            (report.kind === "video" || report.mediaType === "video")) inbound = report;
      });
      const now = performance.now();
      const frames = inbound && finite(inbound.framesDecoded) ? inbound.framesDecoded : null;
      if (frames !== null && frames > ctx.decodedFrames) decoded(ctx);
      if (frames !== null) ctx.decodedFrames = frames;
      const sample = {
        at: inbound && finite(inbound.timestamp) ? inbound.timestamp : now,
        // Presentation callbacks prove frame progress, not the decoder's rate.
        // If framesDecoded is unavailable, show unknown rather than guessing.
        frames,
        bytes: inbound && finite(inbound.bytesReceived) ? inbound.bytesReceived : null,
      };
      const previous = ctx.sample;
      if (previous && sample.at > previous.at) {
        const seconds = (sample.at - previous.at) / 1000;
        const fps = sample.frames !== null && previous.frames !== null && sample.frames >= previous.frames ?
          (sample.frames - previous.frames) / seconds : null;
        const mbps = sample.bytes !== null && previous.bytes !== null && sample.bytes >= previous.bytes ?
          (sample.bytes - previous.bytes) * 8 / seconds / 1000000 : null;
        text("metric-fps", fps === null ? "—" : `${fps.toFixed(1)} fps`);
        text("metric-bitrate", mbps === null ? "—" : `${mbps.toFixed(2)} Mbps`);
      }
      ctx.sample = sample;
      render();
    } catch (_) {
      // Unsupported stats are unknown, never replaced with server targets.
      if (current(ctx)) {
        text("metric-fps", "—");
        text("metric-bitrate", "—");
      }
    } finally {
      ctx.statsBusy = false;
    }
  }

  async function refreshLease(ctx) {
    if (!current(ctx) || !ctx.session || ctx.leaseBusy) return;
    ctx.leaseBusy = true;
    try {
      await bounded(ctx, 5000, async (signal) => {
        const response = await fetch(ctx.session, {
          method: "PATCH", signal, cache: "no-store", redirect: "error",
        });
        if (!response.ok) throw new Error("连接已过期");
      });
    } catch (_) {
      fail(ctx, "画面连接已过期，正在重新连接。");
    } finally {
      ctx.leaseBusy = false;
    }
  }

  async function gather(ctx) {
    await bounded(ctx, 8000, (signal) => new Promise((resolve, reject) => {
      const done = () => {
        ctx.pc.removeEventListener("icegatheringstatechange", changed);
        signal.removeEventListener("abort", cancelled);
      };
      const changed = () => {
        if (ctx.pc.iceGatheringState === "complete") { done(); resolve(); }
      };
      const cancelled = () => { done(); reject(new Error("连接准备超时")); };
      ctx.pc.addEventListener("icegatheringstatechange", changed);
      signal.addEventListener("abort", cancelled, { once: true });
      changed();
    }));
  }

  async function negotiate(ctx) {
    try {
      await bounded(ctx, 10000, async (signal) => {
        const offer = await ctx.pc.createOffer();
        if (!current(ctx) || signal.aborted) return;
        await ctx.pc.setLocalDescription(offer);
      });
      if (!current(ctx)) return;
      await gather(ctx);
      if (!current(ctx)) return;
      const answer = await bounded(ctx, 10000, async (signal) => {
        const response = await fetch("/api/whep", {
          method: "POST", headers: { "Content-Type": "application/sdp", Accept: "application/sdp" },
          body: ctx.pc.localDescription.sdp, signal, cache: "no-store", redirect: "error",
        });
        if (response.status !== 201) throw new Error("暂时无法连接画面");
        const url = sessionPath(response);
        // Fetch can finish after abort/timeout. Capture Location before reading
        // the answer so even a hung/late body cannot leak an allocated session.
        if (!current(ctx) || signal.aborted) { release(url); return null; }
        ctx.session = url;
        ctx.leaseTimer = setInterval(() => refreshLease(ctx), 15000);
        if (!/^application\/sdp(?:\s*;|$)/i.test(response.headers.get("Content-Type") || "")) {
          throw new Error("连接响应无效");
        }
        const sdp = await response.text();
        if (!sdp.trim()) throw new Error("连接响应为空");
        return sdp;
      });
      if (!current(ctx) || answer === null) return;
      await bounded(ctx, 10000, () => ctx.pc.setRemoteDescription({ type: "answer", sdp: answer }));
      if (!current(ctx)) return;
      ctx.negotiated = true;
      ctx.progressAt = performance.now();
      ctx.statsTimer = setInterval(() => collectStats(ctx), 2000);
      render();
    } catch (_) {
      fail(ctx, "暂时无法播放画面，正在自动重试。也可点击重新连接。");
    }
  }

  function startPeer() {
    if (!active || !available() || peer || retryTimer !== null) return;
    message = "";
    if (typeof RTCPeerConnection === "undefined") {
      message = "此浏览器无法播放实时画面，请使用新版浏览器。";
      render();
      return;
    }
    let ctx;
    try {
      ctx = {
        ...scope(), generation, pc: new RTCPeerConnection(), closed: false,
        session: null, frameHandle: null, statsTimer: null, leaseTimer: null,
        statsBusy: false, leaseBusy: false, negotiated: false, played: false,
        hasFrame: false, progressAt: performance.now(), firstFrameAt: null,
        decodedFrames: 0, sample: null,
      };
      peer = ctx;
      const transceiver = ctx.pc.addTransceiver("video", { direction: "recvonly" });
      if (transceiver.setCodecPreferences && typeof RTCRtpReceiver !== "undefined" &&
          RTCRtpReceiver.getCapabilities) {
        const codecs = RTCRtpReceiver.getCapabilities("video")?.codecs || [];
        const h264 = codecs.filter((codec) => codec.mimeType.toLowerCase() === "video/h264");
        if (h264.length) transceiver.setCodecPreferences(h264);
      }
      const changed = () => {
        if ([ctx.pc.connectionState, ctx.pc.iceConnectionState].some(
          (state) => state === "failed" || state === "disconnected")) fail(ctx);
      };
      ctx.pc.onconnectionstatechange = changed;
      ctx.pc.oniceconnectionstatechange = changed;
      ctx.pc.ontrack = async (event) => {
        if (!current(ctx) || event.track.kind !== "video" || ctx.playStarted) return;
        ctx.playStarted = true;
        video.srcObject = event.streams[0] || new MediaStream([event.track]);
        watchFrames(ctx);
        try {
          await bounded(ctx, 8000, () => video.play());
          if (!current(ctx)) return;
          ctx.played = true;
          render();
        } catch (_) {
          fail(ctx, "播放未能启动，请点击重新连接重试。");
        }
      };
      negotiate(ctx);
    } catch (_) {
      if (ctx) fail(ctx);
      else {
        message = "此浏览器无法建立画面连接，请使用新版浏览器重试。";
        render();
      }
    }
    render();
  }

  function validateStatus(value) {
    if (!value || value.mode !== "webrtc" || !["rpicam", "test_pattern"].includes(value.source) ||
        !Object.prototype.hasOwnProperty.call(states, value.state) || typeof value.healthy !== "boolean" ||
        !["width", "height", "configured_fps", "measured_fps", "viewers", "bitrate_bps"].every(
          (key) => finite(value[key])) ||
        !(value.last_error === null || typeof value.last_error === "string") ||
        !(value.media_bytes_received === undefined || value.media_bytes_received === null || finite(value.media_bytes_received)) ||
        !(value.configured_bitrate_bps === undefined || finite(value.configured_bitrate_bps))) {
      throw new Error("状态响应无效");
    }
    return value;
  }

  async function pollStatus() {
    if (!active || statusBusy) return;
    const token = generation, owner = statusScope;
    statusBusy = true;
    try {
      const next = await bounded(owner, 1800, async (signal) => {
        const response = await fetch("/api/status", { signal, cache: "no-store" });
        if (!response.ok) throw new Error("设备暂时无法连接");
        return validateStatus(await response.json());
      });
      if (!active || token !== generation) return;
      serverStatus = next;
      statusFailed = false;
      byId("test-label").hidden = next.source !== "test_pattern";
      text("metric-source", next.source === "test_pattern" ? "测试画面" : "设备摄像头");
      text("metric-state", `${states[next.state]} · ${next.healthy ? "健康" : "未就绪"}`);
      text("metric-resolution", `${next.width} × ${next.height}`);
      const targetBitrate = next.configured_bitrate_bps ?? next.bitrate_bps;
      text("metric-target", `${(targetBitrate / 1000000).toFixed(2)} Mbps · ${next.configured_fps.toFixed(1)} fps`);
      text("metric-viewers", String(next.viewers));
      text("last-error", next.last_error || "");
      byId("error-notice").hidden = !next.last_error;
      text("updated-at", `更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`);
    } catch (_) {
      if (!active || token !== generation) return;
      statusFailed = true;
      text("metric-state", "状态暂不可用");
      text("updated-at", "设备状态待更新");
    } finally {
      if (token === generation) { statusBusy = false; render(); }
    }
  }

  function frameActive() {
    return peer && current(peer) && peer.played && peer.hasFrame &&
      performance.now() - peer.progressAt < 8000;
  }

  function tick() {
    const ctx = peer, now = performance.now();
    if (ctx && current(ctx) && ctx.negotiated) {
      if (now - ctx.progressAt >= 8000) fail(ctx, "画面暂未更新，正在重新连接。");
      else if (ctx.firstFrameAt !== null && now - ctx.firstFrameAt >= 15000) retryStep = 0;
    }
    render();
  }

  function render() {
    const showing = !!frameActive();
    let title = "正在连接画面", detail = "正在准备实时画面。", label = "连接中", tone = "waiting", spinning = true;
    if (pageAway || document.hidden) {
      title = "观看已暂停"; detail = "返回页面后将自动恢复连接。"; label = "已暂停"; spinning = false;
    } else if (!navigator.onLine) {
      title = "网络已离线"; detail = "联网后将自动重连。"; label = "离线"; tone = "bad"; spinning = false;
    } else if (showing) {
      label = "在线"; tone = "good"; spinning = false;
    } else if (retryTimer !== null) {
      title = "正在重新连接画面";
      detail = `${message} ${Math.max(1, Math.ceil((retryAt - performance.now()) / 1000))} 秒后重试。`;
      label = "重连中";
    } else if (message) {
      title = "画面暂不可用"; detail = message; label = "画面中断"; tone = "bad"; spinning = false;
    }
    let deviceNote = "";
    if (showing && statusFailed) deviceNote = "设备状态暂不可用。";
    else if (showing && serverStatus && !serverStatus.healthy) deviceNote = "设备视频源尚未就绪。";
    byId("connection-pill").dataset.tone = tone;
    text("connection-label", label);
    if (!showing) {
      text("view-title", title);
      text("view-detail", detail);
    }
    text("status-detail", deviceNote);
    byId("view-overlay").hidden = showing;
    byId("loader").hidden = !spinning;
    byId("viewport").setAttribute("aria-busy", String(spinning));
    const retry = byId("retry-button");
    retry.hidden = showing || (!message && navigator.onLine);
    retry.disabled = !active || performance.now() < manualRetryAt;
    byId("snapshot-button").disabled = !showing;
  }

  function suspend() {
    active = false;
    generation++;
    clearInterval(pollTimer); clearInterval(clockTimer);
    pollTimer = clockTimer = null;
    clearRetry();
    if (statusScope) abortAll(statusScope);
    statusBusy = false;
    closePeer(peer);
    render();
  }

  function resume() {
    if (!available()) { if (active) suspend(); else render(); return; }
    if (active) return;
    active = true; generation++;
    retryStep = 0; message = ""; serverStatus = null; statusFailed = false;
    statusScope = scope();
    for (const key of ["source", "state", "resolution", "fps", "bitrate", "target", "viewers"]) {
      text(`metric-${key}`, "—");
    }
    text("updated-at", "等待状态更新");
    byId("test-label").hidden = byId("error-notice").hidden = true;
    text("last-error", "");
    pollTimer = setInterval(pollStatus, 2000);
    clockTimer = setInterval(tick, 1000);
    pollStatus(); startPeer(); render();
  }

  byId("snapshot-button").addEventListener("click", () => {
    if (!frameActive() || !video.videoWidth || !video.videoHeight) return;
    text("snapshot-status", "");
    const ctx = peer;
    const failed = () => text("snapshot-status", "暂时无法保存截图，请稍后重试。");
    try {
      const canvas = document.createElement("canvas");
      canvas.width = video.videoWidth; canvas.height = video.videoHeight;
      canvas.getContext("2d").drawImage(video, 0, 0, canvas.width, canvas.height);
      canvas.toBlob((blob) => {
        if (!current(ctx) || !frameActive()) return;
        if (!blob) { failed(); return; }
        const url = URL.createObjectURL(blob), link = document.createElement("a");
        link.href = url; link.download = `catfriend-${Date.now()}.png`;
        link.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      }, "image/png");
    } catch (_) {
      failed();
    }
  });
  byId("retry-button").addEventListener("click", () => {
    if (!active || performance.now() < manualRetryAt) return;
    manualRetryAt = performance.now() + 2000;
    suspend(); resume();
  });
  window.addEventListener("offline", suspend);
  window.addEventListener("online", resume);
  document.addEventListener("visibilitychange", () => { if (document.hidden) suspend(); else resume(); });
  window.addEventListener("pagehide", () => { pageAway = true; suspend(); });
  window.addEventListener("pageshow", () => { pageAway = false; resume(); });
  resume();
})();