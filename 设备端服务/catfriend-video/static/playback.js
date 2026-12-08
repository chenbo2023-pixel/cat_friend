(() => {
  const playerA = document.getElementById('playerA');
  const playerB = document.getElementById('playerB');
  const videoStage = document.getElementById('videoStage');
  const stageOverlay = document.getElementById('stageOverlay');
  const stageSpinner = document.getElementById('stageSpinner');
  const stageMsg = document.getElementById('stageMsg');
  const hudTime = document.getElementById('hudTime');
  const hudToast = document.getElementById('hudToast');
  const clockDisplay = document.getElementById('clockDisplay');
  const storagePill = document.getElementById('storagePill');
  const daySelect = document.getElementById('daySelect');
  const dayLabel = document.getElementById('dayLabel');

  const playBtn = document.getElementById('playBtn');
  const backBtn = document.getElementById('backBtn');
  const fwdBtn = document.getElementById('fwdBtn');
  const rateSelect = document.getElementById('rateSelect');
  const latestBtn = document.getElementById('latestBtn');
  const refreshBtn = document.getElementById('refreshBtn');
  const snapshotBtn = document.getElementById('snapshotBtn');
  const downloadBtn = document.getElementById('downloadBtn');
  const fsBtn = document.getElementById('fsBtn');
  const zoomBtns = Array.from(document.querySelectorAll('[data-span]'));

  const timelineWrap = document.getElementById('timelineWrap');
  const canvas = document.getElementById('timelineCanvas');
  const ctx = canvas.getContext('2d');
  const hoverTip = document.getElementById('hoverTip');

  const overlayCanvas = document.getElementById('overlayCanvas');
  const overlayCtx = overlayCanvas.getContext('2d');
  const overlayToggleBtn = document.getElementById('overlayToggleBtn');
  const eventsToggleBtn = document.getElementById('eventsToggleBtn');
  const eventsPanel = document.getElementById('eventsPanel');
  const eventsCount = document.getElementById('eventsCount');
  const eventsList = document.getElementById('eventsList');

  // Playback state
  let segments = []; // [{ name, start_ms, end_ms, size_bytes, url }]
  let events = [];   // [{ id, event_type, model, start_ms, end_ms, confidence, meta_json }]
  const annotationsCache = new Map();   // event_id -> Annotation[]
  const annotationsLoading = new Set(); // event_id
  let showOverlay = true;
  let showEventsPanel = true;
  let activeEventId = null;
  let overlayRafId = null;
  let segmentSecs = 60;
  let activeSlot = playerA;
  let standbySlot = playerB;
  let currentIdx = -1;
  let preloadedIdx = -1;
  let playheadMs = 0;
  let wantPlaying = false;
  let seekGeneration = 0;
  let playbackRate = 1;

  // Timeline viewport state
  let viewSpanMs = 3600 * 1000; // default 1h
  let viewEndMs = Date.now();
  let viewStartMs = viewEndMs - viewSpanMs;
  let hoverX = null;
  let dragMode = null; // 'scrub' | 'pan'
  let dragStartX = 0;
  let dragStartViewStart = 0;
  let toastTimer = null;

  const MIN_SPAN_MS = 5 * 60 * 1000;       // 5 min
  const MAX_SPAN_MS = 12 * 3600 * 1000;    // 12 h
  const PRELOAD_LEAD_SECS = 8;

  const MediaSourceCtor = window.MediaSource || window.ManagedMediaSource || null;
  const slotStreams = new WeakMap(); // videoEl -> { controller, objectUrl, segUrl, mediaSource }

  function pickMseMime(headerCodec) {
    if (!MediaSourceCtor || typeof MediaSourceCtor.isTypeSupported !== 'function') return null;
    const candidates = [];
    if (headerCodec) candidates.push(`video/mp4; codecs="${headerCodec}"`);
    candidates.push(
      'video/mp4; codecs="avc1.42e01f"',
      'video/mp4; codecs="avc1.42E01E"',
      'video/mp4; codecs="avc1.64001f"',
    );
    return candidates.find((m) => MediaSourceCtor.isTypeSupported(m)) || null;
  }

  function resetSlotStream(slot) {
    const prev = slotStreams.get(slot);
    if (prev) {
      try { prev.controller.abort(); } catch (_) {}
      if (prev.objectUrl) {
        try { URL.revokeObjectURL(prev.objectUrl); } catch (_) {}
      }
      slotStreams.delete(slot);
    }
    slot.pause();
    slot.removeAttribute('src');
    slot.load();
  }

  function isBufferedAt(slot, sec) {
    const b = slot.buffered;
    for (let i = 0; i < b.length; i++) {
      if (sec >= b.start(i) - 0.15 && sec <= b.end(i) + 0.15) {
        return true;
      }
    }
    return false;
  }

  function clampToBuffered(slot, targetSec) {
    const b = slot.buffered;
    if (!b || b.length === 0) return targetSec;
    const start = b.start(0);
    const end = b.end(b.length - 1);
    if (targetSec <= start) return start;
    if (targetSec >= end) return Math.max(start, end - 0.05);
    return targetSec;
  }

  function appendChunk(sb, chunk) {
    return new Promise((resolve, reject) => {
      const onEnd = () => {
        sb.removeEventListener('error', onErr);
        resolve();
      };
      const onErr = () => {
        sb.removeEventListener('updateend', onEnd);
        reject(new Error('SourceBuffer append 失败'));
      };
      sb.addEventListener('updateend', onEnd, { once: true });
      sb.addEventListener('error', onErr, { once: true });
      try {
        sb.appendBuffer(chunk);
      } catch (err) {
        sb.removeEventListener('updateend', onEnd);
        sb.removeEventListener('error', onErr);
        reject(err);
      }
    });
  }

  function loadSegmentFallback(slot, seg, offsetSec, { isActive, gen, autoPlay }) {
    resetSlotStream(slot);
    slotStreams.set(slot, {
      controller: new AbortController(),
      objectUrl: null,
      segUrl: seg.url,
      mediaSource: null,
    });
    slot.src = seg.url;
    slot.playbackRate = playbackRate;

    const onLoaded = () => {
      if (isActive && gen !== seekGeneration) return;
      if (Number.isFinite(slot.duration) && slot.duration > 0) {
        if (segments[segments.length - 1] === seg) {
          seg.end_ms = seg.start_ms + Math.round(slot.duration * 1000);
        }
        const clamped = Math.min(offsetSec, Math.max(0, slot.duration - 0.1));
        if (clamped > 0.05) {
          slot.currentTime = clamped;
        }
      }
      if (isActive) {
        setOverlay(false);
        if (autoPlay && wantPlaying) {
          slot.play().catch(() => {
            wantPlaying = false;
            updatePlayButton();
          });
        }
        updatePlayButton();
        drawTimeline();
      }
    };

    slot.addEventListener('loadedmetadata', onLoaded, { once: true });
    slot.load();
  }

  async function loadSegmentMse(slot, seg, offsetSec, { isActive, gen, autoPlay }) {
    resetSlotStream(slot);
    const controller = new AbortController();
    const state = {
      controller,
      objectUrl: null,
      segUrl: seg.url,
      mediaSource: null,
    };
    slotStreams.set(slot, state);

    const startParam = Math.max(0, offsetSec).toFixed(2);
    const streamUrl = `${seg.url}?start=${startParam}`;

    let res;
    try {
      res = await fetch(streamUrl, { signal: controller.signal });
    } catch (err) {
      if (controller.signal.aborted) return;
      if (isActive && gen === seekGeneration) {
        setOverlay(false);
        showToast('画面加载失败，请刷新', true);
      }
      return;
    }

    if (controller.signal.aborted || (isActive && gen !== seekGeneration)) {
      try { res.body && res.body.cancel(); } catch (_) {}
      return;
    }

    if (!res.ok || !res.body) {
      if (isActive && gen === seekGeneration) {
        setOverlay(false);
        showToast(`录像读取失败（HTTP ${res.status}）`, true);
      }
      return;
    }

    const headerCodec = res.headers.get('x-video-codec');
    const mime = pickMseMime(headerCodec);
    // If server fell back to non-fMP4 (missing custom header) or MSE lacks codec support, use native <video>.
    if (!mime || !res.headers.has('x-stream-offset-sec')) {
      try { res.body.cancel(); } catch (_) {}
      loadSegmentFallback(slot, seg, offsetSec, { isActive, gen, autoPlay });
      return;
    }

    const mediaBaseSec = parseFloat(res.headers.get('x-media-base-sec')) || 0;
    const segDurHeader = parseFloat(res.headers.get('x-segment-duration-sec'));
    const hasDur = Number.isFinite(segDurHeader) && segDurHeader > 0;
    if (hasDur && segments[segments.length - 1] === seg) {
      seg.end_ms = seg.start_ms + Math.round(segDurHeader * 1000);
      drawTimeline();
    }

    const ms = new MediaSourceCtor();
    const objectUrl = URL.createObjectURL(ms);
    state.mediaSource = ms;
    state.objectUrl = objectUrl;

    const opened = new Promise((resolve, reject) => {
      const onOpen = () => resolve();
      const onAbort = () => reject(new Error('aborted'));
      ms.addEventListener('sourceopen', onOpen, { once: true });
      controller.signal.addEventListener('abort', onAbort, { once: true });
    });

    slot.src = objectUrl;
    slot.playbackRate = playbackRate;

    try {
      await opened;
    } catch (_) {
      try { res.body.cancel(); } catch (_) {}
      return;
    }
    if (controller.signal.aborted || ms.readyState !== 'open') {
      try { res.body.cancel(); } catch (_) {}
      return;
    }

    let sb;
    try {
      sb = ms.addSourceBuffer(mime);
      if (mediaBaseSec > 0) {
        sb.timestampOffset = -mediaBaseSec;
      }
      if (hasDur) {
        try { ms.duration = segDurHeader; } catch (_) {}
      }
    } catch (_) {
      try { res.body.cancel(); } catch (_) {}
      loadSegmentFallback(slot, seg, offsetSec, { isActive, gen, autoPlay });
      return;
    }

    const reader = res.body.getReader();
    let revealed = false;

    const revealIfReady = (force = false) => {
      if (revealed) return;
      if (slot.buffered.length === 0) return;
      const bufStart = slot.buffered.start(0);
      const bufEnd = slot.buffered.end(slot.buffered.length - 1);
      const targetReach = hasDur ? Math.min(offsetSec, Math.max(0, segDurHeader - 0.1)) : offsetSec;
      if (!force && bufEnd < targetReach && (bufEnd - bufStart) < 0.8) {
        return;
      }
      revealed = true;
      const targetTime = clampToBuffered(slot, targetReach);
      slot.currentTime = targetTime;
      slot.playbackRate = playbackRate;
      if (isActive && gen === seekGeneration) {
        setOverlay(false);
        if (autoPlay && wantPlaying) {
          slot.play().catch(() => {
            wantPlaying = false;
            updatePlayButton();
          });
        }
        updatePlayButton();
      }
    };

    try {
      while (true) {
        const { value, done } = await reader.read();
        if (controller.signal.aborted) {
          try { await reader.cancel(); } catch (_) {}
          return;
        }
        if (done) {
          if (ms.readyState === 'open' && !sb.updating) {
            try { ms.endOfStream(); } catch (_) {}
          }
          revealIfReady(true);
          return;
        }
        if (value && value.byteLength > 0) {
          if (ms.readyState !== 'open') return;
          await appendChunk(sb, value);
          if (controller.signal.aborted) return;
          revealIfReady(false);
        }
      }
    } catch (err) {
      if (controller.signal.aborted) return;
      if (!revealed && isActive && gen === seekGeneration) {
        // Fallback once to native <video> if MSE decoding fails on an edge segment.
        loadSegmentFallback(slot, seg, offsetSec, { isActive, gen, autoPlay });
      }
    }
  }

  function pad2(n) {
    return String(n).padStart(2, '0');
  }

  function formatDate(ms) {
    const d = new Date(ms);
    return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  }

  function formatTime(ms) {
    const d = new Date(ms);
    return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  }

  function formatHM(ms) {
    const d = new Date(ms);
    return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  }

  function formatBytes(bytes) {
    if (bytes == null) return '--';
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
    if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
  }

  function showToast(text, isError = false) {
    if (toastTimer) clearTimeout(toastTimer);
    hudToast.textContent = text;
    hudToast.classList.toggle('error', isError);
    hudToast.hidden = false;
    toastTimer = setTimeout(() => {
      hudToast.hidden = true;
    }, isError ? 4000 : 2200);
  }

  function setOverlay(visible, text = '', spinning = false) {
    stageOverlay.hidden = !visible;
    stageMsg.textContent = text;
    stageSpinner.hidden = !spinning;
  }

  function setControlsEnabled(enabled) {
    playBtn.disabled = !enabled;
    backBtn.disabled = !enabled;
    fwdBtn.disabled = !enabled;
    latestBtn.disabled = !enabled;
    snapshotBtn.disabled = !enabled;
    downloadBtn.disabled = !enabled;
  }

  function updatePlayButton() {
    const playing = !activeSlot.paused && !activeSlot.ended;
    playBtn.textContent = playing ? '暂停' : '播放';
  }

  function formatDuration(ms) {
    const secs = Math.max(0, Math.round(ms / 1000));
    if (secs < 60) return `${secs}s`;
    const m = Math.floor(secs / 60);
    const s = secs % 60;
    return s > 0 ? `${m}m${s}s` : `${m}m`;
  }

  function eventEndMs(ev) {
    return ev.end_ms != null ? ev.end_ms : ev.start_ms + 1000;
  }

  function findEventAt(ms, marginMs = 0) {
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      if (ms >= ev.start_ms - marginMs && ms <= eventEndMs(ev) + marginMs) {
        return ev;
      }
    }
    return null;
  }

  async function ensureAnnotations(eventId) {
    if (annotationsCache.has(eventId) || annotationsLoading.has(eventId)) return;
    annotationsLoading.add(eventId);
    try {
      const res = await fetch(`/api/events/${eventId}/annotations`, { cache: 'no-store' });
      if (!res.ok) return;
      const data = await res.json();
      const list = Array.isArray(data.annotations) ? data.annotations : [];
      list.sort((a, b) => a.ts_ms - b.ts_ms);
      annotationsCache.set(eventId, list);
      drawOverlay();
    } catch (_) {
      // Ignore transient fetch errors; will retry on next seek/refresh.
    } finally {
      annotationsLoading.delete(eventId);
    }
  }

  function renderEventsList() {
    eventsCount.textContent = String(events.length);
    eventsToggleBtn.textContent = `事件 (${events.length})`;
    if (events.length === 0) {
      eventsList.innerHTML = '<div class="events-empty">暂无检测事件<br>检测到猫咪后会自动显示在这里</div>';
      return;
    }
    eventsList.innerHTML = '';
    // Show newest events first.
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i];
      const end = eventEndMs(ev);
      const card = document.createElement('button');
      card.type = 'button';
      card.className = 'event-card' + (ev.id === activeEventId ? ' active' : '');
      card.dataset.eventId = String(ev.id);

      const top = document.createElement('div');
      top.className = 'event-card-top';
      const rangeSpan = document.createElement('span');
      rangeSpan.textContent = `${formatTime(ev.start_ms)} – ${formatTime(end)}`;
      const durSpan = document.createElement('span');
      durSpan.className = 'event-card-dur';
      durSpan.textContent = formatDuration(end - ev.start_ms);
      top.append(rangeSpan, durSpan);
      card.appendChild(top);

      const meta = document.createElement('div');
      meta.className = 'event-card-meta';
      const confText = ev.confidence != null ? `置信度 ${Math.round(ev.confidence * 100)}%` : ev.model;
      const frames = ev.meta_json && ev.meta_json.frames ? `${ev.meta_json.frames} 帧` : formatDate(ev.start_ms);
      const leftMeta = document.createElement('span');
      leftMeta.textContent = confText;
      const rightMeta = document.createElement('span');
      rightMeta.textContent = frames;
      meta.append(leftMeta, rightMeta);
      card.appendChild(meta);

      if (ev.meta_json && typeof ev.meta_json.summary === 'string' && ev.meta_json.summary.trim()) {
        const summary = document.createElement('div');
        summary.className = 'event-card-summary';
        summary.textContent = ev.meta_json.summary.trim();
        card.appendChild(summary);
      }

      card.addEventListener('click', () => {
        ensureAnnotations(ev.id);
        const jumpMs = Math.max(ev.start_ms - 1000, segments[0] ? segments[0].start_ms : ev.start_ms);
        if (viewSpanMs > 3600 * 1000) {
          setViewSpan(3600 * 1000, ev.start_ms);
        }
        seekToMs(jumpMs, true);
      });

      eventsList.appendChild(card);
    }
  }

  function syncActiveEventCard() {
    const hit = playheadMs ? findEventAt(playheadMs, 1500) : null;
    const nextId = hit ? hit.id : null;
    if (nextId !== activeEventId) {
      activeEventId = nextId;
      const cards = eventsList.querySelectorAll('.event-card');
      cards.forEach((c) => {
        c.classList.toggle('active', Number(c.dataset.eventId) === activeEventId);
      });
    }
    if (hit) {
      ensureAnnotations(hit.id);
    }
  }

  function getVideoRenderRect(videoEl, containerW, containerH) {
    const vw = videoEl.videoWidth;
    const vh = videoEl.videoHeight;
    if (!vw || !vh || !containerW || !containerH) return null;
    const scale = Math.min(containerW / vw, containerH / vh);
    const rw = vw * scale;
    const rh = vh * scale;
    return {
      x: (containerW - rw) * 0.5,
      y: (containerH - rh) * 0.5,
      w: rw,
      h: rh,
    };
  }

  function drawOverlay() {
    const dpr = window.devicePixelRatio || 1;
    const cw = videoStage.clientWidth;
    const ch = videoStage.clientHeight;
    if (cw <= 0 || ch <= 0) return;

    if (overlayCanvas.width !== Math.round(cw * dpr) || overlayCanvas.height !== Math.round(ch * dpr)) {
      overlayCanvas.width = Math.round(cw * dpr);
      overlayCanvas.height = Math.round(ch * dpr);
    }
    overlayCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
    overlayCtx.clearRect(0, 0, cw, ch);

    if (!showOverlay || !playheadMs) return;
    const rect = getVideoRenderRect(activeSlot, cw, ch);
    if (!rect) return;

    const hit = findEventAt(playheadMs, 2000);
    if (!hit) return;
    const anns = annotationsCache.get(hit.id);
    if (!anns || anns.length === 0) {
      ensureAnnotations(hit.id);
      return;
    }

    // 1. Draw trajectory trail up to playheadMs (break line on large time gap or camera movement).
    const trail = [];
    for (let i = 0; i < anns.length; i++) {
      const a = anns[i];
      if (a.ts_ms > playheadMs + 300) break;
      const cx = a.extra_json && typeof a.extra_json.cx === 'number' ? a.extra_json.cx : (a.x + a.w * 0.5);
      const cy = a.extra_json && typeof a.extra_json.cy === 'number' ? a.extra_json.cy : (a.y + a.h * 0.5);
      const moving = Boolean(a.extra_json && a.extra_json.camera_moving);
      trail.push({
        ts_ms: a.ts_ms,
        px: rect.x + cx * rect.w,
        py: rect.y + cy * rect.h,
        moving,
      });
    }

    if (trail.length >= 2) {
      overlayCtx.lineCap = 'round';
      overlayCtx.lineJoin = 'round';
      for (let i = 1; i < trail.length; i++) {
        const prev = trail[i - 1];
        const curr = trail[i];
        if (prev.moving || curr.moving || (curr.ts_ms - prev.ts_ms) > 4000) continue;
        const alpha = 0.22 + 0.72 * (i / trail.length);
        overlayCtx.strokeStyle = `rgba(240, 173, 94, ${alpha.toFixed(2)})`;
        overlayCtx.lineWidth = 2.5;
        overlayCtx.beginPath();
        overlayCtx.moveTo(prev.px, prev.py);
        overlayCtx.lineTo(curr.px, curr.py);
        overlayCtx.stroke();
      }
      const lastPt = trail[trail.length - 1];
      overlayCtx.fillStyle = '#f0ad5e';
      overlayCtx.beginPath();
      overlayCtx.arc(lastPt.px, lastPt.py, 4, 0, Math.PI * 2);
      overlayCtx.fill();
    }

    // 2. Find closest annotation near current playheadMs (within 1.2s) and draw bounding box.
    let best = null;
    let bestDiff = Infinity;
    for (let i = 0; i < anns.length; i++) {
      const diff = Math.abs(anns[i].ts_ms - playheadMs);
      if (diff < bestDiff) {
        bestDiff = diff;
        best = anns[i];
      }
    }
    if (!best || bestDiff > 1200) return;

    const bx = rect.x + best.x * rect.w;
    const by = rect.y + best.y * rect.h;
    const bw = best.w * rect.w;
    const bh = best.h * rect.h;

    overlayCtx.save();
    overlayCtx.strokeStyle = '#f0ad5e';
    overlayCtx.lineWidth = 2.2;
    overlayCtx.fillStyle = 'rgba(240, 173, 94, 0.10)';
    overlayCtx.fillRect(bx, by, bw, bh);
    overlayCtx.strokeRect(bx, by, bw, bh);

    const confPct = best.confidence != null ? ` ${Math.round(best.confidence * 100)}%` : '';
    const tagText = `${best.label}${confPct}`;
    overlayCtx.font = '600 12px -apple-system, BlinkMacSystemFont, sans-serif';
    const textW = overlayCtx.measureText(tagText).width;
    const tagH = 20;
    const tagW = textW + 10;
    const tagX = Math.max(rect.x, Math.min(rect.x + rect.w - tagW, bx));
    const tagY = by - tagH >= rect.y ? by - tagH : by;

    overlayCtx.fillStyle = 'rgba(240, 173, 94, 0.92)';
    overlayCtx.fillRect(tagX, tagY, tagW, tagH);
    overlayCtx.fillStyle = '#141312';
    overlayCtx.textBaseline = 'middle';
    overlayCtx.fillText(tagText, tagX + 5, tagY + tagH * 0.5);
    overlayCtx.restore();
  }

  function startOverlayLoop() {
    if (overlayRafId !== null) return;
    const tick = () => {
      if (activeSlot.paused || activeSlot.ended) {
        overlayRafId = null;
        drawOverlay();
        return;
      }
      if (currentIdx >= 0 && segments[currentIdx] && dragMode !== 'scrub') {
        const t = activeSlot.currentTime;
        if (Number.isFinite(t)) {
          playheadMs = segments[currentIdx].start_ms + Math.round(t * 1000);
          syncActiveEventCard();
          drawOverlay();
        }
      }
      overlayRafId = requestAnimationFrame(tick);
    };
    overlayRafId = requestAnimationFrame(tick);
  }

  async function loadEvents() {
    try {
      let url = '/api/events?limit=1000';
      if (segments.length > 0) {
        const from = segments[0].start_ms - 60 * 1000;
        const to = segments[segments.length - 1].end_ms + 60 * 1000;
        url += `&from=${from}&to=${to}`;
      }
      const res = await fetch(url, { cache: 'no-store' });
      if (!res.ok) return;
      const data = await res.json();
      events = Array.isArray(data.events) ? data.events : [];
      renderEventsList();
      syncActiveEventCard();
      drawTimeline();
      drawOverlay();
    } catch (_) {
      // Keep UI usable even if events endpoint fails transiently.
    }
  }

  function updateClockDisplays() {
    if (!playheadMs || segments.length === 0) {
      hudTime.textContent = '--:--:--';
      clockDisplay.textContent = '--:--:--';
      return;
    }
    const text = `${formatDate(playheadMs)} ${formatTime(playheadMs)}`;
    hudTime.textContent = text;
    clockDisplay.textContent = formatTime(playheadMs);
  }

  function buildSegments(rawList, segSecs) {
    const nominalMs = segSecs * 1000;
    const gapThreshold = nominalMs * 1.25;
    return rawList.map((raw, i) => {
      const next = rawList[i + 1];
      let endMs = raw.start_ms + nominalMs;
      if (next && next.start_ms > raw.start_ms && (next.start_ms - raw.start_ms) <= gapThreshold) {
        endMs = next.start_ms;
      }
      return {
        name: raw.name,
        start_ms: raw.start_ms,
        end_ms: endMs,
        size_bytes: raw.size_bytes,
        url: raw.url,
      };
    });
  }

  function findSegmentAt(ms) {
    if (segments.length === 0) return -1;
    let lo = 0;
    let hi = segments.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const seg = segments[mid];
      if (ms < seg.start_ms) {
        hi = mid - 1;
      } else if (ms >= seg.end_ms) {
        lo = mid + 1;
      } else {
        return mid;
      }
    }
    return -1;
  }

  // Find segment containing ms, or nearest next segment (or last segment if past end).
  function resolveTarget(ms) {
    if (segments.length === 0) return null;
    const exact = findSegmentAt(ms);
    if (exact >= 0) {
      return { idx: exact, ms };
    }
    for (let i = 0; i < segments.length; i++) {
      if (segments[i].start_ms >= ms) {
        return { idx: i, ms: segments[i].start_ms };
      }
    }
    const last = segments.length - 1;
    return { idx: last, ms: Math.max(segments[last].start_ms, segments[last].end_ms - 5000) };
  }

  function preloadNext(idx) {
    const nextIdx = idx + 1;
    if (nextIdx >= segments.length) {
      preloadedIdx = -1;
      return;
    }
    if (preloadedIdx === nextIdx) return;
    preloadedIdx = nextIdx;
    const seg = segments[nextIdx];
    if (MediaSourceCtor) {
      loadSegmentMse(standbySlot, seg, 0, { isActive: false, gen: seekGeneration, autoPlay: false });
    } else {
      loadSegmentFallback(standbySlot, seg, 0, { isActive: false, gen: seekGeneration, autoPlay: false });
    }
  }

  function swapToStandby(targetIdx, offsetSec, autoPlay) {
    const prev = activeSlot;
    activeSlot = standbySlot;
    standbySlot = prev;
    currentIdx = targetIdx;
    preloadedIdx = -1;

    activeSlot.playbackRate = playbackRate;
    if (offsetSec > 0.05) {
      activeSlot.currentTime = clampToBuffered(activeSlot, offsetSec);
    } else {
      activeSlot.currentTime = activeSlot.buffered.length > 0 ? activeSlot.buffered.start(0) : 0;
    }
    activeSlot.classList.add('active');
    activeSlot.classList.remove('standby');
    standbySlot.classList.add('standby');
    standbySlot.classList.remove('active');
    resetSlotStream(standbySlot);

    if (autoPlay) {
      activeSlot.play().catch(() => {
        wantPlaying = false;
        updatePlayButton();
      });
    }
    setOverlay(false);
    updatePlayButton();
  }

  function seekToMs(targetMs, autoPlay = wantPlaying) {
    const resolved = resolveTarget(targetMs);
    if (!resolved) return;

    const seg = segments[resolved.idx];
    const offsetSec = Math.max(0, (resolved.ms - seg.start_ms) / 1000);
    playheadMs = resolved.ms;
    wantPlaying = autoPlay;
    updateClockDisplays();
    syncActiveEventCard();
    ensurePlayheadVisible();
    drawTimeline();
    drawOverlay();

    // Fast path: seeking inside already-buffered range of the currently loaded segment.
    if (resolved.idx === currentIdx && activeSlot.readyState >= 1 && isBufferedAt(activeSlot, offsetSec)) {
      const clamped = clampToBuffered(activeSlot, offsetSec);
      activeSlot.currentTime = clamped;
      activeSlot.playbackRate = playbackRate;
      if (autoPlay) {
        activeSlot.play().catch(() => {});
      } else {
        activeSlot.pause();
      }
      updatePlayButton();
      return;
    }

    // Fast path: jumping into already-buffered range of preloaded next segment.
    if (resolved.idx === preloadedIdx && standbySlot.readyState >= 2 && isBufferedAt(standbySlot, offsetSec)) {
      swapToStandby(resolved.idx, offsetSec, autoPlay);
      return;
    }

    // Standard load path: cancel any in-flight standby preload so the tunnel gives full bandwidth to the seek.
    const gen = ++seekGeneration;
    currentIdx = resolved.idx;
    if (preloadedIdx >= 0) {
      preloadedIdx = -1;
      resetSlotStream(standbySlot);
    }
    setOverlay(true, '加载中', true);

    if (MediaSourceCtor) {
      loadSegmentMse(activeSlot, seg, offsetSec, { isActive: true, gen, autoPlay });
    } else {
      loadSegmentFallback(activeSlot, seg, offsetSec, { isActive: true, gen, autoPlay });
    }
  }

  function handleSegmentEnded(slot) {
    if (slot !== activeSlot) return;
    if (currentIdx < 0 || currentIdx >= segments.length - 1) {
      wantPlaying = false;
      updatePlayButton();
      showToast('已播到最新位置');
      return;
    }
    const nextIdx = currentIdx + 1;
    playheadMs = segments[nextIdx].start_ms;
    updateClockDisplays();
    ensurePlayheadVisible();
    drawTimeline();

    if (preloadedIdx === nextIdx && standbySlot.readyState >= 2) {
      swapToStandby(nextIdx, 0, true);
    } else {
      seekToMs(segments[nextIdx].start_ms, true);
    }
  }

  function bindVideoEvents(slot) {
    slot.addEventListener('timeupdate', () => {
      if (slot !== activeSlot || currentIdx < 0 || dragMode === 'scrub') return;
      const seg = segments[currentIdx];
      if (!seg) return;
      const t = slot.currentTime;
      if (Number.isFinite(t)) {
        playheadMs = seg.start_ms + Math.round(t * 1000);
        updateClockDisplays();
        syncActiveEventCard();
        ensurePlayheadVisible();
        drawTimeline();
        drawOverlay();
        if (Number.isFinite(slot.duration) && slot.duration - t <= PRELOAD_LEAD_SECS) {
          preloadNext(currentIdx);
        }
      }
    });

    slot.addEventListener('play', () => {
      if (slot === activeSlot) {
        wantPlaying = true;
        updatePlayButton();
        startOverlayLoop();
      }
    });

    slot.addEventListener('pause', () => {
      if (slot === activeSlot) {
        updatePlayButton();
        drawOverlay();
      }
    });

    slot.addEventListener('loadeddata', () => {
      if (slot === activeSlot) {
        drawOverlay();
      }
    });

    slot.addEventListener('ended', () => handleSegmentEnded(slot));

    slot.addEventListener('error', () => {
      if (slot !== activeSlot || !slot.getAttribute('src')) return;
      setOverlay(false);
      showToast('画面加载失败，请刷新', true);
    });
  }

  bindVideoEvents(playerA);
  bindVideoEvents(playerB);

  // Timeline coordinate helpers
  function msToX(ms) {
    const w = timelineWrap.clientWidth || 1;
    return ((ms - viewStartMs) / (viewEndMs - viewStartMs)) * w;
  }

  function xToMs(x) {
    const w = timelineWrap.clientWidth || 1;
    return viewStartMs + (x / w) * (viewEndMs - viewStartMs);
  }

  function setViewSpan(spanMs, anchorMs = playheadMs || viewEndMs) {
    const clamped = Math.max(MIN_SPAN_MS, Math.min(MAX_SPAN_MS, spanMs));
    const ratio = (anchorMs - viewStartMs) / (viewEndMs - viewStartMs);
    const safeRatio = Number.isFinite(ratio) && ratio >= 0 && ratio <= 1 ? ratio : 0.7;
    viewSpanMs = clamped;
    viewStartMs = anchorMs - viewSpanMs * safeRatio;
    viewEndMs = viewStartMs + viewSpanMs;
    syncZoomButtons();
    drawTimeline();
  }

  function syncZoomButtons() {
    zoomBtns.forEach((btn) => {
      const span = Number(btn.dataset.span);
      btn.classList.toggle('active', Math.abs(span - viewSpanMs) < 1000);
    });
  }

  function ensurePlayheadVisible() {
    if (!playheadMs) return;
    const margin = viewSpanMs * 0.08;
    if (playheadMs > viewEndMs - margin) {
      viewStartMs = playheadMs - viewSpanMs * 0.2;
      viewEndMs = viewStartMs + viewSpanMs;
    } else if (playheadMs < viewStartMs + margin) {
      viewStartMs = playheadMs - viewSpanMs * 0.8;
      viewEndMs = viewStartMs + viewSpanMs;
    }
  }

  function pickTickStep(spanMs) {
    if (spanMs <= 15 * 60 * 1000) return 60 * 1000;          // 1m
    if (spanMs <= 45 * 60 * 1000) return 5 * 60 * 1000;      // 5m
    if (spanMs <= 2 * 3600 * 1000) return 10 * 60 * 1000;    // 10m
    if (spanMs <= 5 * 3600 * 1000) return 30 * 60 * 1000;    // 30m
    return 60 * 60 * 1000;                                   // 1h
  }

  function drawTimeline() {
    const dpr = window.devicePixelRatio || 1;
    const w = timelineWrap.clientWidth;
    const h = timelineWrap.clientHeight;
    if (w <= 0 || h <= 0) return;

    if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    // Background
    ctx.fillStyle = '#171513';
    ctx.fillRect(0, 0, w, h);

    // Track rail
    const trackTop = 34;
    const trackHeight = 28;
    ctx.fillStyle = '#211e1b';
    ctx.fillRect(0, trackTop, w, trackHeight);

    // Recorded coverage bands (continuous merged visual)
    ctx.fillStyle = 'rgba(183, 223, 200, 0.34)';
    for (let i = 0; i < segments.length; i++) {
      const seg = segments[i];
      if (seg.end_ms < viewStartMs || seg.start_ms > viewEndMs) continue;
      const x1 = Math.max(0, msToX(seg.start_ms));
      const x2 = Math.min(w, msToX(seg.end_ms));
      const bw = Math.max(1.5, x2 - x1);
      ctx.fillRect(x1, trackTop, bw, trackHeight);
    }

    // Subtle top highlight on recorded track
    ctx.fillStyle = 'rgba(183, 223, 200, 0.65)';
    for (let i = 0; i < segments.length; i++) {
      const seg = segments[i];
      if (seg.end_ms < viewStartMs || seg.start_ms > viewEndMs) continue;
      const x1 = Math.max(0, msToX(seg.start_ms));
      const x2 = Math.min(w, msToX(seg.end_ms));
      ctx.fillRect(x1, trackTop, Math.max(1.5, x2 - x1), 2);
    }

    // Cat presence event highlights on timeline
    for (let i = 0; i < events.length; i++) {
      const ev = events[i];
      const evEnd = eventEndMs(ev);
      if (evEnd < viewStartMs || ev.start_ms > viewEndMs) continue;
      const x1 = Math.max(0, msToX(ev.start_ms));
      const x2 = Math.min(w, msToX(evEnd));
      const bw = Math.max(4, x2 - x1);
      const isSelected = ev.id === activeEventId;
      ctx.fillStyle = isSelected ? 'rgba(240, 173, 94, 0.85)' : 'rgba(240, 173, 94, 0.58)';
      ctx.fillRect(x1, trackTop + 3, bw, trackHeight - 6);
      ctx.fillStyle = '#f6c882';
      ctx.fillRect(x1, trackTop, bw, 3);
    }

    // Time ticks & labels
    const step = pickTickStep(viewSpanMs);
    const firstTick = Math.ceil(viewStartMs / step) * step;
    ctx.strokeStyle = 'rgba(152, 145, 134, 0.25)';
    ctx.fillStyle = '#8b8479';
    ctx.font = '11px -apple-system, BlinkMacSystemFont, sans-serif';
    ctx.textAlign = 'center';
    ctx.lineWidth = 1;

    for (let t = firstTick; t <= viewEndMs; t += step) {
      const x = Math.round(msToX(t)) + 0.5;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, 10);
      ctx.moveTo(x, trackTop + trackHeight);
      ctx.lineTo(x, trackTop + trackHeight + 6);
      ctx.stroke();
      ctx.fillText(formatHM(t), x, 24);
    }

    // Hover hairline
    if (hoverX !== null && hoverX >= 0 && hoverX <= w) {
      ctx.save();
      ctx.strokeStyle = 'rgba(236, 233, 227, 0.45)';
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(Math.round(hoverX) + 0.5, 0);
      ctx.lineTo(Math.round(hoverX) + 0.5, h);
      ctx.stroke();
      ctx.restore();
    }

    // Playhead indicator
    if (playheadMs >= viewStartMs && playheadMs <= viewEndMs) {
      const px = Math.round(msToX(playheadMs)) + 0.5;
      ctx.strokeStyle = '#e2b974';
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(px, 0);
      ctx.lineTo(px, h);
      ctx.stroke();

      ctx.fillStyle = '#e2b974';
      ctx.beginPath();
      ctx.moveTo(px - 5, 0);
      ctx.lineTo(px + 5, 0);
      ctx.lineTo(px, 7);
      ctx.closePath();
      ctx.fill();
    }
  }

  function updateHoverTip(clientX) {
    const rect = timelineWrap.getBoundingClientRect();
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    hoverX = x;
    const ms = xToMs(x);
    const hasVideo = findSegmentAt(ms) >= 0;
    const hitEvent = findEventAt(ms, 1000);
    if (hitEvent) {
      const label = (hitEvent.meta_json && hitEvent.meta_json.summary) || '猫咪出没';
      hoverTip.textContent = `${formatTime(ms)} · ${label}`;
    } else {
      hoverTip.textContent = hasVideo ? formatTime(ms) : `${formatTime(ms)} · 无录像`;
    }
    hoverTip.classList.toggle('empty', !hasVideo && !hitEvent);
    const clampedLeft = Math.max(44, Math.min(rect.width - 44, x));
    hoverTip.style.left = `${clampedLeft}px`;
    hoverTip.hidden = false;
    drawTimeline();
  }

  // Timeline mouse & pointer interactions
  timelineWrap.addEventListener('pointerdown', (e) => {
    if (segments.length === 0) return;
    timelineWrap.setPointerCapture(e.pointerId);
    const rect = timelineWrap.getBoundingClientRect();
    dragStartX = e.clientX - rect.left;
    dragStartViewStart = viewStartMs;
    if (e.button === 2 || e.shiftKey) {
      dragMode = 'pan';
      timelineWrap.classList.add('dragging');
    } else {
      dragMode = 'scrub';
      playheadMs = xToMs(dragStartX);
      updateClockDisplays();
      drawTimeline();
    }
  });

  timelineWrap.addEventListener('pointermove', (e) => {
    const rect = timelineWrap.getBoundingClientRect();
    const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
    if (dragMode === 'pan') {
      const dx = x - dragStartX;
      const dMs = (dx / (rect.width || 1)) * viewSpanMs;
      viewStartMs = dragStartViewStart - dMs;
      viewEndMs = viewStartMs + viewSpanMs;
      drawTimeline();
      return;
    }
    if (dragMode === 'scrub') {
      playheadMs = xToMs(x);
      updateClockDisplays();
      updateHoverTip(e.clientX);
      return;
    }
    updateHoverTip(e.clientX);
  });

  timelineWrap.addEventListener('pointerup', (e) => {
    if (!dragMode) return;
    const mode = dragMode;
    dragMode = null;
    timelineWrap.classList.remove('dragging');
    if (mode === 'scrub') {
      const rect = timelineWrap.getBoundingClientRect();
      const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
      seekToMs(xToMs(x), wantPlaying || true);
    }
  });

  timelineWrap.addEventListener('pointerleave', () => {
    if (!dragMode) {
      hoverX = null;
      hoverTip.hidden = true;
      drawTimeline();
    }
  });

  timelineWrap.addEventListener('contextmenu', (e) => e.preventDefault());

  timelineWrap.addEventListener('wheel', (e) => {
    e.preventDefault();
    const rect = timelineWrap.getBoundingClientRect();
    const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
    // Horizontal scroll pans; vertical scroll zooms around cursor.
    if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      const dMs = (e.deltaX / (rect.width || 1)) * viewSpanMs;
      viewStartMs += dMs;
      viewEndMs += dMs;
      drawTimeline();
    } else {
      const anchorMs = xToMs(x);
      const factor = e.deltaY > 0 ? 1.25 : 0.8;
      setViewSpan(viewSpanMs * factor, anchorMs);
    }
  }, { passive: false });

  // Day selector
  function populateDays() {
    const days = Array.from(new Set(segments.map((s) => formatDate(s.start_ms))));
    if (days.length <= 1) {
      daySelect.hidden = true;
      dayLabel.textContent = days[0] || '';
      return;
    }
    dayLabel.textContent = '';
    daySelect.hidden = false;
    const prev = daySelect.value;
    daySelect.innerHTML = '';
    days.forEach((day) => {
      const opt = document.createElement('option');
      opt.value = day;
      opt.textContent = day;
      daySelect.appendChild(opt);
    });
    daySelect.value = days.includes(prev) ? prev : days[days.length - 1];
  }

  daySelect.addEventListener('change', () => {
    const targetDay = daySelect.value;
    const seg = segments.find((s) => formatDate(s.start_ms) === targetDay);
    if (seg) {
      viewStartMs = seg.start_ms - viewSpanMs * 0.1;
      viewEndMs = viewStartMs + viewSpanMs;
      seekToMs(seg.start_ms, true);
    }
  });

  // Load recordings metadata
  async function loadRecordings(isInitial = false) {
    refreshBtn.disabled = true;
    try {
      const res = await fetch('/api/recordings', { cache: 'no-store' });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      segmentSecs = data.segment_secs || 60;
      const raw = Array.isArray(data.segments) ? data.segments : [];
      segments = buildSegments(raw, segmentSecs);

      storagePill.textContent = `${data.retention_hours || 12}h 循环 · 剩余 ${formatBytes(data.available_disk_bytes)}`;
      storagePill.title = `已用 ${formatBytes(data.total_bytes)} / 上限 ${formatBytes(data.max_bytes)}`;
      populateDays();

      if (segments.length === 0) {
        setControlsEnabled(false);
        setOverlay(true, '暂无录像', false);
        drawTimeline();
        return;
      }

      setControlsEnabled(true);
      if (isInitial || currentIdx < 0) {
        const last = segments[segments.length - 1];
        const first = segments[0];
        const totalCovered = last.end_ms - first.start_ms;
        // Fit initial viewport sensibly around available footage.
        viewSpanMs = totalCovered < 15 * 60 * 1000 ? 15 * 60 * 1000 : 3600 * 1000;
        viewEndMs = last.end_ms + viewSpanMs * 0.08;
        viewStartMs = viewEndMs - viewSpanMs;
        syncZoomButtons();

        // Start near the latest completed segment.
        const initialSeg = segments.length > 1 ? segments[segments.length - 2] : last;
        seekToMs(initialSeg.start_ms, false);
      } else {
        // Re-align currentIdx if older segments were rotated out.
        const activeUrl = slotStreams.get(activeSlot)?.segUrl || activeSlot.getAttribute('src');
        currentIdx = segments.findIndex((s) => s.url === activeUrl);
        drawTimeline();
      }
      annotationsCache.clear();
      await loadEvents();
    } catch (err) {
      setOverlay(true, `无法获取录像（${err.message}）`, false);
    } finally {
      refreshBtn.disabled = false;
    }
  }

  // Controls
  function togglePlay() {
    if (segments.length === 0) return;
    if (activeSlot.paused || activeSlot.ended) {
      wantPlaying = true;
      if (activeSlot.ended) {
        seekToMs(segments[0].start_ms, true);
      } else {
        activeSlot.play().catch(() => {});
      }
    } else {
      wantPlaying = false;
      activeSlot.pause();
    }
    updatePlayButton();
  }

  function stepSeconds(deltaSec) {
    if (!playheadMs || segments.length === 0) return;
    seekToMs(playheadMs + deltaSec * 1000, wantPlaying);
  }

  function toggleFullscreen() {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      videoStage.requestFullscreen().catch(() => {});
    }
  }

  function captureSnapshot() {
    if (!activeSlot.videoWidth || !activeSlot.videoHeight) {
      showToast('画面尚未就绪', true);
      return;
    }
    const c = document.createElement('canvas');
    c.width = activeSlot.videoWidth;
    c.height = activeSlot.videoHeight;
    c.getContext('2d').drawImage(activeSlot, 0, 0);
    c.toBlob((blob) => {
      if (!blob) return;
      const a = document.createElement('a');
      const stamp = `${formatDate(playheadMs)}_${formatTime(playheadMs).replace(/:/g, '-')}`;
      a.href = URL.createObjectURL(blob);
      a.download = `snapshot_${stamp}.png`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(a.href), 2000);
      showToast('已保存截图');
    }, 'image/png');
  }

  function downloadCurrentClip() {
    if (currentIdx < 0 || !segments[currentIdx]) return;
    const seg = segments[currentIdx];
    const a = document.createElement('a');
    a.href = seg.url;
    a.download = seg.name;
    a.click();
  }

  playBtn.addEventListener('click', togglePlay);
  backBtn.addEventListener('click', () => stepSeconds(-10));
  fwdBtn.addEventListener('click', () => stepSeconds(10));
  latestBtn.addEventListener('click', () => {
    if (segments.length === 0) return;
    const last = segments[segments.length - 1];
    const target = Math.max(last.start_ms, last.end_ms - 10 * 1000);
    viewEndMs = last.end_ms + viewSpanMs * 0.08;
    viewStartMs = viewEndMs - viewSpanMs;
    seekToMs(target, true);
  });
  rateSelect.addEventListener('change', () => {
    playbackRate = Number(rateSelect.value) || 1;
    activeSlot.playbackRate = playbackRate;
    standbySlot.playbackRate = playbackRate;
  });
  refreshBtn.addEventListener('click', () => loadRecordings(false));
  snapshotBtn.addEventListener('click', captureSnapshot);
  downloadBtn.addEventListener('click', downloadCurrentClip);
  fsBtn.addEventListener('click', toggleFullscreen);

  zoomBtns.forEach((btn) => {
    btn.addEventListener('click', () => {
      setViewSpan(Number(btn.dataset.span));
    });
  });

  videoStage.addEventListener('click', togglePlay);
  videoStage.addEventListener('dblclick', toggleFullscreen);

  window.addEventListener('keydown', (e) => {
    if (e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'SELECT')) return;
    if (e.code === 'Space') {
      e.preventDefault();
      togglePlay();
    } else if (e.code === 'ArrowLeft') {
      e.preventDefault();
      stepSeconds(e.shiftKey ? -60 : -5);
    } else if (e.code === 'ArrowRight') {
      e.preventDefault();
      stepSeconds(e.shiftKey ? 60 : 5);
    } else if (e.key === 'f' || e.key === 'F') {
      e.preventDefault();
      toggleFullscreen();
    }
  });

  overlayToggleBtn.addEventListener('click', () => {
    showOverlay = !showOverlay;
    overlayToggleBtn.classList.toggle('active', showOverlay);
    drawOverlay();
  });

  eventsToggleBtn.addEventListener('click', () => {
    showEventsPanel = !showEventsPanel;
    eventsPanel.hidden = !showEventsPanel;
    eventsToggleBtn.classList.toggle('active', showEventsPanel);
    drawTimeline();
    drawOverlay();
  });

  window.addEventListener('resize', () => {
    drawTimeline();
    drawOverlay();
  });

  loadRecordings(true);
})();
