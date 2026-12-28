#!/usr/bin/env node
// Real Google Chrome WebCrypto Insertable Streams <-> Conflux H.264 + Opus SFrame E2EE driver.
//
// Invoked by `crates/conflux-media/tests/live_browser_h264_e2ee.rs` against a local loopback
// signaling URL exposed by Conflux's live `WebRtcPeer` + `FrameCryptor` + `vah264enc` pipeline.
//
// Usage: node docker/verify-e2ee-browser-h264.mjs <base_url> <passphrase> <expect_success:1|0>

import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const [baseUrl, passphrase, expectSuccessArg] = process.argv.slice(2);
if (!baseUrl || !passphrase || !expectSuccessArg) {
  console.error("Usage: verify-e2ee-browser-h264.mjs <base_url> <passphrase> <1|0>");
  process.exit(2);
}
const expectSuccess = expectSuccessArg === "1";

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
  for (const cand of [
    process.env.CHROME_BIN,
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
  ]) {
    if (cand && fs.existsSync(cand)) return cand;
  }
  throw new Error("No Chrome/Chromium binary found (set CHROME_BIN)");
}

async function launchChrome() {
  const chromeBin = findChromeBinary();
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "conflux-e2ee-chrome-"));
  const proc = spawn(chromeBin, [
    "--headless=new",
    "--no-sandbox",
    "--disable-gpu",
    "--disable-dev-shm-usage",
    "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream",
    "--autoplay-policy=no-user-gesture-required",
    "--window-size=960,600",
    "--remote-debugging-port=0",
    `--user-data-dir=${userDataDir}`,
    "about:blank",
  ], { stdio: ["ignore", "pipe", "pipe"] });

  const wsUrl = await new Promise((resolve, reject) => {
    let stderr = "";
    const t = setTimeout(() => reject(new Error(`Chrome startup timeout:\n${stderr}`)), 15000);
    proc.stderr.on("data", (c) => {
      stderr += c.toString();
      const m = stderr.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) {
        clearTimeout(t);
        resolve(m[1]);
      }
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

const chrome = await launchChrome();
try {
  const { browserContextId } = await chrome.cdp.send("Target.createBrowserContext");
  const { targetId } = await chrome.cdp.send("Target.createTarget", {
    url: baseUrl,
    browserContextId,
  });
  const { sessionId } = await chrome.cdp.send("Target.attachToTarget", { targetId, flatten: true });
  await chrome.cdp.send("Page.enable", {}, sessionId);
  await chrome.cdp.send("Runtime.enable", {}, sessionId);

  // Wait for document ready on loopback origin (secure context for WebCrypto + Insertable Streams)
  for (let i = 0; i < 40; i++) {
    const ready = await chrome.cdp.send(
      "Runtime.evaluate",
      { expression: "document.readyState === 'complete' && !!document.getElementById('rxVideo')", returnByValue: true },
      sessionId,
    );
    if (ready.result?.value) break;
    await sleep(100);
  }

  const expr = `(async () => {
    const passphrase = ${JSON.stringify(passphrase)};
    const expectSuccess = ${JSON.stringify(expectSuccess)};
    const salt = new TextEncoder().encode("LKFrameEncryptionKey");

    // 1. Derive AES-128-GCM key with PBKDF2-HMAC-SHA256 (100,000 iterations) — LiveKit/Jitsi spec
    const keyMaterial = await crypto.subtle.importKey(
      "raw",
      new TextEncoder().encode(passphrase),
      "PBKDF2",
      false,
      ["deriveBits"],
    );
    const keyBits = await crypto.subtle.deriveBits(
      { name: "PBKDF2", salt, iterations: 100000, hash: "SHA-256" },
      keyMaterial,
      128,
    );
    const aesKey = await crypto.subtle.importKey(
      "raw",
      keyBits,
      { name: "AES-GCM" },
      false,
      ["encrypt", "decrypt"],
    );

    function h264UnencryptedPrefixLen(buf) {
      let i = 0;
      while (i + 3 < buf.length) {
        let scLen = 0;
        if (i + 4 <= buf.length && buf[i] === 0 && buf[i+1] === 0 && buf[i+2] === 0 && buf[i+3] === 1) {
          scLen = 4;
        } else if (buf[i] === 0 && buf[i+1] === 0 && buf[i+2] === 1) {
          scLen = 3;
        } else {
          i += 1;
          continue;
        }
        const nalPos = i + scLen;
        if (nalPos >= buf.length) return buf.length;
        const nalType = buf[nalPos] & 0x1f;
        if (nalType >= 1 && nalType <= 5) {
          return Math.min(nalPos + 2, buf.length);
        }
        i = nalPos + 1;
      }
      return 0;
    }

    function canonicalizeH264Prefix(prefix) {
      const nalus = [];
      let zeros = 0;
      let curStart = -1;
      for (let i = 0; i < prefix.length; i++) {
        const b = prefix[i];
        if (b === 0) {
          zeros++;
        } else if (b === 1 && zeros >= 2) {
          if (curStart >= 0) nalus.push(prefix.slice(curStart, i - zeros));
          curStart = i + 1;
          zeros = 0;
        } else {
          zeros = 0;
        }
      }
      if (curStart >= 0) nalus.push(prefix.slice(curStart));
      else return prefix;

      const chunks = [];
      let sps = null;
      let pps = null;
      const sc = new Uint8Array([0, 0, 0, 1]);
      for (const n of nalus) {
        if (n.length === 0) continue;
        const t = n[0] & 0x1f;
        if (t === 9) continue; // drop AUD
        if (t === 7) { sps = n; continue; }
        if (t === 8) { pps = n; continue; }
        if (sps && pps) {
          chunks.push(sc, sps, sc, pps);
          sps = null; pps = null;
        }
        chunks.push(sc, n);
      }
      if (sps) chunks.push(sc, sps);
      if (pps) chunks.push(sc, pps);
      const total = chunks.reduce((s, c) => s + c.length, 0);
      const out = new Uint8Array(total);
      let off = 0;
      for (const c of chunks) { out.set(c, off); off += c.length; }
      return out;
    }

    function trailingZeros(buf) {
      let c = 0;
      for (let i = buf.length - 1; i >= 0 && c < 2; i--) {
        if (buf[i] === 0) c++; else break;
      }
      return c;
    }

    function escapeAnnexB(input, initZeros) {
      const out = [];
      let zeros = Math.min(initZeros, 2);
      for (let i = 0; i < input.length; i++) {
        const b = input[i];
        if (zeros === 2 && b <= 3) { out.push(3); zeros = 0; }
        out.push(b);
        zeros = b === 0 ? Math.min(zeros + 1, 2) : 0;
      }
      return new Uint8Array(out);
    }

    function unescapeAnnexB(input, initZeros) {
      const out = [];
      let zeros = Math.min(initZeros, 2);
      for (let i = 0; i < input.length; i++) {
        const b = input[i];
        if (zeros === 2 && b === 3) { zeros = 0; continue; }
        out.push(b);
        zeros = b === 0 ? Math.min(zeros + 1, 2) : 0;
      }
      return new Uint8Array(out);
    }

    const stats = {
      encryptedAudio: 0,
      encryptedVideo: 0,
      decryptedAudio: 0,
      decryptedVideo: 0,
      decryptFailures: 0,
      rxVideoWidth: 0,
      rxVideoHeight: 0,
      nonBlackPixels: 0,
      negotiatedVideoCodec: "",
      iceState: "",
      errors: [],
    };
    const streamSalt = crypto.getRandomValues(new Uint32Array(1))[0];
    let txCounter = 1;

    async function encryptFrame(kind, rawBuf, ts) {
      const data = new Uint8Array(rawBuf);
      const unencLen = kind === "video" ? h264UnencryptedPrefixLen(data) : Math.min(1, data.length);
      const rawHdr = data.slice(0, unencLen);
      const header = kind === "video" ? canonicalizeH264Prefix(rawHdr) : rawHdr;
      const body = data.slice(unencLen);

      const iv = new Uint8Array(12);
      const dv = new DataView(iv.buffer);
      dv.setUint32(0, streamSalt, false);
      dv.setUint32(4, ts >>> 0, false);
      dv.setUint32(8, (txCounter++) >>> 0, false);

      const ct = new Uint8Array(await crypto.subtle.encrypt(
        { name: "AES-GCM", iv, additionalData: header },
        aesKey,
        body,
      ));
      const trailer = new Uint8Array(ct.length + 14);
      trailer.set(ct, 0);
      trailer.set(iv, ct.length);
      trailer[ct.length + 12] = 12;
      trailer[ct.length + 13] = 0; // key_index = 0

      const tail = kind === "video" ? escapeAnnexB(trailer, trailingZeros(header)) : trailer;
      const out = new Uint8Array(header.length + tail.length);
      out.set(header, 0);
      out.set(tail, header.length);
      if (kind === "video") stats.encryptedVideo++; else stats.encryptedAudio++;
      return out.buffer;
    }

    async function decryptFrame(kind, rawBuf) {
      const data = new Uint8Array(rawBuf);
      const unencLen = kind === "video" ? h264UnencryptedPrefixLen(data) : Math.min(1, data.length);
      const rawHdr = data.slice(0, unencLen);
      const header = kind === "video" ? canonicalizeH264Prefix(rawHdr) : rawHdr;
      const tailRaw = data.slice(unencLen);
      const tail = kind === "video" ? unescapeAnnexB(tailRaw, trailingZeros(header)) : tailRaw;
      if (tail.length < 30) {
        stats.decryptFailures++;
        return null;
      }
      const ivLen = tail[tail.length - 2];
      if (ivLen !== 12 || tail.length < 16 + ivLen + 2) {
        stats.decryptFailures++;
        return null;
      }
      const ivStart = tail.length - 2 - ivLen;
      const iv = tail.slice(ivStart, ivStart + 12);
      const ct = tail.slice(0, ivStart);
      try {
        const plainBody = new Uint8Array(await crypto.subtle.decrypt(
          { name: "AES-GCM", iv, additionalData: header },
          aesKey,
          ct,
        ));
        const out = new Uint8Array(header.length + plainBody.length);
        out.set(header, 0);
        out.set(plainBody, header.length);
        if (kind === "video") stats.decryptedVideo++; else stats.decryptedAudio++;
        return out.buffer;
      } catch (e) {
        stats.decryptFailures++;
        return null;
      }
    }

    const pc = new RTCPeerConnection({ encodedInsertableStreams: true });
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: true,
      video: { width: 640, height: 360, frameRate: 20 },
    });

    const audioTrack = stream.getAudioTracks()[0];
    const videoTrack = stream.getVideoTracks()[0];
    const audioTx = pc.addTransceiver(audioTrack, { direction: "sendrecv", streams: [stream] });
    const videoTx = pc.addTransceiver(videoTrack, { direction: "sendrecv", streams: [stream] });

    // Restrict outbound/inbound video codec preference to H.264 to prove H.264 SFrame interop
    const h264Codecs = (RTCRtpSender.getCapabilities("video")?.codecs || []).filter(
      (c) => c.mimeType.toLowerCase() === "video/h264" || c.mimeType.toLowerCase() === "video/rtx",
    );
    if (h264Codecs.length > 0 && videoTx.setCodecPreferences) {
      videoTx.setCodecPreferences(h264Codecs);
    }

    // Attach Chrome Insertable Streams SFrame transforms on senders
    for (const [kind, sender] of [["audio", audioTx.sender], ["video", videoTx.sender]]) {
      const { readable, writable } = sender.createEncodedStreams();
      const transform = new TransformStream({
        async transform(frame, controller) {
          try {
            frame.data = await encryptFrame(kind, frame.data, frame.timestamp || 0);
            controller.enqueue(frame);
          } catch (e) {
            stats.errors.push("enc:" + kind + ":" + String(e));
          }
        },
      });
      readable.pipeThrough(transform).pipeTo(writable).catch(() => {});
    }

    // Attach Chrome Insertable Streams SFrame transforms on receivers + bind <video>
    const rxVideoEl = document.getElementById("rxVideo");
    const rxStream = new MediaStream();
    rxVideoEl.srcObject = rxStream;
    pc.ontrack = (ev) => {
      rxStream.addTrack(ev.track);
      const kind = ev.track.kind;
      const { readable, writable } = ev.receiver.createEncodedStreams();
      const transform = new TransformStream({
        async transform(frame, controller) {
          const dec = await decryptFrame(kind, frame.data);
          if (dec) {
            frame.data = dec;
            controller.enqueue(frame);
          }
        },
      });
      readable.pipeThrough(transform).pipeTo(writable).catch(() => {});
      rxVideoEl.play().catch(() => {});
    };

    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    await new Promise((resolve) => {
      if (pc.iceGatheringState === "complete") return resolve();
      const onChange = () => {
        if (pc.iceGatheringState === "complete") {
          pc.removeEventListener("icegatheringstatechange", onChange);
          resolve();
        }
      };
      pc.addEventListener("icegatheringstatechange", onChange);
      setTimeout(resolve, 2500);
    });

    const resp = await fetch("/offer", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ sdp: pc.localDescription.sdp }),
    });
    if (!resp.ok) throw new Error("POST /offer failed: " + resp.status);
    const { sdp: answerSdp } = await resp.json();
    await pc.setRemoteDescription({ type: "answer", sdp: answerSdp });

    const deadline = Date.now() + (expectSuccess ? 14000 : 5000);
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext("2d");
    while (Date.now() < deadline) {
      stats.iceState = pc.iceConnectionState;
      if (rxVideoEl.videoWidth > 0 && rxVideoEl.videoHeight > 0) {
        stats.rxVideoWidth = rxVideoEl.videoWidth;
        stats.rxVideoHeight = rxVideoEl.videoHeight;
        canvas.width = Math.min(rxVideoEl.videoWidth, 160);
        canvas.height = Math.min(rxVideoEl.videoHeight, 120);
        ctx.drawImage(rxVideoEl, 0, 0, canvas.width, canvas.height);
        const px = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
        let nonBlack = 0;
        for (let i = 0; i < px.length; i += 4) {
          if (px[i] > 16 || px[i+1] > 16 || px[i+2] > 16) nonBlack++;
        }
        stats.nonBlackPixels = Math.max(stats.nonBlackPixels, nonBlack);
      }
      if (expectSuccess) {
        if (stats.decryptedVideo >= 15 && stats.decryptedAudio >= 15 && stats.encryptedVideo >= 15 && stats.nonBlackPixels > 10) {
          // Give Conflux side 1s extra to collect a clean H.264 GOP from Chrome
          await new Promise((r) => setTimeout(r, 1000));
          break;
        }
      } else {
        if (stats.decryptFailures >= 15) break;
      }
      await new Promise((r) => setTimeout(r, 200));
    }

    const rStats = await pc.getStats();
    rStats.forEach((rep) => {
      if (rep.type === "codec" && rep.mimeType && rep.mimeType.toLowerCase().startsWith("video/h264")) {
        stats.negotiatedVideoCodec = rep.mimeType;
      }
    });

    pc.close();
    stream.getTracks().forEach((t) => t.stop());
    return stats;
  })()`;

  const res = await chrome.cdp.send(
    "Runtime.evaluate",
    { expression: expr, awaitPromise: true, returnByValue: true },
    sessionId,
  );
  if (res.exceptionDetails) {
    console.error("Chrome JS exception:", JSON.stringify(res.exceptionDetails, null, 2));
    process.exit(1);
  }
  console.log(JSON.stringify(res.result?.value || {}));
} finally {
  chrome.cleanup();
}
