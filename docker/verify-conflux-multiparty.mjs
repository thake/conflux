#!/usr/bin/env node
// Comprehensive Multi-Participant & Media Toggle Test Suite for BBB 3.0 & BBB 4.0:
//   Part A: 3–4 Participant Pure-Rust Toggle Matrix (6 scenarios: multi-cam, audio toggle,
//           2x cam OFF->ON, Cam ON->SS->Cam ON, Cam OFF->SS#1->SS#2, leave + late joiner)
//   Part B: 4-Participant Mixed Official Browser (x2) + Conflux Rust (x2) Interop:
//           - Browser 1 sees all 4 webcams (self + Browser 2 + Rust 1 SMPTE + Rust 2 SMPTE)
//           - Rust 1 toggles Cam OFF -> ON and Browser 1 sees clean disappear & SMPTE recovery
//           - Rust 1 starts 1280x720 SMPTE Screen Share while Browser 2 & Rust 2 keep webcams live
//           - Both Rust clients decode >= 2 remote webcams + audio
//
// Usage: node docker/verify-conflux-multiparty.mjs [v3|v4|all] [outDir]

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
const outBase = process.argv[3] || path.join(os.tmpdir(), "conflux-multiparty");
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
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-mp-chrome-"));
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
  const aState = await evalJs(`(async () => {
    const d = Date.now() + 35000;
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
      let nonBlack = 0, changed = 0, smpte = false;
      if (s1[i] && s2[i]) {
        for (let p = 0; p < s1[i].length; p += 4) {
          if (s2[i][p]+s2[i][p+1]+s2[i][p+2] > 15) nonBlack++;
          if (Math.abs(s1[i][p]-s2[i][p])+Math.abs(s1[i][p+1]-s2[i][p+1])+Math.abs(s1[i][p+2]-s2[i][p+2]) > 6) changed++;
        }
        const c = document.createElement("canvas"); c.width = v.videoWidth; c.height = v.videoHeight;
        const ctx = c.getContext("2d"); ctx.drawImage(v, 0, 0, c.width, c.height);
        const y = Math.floor(c.height * 0.35);
        const bars = [];
        for (let b = 0; b < 7; b++) {
          const px = ctx.getImageData(Math.floor(((b+0.5)/7)*c.width), y, 1, 1).data;
          bars.push([px[0], px[1], px[2]]);
        }
        const hi = (x) => x > 120, lo = (x) => x < 90;
        smpte = hi(bars[0][0])&&hi(bars[0][1])&&hi(bars[0][2]) && hi(bars[1][0])&&hi(bars[1][1])&&lo(bars[1][2])
             && lo(bars[2][0])&&hi(bars[2][1])&&hi(bars[2][2]) && lo(bars[3][0])&&hi(bars[3][1])&&lo(bars[3][2])
             && hi(bars[4][0])&&lo(bars[4][1])&&hi(bars[4][2]) && hi(bars[5][0])&&lo(bars[5][1])&&lo(bars[5][2])
             && lo(bars[6][0])&&lo(bars[6][1])&&hi(bars[6][2]);
      }
      return { id: v.id || "", w: v.videoWidth, h: v.videoHeight, nonBlack, changed, smpte };
    });
  })()`);
}

async function waitStatus(file, expected, ms = 40000) {
  const d = Date.now() + ms;
  while (Date.now() < d) {
    if (fs.existsSync(file) && fs.readFileSync(file, "utf8").trim() === expected) return true;
    await sleep(200);
  }
  return false;
}

console.log("[SUITE] Pre-building live_bbb_multiparty test binary...");
execFileSync("cargo", ["test", "-p", "conflux-core", "--test", "live_bbb_multiparty", "--no-run"], {
  cwd: REPO_ROOT, stdio: "inherit",
});

const chrome = await launchChrome();
let allOk = true;

try {
  for (const target of targets) {
    console.log(`\n======================================================================`);
    console.log(`[SUITE ${target.toUpperCase()}] PART A: 3-4 Participant Rust Toggle Matrix (6 Scenarios)`);
    console.log(`======================================================================`);
    const dirA = path.join(outBase, `mp_${target}_rust`);
    fs.rmSync(dirA, { recursive: true, force: true });
    fs.mkdirSync(dirA, { recursive: true });
    const midA = `mp-rust-${target}-${Date.now()}`;

    try {
      execFileSync("cargo", [
        "test", "-p", "conflux-core", "--test", "live_bbb_multiparty",
        "live_bbb_multiparty_toggle_matrix", "--", "--ignored", "--nocapture",
      ], {
        cwd: REPO_ROOT,
        stdio: "inherit",
        env: {
          ...process.env,
          SSL_CERT_FILE: CA_CERT,
          CONFLUX_MP_URL_ALICE: createJoinUrl(target, midA, "Alice", "MODERATOR"),
          CONFLUX_MP_URL_BOB: createJoinUrl(target, midA, "Bob", "MODERATOR"),
          CONFLUX_MP_URL_CAROL: createJoinUrl(target, midA, "Carol", "VIEWER"),
          CONFLUX_MP_URL_DAVE: createJoinUrl(target, midA, "Dave", "VIEWER"),
          CONFLUX_MP_OUT_DIR: dirA,
        },
      });
      console.log(`[SUITE ${target.toUpperCase()}] PART A: PASS (all 6 scenarios)!`);
    } catch (e) {
      console.error(`[SUITE ${target.toUpperCase()}] PART A: FAILED!`);
      allOk = false;
    }

    console.log(`\n======================================================================`);
    console.log(`[SUITE ${target.toUpperCase()}] PART B: 4-Participant Mixed Browser (x2) + Conflux Rust (x2)`);
    console.log(`======================================================================`);
    const dirB = path.join(outBase, `mp_${target}_mixed`);
    fs.rmSync(dirB, { recursive: true, force: true });
    fs.mkdirSync(dirB, { recursive: true });
    const p1Dir = path.join(dirB, "rust1");
    const p2Dir = path.join(dirB, "rust2");
    fs.mkdirSync(p1Dir, { recursive: true });
    fs.mkdirSync(p2Dir, { recursive: true });
    const midB = `mp-mixed-${target}-${Date.now()}`;

    const spawnPeer = (pDir, name, role, pattern) => {
      const logFd = fs.openSync(path.join(pDir, "peer.log"), "w");
      const proc = spawn("cargo", [
        "test", "-p", "conflux-core", "--test", "live_bbb_multiparty",
        "live_bbb_mp_browser_peer", "--", "--ignored", "--nocapture",
      ], {
        cwd: REPO_ROOT,
        env: {
          ...process.env,
          SSL_CERT_FILE: CA_CERT,
          CONFLUX_PEER_URL: createJoinUrl(target, midB, name, role),
          CONFLUX_PEER_NAME: name,
          CONFLUX_PEER_PATTERN: pattern,
          CONFLUX_PEER_DIR: pDir,
        },
        stdio: ["ignore", logFd, logFd],
      });
      return { proc, logFd };
    };

    const r1 = spawnPeer(p1Dir, "Rust One", "MODERATOR", "smpte");
    const r2 = spawnPeer(p2Dir, "Rust Two", "VIEWER", "smpte");
    const b1 = await joinBrowserWithCam(chrome.cdp, createJoinUrl(target, midB, "Browser One", "MODERATOR"), `${target}-b1`);
    const b2 = await joinBrowserWithCam(chrome.cdp, createJoinUrl(target, midB, "Browser Two", "VIEWER"), `${target}-b2`);

    try {
      if (!await waitStatus(path.join(p1Dir, "status.txt"), "CAM_ON")) throw new Error("Rust One failed CAM_ON");
      if (!await waitStatus(path.join(p2Dir, "status.txt"), "CAM_ON")) throw new Error("Rust Two failed CAM_ON");
      await sleep(7000);

      const vAll4 = await inspectVideos(b1);
      await b1.screenshot(path.join(dirB, "mixed_4cams.png"));
      const liveAll4 = vAll4.filter((v) => v.w > 0 && v.nonBlack > 100 && v.changed > 0);
      const smpteCams = liveAll4.filter((v) => v.smpte);
      console.log(`[${target}][Mixed 4-Cam] Browser 1 <video>s:`, vAll4);

      // Toggle Rust One camera OFF -> ON
      fs.writeFileSync(path.join(p1Dir, "cmd.txt"), "CAM_OFF");
      await waitStatus(path.join(p1Dir, "status.txt"), "CAM_OFF");
      await sleep(3000);
      const vAfterOff = await inspectVideos(b1);
      const smpteAfterOff = vAfterOff.filter((v) => v.w > 0 && v.smpte);
      console.log(`[${target}][Mixed Rust1 OFF] Browser 1 smpte count=${smpteAfterOff.length}`);

      fs.writeFileSync(path.join(p1Dir, "cmd.txt"), "CAM_ON");
      await waitStatus(path.join(p1Dir, "status.txt"), "CAM_ON");
      await sleep(5000);
      const vAfterOn = await inspectVideos(b1);
      const smpteAfterOn = vAfterOn.filter((v) => v.w > 0 && v.smpte && v.changed > 0);
      console.log(`[${target}][Mixed Rust1 ON] Browser 1 smpte count=${smpteAfterOn.length}`);

      // Rust One starts Screen Share while Browser 2 & Rust 2 keep webcams ON
      fs.writeFileSync(path.join(p1Dir, "cmd.txt"), "SS_ON");
      await waitStatus(path.join(p1Dir, "status.txt"), "SS_ON");
      await sleep(6000);
      const vWithSS = await inspectVideos(b1);
      await b1.screenshot(path.join(dirB, "mixed_with_ss.png"));
      const ssEl = vWithSS.find((v) => v.id === "screenshareVideo" && v.w >= 640 && v.smpte && v.changed > 0);
      const otherCamsDuringSS = vWithSS.filter((v) => v.id !== "screenshareVideo" && v.w > 0 && v.nonBlack > 100 && v.changed > 0);
      console.log(`[${target}][Mixed Rust1 SS] Browser 1 <video>s:`, vWithSS);

      // Stop both Rust peers and inspect their decoded inbound streams
      fs.writeFileSync(path.join(p1Dir, "cmd.txt"), "DONE");
      fs.writeFileSync(path.join(p2Dir, "cmd.txt"), "DONE");
      await Promise.all([
        new Promise((res) => r1.proc.once("exit", res)),
        new Promise((res) => r2.proc.once("exit", res)),
      ]);
      fs.closeSync(r1.logFd);
      fs.closeSync(r2.logFd);

      const res1 = JSON.parse(fs.readFileSync(path.join(p1Dir, "result.json"), "utf8"));
      const res2 = JSON.parse(fs.readFileSync(path.join(p2Dir, "result.json"), "utf8"));
      console.log(`[${target}][Mixed Rust RX]`, { res1, res2 });

      const checks = [
        ["B1. Browser 1 renders all 4 live webcams simultaneously (2 Browsers + 2 Rust SMPTE)", liveAll4.length >= 4 && smpteCams.length >= 2],
        ["B2. Rust 1 Cam OFF removes 1 SMPTE stream cleanly (leaves Rust 2 SMPTE)", smpteAfterOff.length === 1],
        ["B3. Rust 1 Cam ON restores 2nd SMPTE stream cleanly with live motion", smpteAfterOn.length >= 2],
        ["B4. Rust 1 Screen Share (1280x720 SMPTE) renders while Browser 2 & Rust 2 webcams stay live", !!ssEl && otherCamsDuringSS.length >= 3],
        ["B5. Rust 1 decoded >= 3 remote streams (Browser 1 + Browser 2 + Rust 2) + live audio", res1.audioRms > 0.005 && res1.videoTracks.length >= 3],
        ["B6. Rust 2 decoded >= 3 remote streams (Browser 1 + Browser 2 + Rust 1 / SS) + live audio", res2.audioRms > 0.005 && res2.videoTracks.length >= 3],
      ];
      for (const [desc, ok] of checks) {
        console.log(`  ${ok ? "PASS" : "FAIL"}: ${desc}`);
        if (!ok) allOk = false;
      }
    } finally {
      try { r1.proc.kill("SIGTERM"); } catch {}
      try { r2.proc.kill("SIGTERM"); } catch {}
      await chrome.cdp.send("Target.disposeBrowserContext", { browserContextId: b1.browserContextId }).catch(() => {});
      await chrome.cdp.send("Target.disposeBrowserContext", { browserContextId: b2.browserContextId }).catch(() => {});
    }
  }
} finally {
  chrome.cleanup();
}

process.exit(allOk ? 0 : 1);
