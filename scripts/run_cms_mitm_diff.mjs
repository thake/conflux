#!/usr/bin/env node
/**
 * CMS Web Bridge 3 Anonymized MITM Protocol-Diff Runner.
 *
 * Drives BOTH a real headless Google Chrome session (interacting exclusively
 * with the rendered Web App DOM via CDP — never injecting synthetic fetch/WS
 * scripts) AND Conflux (`mitm_conflux_cms_full_r2`) through an anonymizing MITM
 * proxy, then runs a fail-closed leak check and deterministic comparator
 * (`scripts/cms_protocol_diff.mjs`).
 *
 * Modes:
 *   --mock --out-dir <dir>
 *     Spawns `mitm_mock_cms_r2_server` and runs Chrome + Conflux through
 *     `scripts/wiretap_proxy.mjs`.
 *
 *   --live-cms-url <url> --out-dir <dir>   (or CONFLUX_LIVE_CMS_URL env)
 *     Spawns `uvx --offline --from mitmproxy mitmdump` with an ephemeral
 *     `--set confdir=<tmp>` and `scripts/mitm_anonymize_addon.py`, computes
 *     the ephemeral CA SPKI hash for Chrome, and configures HTTPS_PROXY +
 *     SSL_CERT_FILE for Conflux.
 *
 * Optional flags:
 *   --with-second-peer        Spawn a concurrent second Conflux peer during R2
 *   --drop-ws-after <path>    Trigger one event-driven WS drop after RPC path
 *                             (default: /api/call/messageBoard)
 *   --no-ws-drop              Disable injected WS drop
 *   --display-name <name>     Participant display name (default: Alex Weber)
 *   --strict                  Exit non-zero if CRITICAL/HIGH/MEDIUM diffs exist
 */

import crypto from "node:crypto";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  compareCmsTraces,
  parseJsonlTrace,
  renderMarkdownReport,
  scanTextForLeaks,
} from "./cms_protocol_diff.mjs";
import { startWiretapProxy } from "./wiretap_proxy.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function ensureOutsideRepo(targetDir) {
  const resolved = path.resolve(targetDir);
  if (resolved === REPO_ROOT || resolved.startsWith(REPO_ROOT + path.sep)) {
    throw new Error(`Refusing to write MITM artifacts inside repository: ${resolved}`);
  }
}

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
      this.ws.send(
        JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params })
      );
    });
  }

  close() {
    try {
      this.ws.close();
    } catch {}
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

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
  });
}

async function waitPortOpen(host, port, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await new Promise((resolve) => {
      const sock = net.connect({ host, port });
      sock.once("connect", () => {
        sock.destroy();
        resolve(true);
      });
      sock.once("error", () => {
        sock.destroy();
        resolve(false);
      });
    });
    if (ok) return;
    await sleep(150);
  }
  throw new Error(`Timed out waiting for ${host}:${port}`);
}

function computeSpkiSha256(certPemPath) {
  const pem = fs.readFileSync(certPemPath, "utf8");
  const cert = new crypto.X509Certificate(pem);
  const spkiDer = cert.publicKey.export({ type: "spki", format: "der" });
  return crypto.createHash("sha256").update(spkiDer).digest("base64");
}

async function launchHeadlessChrome({
  proxyUrl = null,
  spkiHash = null,
  captureMode = "desktop",
} = {}) {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-cms-mitm-chrome-"));
  const chromeArgs = [
    "--headless=new",
    "--user-agent=Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36",
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    "--remote-debugging-port=0",
    "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream",
    "--autoplay-policy=no-user-gesture-required",
    "--disable-quic",
    "--ignore-certificate-errors",
    `--user-data-dir=${userDataDir}`,
  ];
  if (spkiHash) {
    chromeArgs.push(`--ignore-certificate-errors-spki-list=${spkiHash}`);
  }
  if (proxyUrl) {
    chromeArgs.push(`--proxy-server=${proxyUrl}`);
  }
  if (captureMode === "desktop") {
    chromeArgs.push("--auto-select-desktop-capture-source=Entire screen");
  } else if (captureMode === "tab") {
    chromeArgs.push("--auto-select-tab-capture-source-by-title=Cisco");
  }
  chromeArgs.push("about:blank");

  const proc = spawn(findChromeBinary(), chromeArgs, {
    stdio: ["ignore", "pipe", "pipe"],
  });

  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const timer = setTimeout(() => reject(new Error(`Chrome startup timeout: ${stderr}`)), 20000);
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
      try {
        proc.kill("SIGTERM");
      } catch {}
      await sleep(300);
      try {
        fs.rmSync(userDataDir, { recursive: true, force: true });
      } catch {}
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

function killProcessTree(proc) {
  if (!proc || proc.killed || !proc.pid) return;
  try {
    process.kill(-proc.pid, "SIGTERM");
  } catch {
    try {
      proc.kill("SIGTERM");
    } catch {}
  }
  setTimeout(() => {
    try {
      process.kill(-proc.pid, "SIGKILL");
    } catch {}
  }, 500).unref();
}

function spawnUntilPattern(cmd, args, pattern, env = {}) {
  return new Promise((resolve, reject) => {
    const proc = spawn(cmd, args, {
      cwd: REPO_ROOT,
      detached: true,
      env: { ...process.env, CARGO_BUILD_JOBS: "2", ...env },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let combined = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        killProcessTree(proc);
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

async function startMitmdump({ outPath, redacts, onlyHost, dropWsAfterPath }) {
  const port = await getFreePort();
  const confdir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-mitm-confdir-"));
  const addonPath = path.join(REPO_ROOT, "scripts", "mitm_anonymize_addon.py");
  const env = {
    ...process.env,
    WIRETAP_OUT: outPath,
    WIRETAP_REDACT: redacts.join(","),
    WIRETAP_ONLY_HOSTS: onlyHost || "",
    WIRETAP_DROP_WS_ONCE_AFTER_PATH: dropWsAfterPath || "",
  };
  const proc = spawn(
    "uvx",
    [
      "--offline",
      "--from",
      "mitmproxy",
      "mitmdump",
      "-q",
      "--listen-host",
      "127.0.0.1",
      "-p",
      String(port),
      "--set",
      `confdir=${confdir}`,
      "-s",
      addonPath,
    ],
    {
      cwd: REPO_ROOT,
      env,
      stdio: ["ignore", "pipe", "pipe"],
    }
  );
  let stderr = "";
  proc.stderr.on("data", (d) => (stderr += d.toString()));

  const caCertPath = path.join(confdir, "mitmproxy-ca-cert.pem");
  try {
    await waitPortOpen("127.0.0.1", port, 25000);
    const certDeadline = Date.now() + 10000;
    while (!fs.existsSync(caCertPath) && Date.now() < certDeadline) {
      await sleep(100);
    }
    if (!fs.existsSync(caCertPath)) {
      throw new Error(`mitmproxy CA cert not generated in ${confdir}: ${stderr}`);
    }
  } catch (err) {
    try {
      proc.kill("SIGTERM");
    } catch {}
    try {
      fs.rmSync(confdir, { recursive: true, force: true });
    } catch {}
    throw err;
  }

  return {
    port,
    proxyUrl: `http://127.0.0.1:${port}`,
    caCertPath,
    spkiHash: computeSpkiSha256(caCertPath),
    close: async () => {
      try {
        proc.kill("SIGTERM");
      } catch {}
      await new Promise((resolve) => {
        const t = setTimeout(resolve, 3000);
        proc.once("exit", () => {
          clearTimeout(t);
          resolve();
        });
      });
      try {
        fs.rmSync(confdir, { recursive: true, force: true });
      } catch {}
    },
  };
}

async function evalPage(cdp, sessionId, expr) {
  const res = await cdp.send(
    "Runtime.evaluate",
    { expression: expr, awaitPromise: true, returnByValue: true },
    sessionId
  );
  if (res?.exceptionDetails) {
    throw new Error(`Page eval error: ${JSON.stringify(res.exceptionDetails)}`);
  }
  return res?.result?.value;
}

async function waitForSelector(cdp, sessionId, selectors, timeoutMs = 15000, requireVisible = true) {
  const deadline = Date.now() + timeoutMs;
  const list = Array.isArray(selectors) ? selectors : [selectors];
  while (Date.now() < deadline) {
    const matched = await evalPage(
      cdp,
      sessionId,
      `(() => {
        const sels = ${JSON.stringify(list)};
        const needVis = ${JSON.stringify(requireVisible)};
        for (const s of sels) {
          const el = document.querySelector(s);
          if (!el) continue;
          if (!needVis) return s;
          const style = getComputedStyle(el);
          if (!el.hidden && style.display !== 'none' && style.visibility !== 'hidden') return s;
        }
        return null;
      })()`
    );
    if (matched) return matched;
    await sleep(150);
  }
  return null;
}

async function fillDomInput(cdp, sessionId, selectors, value) {
  const list = Array.isArray(selectors) ? selectors : [selectors];
  const rect = await evalPage(
    cdp,
    sessionId,
    `(() => {
      const sels = ${JSON.stringify(list)};
      for (const s of sels) {
        const el = document.querySelector(s);
        if (!el) continue;
        const style = getComputedStyle(el);
        if (el.hidden || style.display === 'none') continue;
        el.focus();
        const proto = el.tagName === 'TEXTAREA'
          ? Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')
          : Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value');
        if (proto && proto.set) proto.set.call(el, '');
        else el.value = '';
        el.dispatchEvent(new Event('input', { bubbles: true }));
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, selector: s };
      }
      return null;
    })()`
  );
  if (!rect) return false;
  if (rect.x > 0 && rect.y > 0) {
    await cdp.send("Input.dispatchMouseEvent", { type: "mousePressed", x: rect.x, y: rect.y, button: "left", clickCount: 1 }, sessionId);
    await cdp.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: rect.x, y: rect.y, button: "left", clickCount: 1 }, sessionId);
  }
  await cdp.send("Input.insertText", { text: String(value) }, sessionId);
  await evalPage(
    cdp,
    sessionId,
    `(() => {
      const el = document.querySelector(${JSON.stringify(rect.selector)});
      if (el) {
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      }
    })()`
  );
  return true;
}

async function clickDomElement(cdp, sessionId, selectors) {
  const list = Array.isArray(selectors) ? selectors : [selectors];
  const target = await evalPage(
    cdp,
    sessionId,
    `(() => {
      const sels = ${JSON.stringify(list)};
      for (const s of sels) {
        const el = document.querySelector(s);
        if (!el) continue;
        const style = getComputedStyle(el);
        if (el.hidden || style.display === 'none' || el.disabled) continue;
        const r = el.getBoundingClientRect();
        if (el.tagName === 'MDC-BUTTON') {
          const inner = el.shadowRoot && el.shadowRoot.querySelector('button');
          (inner || el).click();
          return { clickedDirect: true, selector: s };
        }
        if (r.width > 0 && r.height > 0) {
          return { x: r.left + r.width / 2, y: r.top + r.height / 2, selector: s };
        }
        el.click();
        return { clickedDirect: true, selector: s };
      }
      return null;
    })()`
  );
  if (!target) return null;
  if (target.clickedDirect) return target.selector;
  await cdp.send("Input.dispatchMouseEvent", { type: "mousePressed", x: target.x, y: target.y, button: "left", clickCount: 1 }, sessionId);
  await cdp.send("Input.dispatchMouseEvent", { type: "mouseReleased", x: target.x, y: target.y, button: "left", clickCount: 1 }, sessionId);
  return target.selector;
}

async function runBrowserDomSession({
  targetUrl,
  displayName,
  passcode,
  proxyUrl = null,
  spkiHash = null,
  captureMode = "desktop",
  expectReconnect = false,
  phaseDelayMs = 450,
}) {
  const chrome = await launchHeadlessChrome({ proxyUrl, spkiHash, captureMode });
  const report = {
    captureMode,
    joined: false,
    lobbyObserved: false,
    micToggled: false,
    camToggled: false,
    screenshareAttempted: false,
    screenshareActiveConfirmed: false,
    chatSent: false,
    handToggled: false,
    reconnectObserved: false,
    leftCleanly: false,
  };

  try {
    const { targetId } = await chrome.cdp.send("Target.createTarget", { url: targetUrl });
    const { sessionId } = await chrome.cdp.send("Target.attachToTarget", { targetId, flatten: true });
    await chrome.cdp.send("Page.enable", {}, sessionId);
    await chrome.cdp.send("Runtime.enable", {}, sessionId);

    // P1: Wait for join form, enter displayName (+ passcode if present), click Join
    const nameSelectors = [
      'input[data-testid="cms-display-name"]',
      'input[name="cma_display_name_input"]',
      'input[name="name"]',
      'input[name="displayName"]',
      'input[placeholder*="name" i]',
      'input[type="text"]',
    ];
    const passSelectors = [
      'input[data-testid="cms-passcode"]',
      'input[name="passcode"]',
      'input[type="password"]',
    ];
    const setNameSelectors = [
      'mdc-button[aria-label="Set display name"]',
      'button[aria-label="Set display name"]',
    ];
    const joinSelectors = [
      'button[data-testid="cms-join-btn"]',
      'mdc-button[aria-label="Join meeting"]',
      'button[aria-label="Join meeting"]',
      'button[type="submit"]',
    ];

    const nameSel = await waitForSelector(chrome.cdp, sessionId, nameSelectors, 25000);
    if (!nameSel) {
      throw new Error("CMS Web App join name input did not render");
    }
    await fillDomInput(chrome.cdp, sessionId, nameSelectors, displayName);
    await sleep(300);

    // Two-step live CMS SPA modal: click "Set display name" if present before "Join meeting"
    if (await clickDomElement(chrome.cdp, sessionId, setNameSelectors)) {
      await waitForSelector(
        chrome.cdp,
        sessionId,
        ['mdc-button[aria-label="Join meeting"]:not([disabled])', 'button[aria-label="Join meeting"]:not([disabled])'],
        8000
      );
      await sleep(300);
    }

    if (passcode) {
      await fillDomInput(chrome.cdp, sessionId, passSelectors, passcode);
    }

    const clickedJoin = await clickDomElement(chrome.cdp, sessionId, joinSelectors);
    if (!clickedJoin) {
      // Fallback: match button / mdc-button by visible text ("Join")
      const fallbackClicked = await evalPage(
        chrome.cdp,
        sessionId,
        `(() => {
          const btns = Array.from(document.querySelectorAll('button, mdc-button, [role="button"]'));
          const b = btns.find((x) => /join/i.test(x.textContent || '') && !x.disabled);
          if (b) { b.click(); return true; }
          return false;
        })()`
      );
      if (!fallbackClicked) throw new Error("CMS Join button not found");
    }

    // Check lobby or active meeting state (must NOT match pre-call Microphone/Video toggles!)
    const meetingSel = [
      '[data-testid="cms-meeting-active"]',
      'button[data-testid="cms-leave-btn"]',
      'mdc-button[title="Leave meeting"]',
      'mdc-button[title="Start sharing"]',
    ];
    const lobbySel = ['[data-testid="cms-lobby-status"]'];
    const deadline = Date.now() + 25000;
    while (Date.now() < deadline) {
      const inLobby = await waitForSelector(chrome.cdp, sessionId, lobbySel, 200);
      if (inLobby) report.lobbyObserved = true;
      const active = await waitForSelector(chrome.cdp, sessionId, meetingSel, 300);
      if (active) {
        report.joined = true;
        break;
      }
      // Also detect live CMS SPA in-call controls via leave / end call / sharing
      const liveControls = await evalPage(
        chrome.cdp,
        sessionId,
        `Boolean(document.querySelector('button[aria-label*="leave" i], mdc-button[title*="leave" i], button[aria-label*="end call" i]'))`
      );
      if (liveControls) {
        report.joined = true;
        break;
      }
      await sleep(250);
    }
    if (!report.joined) {
      throw new Error("CMS Web App did not reach active meeting state");
    }

    // P2: Stabilize initial media & SDP offer/answer
    await sleep(Math.max(phaseDelayMs, 800));

    // P3: Mic mute -> unmute
    const micSelectors = [
      'button[data-testid="cms-mic-toggle"]',
      'mdc-button[aria-label^="Microphone"]',
      'button[aria-label*="microphone" i]',
      'button[aria-label*="mute" i]',
    ];
    if (await clickDomElement(chrome.cdp, sessionId, micSelectors)) {
      await sleep(phaseDelayMs);
      await clickDomElement(chrome.cdp, sessionId, micSelectors);
      await sleep(phaseDelayMs);
      report.micToggled = true;
    }

    // P4: Camera off -> on
    const camSelectors = [
      'button[data-testid="cms-cam-toggle"]',
      'mdc-button[aria-label^="Video"]',
      'button[aria-label*="camera" i]',
      'button[aria-label*="video" i]',
    ];
    if (await clickDomElement(chrome.cdp, sessionId, camSelectors)) {
      await sleep(phaseDelayMs);
      await clickDomElement(chrome.cdp, sessionId, camSelectors);
      await sleep(phaseDelayMs);
      report.camToggled = true;
    }

    // P5: Screenshare start -> stop
    const shareStartSelectors = [
      'button[data-testid="cms-share-toggle"]',
      'mdc-button[title="Start sharing"]',
      'mdc-button[title*="sharing" i]',
      'button[aria-label*="share" i]',
      'button[aria-label*="present" i]',
    ];
    const shareStopSelectors = [
      'button[data-testid="cms-share-toggle"]',
      'mdc-button[title="Stop sharing"]',
      'mdc-button[title*="Stop sharing" i]',
      'button[aria-label*="stop sharing" i]',
      'button[aria-label*="share" i]',
    ];
    if (await clickDomElement(chrome.cdp, sessionId, shareStartSelectors)) {
      report.screenshareAttempted = true;
      await sleep(Math.max(phaseDelayMs, 1000));
      const confirmed = await evalPage(
        chrome.cdp,
        sessionId,
        `Boolean(
          document.querySelector('mdc-button[title="Stop sharing"], mdc-button[title*="Stop sharing" i]') ||
          document.querySelector('button[data-testid="cms-share-toggle"][aria-pressed="true"]')
        )`
      );
      report.screenshareActiveConfirmed = Boolean(confirmed);
      await clickDomElement(chrome.cdp, sessionId, shareStopSelectors);
      await sleep(Math.max(phaseDelayMs, 700));
    }

    // P7: Chat
    const chatToggleSelectors = [
      'button[data-testid="cms-chat-toggle"]',
      'mdc-button[aria-label="Chat"]',
      'mdc-button[title="Chat"]',
      'button[aria-label*="chat" i]',
      'button[aria-label*="message" i]',
    ];
    await clickDomElement(chrome.cdp, sessionId, chatToggleSelectors);
    await sleep(400);
    const chatInputSelectors = [
      'input[data-testid="cms-chat-input"]',
      'textarea[placeholder*="Write a message" i]',
      'textarea[placeholder*="message" i]',
      'input[placeholder*="message" i]',
    ];
    const chatSendSelectors = [
      'button[data-testid="cms-chat-send"]',
      'button[aria-label*="send" i]',
      'mdc-button[aria-label*="send" i]',
    ];
    if (await fillDomInput(chrome.cdp, sessionId, chatInputSelectors, "Hello from test session")) {
      const clickedSend = await clickDomElement(chrome.cdp, sessionId, chatSendSelectors);
      if (!clickedSend) {
        await chrome.cdp.send("Input.dispatchKeyEvent", {
          type: "keyDown",
          key: "Enter",
          code: "Enter",
          windowsVirtualKeyCode: 13,
          nativeVirtualKeyCode: 13,
        }, sessionId);
        await chrome.cdp.send("Input.dispatchKeyEvent", {
          type: "keyUp",
          key: "Enter",
          code: "Enter",
          windowsVirtualKeyCode: 13,
          nativeVirtualKeyCode: 13,
        }, sessionId);
      }
      report.chatSent = true;
      await sleep(phaseDelayMs);
    }

    // P9: If WS drop is injected after chat, wait for reconnect before continuing
    if (expectReconnect) {
      const reconDeadline = Date.now() + 4000;
      while (Date.now() < reconDeadline) {
        const cnt = await evalPage(
          chrome.cdp,
          sessionId,
          `Number(document.querySelector('[data-testid="cms-ws-reconnect-count"]')?.textContent || '0')`
        );
        if (cnt > 0) {
          report.reconnectObserved = true;
          break;
        }
        await sleep(150);
      }
    }

    // P8: Raise / lower hand
    const handRaiseSelectors = [
      'button[data-testid="cms-hand-toggle"]',
      'mdc-button[title="Raise hand"]',
      'mdc-button[title*="hand" i]',
      'button[aria-label*="hand" i]',
    ];
    const handLowerSelectors = [
      'button[data-testid="cms-hand-toggle"]',
      'mdc-button[title="Lower hand"]',
      'mdc-button[title*="hand" i]',
      'button[aria-label*="hand" i]',
    ];
    if (await clickDomElement(chrome.cdp, sessionId, handRaiseSelectors)) {
      await sleep(phaseDelayMs);
      await clickDomElement(chrome.cdp, sessionId, handLowerSelectors);
      await sleep(phaseDelayMs);
      report.handToggled = true;
    }

    // P11: Leave
    const leaveSelectors = [
      'button[data-testid="cms-leave-btn"]',
      'mdc-button[title="Leave meeting"]',
      'button[aria-label*="leave" i]',
      'button[aria-label*="end call" i]',
    ];
    if (await clickDomElement(chrome.cdp, sessionId, leaveSelectors)) {
      await sleep(500);
      report.leftCleanly = true;
    }
  } finally {
    await chrome.close();
  }

  return report;
}

async function runBrowserWithShareFallback(opts) {
  const first = await runBrowserDomSession({ ...opts, captureMode: "desktop" });
  if (first.screenshareAttempted && !first.screenshareActiveConfirmed) {
    // Relaunch with tab capture fallback per SPEC §5
    const second = await runBrowserDomSession({ ...opts, captureMode: "tab" });
    return second;
  }
  return first;
}

async function withOptionalSecondPeer(enabled, targetUrl, extraEnv, fn) {
  if (!enabled) return await fn();
  const proc = spawn(
    "cargo",
    [
      "test",
      "-p",
      "conflux-cli",
      "--test",
      "wiretap_audit",
      "mitm_conflux_cms_full_r2",
      "--",
      "--ignored",
      "--nocapture",
    ],
    {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        CARGO_BUILD_JOBS: "2",
        ...extraEnv,
        CONFLUX_WIRETAP_CMS_URL: targetUrl,
        CONFLUX_WIRETAP_NAME: "Peer Two",
        CONFLUX_WIRETAP_SKIP_WS_DROP: "1",
        CONFLUX_WIRETAP_PHASE_DELAY_MS: "700",
      },
      stdio: ["ignore", "pipe", "pipe"],
    }
  );
  try {
    await sleep(1500);
    return await fn();
  } finally {
    try {
      proc.kill("SIGTERM");
    } catch {}
  }
}

function purgeDirFiles(paths) {
  for (const p of paths) {
    try {
      if (fs.existsSync(p)) fs.unlinkSync(p);
    } catch {}
  }
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    console.log(
      "Usage: run_cms_mitm_diff.mjs (--mock | --live-cms-url <url>) [--out-dir <dir>] [--with-second-peer] [--drop-ws-after <path>] [--no-ws-drop] [--display-name <name>] [--strict]"
    );
    process.exit(0);
  }

  const getArg = (flag, fallback = null) => {
    const i = args.indexOf(flag);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
  };

  const isMock = args.includes("--mock");
  const liveCmsUrl = getArg("--live-cms-url") || process.env.CONFLUX_LIVE_CMS_URL || "";
  if (!isMock && !liveCmsUrl) {
    console.error("Specify either --mock or --live-cms-url <url> (or CONFLUX_LIVE_CMS_URL)");
    process.exit(2);
  }

  const outDir = getArg(
    "--out-dir",
    path.join(os.tmpdir(), `conflux-cms-mitm-${Date.now()}`)
  );
  ensureOutsideRepo(outDir);
  fs.mkdirSync(outDir, { recursive: true, mode: 0o700 });

  const withSecondPeer = args.includes("--with-second-peer");
  const noWsDrop = args.includes("--no-ws-drop");
  const dropWsAfterPath = noWsDrop
    ? ""
    : getArg("--drop-ws-after", "/api/call/messageBoard");
  const displayName = getArg("--display-name", "Alex Weber");
  const strict = args.includes("--strict");

  const browserTrace = path.join(outDir, "browser.jsonl");
  const confluxTrace = path.join(outDir, "conflux.jsonl");
  const diffJsonPath = path.join(outDir, "diff_report.json");
  const diffMdPath = path.join(outDir, "diff_report.md");
  const summaryPath = path.join(outDir, "run_summary.json");

  let mockProc = null;
  let browserSummary = null;
  let extraRedacts = [displayName];

  try {
    if (isMock) {
      const numericId = "5543327";
      const passcode = "9850559056";
      extraRedacts.push(numericId, passcode);
      const meetingPath = `/en-US/meeting/${numericId}?passcode=${passcode}`;

      const started = await spawnUntilPattern(
        "cargo",
        [
          "test",
          "-p",
          "conflux-cli",
          "--test",
          "wiretap_audit",
          "mitm_mock_cms_r2_server",
          "--",
          "--ignored",
          "--nocapture",
        ],
        /MOCK_CMS_READY (http:\/\/127\.0\.0\.1:\d+)/
      );
      mockProc = started.proc;
      const upstreamOrigin = started.match[1];

      // 1. Browser capture through wiretap_proxy.mjs
      const proxyBrowser = await startWiretapProxy({
        upstreamUrl: upstreamOrigin,
        outPath: browserTrace,
        extraRedacts,
        dropWsOnceAfterPath: dropWsAfterPath,
      });
      try {
        browserSummary = await withOptionalSecondPeer(
          withSecondPeer,
          `${upstreamOrigin}${meetingPath}`,
          {},
          () =>
            runBrowserWithShareFallback({
              targetUrl: `${proxyBrowser.baseUrl}${meetingPath}`,
              displayName,
              passcode,
              expectReconnect: Boolean(dropWsAfterPath),
            })
        );
      } finally {
        await proxyBrowser.close();
      }

      // 2. Conflux capture through wiretap_proxy.mjs
      const proxyConflux = await startWiretapProxy({
        upstreamUrl: upstreamOrigin,
        outPath: confluxTrace,
        extraRedacts,
        dropWsOnceAfterPath: dropWsAfterPath,
      });
      try {
        await withOptionalSecondPeer(
          withSecondPeer,
          `${upstreamOrigin}${meetingPath}`,
          {},
          () =>
            runCmd(
              "cargo",
              [
                "test",
                "-p",
                "conflux-cli",
                "--test",
                "wiretap_audit",
                "mitm_conflux_cms_full_r2",
                "--",
                "--ignored",
                "--nocapture",
              ],
              {
                CONFLUX_WIRETAP_CMS_URL: `${proxyConflux.baseUrl}${meetingPath}`,
                CONFLUX_WIRETAP_NAME: displayName,
                ...(noWsDrop ? { CONFLUX_WIRETAP_SKIP_WS_DROP: "1" } : {}),
              }
            )
        );
      } finally {
        await proxyConflux.close();
      }
    } else {
      // Live CMS Web Bridge 3 via forward HTTPS MITM (mitmdump)
      const parsed = new URL(liveCmsUrl);
      const passcode =
        parsed.searchParams.get("passcode") || parsed.searchParams.get("secret") || "";
      extraRedacts.push(liveCmsUrl, parsed.hostname);
      const mRoom = parsed.pathname.match(/\/meeting\/([^/]+)/i);
      if (mRoom) extraRedacts.push(mRoom[1]);
      if (passcode) extraRedacts.push(passcode);

      // 1. Browser capture through mitmdump
      const mitmBrowser = await startMitmdump({
        outPath: browserTrace,
        redacts: extraRedacts,
        onlyHost: parsed.hostname,
        dropWsAfterPath,
      });
      try {
        browserSummary = await withOptionalSecondPeer(
          withSecondPeer,
          liveCmsUrl,
          {},
          () =>
            runBrowserWithShareFallback({
              targetUrl: liveCmsUrl,
              displayName,
              passcode,
              proxyUrl: mitmBrowser.proxyUrl,
              spkiHash: mitmBrowser.spkiHash,
              expectReconnect: Boolean(dropWsAfterPath),
            })
        );
      } finally {
        await mitmBrowser.close();
      }

      // 2. Conflux capture through mitmdump
      const mitmConflux = await startMitmdump({
        outPath: confluxTrace,
        redacts: extraRedacts,
        onlyHost: parsed.hostname,
        dropWsAfterPath,
      });
      try {
        await withOptionalSecondPeer(
          withSecondPeer,
          liveCmsUrl,
          {},
          () =>
            runCmd(
              "cargo",
              [
                "test",
                "-p",
                "conflux-cli",
                "--test",
                "wiretap_audit",
                "mitm_conflux_cms_full_r2",
                "--",
                "--ignored",
                "--nocapture",
              ],
              {
                CONFLUX_WIRETAP_CMS_URL: liveCmsUrl,
                CONFLUX_WIRETAP_NAME: displayName,
                HTTPS_PROXY: mitmConflux.proxyUrl,
                HTTP_PROXY: mitmConflux.proxyUrl,
                SSL_CERT_FILE: mitmConflux.caCertPath,
                ...(noWsDrop ? { CONFLUX_WIRETAP_SKIP_WS_DROP: "1" } : {}),
              }
            )
        );
      } finally {
        await mitmConflux.close();
      }
    }
  } finally {
    if (mockProc) {
      killProcessTree(mockProc);
    }
  }

  // Mandatory fail-closed post-capture leak verification
  const browserText = fs.readFileSync(browserTrace, "utf8");
  const confluxText = fs.readFileSync(confluxTrace, "utf8");
  const inputLeaks = [
    ...scanTextForLeaks(browserText, "browser.jsonl", extraRedacts),
    ...scanTextForLeaks(confluxText, "conflux.jsonl", extraRedacts),
  ];
  if (inputLeaks.length > 0) {
    purgeDirFiles([browserTrace, confluxTrace, diffJsonPath, diffMdPath, summaryPath]);
    console.error("POST_CAPTURE_LEAK_CHECK_FAILED (inputs purged):\n" + inputLeaks.join("\n"));
    process.exit(3);
  }

  const diffReport = compareCmsTraces(
    parseJsonlTrace(browserText),
    parseJsonlTrace(confluxText)
  );
  const diffJsonStr = JSON.stringify(diffReport, null, 2) + "\n";
  const diffMdStr = renderMarkdownReport(diffReport);
  const summaryStr =
    JSON.stringify(
      {
        mode: isMock ? "mock" : "live",
        withSecondPeer,
        wsDropPath: dropWsAfterPath || null,
        browser: browserSummary,
        diffCounts: diffReport.summary.counts,
      },
      null,
      2
    ) + "\n";

  const outputLeaks = [
    ...scanTextForLeaks(diffJsonStr, "diff_report.json", extraRedacts),
    ...scanTextForLeaks(diffMdStr, "diff_report.md", extraRedacts),
    ...scanTextForLeaks(summaryStr, "run_summary.json", extraRedacts),
  ];
  if (outputLeaks.length > 0) {
    purgeDirFiles([browserTrace, confluxTrace, diffJsonPath, diffMdPath, summaryPath]);
    console.error("POST_CAPTURE_LEAK_CHECK_FAILED (outputs purged):\n" + outputLeaks.join("\n"));
    process.exit(3);
  }

  fs.writeFileSync(diffJsonPath, diffJsonStr, { mode: 0o600 });
  fs.writeFileSync(diffMdPath, diffMdStr, { mode: 0o600 });
  fs.writeFileSync(summaryPath, summaryStr, { mode: 0o600 });

  console.log(
    `CMS_MITM_DIFF_DONE outDir=${outDir} CRITICAL=${diffReport.summary.counts.CRITICAL} HIGH=${diffReport.summary.counts.HIGH} MEDIUM=${diffReport.summary.counts.MEDIUM} LOW=${diffReport.summary.counts.LOW}`
  );
  if (
    strict &&
    (diffReport.summary.counts.CRITICAL > 0 ||
      diffReport.summary.counts.HIGH > 0 ||
      diffReport.summary.counts.MEDIUM > 0)
  ) {
    process.exit(1);
  }
  process.exit(0);
}

main().catch((err) => {
  console.error(err?.stack || String(err));
  process.exit(1);
});
