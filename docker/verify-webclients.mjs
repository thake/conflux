#!/usr/bin/env node
// Automated headless Chrome verification of local BBB 3.0 & BBB 4.0 webclients:
// Joins two real BBB HTML5 clients (Publisher + Receiver) in isolated browser contexts,
// activates Audio (mic + listen/mic), Webcam video, and Screen Share on Publisher,
// and verifies real WebRTC RTP stats (outbound + inbound) AND decoded non-black <video>
// frames on Receiver.
//
// Usage: node docker/verify-webclients.mjs [v3|v4|all]

import { spawn, execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BBB_CTL = path.join(__dirname, "bbb-ctl.sh");
const targetArg = process.argv[2] || "all";
const targets = targetArg === "all" ? ["v3", "v4"] : [targetArg];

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
        for (const fn of this.listeners.get(msg.method) || []) fn(msg.params, msg.sessionId);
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

  close() {
    try { this.ws.close(); } catch {}
  }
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
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-bbb-chrome-"));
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
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    });
    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early (${code}):\n${stderr}`));
    });
  });

  const cdp = new CdpClient(wsUrl);
  await cdp.connect();
  return {
    proc,
    cdp,
    cleanup: () => {
      cdp.close();
      try { proc.kill("SIGKILL"); } catch {}
      try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
    },
  };
}

const HOOK_SCRIPT_BASE = `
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
})();
`;

const SCREENSHARE_STUB_SCRIPT = `
(() => {
  const makeSyntheticScreenStream = () => {
    const canvas = document.createElement("canvas");
    canvas.width = 1280;
    canvas.height = 720;
    const ctx = canvas.getContext("2d");
    let frame = 0;
    const draw = () => {
      frame++;
      // Colorful moving gradient + sweeping bar so encoder & pixel diff clearly see live motion
      ctx.fillStyle = "#14213d";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      const colors = ["#e63946", "#f4a261", "#2a9d8f", "#457b9d", "#e9c46a"];
      for (let i = 0; i < colors.length; i++) {
        ctx.fillStyle = colors[i];
        const x = ((i * 220 + frame * 8) % (canvas.width + 200)) - 200;
        ctx.fillRect(x, 80 + i * 110, 260, 80);
      }
      ctx.fillStyle = "#ffffff";
      ctx.font = "bold 48px monospace";
      ctx.fillText("CONFLUX BBB SCREENSHARE TEST #" + frame, 80, 660);
    };
    draw();
    const timer = setInterval(draw, 66);
    const stream = canvas.captureStream(15);
    const track = stream.getVideoTracks()[0];
    const origStop = track.stop.bind(track);
    track.stop = () => { clearInterval(timer); origStop(); };
    // Provide typical screen capture settings expected by BBB html5 client
    const origGetSettings = track.getSettings.bind(track);
    track.getSettings = () => ({ ...origGetSettings(), width: 1280, height: 720, frameRate: 15, displaySurface: "monitor" });
    return stream;
  };
  if (navigator.mediaDevices) {
    navigator.mediaDevices.getDisplayMedia = async () => makeSyntheticScreenStream();
  }
})();
`;

async function createIsolatedTab(cdp, { enableFakeScreenShare = false, label = "tab" }) {
  const { browserContextId } = await cdp.send("Target.createBrowserContext");
  const { targetId } = await cdp.send("Target.createTarget", {
    url: "about:blank",
    browserContextId,
  });
  const { sessionId } = await cdp.send("Target.attachToTarget", {
    targetId,
    flatten: true,
  });
  await cdp.send("Page.enable", {}, sessionId);
  await cdp.send("Runtime.enable", {}, sessionId);
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1280, height: 800, deviceScaleFactor: 1, mobile: false,
  }, sessionId);
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: HOOK_SCRIPT_BASE }, sessionId);
  if (enableFakeScreenShare) {
    await cdp.send("Page.addScriptToEvaluateOnNewDocument", { source: SCREENSHARE_STUB_SCRIPT }, sessionId);
  }

  const consoleLogs = [];
  cdp.on(`${sessionId}:Runtime.consoleAPICalled`, (p) => {
    if (p.type === "error" || p.type === "warning") {
      const txt = (p.args || []).map((a) => a.value ?? a.description ?? "").join(" ");
      if (consoleLogs.length < 40) consoleLogs.push(`[${p.type}] ${txt.slice(0, 220)}`);
    }
  });

  const evalJs = async (expression) => {
    const res = await cdp.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    }, sessionId);
    if (res.exceptionDetails) {
      throw new Error(`[${label}] JS exception: ${res.exceptionDetails.text} ${res.exceptionDetails.exception?.description || ""}`);
    }
    return res.result?.value;
  };

  const navigate = async (url) => {
    await cdp.send("Page.navigate", { url }, sessionId);
  };

  const clickSelector = async (selectors, timeoutMs = 20000) => {
    const list = Array.isArray(selectors) ? selectors : [selectors];
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const clicked = await evalJs(`(() => {
        const sels = ${JSON.stringify(list)};
        for (const s of sels) {
          const el = document.querySelector(s);
          if (el && !el.disabled && el.offsetParent !== null) {
            el.click();
            return s;
          }
        }
        return null;
      })()`);
      if (clicked) return clicked;
      await sleep(300);
    }
    const visible = await evalJs(`({
      dataTests: Array.from(document.querySelectorAll('[data-test]')).map(e => e.getAttribute('data-test')).slice(0, 40),
      bodyText: (document.body?.innerText || "").slice(0, 400),
      url: location.href,
      errors: (window.__confluxErrors || []).slice(0, 10),
    })`);
    throw new Error(`[${label}] Timed out clicking ${JSON.stringify(list)}. State: ${JSON.stringify(visible)} Console: ${JSON.stringify(consoleLogs.slice(-10))}`);
  };

  const tryClickSelector = async (selectors, timeoutMs = 4000) => {
    try { return await clickSelector(selectors, timeoutMs); } catch { return null; }
  };

  return { browserContextId, targetId, sessionId, evalJs, navigate, clickSelector, tryClickSelector, consoleLogs };
}

async function collectStatsAndVideos(tab) {
  return await tab.evalJs(`(async () => {
    const pcs = (window.__confluxPcs || []).filter(Boolean);
    const pcSummaries = [];
    for (let i = 0; i < pcs.length; i++) {
      const pc = pcs[i];
      let outbound = [];
      let inbound = [];
      let codecs = {};
      try {
        const stats = await pc.getStats();
        stats.forEach((r) => {
          if (r.type === "codec") codecs[r.id] = r.mimeType;
        });
        stats.forEach((r) => {
          if (r.type === "outbound-rtp") {
            outbound.push({
              kind: r.kind || r.mediaType,
              codec: codecs[r.codecId] || "",
              packetsSent: r.packetsSent || 0,
              bytesSent: r.bytesSent || 0,
              framesEncoded: r.framesEncoded || 0,
              frameWidth: r.frameWidth || 0,
              frameHeight: r.frameHeight || 0,
              active: r.active,
            });
          } else if (r.type === "inbound-rtp") {
            inbound.push({
              kind: r.kind || r.mediaType,
              codec: codecs[r.codecId] || "",
              packetsReceived: r.packetsReceived || 0,
              bytesReceived: r.bytesReceived || 0,
              framesDecoded: r.framesDecoded || 0,
              frameWidth: r.frameWidth || 0,
              frameHeight: r.frameHeight || 0,
              totalAudioEnergy: r.totalAudioEnergy || 0,
              audioLevel: r.audioLevel || 0,
            });
          }
        });
      } catch (e) {}
      pcSummaries.push({
        idx: i,
        connectionState: pc.connectionState,
        iceConnectionState: pc.iceConnectionState,
        outbound,
        inbound,
      });
    }

    const videos = [];
    const vEls = Array.from(document.querySelectorAll("video"));
    const sampleFrame = (v) => {
      if (v.videoWidth === 0 || v.videoHeight === 0) return null;
      const c = document.createElement("canvas");
      c.width = 64;
      c.height = 36;
      const ctx = c.getContext("2d");
      ctx.drawImage(v, 0, 0, 64, 36);
      return ctx.getImageData(0, 0, 64, 36).data;
    };
    const firstSamples = vEls.map(sampleFrame);
    await new Promise((r) => setTimeout(r, 600));
    const secondSamples = vEls.map(sampleFrame);

    for (let i = 0; i < vEls.length; i++) {
      const v = vEls[i];
      const s1 = firstSamples[i];
      const s2 = secondSamples[i];
      let nonBlack = 0;
      let changed = 0;
      if (s1 && s2) {
        for (let p = 0; p < s1.length; p += 4) {
          const lum = s2[p] + s2[p + 1] + s2[p + 2];
          if (lum > 15) nonBlack++;
          const diff = Math.abs(s1[p] - s2[p]) + Math.abs(s1[p + 1] - s2[p + 1]) + Math.abs(s1[p + 2] - s2[p + 2]);
          if (diff > 6) changed++;
        }
      }
      videos.push({
        id: v.id || "",
        className: (v.className || "").toString().slice(0, 80),
        dataTest: v.getAttribute("data-test") || v.closest("[data-test]")?.getAttribute("data-test") || "",
        readyState: v.readyState,
        videoWidth: v.videoWidth,
        videoHeight: v.videoHeight,
        paused: v.paused,
        nonBlackPixels: nonBlack,
        changedPixels: changed,
      });
    }
    const audios = Array.from(document.querySelectorAll("audio")).map((a) => ({
      id: a.id || "",
      paused: a.paused,
      muted: a.muted,
      readyState: a.readyState,
      hasSrcObject: !!a.srcObject,
      tracks: a.srcObject?.getAudioTracks?.().length || 0,
    }));
    return {
      url: location.href,
      title: document.title,
      pcCount: pcs.length,
      pcSummaries,
      videos,
      audios,
      errors: (window.__confluxErrors || []).slice(0, 15),
    };
  })()`);
}

function createJoinUrl(target, meetingId, name, role) {
  return execFileSync(BBB_CTL, ["create-join", target, meetingId, name, role], { encoding: "utf8" }).trim();
}

async function verifyTarget(cdp, target) {
  const meetingId = `verify-${target}-${Date.now()}`;
  console.log(`\n============================================================`);
  console.log(`[VERIFY ${target.toUpperCase()}] Creating meeting ${meetingId}`);
  console.log(`============================================================`);

  const pubUrl = createJoinUrl(target, meetingId, "Publisher Alice", "MODERATOR");
  const subUrl = createJoinUrl(target, meetingId, "Receiver Bob", "VIEWER");

  const pub = await createIsolatedTab(cdp, { enableFakeScreenShare: true, label: `${target}-pub` });
  const sub = await createIsolatedTab(cdp, { enableFakeScreenShare: false, label: `${target}-sub` });

  try {
    await pub.navigate(pubUrl);
    await sub.navigate(subUrl);

    // Wait for audio modal or already-joined audio controls on both tabs
    // (BBB 3.0 shows an audio modal; BBB 4.0 with LiveKit auto-joins audio directly!)
    console.log(`[${target}] Waiting for Publisher & Receiver HTML5 client UI...`);
    const pubReady = await pub.clickSelector([
      '[data-test="microphoneBtn"]',
      '[data-test="unmuteMicButton"]',
      '[data-test="joinAudio"]',
      '[data-test="muteMicButton"]',
    ], 35000);
    console.log(`[${target}] Publisher audio control: ${pubReady}`);
    if (pubReady === '[data-test="muteMicButton"]') {
      // Oops — clicking muteMicButton would mute Publisher; click unmuteMicButton right back!
      await pub.tryClickSelector(['[data-test="unmuteMicButton"]'], 3000);
    } else if (pubReady === '[data-test="joinAudio"]') {
      await pub.tryClickSelector(['[data-test="microphoneBtn"]'], 4000);
    }
    await pub.tryClickSelector(['[data-test="echoYesBtn"]'], 2000);
    await pub.tryClickSelector(['[data-test="joinEchoTestButton"]', '[data-test="confirmAudioBtn"]'], 1500);

    // For Receiver: wait for audio modal OR already-connected audio (BBB 4.0 LiveKit)
    const subReady = await sub.evalJs(`(async () => {
      const deadline = Date.now() + 35000;
      const sels = [
        '[data-test="listenOnlyBtn"]',
        '[data-test="microphoneBtn"]',
        '[data-test="joinAudio"]',
        '[data-test="muteMicButton"]',
        '[data-test="unmuteMicButton"]',
        '[data-test="audioDropdownMenu"]',
      ];
      while (Date.now() < deadline) {
        for (const s of sels) {
          const el = document.querySelector(s);
          if (el && !el.disabled && el.offsetParent !== null) {
            if (s === '[data-test="listenOnlyBtn"]' || s === '[data-test="microphoneBtn"]' || s === '[data-test="joinAudio"]') {
              el.click();
              return "clicked:" + s;
            }
            return "already-joined:" + s;
          }
        }
        await new Promise((r) => setTimeout(r, 300));
      }
      return null;
    })()`);
    if (!subReady) throw new Error(`[${target}-sub] Timed out waiting for Receiver UI`);
    console.log(`[${target}] Receiver audio state: ${subReady}`);
    if (subReady === 'clicked:[data-test="joinAudio"]') {
      await sub.tryClickSelector(['[data-test="listenOnlyBtn"]', '[data-test="microphoneBtn"]'], 4000);
    }

    // Wait for audio modal to close (audio connected) before clicking webcam/screenshare
    await pub.evalJs(`(async () => {
      const deadline = Date.now() + 20000;
      while (Date.now() < deadline) {
        if (!document.querySelector('[data-test="audioModal"]')) return true;
        await new Promise((r) => setTimeout(r, 250));
      }
      return false;
    })()`);

    // Dismiss BBB's "Session Details" modal if it popped up for moderators
    await sleep(600);
    const closedDetails = await pub.tryClickSelector([
      '[data-test="sessionDetailsModal"] [data-test="closeModal"]',
      '[data-test="closeModal"]',
    ], 1500);
    if (closedDetails) console.log(`[${target}] Publisher dismissed modal via ${closedDetails}`);

    // Make sure Publisher is unmuted if muted on join
    const unmuted = await pub.tryClickSelector(['[data-test="unmuteMicButton"]'], 1500);
    if (unmuted) console.log(`[${target}] Publisher clicked ${unmuted}`);

    // Start Webcam on Publisher
    const joinVid = await pub.clickSelector(['[data-test="joinVideo"]'], 15000);
    console.log(`[${target}] Publisher clicked ${joinVid}`);
    const startCam = await pub.clickSelector([
      '[data-test="startSharingWebcam"]',
      '[data-test="startSharingCamera"]',
    ], 15000);
    console.log(`[${target}] Publisher clicked ${startCam}`);

    // Start Screen Share on Publisher
    const startScreen = await pub.clickSelector([
      '[data-test="startScreenShare"]',
      '[data-test="startScreenSharing"]',
    ], 15000);
    console.log(`[${target}] Publisher clicked ${startScreen}`);

    // Give WebRTC ICE/DTLS/SRTP + encoders/decoders time to settle and transfer frames
    console.log(`[${target}] Waiting 10s for Audio + Webcam + Screen Share media streams...`);
    await sleep(10000);

    const pubStats = await collectStatsAndVideos(pub);
    const subStats = await collectStatsAndVideos(sub);

    const flatten = (summaries, dir) =>
      summaries.flatMap((pc) => pc[dir].map((s) => ({ pcIdx: pc.idx, state: pc.connectionState, ...s })));

    const pubOut = flatten(pubStats.pcSummaries, "outbound").filter((s) => s.packetsSent > 0);
    const subIn = flatten(subStats.pcSummaries, "inbound").filter((s) => s.packetsReceived > 0);

    console.log(`\n[${target}] --- Publisher (${pubStats.pcCount} PCs) outbound-rtp ---`);
    for (const s of pubOut) {
      console.log(`  PC#${s.pcIdx}(${s.state}) ${s.kind} ${s.codec} pkts=${s.packetsSent} bytes=${s.bytesSent} frames=${s.framesEncoded} ${s.frameWidth}x${s.frameHeight}`);
    }
    console.log(`[${target}] --- Receiver (${subStats.pcCount} PCs) inbound-rtp ---`);
    for (const s of subIn) {
      console.log(`  PC#${s.pcIdx}(${s.state}) ${s.kind} ${s.codec} pkts=${s.packetsReceived} bytes=${s.bytesReceived} frames=${s.framesDecoded} ${s.frameWidth}x${s.frameHeight} audioEnergy=${s.totalAudioEnergy.toFixed(4)}`);
    }
    console.log(`[${target}] --- Receiver <video> elements (${subStats.videos.length}) ---`);
    for (const v of subStats.videos) {
      console.log(`  <video id="${v.id}" data-test="${v.dataTest}"> ${v.videoWidth}x${v.videoHeight} ready=${v.readyState} paused=${v.paused} nonBlack=${v.nonBlackPixels}/2304 changed=${v.changedPixels}`);
    }
    console.log(`[${target}] --- Receiver <audio> elements (${subStats.audios.length}) ---`);
    for (const a of subStats.audios) {
      console.log(`  <audio id="${a.id}"> ready=${a.readyState} paused=${a.paused} muted=${a.muted} tracks=${a.tracks}`);
    }
    if (pubStats.errors.length || subStats.errors.length) {
      console.log(`[${target}] Page errors:`, { pub: pubStats.errors, sub: subStats.errors });
    }

    // Assertions:
    const pubAudioOut = pubOut.filter((s) => s.kind === "audio" && s.packetsSent >= 20 && s.bytesSent > 500);
    const pubVideoOut = pubOut.filter((s) => s.kind === "video" && s.packetsSent >= 20 && s.framesEncoded >= 10 && s.frameWidth > 0);

    const subAudioIn = subIn.filter((s) => s.kind === "audio" && s.packetsReceived >= 20 && s.bytesReceived > 500);
    const subVideoIn = subIn.filter((s) => s.kind === "video" && s.packetsReceived >= 20 && s.framesDecoded >= 10 && s.frameWidth > 0);
    const liveVideos = subStats.videos.filter((v) => v.videoWidth > 0 && v.videoHeight > 0 && v.nonBlackPixels > 100 && v.changedPixels > 20);

    const checks = [
      ["Publisher outbound audio (Opus)", pubAudioOut.length >= 1],
      ["Publisher outbound video streams (webcam + screenshare >= 2)", pubVideoOut.length >= 2],
      ["Receiver inbound audio (packets & bytes received)", subAudioIn.length >= 1],
      ["Receiver inbound video streams (webcam + screenshare >= 2)", subVideoIn.length >= 2],
      ["Receiver decoded live non-black <video> elements (>= 2: webcam + screenshare)", liveVideos.length >= 2],
    ];

    let allPass = true;
    console.log(`\n[${target}] === Verification Summary ===`);
    for (const [desc, ok] of checks) {
      console.log(`  ${ok ? "PASS" : "FAIL"}: ${desc}`);
      if (!ok) allPass = false;
    }

    if (!allPass) {
      console.log(`[${target}] Publisher console errors/warns:`, pub.consoleLogs.slice(-15));
      console.log(`[${target}] Receiver console errors/warns:`, sub.consoleLogs.slice(-15));
    }
    return allPass;
  } finally {
    await cdp.send("Target.disposeBrowserContext", { browserContextId: pub.browserContextId }).catch(() => {});
    await cdp.send("Target.disposeBrowserContext", { browserContextId: sub.browserContextId }).catch(() => {});
  }
}

const chrome = await launchChrome();
let overall = true;
try {
  for (const t of targets) {
    const ok = await verifyTarget(chrome.cdp, t);
    if (!ok) overall = false;
  }
} finally {
  chrome.cleanup();
}

process.exit(overall ? 0 : 1);
