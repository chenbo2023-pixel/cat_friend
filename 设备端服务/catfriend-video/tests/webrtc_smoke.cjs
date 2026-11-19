#!/usr/bin/env node
"use strict";

// Real Chromium receives and decodes WebRTC. This supplements the mocked UI tests.
// npm install --prefix /tmp/catfriend-browser --no-save playwright
// CATFRIEND_PLAYWRIGHT=/tmp/catfriend-browser/node_modules/playwright node tests/webrtc_smoke.cjs [URL]
const assert = require("node:assert/strict");
const { chromium } = require(process.env.CATFRIEND_PLAYWRIGHT || "playwright");
const base = process.argv[2] || "http://127.0.0.1:8090";
const duration = Number(process.env.CATFRIEND_SMOKE_SECONDS || 10);

async function waitUntil(check, seconds = 15) {
  const until = Date.now() + seconds * 1000;
  while (Date.now() < until) {
    if (await check()) return;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error("Timed out waiting for verification");
}

(async () => {
  const browser = await chromium.launch({ channel: "chromium", headless: true });
  try {
    const page = await browser.newPage();
    const errors = [];
    const requests = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      if (request.url().includes("/api/whep")) requests.push(request.method());
    });
    const openedAt = Date.now();
    await page.goto(base, { waitUntil: "domcontentloaded" });
    await page.waitForFunction(() => {
      const video = document.querySelector("video");
      return video && video.videoWidth > 0 &&
        video.getVideoPlaybackQuality().totalVideoFrames > 0;
    }, null, { timeout: 30000 });
    const firstFrameSeconds = (Date.now() - openedAt) / 1000;
    await page.waitForFunction(() => {
      const video = document.querySelector("video");
      return video && video.videoWidth > 0 &&
        video.getVideoPlaybackQuality().totalVideoFrames > 10;
    }, null, { timeout: 30000 });
    const start = await page.evaluate(() => {
      const video = document.querySelector("video");
      return { frames: video.getVideoPlaybackQuality().totalVideoFrames, width: video.videoWidth, height: video.videoHeight };
    });
    const clock = Date.now();
    await new Promise((resolve) => setTimeout(resolve, duration * 1000));
    const end = await page.evaluate(() => {
      const video = document.querySelector("video");
      return { frames: video.getVideoPlaybackQuality().totalVideoFrames, width: video.videoWidth, height: video.videoHeight };
    });
    const fps = (end.frames - start.frames) / ((Date.now() - clock) / 1000);
    assert(fps > 5, `Decoded frame rate too low: ${fps}`);
    assert.equal(start.width, 1280);
    assert.equal(start.height, 720);
    const downloadReady = page.waitForEvent("download");
    await page.locator("#snapshot-button").click();
    const screenshot = await downloadReady;
    assert.match(screenshot.suggestedFilename(), /^catfriend-\d+\.png$/);
    await screenshot.delete();
    await page.evaluate(() => window.dispatchEvent(new Event("pagehide")));
    await waitUntil(async () => {
      const state = await (await fetch(`${base}/api/status`)).json();
      return state.viewers === 0;
    });
    await page.evaluate(() => window.dispatchEvent(new Event("pageshow")));
    await page.waitForFunction(() => {
      const video = document.querySelector("video");
      return video && video.getVideoPlaybackQuality().totalVideoFrames > 10 && video.srcObject;
    }, null, { timeout: 30000 });
    await page.reload({ waitUntil: "domcontentloaded" });
    await page.waitForFunction(() => {
      const video = document.querySelector("video");
      return video && video.getVideoPlaybackQuality().totalVideoFrames > 10;
    }, null, { timeout: 30000 });
    await page.close();
    await waitUntil(async () => {
      const state = await (await fetch(`${base}/api/status`)).json();
      return state.viewers === 0;
    });
    const forbidden = await fetch(`${base}/api/whep`, {
      method: "POST", headers: { Origin: "https://example.com", "Content-Type": "application/sdp" },
      body: "v=0\r\n",
    });
    assert.equal(forbidden.status, 403);
    assert.deepEqual(errors, []);
    assert(requests.includes("POST"));
    assert(requests.includes("DELETE"));
    console.log(JSON.stringify({ result: "passed", width: end.width, height: end.height,
      decoded_fps: Number(fps.toFixed(2)), first_frame_seconds: firstFrameSeconds,
      screenshot: "passed", duration_seconds: duration, requests }, null, 2));
  } finally {
    await browser.close();
  }
})().catch((error) => { console.error(error); process.exitCode = 1; });