#!/usr/bin/env node
// Real Headless GTK4 UI Live Interop Test against local Docker BBB 3.0 & BBB 4.0:
// Launches the ACTUAL `conflux` GTK4 desktop binary under Xvfb alongside an Official BBB HTML5
// Chrome client and exercises real GTK4 button clicks (Mic, Camera OFF/ON, Screen Share ON/OFF,
// Camera restore after Screen Share, Chat, Raise Hand, Leave), verifying bidirectional media
// rendering in BOTH Browser <video> elements AND GTK4 gdk::Paintable tiles + PNG snapshots.
//
// Usage: node docker/verify-conflux-ui-live.mjs [v3|v4|all] [outDir]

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
const outBase = process.argv[3] || path.join(os.tmpdir(), "conflux-ui-live");
const targets = targetArg === "all" ? ["v3", "v4"] : [targetArg];
fs.mkdirSync(outBase, { recursive: true });

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function createJoinUrl(target, meetingId, name, role) {
  return execFileSync(BBB_CTL, ["create-join", target, meetingId, name, role], { encoding: "utf8" }).trim();
}

class CdpClient {
  constructor(wsUrl) { this.wsUrl = wsUrl; this.nextId = 1; this.pending = new Map(); }
  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((res, rej) => {
      this.ws.addEventListener("open", res, { once: true });
      this.ws.addEventListener("error", rej, { once: true });
    });
    this.ws.addEventListener("message", (ev) => {
      const m = JSON.parse(ev.data.toString());
      if (m.id && this.pending.has(m.id)) {
        const { resolve, reject } = this.pending.get(m.id);
        this.pending.delete(m.id);
        if (m.error) reject(new Error(m.error.message));
        else resolve(m.result);
      }
    });
  }
  send(method, params = {}, sessionId = undefined) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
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
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-uilive-chrome-"));
  const proc = spawn(findChromeBinary(), [
    "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
    "--ignore-certificate-errors", "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream", "--autoplay-policy=no-user-gesture-required",
    "--window-size=1280,800", "--remote-debugging-port=0",
    `--user-data-dir=${userDataDir}`, "about:blank",
  ], { stdio: ["ignore", "pipe", "pipe"] });
  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const t = setTimeout(() => reject(new Error(`Chrome timeout:\n${stderr}`)), 15000);
    proc.stderr.on("data", (c) => {
      stderr += c.toString();
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) { clearTimeout(t); resolve(m[1]); }
    });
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

async function joinBrowserWithCam(cdp, url, label) {
  const { browserContextId } = await cdp.send("Target.createBrowserContext");
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  await cdp.send("Page.enable", {}, sessionId);
  await cdp.send("Runtime.enable", {}, sessionId);
  await cdp.send("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false }, sessionId);
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `
      window.__bbbPcs = [];
      const OrigPC = window.RTCPeerConnection;
      window.RTCPeerConnection = function(...args) {
        const pc = new OrigPC(...args);
        window.__bbbPcs.push(pc);
        return pc;
      };
      window.RTCPeerConnection.prototype = OrigPC.prototype;
    `,
  }, sessionId);

  const evalJs = async (expression) => {
    const r = await cdp.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (r.exceptionDetails) throw new Error(`[${label}] ${r.exceptionDetails.text}`);
    return r.result?.value;
  };
  const tryClick = async (sels, ms = 3000) => {
    const d = Date.now() + ms;
    while (Date.now() < d) {
      const hit = await evalJs(`(() => {
        for (const s of ${JSON.stringify(sels)}) {
          const el = document.querySelector(s);
          if (el && !el.disabled && el.offsetParent !== null) { el.click(); return s; }
        }
        return null;
      })()`);
      if (hit) return hit;
      await sleep(250);
    }
    return null;
  };

  await cdp.send("Page.navigate", { url }, sessionId);
  const waitAudioControls = () => evalJs(`(async () => {
    const d = Date.now() + 60000;
    const sels = ['[data-test="microphoneBtn"]','[data-test="unmuteMicButton"]','[data-test="joinAudio"]','[data-test="muteMicButton"]','[data-test="audioDropdownMenu"]'];
    while (Date.now() < d) {
      for (const s of sels) {
        const el = document.querySelector(s);
        if (el && !el.disabled && el.offsetParent !== null) {
          if (s.includes("microphone") || s.includes("unmute") || s.includes("joinAudio")) { el.click(); return "clicked:" + s; }
          return "already:" + s;
        }
      }
      await new Promise(r => setTimeout(r, 250));
    }
    return null;
  })()`);
  let aState = await waitAudioControls();
  if (!aState) {
    await cdp.send("Page.reload", {}, sessionId);
    aState = await waitAudioControls();
  }
  if (!aState) {
    const curUrl = await evalJs("location.href");
    throw new Error(`[${label}] Timed out waiting for BBB HTML5 UI to finish loading (${curUrl})`);
  }
  if (aState === 'clicked:[data-test="joinAudio"]') await tryClick(['[data-test="microphoneBtn"]'], 4000);
  await tryClick(['[data-test="echoYesBtn"]'], 2000);
  await evalJs(`(async () => { const d = Date.now()+20000; while(Date.now()<d){ if(!document.querySelector('[data-test="audioModal"]')) return; await new Promise(r=>setTimeout(r,250)); } })()`);
  await sleep(500);
  await tryClick(['[data-test="sessionDetailsModal"] [data-test="closeModal"]', '[data-test="closeModal"]'], 1200);
  await tryClick(['[data-test="unmuteMicButton"]'], 1200);
  await tryClick(['[data-test="joinVideo"]'], 15000);
  await sleep(700);
  for (let i = 0; i < 8; i++) {
    if (!await evalJs(`!!document.querySelector('#preview')`)) break;
    await tryClick(['[data-test="startSharingWebcam"]', '[data-test="startSharingCamera"]'], 2500);
    await sleep(500);
  }
  return {
    browserContextId, sessionId, evalJs,
    screenshot: async (p) => {
      const { data } = await cdp.send("Page.captureScreenshot", { format: "png" }, sessionId);
      fs.writeFileSync(p, Buffer.from(data, "base64"));
    },
  };
}

async function inspectVideos(tab) {
  return await tab.evalJs(`(async () => {
    const vEls = Array.from(document.querySelectorAll("video"));
    const grab = (v) => {
      if (!v.videoWidth || !v.videoHeight) return null;
      const c = document.createElement("canvas"); c.width = 70; c.height = 40;
      const ctx = c.getContext("2d"); ctx.drawImage(v, 0, 0, 70, 40);
      return ctx.getImageData(0, 0, 70, 40).data;
    };
    const s1 = vEls.map(grab);
    await new Promise(r => setTimeout(r, 600));
    const s2 = vEls.map(grab);
    return vEls.map((v, i) => {
      let nonBlack = 0, changed = 0, greenPx = 0, whitePx = 0;
      if (s1[i] && s2[i]) {
        for (let p = 0; p < s1[i].length; p += 4) {
          const r = s2[i][p], g = s2[i][p+1], b = s2[i][p+2];
          if (r + g + b > 15) nonBlack++;
          if (g > 100 && g > r + 40 && g > b + 40) greenPx++;
          if (r > 180 && g > 180 && b > 180) whitePx++;
          if (Math.abs(s1[i][p]-r)+Math.abs(s1[i][p+1]-g)+Math.abs(s1[i][p+2]-b) > 6) changed++;
        }
      }
      // Browser fake cam is all-green (greenPx > 1500); Conflux CONFLUX_FAKE_MEDIA=1 uses
      // GStreamer videotestsrc pattern=ball (bright moving white ball on dark background).
      // With 3-layer simulcast (q=160x120, h=320x240, f=640x480), LiveKit adaptiveStream
      // selects 160x120 ("q") when the webcam tile sits in BBB 4.0's top filmstrip strip.
      const isConfluxLive = v.videoWidth >= 160 && nonBlack >= 4 && changed >= 8 && greenPx < 100 && whitePx >= 1;
      return { id: v.id || "", w: v.videoWidth, h: v.videoHeight, nonBlack, changed, greenPx, whitePx, isConfluxLive };
    });
  })()`);
}

async function waitFileText(file, expected, ms = 45000) {
  const d = Date.now() + ms;
  while (Date.now() < d) {
    if (fs.existsSync(file) && fs.readFileSync(file, "utf8").trim() === expected) return true;
    await sleep(150);
  }
  return false;
}

function readMetrics(dir) {
  const p = path.join(dir, "metrics.json");
  if (!fs.existsSync(p)) return null;
  try { return JSON.parse(fs.readFileSync(p, "utf8")); } catch { return null; }
}

console.log("[UI-LIVE] Pre-building conflux-ui binary & ui_e2e headless runner...");
execFileSync("cargo", ["test", "-p", "conflux-ui", "--test", "ui_e2e", "--no-run"], {
  cwd: REPO_ROOT, stdio: "inherit",
});

let overallOk = true;

for (const target of targets) {
  console.log(`\n${"=".repeat(72)}`);
  console.log(`[UI-LIVE ${target.toUpperCase()}] Real Headless GTK4 Conflux UI <-> Official BBB HTML5 Browser`);
  console.log(`${"=".repeat(72)}`);

  const runDir = path.join(outBase, `ui_live_${target}`);
  fs.rmSync(runDir, { recursive: true, force: true });
  fs.mkdirSync(runDir, { recursive: true });
  const meetingId = `ui-live-${target}-${Date.now()}`;
  const urlBrowser = createJoinUrl(target, meetingId, "BBB Browser", "MODERATOR");
  const urlGtk = createJoinUrl(target, meetingId, "Conflux GTK4", "MODERATOR");

  let seq = 0;
  const sendUiCmd = async (cmd) => {
    seq += 1;
    const tag = `${seq}`;
    fs.writeFileSync(path.join(runDir, "cmd.txt"), `${tag}:${cmd}`);
    const ok = await waitFileText(path.join(runDir, "ack.txt"), `${tag}:ok`, 20000);
    if (!ok) throw new Error(`GTK4 UI did not ack command '${cmd}'`);
  };

  const logFd = fs.openSync(path.join(runDir, "gtk4.log"), "w");
  const gtkProc = spawn("cargo", [
    "test", "-p", "conflux-ui", "--test", "ui_e2e",
    "headless_gtk4_ui_live_bbb_interop_peer", "--", "--ignored", "--nocapture",
  ], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      SSL_CERT_FILE: CA_CERT,
      CONFLUX_LIVE_BBB_URL: urlGtk,
      CONFLUX_BBB_UI_INTEROP_DIR: runDir,
      RUST_LOG: "info,conflux_ui=info,conflux_core=info,conflux_bbb=info",
    },
    stdio: ["ignore", logFd, logFd],
  });
  const gtkExit = new Promise((r) => gtkProc.on("close", (code) => { fs.closeSync(logFd); r(code); }));

  const chrome = await launchChrome();
  const checks = [];
  const check = (name, ok) => {
    checks.push({ name, ok });
    console.log(`  ${ok ? "PASS" : "FAIL"}: ${name}`);
    if (!ok) overallOk = false;
  };

  try {
    const bTab = await joinBrowserWithCam(chrome.cdp, urlBrowser, `Browser-${target}`);
    const joined = await waitFileText(path.join(runDir, "status.txt"), "joined", 45000);
    if (!joined) throw new Error(`GTK4 UI failed to join ${target} — see ${path.join(runDir, "gtk4.log")}`);

    // Enable Mic, Camera, Sidebar & Raise Hand via REAL GTK4 buttons
    await sendUiCmd("sidebar");
    await sendUiCmd("mic_on");
    await sendUiCmd("cam_on");
    await sendUiCmd("hand_toggle");
    await sendUiCmd(`chat:Hello from REAL Conflux GTK4 (${target})!`);

    // Wait for Browser's webcam tile to decode into GTK4 gdk::Paintable & inbound audio to arrive
    let mCam = null;
    for (let i = 0; i < 30; i++) {
      mCam = readMetrics(runDir);
      const hasRemote = (mCam?.remoteTiles || []).some((t) => t.width > 0 && t.height > 0);
      if (mCam && hasRemote && mCam.audioRxPackets >= 20 && mCam.micSentPackets >= 20 && mCam.videoTxFrames >= 20 && mCam.localPipWidth > 0) {
        break;
      }
      await sleep(500);
    }
    console.log(`[${target}][GTK4 metrics during Cam ON]`, JSON.stringify(mCam));
    check(
      "U1. Real GTK4 UI renders Browser live webcam in gdk::Paintable + decodes inbound Opus audio",
      Boolean(mCam && (mCam.remoteTiles || []).some((t) => t.width > 0 && t.height > 0) && mCam.audioRxPackets >= 20)
    );
    if (target === "v4") {
      const lf = mCam?.simulcastLayerFrames || {};
      check(
        "U1b. BBB 4.0 LiveKit negotiates & encodes live 3-layer Simulcast (q / h / f)",
        Boolean(
          mCam?.simulcastEnabled
          && JSON.stringify(mCam?.simulcastActiveRids) === JSON.stringify(["q", "h", "f"])
          && (lf.q || 0) >= 10 && (lf.h || 0) >= 10 && (lf.f || 0) >= 10
        )
      );
    } else {
      check(
        "U1b. BBB 3.0 bbb-webrtc-sfu auto-selects single-layer webcam encoding cleanly",
        Boolean(mCam && mCam.simulcastEnabled === false && mCam.videoTxFrames >= 15)
      );
    }

    // Verify Browser renders Conflux GTK4's live moving webcam & received GTK4's chat
    let bVidsCam = [];
    for (let i = 0; i < 16; i++) {
      bVidsCam = await inspectVideos(bTab);
      if (bVidsCam.some((v) => v.isConfluxLive && v.id !== "screenshareVideo")) break;
      await sleep(1000);
    }
    console.log(`[${target}][Browser <video>s with GTK4 Cam ON]`, bVidsCam);
    check(
      "U2. Official BBB Browser renders Conflux GTK4 live moving webcam + local PiP live",
      Boolean(
        bVidsCam.some((v) => v.isConfluxLive && v.id !== "screenshareVideo")
        && mCam?.localPipVisible && mCam?.localPipWidth > 0 && mCam?.micSentPackets >= 20
      )
    );

    let browserSeesChat = false;
    let mChat = mCam;
    for (let i = 0; i < 8; i++) {
      browserSeesChat = await bTab.evalJs(`document.body.innerText.includes("Hello from REAL Conflux GTK4 (${target})!")`);
      mChat = readMetrics(runDir) || mCam;
      if (browserSeesChat && (mChat?.chatCount || 0) >= 1) break;
      await sleep(400);
    }
    check(
      "U3. Real GTK4 Chat send delivers message to BBB Browser Public Chat & displays in GTK4 chat list",
      Boolean(browserSeesChat && (mChat?.chatCount || 0) >= 1)
    );

    // U3b. Verify live BBB Read-Only Presentation slide (`default.pdf` SVG) rendered on GTK4 stage + Speaker Mute & HW-Accel CPU fallback toggles
    let mSlide = mCam;
    for (let i = 0; i < 16 && !(mSlide?.stageWidth > 0 && mSlide?.stageHeight > 0); i++) {
      await sleep(500);
      mSlide = readMetrics(runDir);
    }
    await sendUiCmd("speaker_toggle");
    const mSpkMuted = readMetrics(runDir);
    await sendUiCmd("speaker_toggle");
    const mSpkUnmuted = readMetrics(runDir);
    await sendUiCmd("hw_accel_off");
    const mHwOff = readMetrics(runDir);
    await sendUiCmd("hw_accel_on");
    const mHwOn = readMetrics(runDir);
    check(
      "U3b. Live BBB default.pdf Presentation renders on GTK4 Stage + Speaker Mute & HW-Accel CPU fallback toggle cleanly",
      Boolean(
        (mSlide?.stageWidth || 0) > 0 && (mSlide?.stageHeight || 0) > 0
        && mSpkMuted?.speakerMuted === true && mSpkUnmuted?.speakerMuted === false
        && mHwOff?.hwAccelEnabled === false && mHwOn?.hwAccelEnabled === true
      )
    );

    await sendUiCmd("snap:gtk4_meeting_cam.png");
    await bTab.screenshot(path.join(runDir, "browser_with_gtk4_cam.png"));

    // Toggle GTK4 Camera OFF -> ON
    await sendUiCmd("cam_off");
    let camOffOk = false;
    for (let i = 0; i < 14; i++) {
      const vs = await inspectVideos(bTab);
      if (vs.filter((v) => v.isConfluxLive && v.id !== "screenshareVideo").length === 0) { camOffOk = true; break; }
      await sleep(800);
    }
    await sendUiCmd("cam_on");
    let camOnOk = false;
    for (let i = 0; i < 16; i++) {
      const vs = await inspectVideos(bTab);
      if (vs.some((v) => v.isConfluxLive && v.id !== "screenshareVideo")) { camOnOk = true; break; }
      await sleep(800);
    }
    check(
      "U4. Real GTK4 Camera button OFF -> ON removes and restores live webcam in BBB Browser",
      camOffOk && camOnOk
    );

    // Start Screen Share via REAL GTK4 share_btn (keeping webcam concurrently active!)
    await sendUiCmd("ss_on");
    let bVidsSS = [];
    for (let i = 0; i < 20; i++) {
      bVidsSS = await inspectVideos(bTab);
      const ssReady = bVidsSS.some((v) => v.id === "screenshareVideo" && v.w >= 1000 && v.isConfluxLive);
      const camReady = bVidsSS.some((v) => v.id !== "screenshareVideo" && v.isConfluxLive);
      if (ssReady && camReady) break;
      await sleep(1000);
    }
    console.log(`[${target}][Browser <video>s with GTK4 Screen Share]`, bVidsSS);
    const hasLiveSS = bVidsSS.some((v) => v.id === "screenshareVideo" && v.w >= 1000 && v.isConfluxLive);
    const hasConcurrentCam = bVidsSS.some((v) => v.id !== "screenshareVideo" && v.isConfluxLive);
    const mDuringSS = readMetrics(runDir);
    check(
      "U5. Real GTK4 Share button streams live 1280x720 screen share + concurrent webcam + opens Presenter Companion",
      Boolean(hasLiveSS && hasConcurrentCam && mDuringSS?.presenterWindowVisible)
    );

    // U5b. Verify Screen Share Audio reaches Official BBB Browser EVEN WITH CONFLUX MIC MUTED + live toggle OFF -> ON!
    await sendUiCmd("mic_off");
    await sleep(600);
    const readBrowserAudio = async () => bTab.evalJs(`(async () => {
      const tracks = [];
      let totalPkts = 0, totalEnergy = 0;
      for (const pc of (window.__bbbPcs || [])) {
        const rep = await pc.getStats();
        rep.forEach((v) => {
          if (v.type === "inbound-rtp" && v.kind === "audio") {
            const pkts = v.packetsReceived || 0;
            const energy = v.totalAudioEnergy || 0;
            totalPkts += pkts;
            totalEnergy += energy;
            tracks.push({ mid: v.mid, pkts, energy: Number(energy.toFixed(4)) });
          }
        });
      }
      const ssAudioTracks = document.getElementById("screenshareVideo")?.srcObject?.getAudioTracks()?.length || 0;
      return { totalPkts, totalEnergy, trackCount: tracks.length, ssAudioTracks, tracks };
    })()`);
    const audioBefore = await readBrowserAudio();
    await sleep(2200);
    const audioAfter = await readBrowserAudio();
    const mSS = readMetrics(runDir);
    const audioPktDelta = audioAfter.totalPkts - audioBefore.totalPkts;
    const audioEnergyDelta = audioAfter.totalEnergy - audioBefore.totalEnergy;
    await sendUiCmd("sa_toggle");
    const mSaMuted = readMetrics(runDir);
    await sendUiCmd("sa_toggle");
    await sleep(400);
    const mSaResumed = readMetrics(runDir);
    console.log(`[${target}][Screen Share Audio while Mic Muted]`, JSON.stringify({
      micMuted: mSS?.micMuted,
      screenAudioActive: mSS?.screenAudioActive,
      screenAudioTxPackets: mSS?.screenAudioTxPackets,
      saToggleMuted: mSaMuted?.screenAudioActive === false,
      saToggleResumed: mSaResumed?.screenAudioActive === true,
      audioPktDelta,
      audioEnergyDelta: Number(audioEnergyDelta.toFixed(4)),
      audioTracksAfter: audioAfter.tracks,
      ssAudioTracks: audioAfter.ssAudioTracks,
    }));
    check(
      "U5b. Screen Share Audio streams to Official BBB Browser while mic is muted & toggles OFF -> ON live",
      Boolean(
        mSS?.micMuted
        && mSS?.screenAudioActive
        && (mSS?.screenAudioTxPackets || 0) >= 10
        && mSaMuted?.screenAudioActive === false
        && mSaResumed?.screenAudioActive === true
        && (mSaResumed?.screenAudioTxPackets || 0) > (mSaMuted?.screenAudioTxPackets || 0)
        && audioPktDelta >= 20
        && audioEnergyDelta > 0.0005
      )
    );
    await sendUiCmd("mic_on");

    await sendUiCmd("snap:gtk4_meeting_ss.png");
    await bTab.screenshot(path.join(runDir, "browser_with_gtk4_ss.png"));

    // Stop Screen Share via REAL GTK4 share_btn -> Re-enable Camera via REAL GTK4 cam_btn
    await sendUiCmd("ss_off");
    await sleep(1500);
    await sendUiCmd("cam_on");
    let camAfterSsOk = false;
    for (let i = 0; i < 18; i++) {
      const vs = await inspectVideos(bTab);
      const ssGone = !vs.some((v) => v.id === "screenshareVideo" && v.w > 0);
      const camBack = vs.some((v) => v.id !== "screenshareVideo" && v.isConfluxLive);
      if (ssGone && camBack) { camAfterSsOk = true; break; }
      await sleep(800);
    }
    check(
      "U6. Real GTK4 Stop Share -> Camera ON stops screen share and restores live webcam",
      camAfterSsOk
    );

    // Clean leave via REAL GTK4 leave_btn
    await sendUiCmd("hand_toggle");
    await sendUiCmd("leave");
    const exitCode = await Promise.race([gtkExit, sleep(15000).then(() => -1)]);
    const snap1 = path.join(runDir, "gtk4_meeting_cam.png");
    const snap2 = path.join(runDir, "gtk4_meeting_ss.png");
    check(
      "U7. Real GTK4 UI captured valid PNG snapshots & left meeting cleanly (exit code 0)",
      exitCode === 0
      && fs.existsSync(snap1) && fs.statSync(snap1).size > 10_000
      && fs.existsSync(snap2) && fs.statSync(snap2).size > 10_000
    );
  } finally {
    chrome.cleanup();
    try { gtkProc.kill("SIGTERM"); } catch {}
  }
}

process.exit(overallOk ? 0 : 1);
