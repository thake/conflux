#!/usr/bin/env node
// Bidirectional pixel-level Conflux Rust <-> Official BBB HTML5 Webclient verifier
// Tests BOTH BBB 3.0 (mediasoup/FreeSWITCH) and BBB 4.0 (LiveKit):
//   Phase A: Rust 440Hz Opus + 640x480 SMPTE VP8 webcam  <->  Browser mic + webcam
//   Phase B: Rust 1280x720 SMPTE VP8 screen share         ->  Browser <video id="screenshareVideo">
//   Phase C: Browser 1280x720 animated VP8 screen share   ->  Rust GStreamer VP8 decoder
//
// Saves full-resolution decoded <video> PNGs & screenshots to outputDir for visual inspection.
// Usage: node docker/verify-conflux-interop.mjs [v3|v4|all] [outputDir]

import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");
const BBB_CTL = path.join(__dirname, "bbb-ctl.sh");
const CA_CERT = path.join(__dirname, "certs", "ca.crt");

const targetArg = process.argv[2] || "all";
const outBase = process.argv[3] || path.join(os.tmpdir(), "conflux-interop");
const targets = targetArg === "all" ? ["v3", "v4"] : [targetArg];
fs.mkdirSync(outBase, { recursive: true });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class CdpClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
  }
  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener("open", resolve, { once: true });
      this.ws.addEventListener("error", reject, { once: true });
    });
    this.ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(ev.data.toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(`${msg.error.message} (${msg.error.code})`));
        else resolve(msg.result);
      } else if (msg.method) {
        const key = msg.sessionId ? `${msg.sessionId}:${msg.method}` : msg.method;
        for (const fn of this.listeners.get(key) || []) fn(msg.params);
      }
    });
  }
  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }
  on(eventKey, fn) {
    if (!this.listeners.has(eventKey)) this.listeners.set(eventKey, []);
    this.listeners.get(eventKey).push(fn);
  }
  close() { try { this.ws.close(); } catch {} }
}

function findChromeBinary() {
  if (process.env.CHROME_BIN) return process.env.CHROME_BIN;
  const dirs = (process.env.PATH || "/usr/bin:/usr/local/bin").split(path.delimiter);
  for (const name of ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"]) {
    for (const dir of dirs) {
      const full = path.join(dir, name);
      try { fs.accessSync(full, fs.constants.X_OK); return full; } catch {}
    }
  }
  return "google-chrome";
}

async function launchChrome() {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-interop-chrome-"));
  const proc = spawn(findChromeBinary(), [
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    "--ignore-certificate-errors",
    "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream",
    "--autoplay-policy=no-user-gesture-required",
    "--window-size=1280,800",
    "--remote-debugging-port=0",
    `--user-data-dir=${userDataDir}`,
    "about:blank",
  ], { stdio: ["ignore", "pipe", "pipe"] });

  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const timer = setTimeout(() => reject(new Error(`Chrome startup timeout:\n${stderr}`)), 15000);
    proc.stderr.on("data", (chunk) => {
      stderr += chunk.toString();
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) { clearTimeout(timer); resolve(m[1]); }
    });
    proc.on("exit", (code) => { clearTimeout(timer); reject(new Error(`Chrome exited (${code}):\n${stderr}`)); });
  });
  const cdp = new CdpClient(wsUrl);
  await cdp.connect();
  return {
    cdp,
    cleanup: () => {
      cdp.close();
      try { proc.kill("SIGKILL"); } catch {}
      try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
    },
  };
}

const HOOK_SCRIPT = `
(() => {
  window.__confluxPcs = [];
  window.__confluxErrors = [];
  window.addEventListener("error", (e) => window.__confluxErrors.push("ERR: " + e.message));
  window.addEventListener("unhandledrejection", (e) => window.__confluxErrors.push("REJ: " + String(e.reason)));
  const OrigPC = window.RTCPeerConnection;
  if (OrigPC) {
    window.RTCPeerConnection = function(...args) {
      const pc = new OrigPC(...args);
      window.__confluxPcs.push(pc);
      return pc;
    };
    window.RTCPeerConnection.prototype = OrigPC.prototype;
    Object.setPrototypeOf(window.RTCPeerConnection, OrigPC);
  }
  const makeSyntheticScreenStream = () => {
    const canvas = document.createElement("canvas");
    canvas.width = 1280;
    canvas.height = 720;
    const ctx = canvas.getContext("2d");
    let frame = 0;
    const draw = () => {
      frame++;
      // Crisp 4-quadrant high-contrast screen share test card + moving bar
      ctx.fillStyle = "#c1121f"; ctx.fillRect(0, 0, 640, 360);
      ctx.fillStyle = "#2a9d8f"; ctx.fillRect(640, 0, 640, 360);
      ctx.fillStyle = "#1d3557"; ctx.fillRect(0, 360, 640, 360);
      ctx.fillStyle = "#e9c46a"; ctx.fillRect(640, 360, 640, 360);
      ctx.fillStyle = "#ffffff";
      const x = (frame * 14) % 1160;
      ctx.fillRect(x, 320, 120, 80);
      ctx.fillStyle = "#000000";
      ctx.font = "bold 46px monospace";
      ctx.fillText("BROWSER SCREENSHARE #" + frame, 240, 200);
    };
    draw();
    const timer = setInterval(draw, 66);
    const stream = canvas.captureStream(15);
    const track = stream.getVideoTracks()[0];
    const origStop = track.stop.bind(track);
    track.stop = () => { clearInterval(timer); origStop(); };
    const origGetSettings = track.getSettings.bind(track);
    track.getSettings = () => ({ ...origGetSettings(), width: 1280, height: 720, frameRate: 15, displaySurface: "monitor" });
    return stream;
  };
  if (navigator.mediaDevices) {
    navigator.mediaDevices.getDisplayMedia = async () => makeSyntheticScreenStream();
  }
})();
`;

async function createTab(cdp, label) {
  const { browserContextId } = await cdp.send("Target.createBrowserContext");
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  await cdp.send("Page.enable", {}, sessionId);
  await cdp.send("Runtime.enable", {}, sessionId);
  await cdp.send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false }, sessionId);
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: HOOK_SCRIPT }, sessionId);

  const consoleLogs = [];
  cdp.on(`${sessionId}:Runtime.consoleAPICalled`, (p) => {
    if (p.type === "error" || p.type === "warning") {
      const txt = (p.args || []).map((a) => a.value ?? a.description ?? "").join(" ");
      if (consoleLogs.length < 60) consoleLogs.push(`[${p.type}] ${txt.slice(0, 220)}`);
    }
  });

  const evalJs = async (expression) => {
    const res = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (res.exceptionDetails) {
      throw new Error(`[${label}] JS exception: ${res.exceptionDetails.text} ${res.exceptionDetails.exception?.description || ""}`);
    }
    return res.result?.value;
  };

  const clickSelector = async (selectors, timeoutMs = 20000) => {
    const list = Array.isArray(selectors) ? selectors : [selectors];
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const clicked = await evalJs(`(() => {
        for (const s of ${JSON.stringify(list)}) {
          const el = document.querySelector(s);
          if (el && !el.disabled && el.offsetParent !== null) { el.click(); return s; }
        }
        return null;
      })()`);
      if (clicked) return clicked;
      await sleep(250);
    }
    const state = await evalJs(`({
      dataTests: Array.from(document.querySelectorAll('[data-test]')).map(e => e.getAttribute('data-test')).slice(0, 40),
      bodyText: (document.body?.innerText || "").slice(0, 300),
    })`);
    throw new Error(`[${label}] Timed out clicking ${JSON.stringify(list)} state=${JSON.stringify(state)}`);
  };

  const tryClick = async (selectors, timeoutMs = 3000) => {
    try { return await clickSelector(selectors, timeoutMs); } catch { return null; }
  };

  const screenshot = async (filePath) => {
    const { data } = await cdp.send("Page.captureScreenshot", { format: "png" }, sessionId);
    fs.writeFileSync(filePath, Buffer.from(data, "base64"));
  };

  return { browserContextId, sessionId, evalJs, clickSelector, tryClick, screenshot, consoleLogs,
    navigate: (url) => cdp.send("Page.navigate", { url }, sessionId),
  };
}

// Inspects all <video> elements (including full-res PNG extraction + SMPTE 7-bar color check + frame motion)
// and all RTCPeerConnection inbound/outbound stats.
async function inspectBrowserMedia(tab) {
  return await tab.evalJs(`(async () => {
    const pcs = (window.__confluxPcs || []).filter(Boolean);
    const pcSummaries = [];
    for (let i = 0; i < pcs.length; i++) {
      const pc = pcs[i];
      let outbound = [], inbound = [], codecs = {};
      try {
        const stats = await pc.getStats();
        stats.forEach((r) => { if (r.type === "codec") codecs[r.id] = r.mimeType; });
        stats.forEach((r) => {
          if (r.type === "outbound-rtp") {
            outbound.push({
              kind: r.kind || r.mediaType, codec: codecs[r.codecId] || "",
              packetsSent: r.packetsSent || 0, bytesSent: r.bytesSent || 0,
              framesEncoded: r.framesEncoded || 0, frameWidth: r.frameWidth || 0, frameHeight: r.frameHeight || 0,
            });
          } else if (r.type === "inbound-rtp") {
            inbound.push({
              kind: r.kind || r.mediaType, codec: codecs[r.codecId] || "",
              packetsReceived: r.packetsReceived || 0, bytesReceived: r.bytesReceived || 0,
              framesDecoded: r.framesDecoded || 0, frameWidth: r.frameWidth || 0, frameHeight: r.frameHeight || 0,
              totalAudioEnergy: r.totalAudioEnergy || 0,
            });
          }
        });
      } catch {}
      pcSummaries.push({ idx: i, state: pc.connectionState, ice: pc.iceConnectionState, outbound, inbound });
    }

    const vEls = Array.from(document.querySelectorAll("video"));
    const grabSmall = (v) => {
      if (!v.videoWidth || !v.videoHeight) return null;
      const c = document.createElement("canvas");
      c.width = 70; c.height = 40;
      const ctx = c.getContext("2d");
      ctx.drawImage(v, 0, 0, 70, 40);
      return ctx.getImageData(0, 0, 70, 40).data;
    };
    const s1 = vEls.map(grabSmall);
    await new Promise((r) => setTimeout(r, 700));
    const s2 = vEls.map(grabSmall);

    const videos = [];
    for (let i = 0; i < vEls.length; i++) {
      const v = vEls[i];
      let nonBlack = 0, changed = 0, smpteBars = null, smpteMatch = false, pngDataUrl = null;
      if (s1[i] && s2[i]) {
        for (let p = 0; p < s1[i].length; p += 4) {
          if (s2[i][p] + s2[i][p+1] + s2[i][p+2] > 15) nonBlack++;
          const d = Math.abs(s1[i][p]-s2[i][p]) + Math.abs(s1[i][p+1]-s2[i][p+1]) + Math.abs(s1[i][p+2]-s2[i][p+2]);
          if (d > 6) changed++;
        }
        // Sample 7 SMPTE bar centers at y=35% (below timeoverlay at top-left, in main color bars)
        const c = document.createElement("canvas");
        c.width = v.videoWidth; c.height = v.videoHeight;
        const ctx = c.getContext("2d");
        ctx.drawImage(v, 0, 0, c.width, c.height);
        pngDataUrl = c.toDataURL("image/png");
        const y = Math.floor(c.height * 0.35);
        const bars = [];
        for (let b = 0; b < 7; b++) {
          const x = Math.floor(((b + 0.5) / 7) * c.width);
          const px = ctx.getImageData(x, y, 1, 1).data;
          bars.push([px[0], px[1], px[2]]);
        }
        smpteBars = bars;
        // Standard SMPTE 75% color bars:
        // 0: white/gray (R,G,B high), 1: yellow (R,G high, B low), 2: cyan (G,B high, R low),
        // 3: green (G high, R,B low), 4: magenta (R,B high, G low), 5: red (R high, G,B low), 6: blue (B high, R,G low)
        const hi = (x) => x > 120;
        const lo = (x) => x < 90;
        smpteMatch =
          hi(bars[0][0]) && hi(bars[0][1]) && hi(bars[0][2]) &&
          hi(bars[1][0]) && hi(bars[1][1]) && lo(bars[1][2]) &&
          lo(bars[2][0]) && hi(bars[2][1]) && hi(bars[2][2]) &&
          lo(bars[3][0]) && hi(bars[3][1]) && lo(bars[3][2]) &&
          hi(bars[4][0]) && lo(bars[4][1]) && hi(bars[4][2]) &&
          hi(bars[5][0]) && lo(bars[5][1]) && lo(bars[5][2]) &&
          lo(bars[6][0]) && lo(bars[6][1]) && hi(bars[6][2]);
      }
      const containerText = (v.closest('[data-test="webcamItem"], [data-test="videoContainer"], [id="screenshareContainer"]')?.innerText || "").trim().slice(0, 60);
      videos.push({
        idx: i,
        id: v.id || "",
        dataTest: v.getAttribute("data-test") || v.closest("[data-test]")?.getAttribute("data-test") || "",
        containerText,
        videoWidth: v.videoWidth,
        videoHeight: v.videoHeight,
        readyState: v.readyState,
        paused: v.paused,
        nonBlack,
        changed,
        smpteMatch,
        smpteBars,
        pngDataUrl,
      });
    }
    return { pcSummaries, videos, errors: (window.__confluxErrors || []).slice(0, 10) };
  })()`);
}

function saveDataUrlPng(dataUrl, filePath) {
  if (!dataUrl) return;
  const b64 = dataUrl.replace(/^data:image\/png;base64,/, "");
  fs.writeFileSync(filePath, Buffer.from(b64, "base64"));
}

async function waitFileEquals(filePath, expected, timeoutMs = 45000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fs.existsSync(filePath) && fs.readFileSync(filePath, "utf8").trim() === expected) return true;
    await sleep(200);
  }
  return false;
}

function createJoinUrl(target, meetingId, name, role) {
  return execFileSync(BBB_CTL, ["create-join", target, meetingId, name, role], { encoding: "utf8" }).trim();
}

// Pre-build test binary once
console.log("[INTEROP] Building conflux-core live_bbb_av test binary...");
execFileSync("cargo", ["test", "-p", "conflux-core", "--test", "live_bbb_av", "--no-run"], {
  cwd: REPO_ROOT, stdio: "inherit",
});

const chrome = await launchChrome();
let allTargetsPassed = true;

try {
  for (const target of targets) {
    const meetingId = `interop-${target}-${Date.now()}`;
    const dir = path.join(outBase, `interop_${target}`);
    fs.rmSync(dir, { recursive: true, force: true });
    fs.mkdirSync(dir, { recursive: true });
    const statusFile = path.join(dir, "rust_status.txt");
    const cmdFile = path.join(dir, "browser_cmd.txt");

    console.log(`\n======================================================================`);
    console.log(`[INTEROP ${target.toUpperCase()}] Meeting: ${meetingId}  Artifacts: ${dir}`);
    console.log(`======================================================================`);

    const rustUrl = createJoinUrl(target, meetingId, "Conflux Rust", "MODERATOR");
    const browserUrl = createJoinUrl(target, meetingId, "Official Browser", "MODERATOR");

    // Spawn Conflux Rust client
    const rustLog = fs.openSync(path.join(dir, "rust.log"), "w");
    const rustProc = spawn("cargo", [
      "test", "-p", "conflux-core", "--test", "live_bbb_av",
      "live_bbb_interop_av_and_screenshare", "--", "--ignored", "--nocapture",
    ], {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        SSL_CERT_FILE: CA_CERT,
        CONFLUX_LIVE_BBB_URL: rustUrl,
        CONFLUX_INTEROP_DIR: dir,
      },
      stdio: ["ignore", rustLog, rustLog],
    });

    const tab = await createTab(chrome.cdp, `${target}-browser`);
    try {
      await tab.navigate(browserUrl);

      // Join audio & webcam on Official Browser
      const audioCtrl = await tab.evalJs(`(async () => {
        const deadline = Date.now() + 35000;
        const sels = [
          '[data-test="microphoneBtn"]',
          '[data-test="unmuteMicButton"]',
          '[data-test="joinAudio"]',
          '[data-test="muteMicButton"]',
          '[data-test="audioDropdownMenu"]',
        ];
        while (Date.now() < deadline) {
          for (const s of sels) {
            const el = document.querySelector(s);
            if (el && !el.disabled && el.offsetParent !== null) {
              if (s === '[data-test="microphoneBtn"]' || s === '[data-test="unmuteMicButton"]' || s === '[data-test="joinAudio"]') {
                el.click(); return "clicked:" + s;
              }
              return "already:" + s;
            }
          }
          await new Promise((r) => setTimeout(r, 250));
        }
        return null;
      })()`);
      console.log(`[${target}] Browser audio: ${audioCtrl}`);
      if (audioCtrl === 'clicked:[data-test="joinAudio"]') {
        await tab.tryClick(['[data-test="microphoneBtn"]'], 4000);
      }
      await tab.tryClick(['[data-test="echoYesBtn"]'], 2000);
      // Wait for audioModal to close
      await tab.evalJs(`(async () => {
        const d = Date.now() + 20000;
        while (Date.now() < d) {
          if (!document.querySelector('[data-test="audioModal"]')) return true;
          await new Promise(r => setTimeout(r, 250));
        }
      })()`);
      await sleep(500);
      await tab.tryClick(['[data-test="sessionDetailsModal"] [data-test="closeModal"]', '[data-test="closeModal"]'], 1500);
      await tab.tryClick(['[data-test="unmuteMicButton"]'], 1500);

      // Start Browser webcam (wait until preview is active and webcam modal actually closes)
      await tab.clickSelector(['[data-test="joinVideo"]'], 15000);
      await sleep(800);
      for (let attempt = 0; attempt < 8; attempt++) {
        const modalOpen = await tab.evalJs(`!!document.querySelector('#preview')`);
        if (!modalOpen) break;
        await tab.tryClick(['[data-test="startSharingWebcam"]', '[data-test="startSharingCamera"]'], 3000);
        await sleep(600);
      }
      console.log(`[${target}] Browser webcam started`);

      // Wait for Conflux Rust Phase A
      if (!await waitFileEquals(statusFile, "PHASE_A_READY", 45000)) {
        throw new Error(`Rust never reached PHASE_A_READY (see ${dir}/rust.log)`);
      }
      console.log(`[${target}] Phase A active (both sending mic + webcam) — waiting 9s...`);
      await sleep(9000);

      const phaseA = await inspectBrowserMedia(tab);
      await tab.screenshot(path.join(dir, "browser_phaseA_page.png"));
      for (const v of phaseA.videos) {
        saveDataUrlPng(v.pngDataUrl, path.join(dir, `browser_phaseA_video_${v.idx}_${v.id || "cam"}.png`));
      }

      const aIn = phaseA.pcSummaries.flatMap((p) => p.inbound).filter((r) => r.packetsReceived > 0);
      const aAudioIn = aIn.filter((r) => r.kind === "audio" && r.packetsReceived >= 20);
      const aVideoIn = aIn.filter((r) => r.kind === "video" && r.framesDecoded >= 10 && r.frameWidth > 0);
      const smpteCam = phaseA.videos.find((v) => v.smpteMatch && v.changed > 0);

      console.log(`[${target}] Phase A Browser inbound RTP:`);
      for (const r of aIn) {
        console.log(`  IN  ${r.kind} ${r.codec} pkts=${r.packetsReceived} bytes=${r.bytesReceived} frames=${r.framesDecoded} ${r.frameWidth}x${r.frameHeight} audioEnergy=${r.totalAudioEnergy.toFixed(4)}`);
      }
      console.log(`[${target}] Phase A Browser <video> elements:`);
      for (const v of phaseA.videos) {
        console.log(`  <video #${v.idx} id="${v.id}" text="${v.containerText}"> ${v.videoWidth}x${v.videoHeight} nonBlack=${v.nonBlack} changed=${v.changed} smpteMatch=${v.smpteMatch} bars=${JSON.stringify(v.smpteBars)}`);
      }

      // === PHASE B: Conflux Rust Screen Share -> Browser ===
      fs.writeFileSync(cmdFile, "PHASE_B");
      if (!await waitFileEquals(statusFile, "PHASE_B_READY", 30000)) {
        throw new Error(`Rust never reached PHASE_B_READY`);
      }
      console.log(`[${target}] Phase B active (Rust 1280x720 SMPTE screenshare) — waiting 9s...`);
      await sleep(9000);

      const phaseB = await inspectBrowserMedia(tab);
      await tab.screenshot(path.join(dir, "browser_phaseB_page.png"));
      for (const v of phaseB.videos) {
        saveDataUrlPng(v.pngDataUrl, path.join(dir, `browser_phaseB_video_${v.idx}_${v.id || "vid"}.png`));
      }
      const ssVideo = phaseB.videos.find((v) => v.id === "screenshareVideo" || (v.smpteMatch && v.videoWidth >= 640));
      console.log(`[${target}] Phase B Browser <video> elements:`);
      for (const v of phaseB.videos) {
        console.log(`  <video #${v.idx} id="${v.id}"> ${v.videoWidth}x${v.videoHeight} nonBlack=${v.nonBlack} changed=${v.changed} smpteMatch=${v.smpteMatch} bars=${JSON.stringify(v.smpteBars)}`);
      }

      // === PHASE C: Browser Screen Share -> Conflux Rust ===
      fs.writeFileSync(cmdFile, "PHASE_C");
      if (!await waitFileEquals(statusFile, "PHASE_C_READY", 30000)) {
        throw new Error(`Rust never reached PHASE_C_READY`);
      }
      // Make Browser presenter (since Rust took presenter in Phase B!) so startScreenShare appears
      const hasSS = await tab.tryClick(['[data-test="startScreenShare"]', '[data-test="startScreenSharing"]'], 2500);
      if (!hasSS) {
        // Click own user list item -> "Take presenter" (or open user list first on BBB 4)
        await tab.tryClick(['[data-test="usersListSidebarButton"]'], 1500);
        await tab.tryClick(['[data-test="userListItemCurrent"]'], 2500);
        await tab.tryClick(['[data-test="takePresenter"]'], 2500);
        await sleep(600);
        await tab.clickSelector(['[data-test="startScreenShare"]', '[data-test="startScreenSharing"]'], 10000);
      }
      console.log(`[${target}] Phase C active (Browser 1280x720 screenshare -> Rust) — waiting 9s...`);
      await sleep(9000);
      await tab.screenshot(path.join(dir, "browser_phaseC_page.png"));

      // Signal DONE and wait for Rust to decode & exit
      fs.writeFileSync(cmdFile, "DONE");
      await new Promise((resolve) => rustProc.once("exit", resolve));
      fs.closeSync(rustLog);

      const rustResultPath = path.join(dir, "rust_result.json");
      const rustResult = fs.existsSync(rustResultPath)
        ? JSON.parse(fs.readFileSync(rustResultPath, "utf8"))
        : null;

      console.log(`[${target}] Conflux Rust inbound decode result:`, JSON.stringify(rustResult, null, 2));

      const rustDecodedTracks = (rustResult?.videoTracks || []).filter(
        (t) => !t.error && t.decodedFrames > 0 && t.width > 0 && t.meanLuma > 5.0
      );
      const hasRustWebcamRx = rustDecodedTracks.length >= 1;
      const hasRustScreenRx = rustDecodedTracks.length >= 2 && rustDecodedTracks.some((t) => t.width >= 320);

      const checks = [
        ["1. Rust -> Browser Audio (Opus inbound packets & energy > 0)", aAudioIn.length >= 1 && aAudioIn.some((r) => r.totalAudioEnergy > 0.001)],
        ["2. Rust -> Browser Webcam (VP8 decoded + exact 7-bar SMPTE RGB + live motion)", aVideoIn.length >= 1 && !!smpteCam],
        ["3. Rust -> Browser Screen Share (VP8 decoded + exact 7-bar SMPTE RGB + live motion)", !!ssVideo && ssVideo.smpteMatch && ssVideo.changed > 0 && ssVideo.videoWidth >= 640],
        ["4. Browser -> Rust Audio (GStreamer Opus decoded RMS > 0.005)", (rustResult?.audioPackets || 0) >= 20 && (rustResult?.audioRms || 0) > 0.005],
        ["5. Browser -> Rust Webcam (GStreamer VP8 decoded non-black PNG)", hasRustWebcamRx],
        ["6. Browser -> Rust Screen Share (GStreamer VP8 decoded non-black PNG)", hasRustScreenRx],
      ];

      console.log(`\n[${target.toUpperCase()}] === BIDIRECTIONAL PIXEL/AUDIO INTEROP SUMMARY ===`);
      let ok = true;
      for (const [name, pass] of checks) {
        console.log(`  ${pass ? "PASS" : "FAIL"}: ${name}`);
        if (!pass) ok = false;
      }
      if (!ok) {
        allTargetsPassed = false;
        console.log(`[${target}] Browser console warnings/errors:`, tab.consoleLogs.slice(-15));
      }
    } finally {
      try { rustProc.kill("SIGTERM"); } catch {}
      await chrome.cdp.send("Target.disposeBrowserContext", { browserContextId: tab.browserContextId }).catch(() => {});
    }
  }
} finally {
  chrome.cleanup();
}

process.exit(allTargetsPassed ? 0 : 1);
