"use strict";

// Runs the production WebRTC page with a test camera and a simulated UART CLI.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join, resolve } = require("node:path");
const { chromium } = require(process.env.CATFRIEND_PLAYWRIGHT || "playwright");

const base = "http://127.0.0.1:18090";
const api = `${base}/api/gimbal`;
const mediamtx = process.env.CATFRIEND_MEDIAMTX;
assert(mediamtx, "Set CATFRIEND_MEDIAMTX to the MediaMTX executable");
const dir = mkdtempSync(join(tmpdir(), "catfriend-gimbal-browser-"));
const cli = join(dir, "fake-gimbal");
const config = join(dir, "test.toml");

writeFileSync(cli, `#!/bin/sh
case "$*" in
  *status)
    if [ -f "$0.goal" ]; then cat "$0.goal"; else echo '{"status":"ok","actual":{"pan":10,"tilt":5}}'; fi ;;
  *stop)
    echo stop >> "$0.commands"
    echo '{"status":"stopped","actual":null,"target":null}' ;;
  *jog*)
    printf '%s\\n' "$*" >> "$0.commands"
    echo '{"status":"sent","actual":null,"target":{"pan":20,"tilt":5}}' ;;
  *aim*)
    for arg in "$@"; do
      case "$arg" in --pan=*) pan=\${arg#*=} ;; --tilt=*) tilt=\${arg#*=} ;; esac
    done
    printf '{"status":"ok","actual":{"pan":%s,"tilt":%s}}\\n' "$pan" "$tilt" > "$0.goal"
    printf '{"status":"sent","actual":null,"target":{"pan":%s,"tilt":%s}}\\n' "$pan" "$tilt" ;;
  *) exit 1 ;;
esac
`);
chmodSync(cli, 0o700);
writeFileSync(config, `mode = "webrtc"
[server]
listen = "127.0.0.1:18090"
[capture]
source = "test_pattern"
width = 320
height = 240
fps = 15
[media]
mediamtx_binary = ${JSON.stringify(mediamtx)}
rtsp_port = 18554
whep_port = 18889
api_port = 19997
udp_port = 18189
[gimbal]
binary = ${JSON.stringify(cli)}
port = "/not-a-real-serial-port"
pan_range = [-20, 20]
tilt_range = [-20, 20]
step_deg = 3
speed = 5
acceleration = 2
jog_speed = 600
`);

const child = spawn(resolve(process.argv[2] || "target/debug/catfriend-video"),
  ["--config", config], { env: { ...process.env, TMPDIR: dir }, stdio: ["ignore", "inherit", "inherit"] });
let startError;
const exited = new Promise((done) => {
  child.on("error", (error) => { startError = error; });
  child.on("close", done);
});
const post = (origin) => fetch(`${api}/aim`, {
  method: "POST",
  headers: { "Content-Type": "application/json", Origin: origin, "X-Catfriend-Control": "1" },
  body: JSON.stringify({ pan: 200, tilt: -100 }),
});

(async () => {
  let browser;
  try {
    for (let attempt = 0; ; attempt++) {
      if (startError) throw startError;
      if (child.exitCode !== null) throw new Error(`Preview exited: ${child.exitCode}`);
      if (await fetch(`${base}/api/status`).then((r) => r.ok, () => false)) break;
      if (attempt === 49) throw new Error("Preview never started listening");
      await new Promise((done) => setTimeout(done, 100));
    }
    browser = await chromium.launch({ channel: process.env.CATFRIEND_CHROME_CHANNEL || "chromium", headless: true });
    const page = await browser.newPage({ isMobile: true, hasTouch: true, viewport: { width: 390, height: 844 } });
    page.setDefaultTimeout(10000);
    await page.goto(base, { waitUntil: "domcontentloaded" });
    await page.waitForFunction(() => document.querySelector("video")?.getVideoPlaybackQuality().totalVideoFrames > 5);
    await page.waitForFunction(() => document.querySelector("#gimbal-status")?.textContent === "就绪");
    const wheel = page.locator(".gimbal-directions");
    const viewport = page.locator("#viewport");
    const controls = wheel.getByRole("button");
    for (const size of [{ width: 320, height: 480 }, { width: 390, height: 640 }, { width: 430, height: 760 }]) {
      await page.setViewportSize(size);
      const frame = await viewport.boundingBox();
      const wheelBox = await wheel.boundingBox();
      assert(Math.abs(frame.width / frame.height - 16 / 9) < 0.02);
      assert(frame.y >= 0 && frame.y + frame.height <= wheelBox.y);
      assert(wheelBox.y + wheelBox.height <= size.height, `Wheel below fold at ${size.width}×${size.height}`);
      for (const button of await controls.all()) {
        const { width, height } = await button.boundingBox();
        assert(width >= 44 && height >= 44);
      }
    }
    await page.setViewportSize({ width: 390, height: 640 });
    const wheelBox = await wheel.boundingBox();
    const details = page.getByText("设备详情", { exact: true });
    assert.equal(await page.locator("#gimbal-pan").isVisible(), false);
    await details.click();
    assert.equal(await page.locator("#gimbal-pan").textContent(), "10");
    assert.equal(await page.locator("#gimbal-pan").isVisible(), true);
    assert.deepEqual(await wheel.boundingBox(), wheelBox);
    await details.click();
    const [snapshot] = await Promise.all([
      page.waitForEvent("download"),
      page.getByRole("button", { name: "截图", exact: true }).click(),
    ]);
    assert.match(snapshot.suggestedFilename(), /^catfriend-\d+\.png$/);
    assert.equal((await post("https://example.test")).status, 403);

    const requests = [];
    page.on("request", (request) => {
      if (request.url() === `${api}/jog`) requests.push(request.postDataJSON());
    });
    const pad = page.locator("#gimbal-right");
    assert.equal(await pad.textContent(), "");
    assert.equal(await pad.evaluate((button) => getComputedStyle(button).userSelect), "none");
    await pad.scrollIntoViewIfNeeded();
    const box = await pad.boundingBox();
    const x = Math.round(box.x + box.width / 2);
    const y = Math.round(box.y + box.height / 2);
    const touch = await page.context().newCDPSession(page);
    const touchAt = (type) => touch.send("Input.dispatchTouchEvent", {
      type, touchPoints: type === "touchEnd" ? [] : [{ x, y }],
    });
    const outgoing = (action) => page.waitForResponse((result) =>
      result.url() === `${api}/jog` && result.request().postDataJSON().action === action);
    const [started] = await Promise.all([outgoing("start"), touchAt("touchStart")]);
    assert.equal((await started.json()).status, "jogging");
    for (let i = 0; i < 3; i++) {
      assert.equal((await (await outgoing("keep_alive")).json()).status, "jogging");
    }
    assert.equal(await pad.getAttribute("data-pressed"), "true");
    assert.deepEqual(await wheel.boundingBox(), wheelBox);
    assert.equal(await page.evaluate(() => window.getSelection().toString()), "");
    assert.equal(await pad.evaluate((button) => button.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true }),
    )), false);
    const [stopped] = await Promise.all([outgoing("stop"), touchAt("touchEnd")]);
    assert.equal((await stopped.json()).status, "stopped");
    await page.waitForFunction(() => document.querySelector("#gimbal-status")?.textContent === "就绪");
    assert.deepEqual(await wheel.boundingBox(), wheelBox);
    assert.equal(requests[0].direction, "right");
    assert.equal(requests.at(-1).action, "stop");
    assert(requests.every(({ id }) => id === requests[0].id));
    function commands() {
      return readFileSync(`${cli}.commands`, "utf8").trim().split("\n");
    }
    assert.equal(commands().length, 2);
    assert.match(commands()[0], /jog --pan=20 --tilt=5 .*--jog-speed=600$/);
    assert.equal(commands()[1], "stop");

    const jog = (body) => fetch(`${api}/jog`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Origin: base, "X-Catfriend-Control": "1" },
      body: JSON.stringify(body),
    });
    assert.equal((await (await jog({ action: "start", id: 101, direction: "up" })).json()).status, "jogging");
    assert.equal((await (await jog({ action: "start", id: 102, direction: "left" })).json()).status, "busy");
    for (let i = 0; commands().length < 4 && i < 30; i++) await new Promise((done) => setTimeout(done, 70));
    assert.match(commands()[2], /jog --pan=10 --tilt=20 .*--jog-speed=600$/);
    assert.equal(commands()[3], "stop", "The device must write a stop when the browser disappears");
    assert.equal((await (await jog({ action: "keep_alive", id: 101 })).json()).reason, "jog_expired");
    const limited = await post(base);
    assert.equal(limited.status, 200);
    assert.deepEqual((await limited.json()).target, { pan: 20, tilt: -20 });

    await page.context().setOffline(true);
    await page.getByText("网络已离线", { exact: true }).waitFor({ state: "visible" });
    assert.equal(await viewport.getByRole("button", { name: "重新连接" }).isVisible(), true);
    assert.deepEqual(await wheel.boundingBox(), wheelBox);
    console.log("PASS Chromium: mobile first screen, stable directional pad, screenshot, details, offline, and gimbal lifecycle");
  } finally {
    if (browser) await browser.close();
    child.kill("SIGTERM");
    const fallback = setTimeout(() => child.kill("SIGKILL"), 10000);
    await exited;
    clearTimeout(fallback);
    rmSync(dir, { recursive: true, force: true });
  }
})().catch((error) => { console.error(error); process.exitCode = 1; });