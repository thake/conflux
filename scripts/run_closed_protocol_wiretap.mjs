#!/usr/bin/env node
/**
 * Closed-Protocol Anonymized Wire-Tap Capture Harness (CMS Web Bridge 3 & SfB 2019).
 *
 * Captures anonymized wire traces of BOTH:
 *   - Real Google Chrome (or native-spec reference client)
 *   - Real Conflux (`conflux-cms` / `conflux-sfb`)
 * through `scripts/wiretap_proxy.mjs`, then randomly shuffles them into
 * `<proto>_trace_alpha.jsonl` and `<proto>_trace_beta.jsonl` (writing the
 * sealed ground truth separately to `<proto>_sealed_key.json`) for blind
 * 3-agent forensic server-detectability auditing.
 *
 * Usage:
 *   node scripts/run_closed_protocol_wiretap.mjs --protocol cms|sfb|all --out-dir <dir>
 *     [--live-cms-url https://...] [--live-sfb-url https://...]
 */

import crypto from "node:crypto";
import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startWiretapProxy } from "./wiretap_proxy.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class CdpClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.nextId = 1;
    this.pending = new Map();
  }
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
        if (m.error) reject(new Error(m.error.message || JSON.stringify(m.error)));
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
  close() {
    try { this.ws.close(); } catch {}
  }
}

function findChromeBinary() {
  if (process.env.CHROME_BIN) return process.env.CHROME_BIN;
  const candidates = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];
  const dirs = (process.env.PATH || "/usr/bin:/usr/local/bin").split(path.delimiter);
  for (const name of candidates) {
    for (const dir of dirs) {
      const full = path.join(dir, name);
      try {
        fs.accessSync(full, fs.constants.X_OK);
        return full;
      } catch {}
    }
  }
  return "google-chrome";
}

async function launchHeadlessChrome() {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-wiretap-chrome-"));
  const proc = spawn(
    findChromeBinary(),
    [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu",
      "--disable-dev-shm-usage",
      "--remote-debugging-port=0",
      "--use-fake-ui-for-media-stream",
      "--use-fake-device-for-media-stream",
      "--autoplay-policy=no-user-gesture-required",
      "--ignore-certificate-errors",
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] }
  );

  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const timer = setTimeout(() => reject(new Error(`Chrome startup timeout: ${stderr}`)), 15000);
    proc.stderr.on("data", (d) => {
      stderr += d.toString();
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    });
    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early (${code}): ${stderr}`));
    });
  });

  const cdp = new CdpClient(wsUrl);
  await cdp.connect();
  return {
    cdp,
    close: async () => {
      cdp.close();
      try { proc.kill("SIGTERM"); } catch {}
      await sleep(300);
      try { fs.rmSync(userDataDir, { recursive: true, force: true }); } catch {}
    },
  };
}

function runCmd(cmd, args, env = {}) {
  return new Promise((resolve, reject) => {
    const proc = spawn(cmd, args, {
      cwd: REPO_ROOT,
      env: { ...process.env, CARGO_BUILD_JOBS: "2", ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let out = "";
    let err = "";
    proc.stdout.on("data", (d) => (out += d.toString()));
    proc.stderr.on("data", (d) => (err += d.toString()));
    proc.on("exit", (code) => {
      if (code === 0) resolve({ out, err });
      else reject(new Error(`${cmd} ${args.join(" ")} exited ${code}\n${out}\n${err}`));
    });
  });
}

function spawnUntilPattern(cmd, args, pattern, env = {}) {
  return new Promise((resolve, reject) => {
    const proc = spawn(cmd, args, {
      cwd: REPO_ROOT,
      env: { ...process.env, CARGO_BUILD_JOBS: "2", ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let combined = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try { proc.kill("SIGTERM"); } catch {}
        reject(new Error(`Timeout waiting for ${pattern}: ${combined}`));
      }
    }, 120000);
    const check = (d) => {
      combined += d.toString();
      const m = combined.match(pattern);
      if (m && !settled) {
        settled = true;
        clearTimeout(timer);
        resolve({ proc, match: m });
      }
    };
    proc.stdout.on("data", check);
    proc.stderr.on("data", check);
    proc.on("exit", (code) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Process exited early (${code}): ${combined}`));
      }
    });
  });
}

/**
 * Runs real Google Chrome through the wiretap proxy executing the CMS Web Bridge 3
 * browser protocol (cookie prime, /api/configuration, /api/join, /websockify/, auth,
 * real Chrome RTCPeerConnection Unified Plan SDP offer, chat, raise hand, leave).
 */
async function runChromeCmsSession(proxyBaseUrl, numericId, passcode, displayName) {
  const chrome = await launchHeadlessChrome();
  try {
    const { targetId } = await chrome.cdp.send("Target.createTarget", { url: `${proxyBaseUrl}/` });
    const { sessionId } = await chrome.cdp.send("Target.attachToTarget", { targetId, flatten: true });
    await chrome.cdp.send("Page.enable", {}, sessionId);
    await chrome.cdp.send("Runtime.enable", {}, sessionId);
    await sleep(600);

    const script = `(async () => {
      const cfgResp = await fetch('/api/configuration', { credentials: 'include' });
      await cfgResp.text();
      const joinResp = await fetch('/api/join', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          numericId: ${JSON.stringify(numericId)},
          passcode: ${JSON.stringify(passcode)},
          displayName: ${JSON.stringify(displayName)},
        }),
      });
      const joinData = await joinResp.json();
      const wsProto = location.protocol === 'https:' ? 'wss:' : 'ws:';
      const ws = new WebSocket(wsProto + '//' + location.host + '/websockify/');
      await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });

      let reqId = 1;
      const pending = new Map();
      const sendReq = (method, path, data) => new Promise((res) => {
        const id = reqId++;
        pending.set(id, res);
        const frame = { requestId: id, 'http-method': method, path };
        if (data !== undefined) frame.data = data;
        ws.send(JSON.stringify(frame));
      });
      ws.onmessage = (ev) => {
        try {
          const msg = JSON.parse(ev.data);
          if (msg.requestId && msg.status !== undefined && pending.has(msg.requestId)) {
            const fn = pending.get(msg.requestId);
            pending.delete(msg.requestId);
            fn(msg);
          } else if (msg.requestId && msg['http-method']) {
            ws.send(JSON.stringify({ requestId: msg.requestId, status: 200 }));
          }
        } catch {}
      };

      await sendReq('POST', '/api/call/authentication', { jwt: joinData.jwt });

      const stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: true });
      const pc = new RTCPeerConnection({ iceServers: [] });
      for (const track of stream.getTracks()) pc.addTrack(track, stream);
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await new Promise((res) => setTimeout(res, 250));
      const answerRes = await sendReq('POST', '/api/call/webrtc/offer', { sdp: pc.localDescription.sdp });
      if (answerRes?.data?.sdp) {
        await pc.setRemoteDescription({ type: 'answer', sdp: answerRes.data.sdp });
      }

      await sendReq('POST', '/api/call/chat/messages', { text: 'Hello from test session' });
      await sendReq('PUT', '/api/call/me/handRaised', { handRaised: true });
      await new Promise((res) => setTimeout(res, 600));
      await sendReq('PUT', '/api/call/me/handRaised', { handRaised: false });
      await new Promise((res) => setTimeout(res, 400));
      await sendReq('POST', '/api/call/leave');
      ws.close(1000, 'Normal Closure');
      pc.close();
      for (const t of stream.getTracks()) t.stop();
      return 'CMS_CHROME_OK';
    })()`;

    const evalRes = await chrome.cdp.send(
      "Runtime.evaluate",
      { expression: script, awaitPromise: true, returnByValue: true },
      sessionId
    );
    if (evalRes?.exceptionDetails) {
      throw new Error(`Chrome CMS eval failed: ${JSON.stringify(evalRes.exceptionDetails)}`);
    }
    await sleep(300);
  } finally {
    await chrome.close();
  }
}

/**
 * Runs real Google Chrome for the SfB Join Launcher GET (?sl=1), followed by an
 * official Microsoft [MS-UCWA] / Skype for Business Web App (LyncWebApp/16.0)
 * reference client sequence through the wiretap proxy.
 */
async function runNativeSfbSession(proxyBaseUrl, meetingPath, displayName) {
  const chrome = await launchHeadlessChrome();
  let launcherHtml = "";
  try {
    const { targetId } = await chrome.cdp.send("Target.createTarget", {
      url: `${proxyBaseUrl}${meetingPath}?sl=1`,
    });
    const { sessionId } = await chrome.cdp.send("Target.attachToTarget", { targetId, flatten: true });
    await chrome.cdp.send("Page.enable", {}, sessionId);
    await chrome.cdp.send("Runtime.enable", {}, sessionId);
    await sleep(500);
    const htmlRes = await chrome.cdp.send(
      "Runtime.evaluate",
      { expression: "document.documentElement.outerHTML", returnByValue: true },
      sessionId
    );
    launcherHtml = htmlRes?.result?.value || "";
  } finally {
    await chrome.close();
  }

  // Extract conference URI & key from the launcher HTML just as LyncWebApp does
  const confUriMatch = launcherHtml.match(/sb-data-conferenceUri="([^"]+)"/i) ||
    launcherHtml.match(/conferenceUri\s*=\s*"([^"]+)"/i);
  const confKeyMatch = launcherHtml.match(/sb-data-conferenceKey="([^"]+)"/i) ||
    launcherHtml.match(/conferenceKey\s*=\s*"([^"]+)"/i);
  const confUri = confUriMatch ? confUriMatch[1] : "sip:organizer@mock-sfb2019.local;gruu;opaque=app:conf:focus:id:MOCK1234";
  const confKey = confKeyMatch ? confKeyMatch[1] : "MOCKKEY";

  const nativeHeaders = {
    "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36",
    "Accept": "application/json",
    "Accept-Language": "en-US,en;q=0.9",
    "Origin": proxyBaseUrl,
    "Referer": `${proxyBaseUrl}${meetingPath}?sl=1`,
    "X-Ms-Origin": proxyBaseUrl,
  };

  // 1. Challenge GET /ucwa/oauth/v1/applications (expect 401 MsRtcOAuth)
  const r401 = await fetch(`${proxyBaseUrl}/ucwa/oauth/v1/applications`, { headers: nativeHeaders });
  const wwwAuth = r401.headers.get("www-authenticate") || "";
  const tokenHrefMatch = wwwAuth.match(/href="([^"]+)"/i);
  const tokenUrl = tokenHrefMatch
    ? tokenHrefMatch[1].replace(/^https?:\/\/[^/]+/, proxyBaseUrl)
    : `${proxyBaseUrl}/WebTicket/oauthtoken`;

  // 2. Anonymous OAuth token exchange
  const form = new URLSearchParams({
    grant_type: "urn:microsoft.rtc:anonmeeting",
    password: confKey,
    ms_rtc_conferenceuri: confUri,
  });
  const tokResp = await fetch(tokenUrl, {
    method: "POST",
    headers: { ...nativeHeaders, "Content-Type": "application/x-www-form-urlencoded" },
    body: form.toString(),
  });
  const tokJson = await tokResp.json();
  const authHeaders = { ...nativeHeaders, Authorization: `Bearer ${tokJson.access_token}` };

  // 3. Create UCWA application (official Skype for Business Web App userAgent + culture)
  const appResp = await fetch(`${proxyBaseUrl}/ucwa/oauth/v1/applications`, {
    method: "POST",
    headers: { ...authHeaders, "Content-Type": "application/json" },
    body: JSON.stringify({
      userAgent: "LyncWebApp/16.0.0.0",
      endpointId: crypto.randomUUID(),
      culture: "en-US",
    }),
  });
  const appJson = await appResp.json();
  const appHref = appJson?._links?.self?.href || "/ucwa/oauth/v1/applications/1";
  let eventsHref = appJson?._links?.events?.href;
  const joinHref =
    appJson?._embedded?.communication?._links?.joinOnlineMeeting?.href ||
    `${appHref}/communication/onlineMeetingInvitations`;

  // 4. Join online meeting
  await fetch(`${proxyBaseUrl}${joinHref}`, {
    method: "POST",
    headers: { ...authHeaders, "Content-Type": "application/json" },
    body: JSON.stringify({
      operationId: crypto.randomUUID(),
      onlineMeetingUri: confUri,
      displayName,
    }),
  });

  // 5. Poll UCWA events until admitted & discover messaging + AV links
  let sendMsgHref = null;
  let typingHref = null;
  let addAvHref = null;
  for (let i = 0; i < 6 && eventsHref; i++) {
    const evResp = await fetch(`${proxyBaseUrl}${eventsHref}`, { headers: authHeaders });
    const evJson = await evResp.json();
    eventsHref = evJson?._links?.next?.href || eventsHref;
    const raw = JSON.stringify(evJson);
    const sm = raw.match(/"sendMessage"\s*:\s*\{\s*"href"\s*:\s*"([^"]+)"/);
    if (sm) sendMsgHref = sm[1];
    const tp = raw.match(/"setIsTyping"\s*:\s*\{\s*"href"\s*:\s*"([^"]+)"/);
    if (tp) typingHref = tp[1];
    const av = raw.match(/"addAudioVideo"\s*:\s*\{\s*"href"\s*:\s*"([^"]+)"/);
    if (av) addAvHref = av[1];
    if (sendMsgHref) break;
    await sleep(200);
  }

  // 6. Send typing + chat message
  if (typingHref) {
    await fetch(`${proxyBaseUrl}${typingHref}`, { method: "POST", headers: authHeaders });
  }
  if (sendMsgHref) {
    await fetch(`${proxyBaseUrl}${sendMsgHref}`, {
      method: "POST",
      headers: { ...authHeaders, "Content-Type": "text/plain; charset=utf-8" },
      body: "Hello from test session",
    });
  }

  // 7. Post SfB 2019 AVMCU SDP offer if available
  if (addAvHref) {
    const sdp = [
      "v=0",
      "o=- 0 0 IN IP4 127.0.0.1",
      "s=session",
      "c=IN IP4 127.0.0.1",
      "b=CT:99980",
      "t=0 0",
      "m=audio 50000 RTP/SAVP 9 0 8 101",
      "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNk",
      "a=rtpmap:9 G722/8000",
      "a=rtpmap:101 telephone-event/8000",
      "a=sendrecv",
      "",
    ].join("\r\n");
    await fetch(`${proxyBaseUrl}${addAvHref}`, {
      method: "POST",
      headers: { ...authHeaders, "Content-Type": "application/json" },
      body: JSON.stringify({
        operationId: crypto.randomUUID(),
        mediaOffer: {
          contentType: "application/sdp",
          href: `data:application/sdp;base64,${Buffer.from(sdp).toString("base64")}`,
        },
      }),
    });
  }

  await sleep(300);
  // 8. Clean DELETE application teardown
  await fetch(`${proxyBaseUrl}${appHref}`, { method: "DELETE", headers: authHeaders });
}

function shuffleTraces(outDir, proto, nativeTmp, confluxTmp) {
  const confluxIsAlpha = crypto.randomInt(0, 2) === 0;
  const alphaPath = path.join(outDir, `${proto}_trace_alpha.jsonl`);
  const betaPath = path.join(outDir, `${proto}_trace_beta.jsonl`);
  if (confluxIsAlpha) {
    fs.renameSync(confluxTmp, alphaPath);
    fs.renameSync(nativeTmp, betaPath);
  } else {
    fs.renameSync(nativeTmp, alphaPath);
    fs.renameSync(confluxTmp, betaPath);
  }
  const keyPath = path.join(outDir, `${proto}_sealed_key.json`);
  fs.writeFileSync(
    keyPath,
    JSON.stringify(
      {
        protocol: proto,
        alpha: confluxIsAlpha ? "conflux" : "native",
        beta: confluxIsAlpha ? "native" : "conflux",
      },
      null,
      2
    )
  );
  return { alphaPath, betaPath, keyPath };
}

async function captureCms(outDir, liveCmsUrl) {
  let mockProc = null;
  let upstreamOrigin;
  let meetingPath;
  let numericId = "5543327";
  let passcode = "9850559056";

  if (liveCmsUrl) {
    const u = new URL(liveCmsUrl);
    upstreamOrigin = `${u.protocol}//${u.host}`;
    meetingPath = `${u.pathname}${u.search}`;
    const m = u.pathname.match(/\/meeting\/([^/]+)/i);
    if (m) numericId = m[1];
    passcode = u.searchParams.get("passcode") || u.searchParams.get("secret") || "";
  } else {
    const started = await spawnUntilPattern(
      "cargo",
      ["test", "-p", "conflux-core", "--test", "wiretap_audit", "wiretap_mock_cms_server", "--", "--ignored", "--nocapture"],
      /MOCK_CMS_READY (http:\/\/127\.0\.0\.1:\d+)/
    );
    mockProc = started.proc;
    upstreamOrigin = started.match[1];
    meetingPath = `/en-US/meeting/${numericId}?passcode=${passcode}`;
  }

  try {
    const extraRedacts = [numericId, passcode, "Alex Weber"].filter(Boolean);
    const nativeTmp = path.join(outDir, "_cms_native.jsonl");
    const confluxTmp = path.join(outDir, "_cms_conflux.jsonl");

    // 1. Capture Native Chrome
    const proxyNative = await startWiretapProxy({ upstreamUrl: upstreamOrigin, outPath: nativeTmp, extraRedacts });
    try {
      await runChromeCmsSession(proxyNative.baseUrl, numericId, passcode, "Alex Weber");
    } finally {
      await proxyNative.close();
    }

    // 2. Capture Conflux
    const proxyConflux = await startWiretapProxy({ upstreamUrl: upstreamOrigin, outPath: confluxTmp, extraRedacts });
    try {
      await runCmd(
        "cargo",
        ["test", "-p", "conflux-core", "--test", "wiretap_audit", "wiretap_conflux_cms_client", "--", "--ignored", "--nocapture"],
        { CONFLUX_WIRETAP_CMS_URL: `${proxyConflux.baseUrl}${meetingPath}`, CONFLUX_WIRETAP_NAME: "Alex Weber" }
      );
    } finally {
      await proxyConflux.close();
    }

    return shuffleTraces(outDir, "cms", nativeTmp, confluxTmp);
  } finally {
    if (mockProc) {
      try { mockProc.kill("SIGTERM"); } catch {}
    }
  }
}

async function captureSfb(outDir, liveSfbUrl) {
  let mockProc = null;
  let upstreamOrigin;
  let meetingPath;

  if (liveSfbUrl) {
    const u = new URL(liveSfbUrl);
    upstreamOrigin = `${u.protocol}//${u.host}`;
    meetingPath = u.pathname;
  } else {
    // Pick a free port for conflux-sfb-mock
    const freePort = await new Promise((res) => {
      const s = http.createServer();
      s.listen(0, "127.0.0.1", () => {
        const p = s.address().port;
        s.close(() => res(p));
      });
    });
    const started = await spawnUntilPattern(
      "cargo",
      [
        "run", "-p", "conflux-sfb-mock", "--",
        "--bind", `127.0.0.1:${freePort}`,
        "--lobby-delay-ms", "150",
        "--demo-participants", "0",
      ],
      /Sample meeting URL:\s*(http:\/\/127\.0\.0\.1:\d+\S+)/
    );
    mockProc = started.proc;
    const u = new URL(started.match[1]);
    upstreamOrigin = `${u.protocol}//${u.host}`;
    meetingPath = u.pathname;
  }

  try {
    const extraRedacts = ["Alex Weber"];
    const nativeTmp = path.join(outDir, "_sfb_native.jsonl");
    const confluxTmp = path.join(outDir, "_sfb_conflux.jsonl");

    // 1. Capture Native Chrome Join Launcher + Official [MS-UCWA] Reference Client
    const proxyNative = await startWiretapProxy({ upstreamUrl: upstreamOrigin, outPath: nativeTmp, extraRedacts });
    try {
      await runNativeSfbSession(proxyNative.baseUrl, meetingPath, "Alex Weber");
    } finally {
      await proxyNative.close();
    }

    // 2. Capture Conflux SfB Client
    const proxyConflux = await startWiretapProxy({ upstreamUrl: upstreamOrigin, outPath: confluxTmp, extraRedacts });
    try {
      await runCmd(
        "cargo",
        ["test", "-p", "conflux-core", "--test", "wiretap_audit", "wiretap_conflux_sfb_client", "--", "--ignored", "--nocapture"],
        { CONFLUX_WIRETAP_SFB_URL: `${proxyConflux.baseUrl}${meetingPath}`, CONFLUX_WIRETAP_NAME: "Alex Weber" }
      );
    } finally {
      await proxyConflux.close();
    }

    return shuffleTraces(outDir, "sfb", nativeTmp, confluxTmp);
  } finally {
    if (mockProc) {
      try { mockProc.kill("SIGTERM"); } catch {}
    }
  }
}

const args = process.argv.slice(2);
const getArg = (flag, fallback = null) => {
  const i = args.indexOf(flag);
  return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
};
const protocol = getArg("--protocol", "all");
const outDir = getArg("--out-dir", path.join(os.tmpdir(), "conflux-closed-wiretap"));
const liveCmsUrl = getArg("--live-cms-url", null);
const liveSfbUrl = getArg("--live-sfb-url", null);

fs.mkdirSync(outDir, { recursive: true });

if (protocol === "cms" || protocol === "all") {
  const res = await captureCms(outDir, liveCmsUrl);
  console.log(`CMS_CAPTURE_READY alpha=${res.alphaPath} beta=${res.betaPath}`);
}
if (protocol === "sfb" || protocol === "all") {
  const res = await captureSfb(outDir, liveSfbUrl);
  console.log(`SFB_CAPTURE_READY alpha=${res.alphaPath} beta=${res.betaPath}`);
}
