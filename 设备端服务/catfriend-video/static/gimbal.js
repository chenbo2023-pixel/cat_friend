(() => {
  "use strict";

  if (!document.getElementById("gimbal-panel")) return;
  const status = document.getElementById("gimbal-status");
  const pan = document.getElementById("gimbal-pan");
  const tilt = document.getElementById("gimbal-tilt");
  const refresh = document.getElementById("gimbal-refresh");
  const directions = ["left", "right", "up", "down"];
  const buttons = directions.map((name) => document.getElementById(`gimbal-${name}`));
  let pressed;
  let reading = false;
  let stopping = Promise.resolve();

  function show(label, tone) {
    status.textContent = label;
    status.dataset.tone = tone;
  }

  async function readPosition() {
    if (pressed || reading) return;
    reading = true;
    refresh.disabled = true;
    try {
      const response = await fetch("/api/gimbal", { cache: "no-store" });
      const result = await response.json();
      if (pressed) return;
      if (result.limits) buttons.forEach((button) => { button.disabled = false; });
      if (result.status === "ok" && result.actual) {
        pan.textContent = String(result.actual.pan);
        tilt.textContent = String(result.actual.tilt);
        show("就绪", "good");
      } else {
        show(result.status === "disabled" ? "云台未启用" : "暂未读到位置", "bad");
      }
    } catch {
      if (!pressed) show("暂未读到位置", "bad");
    } finally {
      reading = false;
      refresh.disabled = Boolean(pressed);
    }
  }

  async function command(hold, action, expected) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 1800);
    const body = { action, id: hold.id };
    if (action === "start") body.direction = hold.direction;
    try {
      const response = await fetch("/api/gimbal/jog", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Catfriend-Control": "1" },
        body: JSON.stringify(body),
        signal: controller.signal,
        keepalive: action === "stop",
      });
      const result = await response.json();
      if (!response.ok || result.status !== expected) throw new Error("gimbal command failed");
    } finally {
      clearTimeout(timer);
    }
  }

  function renew(hold) {
    if (pressed !== hold) return;
    hold.timer = setTimeout(async () => {
      if (pressed !== hold) return;
      try {
        await command(hold, "keep_alive", "jogging");
        renew(hold);
      } catch {
        if (pressed === hold) finish("云台连接中断");
      }
    }, 240);
  }

  function start(button, direction, pointer) {
    if (pressed || button.disabled) return;
    const [id] = crypto.getRandomValues(new Uint32Array(1));
    const hold = { button, direction, pointer, id };
    pressed = hold;
    button.dataset.pressed = "true";
    refresh.disabled = true;
    show("正在转动", "waiting");
    hold.start = stopping.then(async () => {
      if (pressed !== hold) return;
      hold.started = true;
      await command(hold, "start", "jogging");
      renew(hold);
    });
    hold.start.catch(() => {
      if (pressed === hold) finish("云台未能开始转动");
    });
    return hold;
  }

  function finish(error) {
    const hold = pressed;
    if (!hold) return;
    pressed = null;
    clearTimeout(hold.timer);
    hold.button.dataset.pressed = "false";
    stopping = hold.start.catch(() => {}).then(async () => {
      if (hold.started) await command(hold, "stop", "stopped");
      if (pressed) return;
      if (error) {
        show(error, "bad");
        refresh.disabled = false;
      } else {
        readPosition();
      }
    }).catch(() => {
      if (pressed) return;
      show("正在等待设备停止", "bad");
      refresh.disabled = false;
    });
  }

  for (const [index, button] of buttons.entries()) {
    const direction = directions[index];
    button.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || !event.isPrimary || pressed) return;
      button.setPointerCapture(event.pointerId);
      start(button, direction, event.pointerId);
    });
    for (const type of ["pointerup", "pointercancel", "lostpointercapture"]) {
      button.addEventListener(type, (event) => {
        if (pressed?.button === button && pressed.pointer === event.pointerId) finish();
      });
    }
    button.addEventListener("contextmenu", (event) => event.preventDefault());
    button.addEventListener("keydown", (event) => {
      if (event.key !== " " && event.key !== "Enter") return;
      event.preventDefault();
      if (!event.repeat) start(button, direction, event.key);
    });
    button.addEventListener("keyup", (event) => {
      if (pressed?.button === button && pressed.pointer === event.key) finish();
    });
    button.addEventListener("blur", () => {
      if (pressed?.button === button && typeof pressed.pointer === "string") finish();
    });
    button.addEventListener("click", (event) => {
      if (event.detail !== 0 || event.pointerType) return;
      const hold = start(button, direction);
      if (hold) setTimeout(() => { if (pressed === hold) finish(); }, 180);
    });
  }
  refresh.addEventListener("click", readPosition);
  window.addEventListener("blur", () => finish());
  window.addEventListener("pagehide", () => finish());
  document.addEventListener("visibilitychange", () => { if (document.hidden) finish(); });
  readPosition();
})();