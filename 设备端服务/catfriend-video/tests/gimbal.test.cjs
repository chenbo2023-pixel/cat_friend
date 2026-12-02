"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const script = fs.readFileSync(path.join(__dirname, "../static/gimbal.js"), "utf8");
const flush = () => new Promise((resolve) => setImmediate(resolve));

function harness() {
  const requests = [];
  const timers = new Map();
  let timerId = 0;
  let gestureId = 0;
  const elements = new Map();
  for (const name of ["panel", "left", "right", "up", "down", "status", "pan", "tilt", "refresh"]) {
    elements.set(`gimbal-${name}`, {
      textContent: "", dataset: {}, disabled: true,
      addEventListener(type, handler) { this[type] = handler; },
      setPointerCapture() {},
    });
  }
  vm.runInNewContext(script, {
    AbortController,
    crypto: { getRandomValues: (array) => { array[0] = ++gestureId; return array; } },
    setTimeout(callback, ms) { const id = ++timerId; timers.set(id, { callback, ms }); return id; },
    clearTimeout: (id) => timers.delete(id),
    document: { getElementById: (id) => elements.get(id), addEventListener() {} },
    window: { addEventListener() {} },
    fetch: (url, options) => new Promise((resolve) => {
      requests.push({
        url, options, body: options.body ? JSON.parse(options.body) : null,
        respond(result, ok = true) { resolve({ ok, json: async () => result }); },
      });
    }),
  });
  function element(name) { return elements.get(`gimbal-${name}`); }
  return {
    requests, timers, element,
    event(name, type) { element(name)[type]({ button: 0, isPrimary: true, pointerId: 1 }); },
    async ready() {
      requests[0].respond({ status: "ok", actual: { pan: 10, tilt: 5 }, limits: {} });
      await flush();
    },
  };
}

test("holding sends one start, renews without reading positions, and stops on release", async () => {
  const h = harness();
  await h.ready();
  h.event("right", "pointerdown");
  await flush();
  assert.deepEqual(h.requests[1].body, { action: "start", id: 1, direction: "right" });
  h.requests[1].respond({ status: "jogging" });
  await flush();
  const renew = [...h.timers.values()].find(({ ms }) => ms === 240);
  const renewed = renew.callback();
  assert.deepEqual(h.requests[2].body, { action: "keep_alive", id: 1 });
  h.requests[2].respond({ status: "jogging" });
  await renewed;
  h.event("right", "pointerup");
  await flush();
  assert.deepEqual(h.requests[3].body, { action: "stop", id: 1 });
  assert.equal(h.requests[3].options.keepalive, true);
  h.requests[3].respond({ status: "stopped" });
  await flush();
  assert.equal(h.requests[4].url, "/api/gimbal");
});

test("release during startup stops the old direction before starting a new one", async () => {
  const h = harness();
  await h.ready();
  h.event("right", "pointerdown");
  await flush();
  h.event("right", "pointercancel");
  h.event("left", "pointerdown");
  assert.equal(h.requests.length, 2);
  h.requests[1].respond({ status: "jogging" });
  await flush();
  assert.deepEqual(h.requests[2].body, { action: "stop", id: 1 });
  h.requests[2].respond({ status: "stopped" });
  await flush();
  assert.deepEqual(h.requests[3].body, { action: "start", id: 2, direction: "left" });
});