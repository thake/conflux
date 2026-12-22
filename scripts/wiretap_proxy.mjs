#!/usr/bin/env node
/**
 * Anonymized Wire-Tap Reverse Proxy ("Record Once, Blind-Audit Forever").
 *
 * Sits transparently between any client (native browser or Conflux) and a real
 * or mock conferencing server (Cisco Meeting Server Web Bridge 3, Skype for
 * Business Server 2019, etc.), recording EVERY inbound HTTP request, HTTP
 * header (in exact wire order), WebSocket upgrade header, WebSocket frame,
 * close code, and relative timestamp (`t_ms`) into an anonymized JSONL trace.
 *
 * ALL sensitive identifiers (hostnames, IPs, JWTs, bearer tokens, cookies,
 * passcodes, secrets, meeting IDs, SIP URIs, display names, SDP ICE creds)
 * are deterministically scrubbed IN MEMORY before a single byte hits disk.
 *
 * Zero external npm dependencies — pure Node.js built-ins only.
 *
 * Usage:
 *   node scripts/wiretap_proxy.mjs --upstream https://host --out trace.jsonl [--listen-port 0] [--label client]
 *   node scripts/wiretap_proxy.mjs --self-test
 */

import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import tls from "node:tls";
import { URL } from "node:url";

const SENSITIVE_QUERY_KEYS = new Set([
  "secret",
  "passcode",
  "password",
  "jwt",
  "token",
  "access_token",
  "sessiontoken",
  "id",
  "code",
  "key",
  "auth",
]);

const SENSITIVE_JSON_KEYS = new Set([
  "jwt",
  "token",
  "access_token",
  "secret",
  "passcode",
  "password",
  "credential",
  "username",
  "conferencekey",
  "conferenceuri",
  "displayname",
  "name",
  "callid",
  "numericid",
  "uri",
  "target",
  "ms_rtc_identity",
]);

export class Anonymizer {
  constructor(upstreamHost = "", extraRedactStrings = []) {
    this.upstreamHost = upstreamHost.toLowerCase();
    this.extraRedacts = extraRedactStrings.filter(Boolean);
    this.maps = {
      tok: new Map(),
      jwt: new Map(),
      cookie: new Map(),
      ip: new Map(),
      val: new Map(),
      uuid: new Map(),
      sip: new Map(),
    };
  }

  _tag(bucket, raw) {
    const m = this.maps[bucket];
    if (!m.has(raw)) {
      const idx = String(m.size + 1).padStart(2, "0");
      m.set(raw, `${bucket}_${idx}`);
    }
    return m.get(raw);
  }

  scrubString(str) {
    if (typeof str !== "string" || str.length === 0) return str;
    let out = str;

    // 1. Extra caller-supplied literal secrets (e.g. room ID, display name, passcode)
    for (const lit of this.extraRedacts) {
      if (lit.length >= 3 && out.includes(lit)) {
        out = out.split(lit).join(this._tag("val", lit));
      }
    }

    // 2. Upstream hostname & subdomains
    if (this.upstreamHost) {
      const escaped = this.upstreamHost.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      out = out.replace(new RegExp(escaped, "gi"), "meeting.example.test");
    }

    // 3. JWTs (header.payload.sig)
    out = out.replace(/\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g, (m) =>
      this._tag("jwt", m)
    );

    // 4. SIP URIs
    out = out.replace(/\bsip:[^\s"'<>;,]+/gi, (m) => `sip:${this._tag("sip", m)}@example.test`);

    // 5. Public/private IPv4 addresses (keep 127.0.0.1 normalized too)
    out = out.replace(/\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b/g, (ip) => {
      if (ip === "0.0.0.0") return ip;
      const m = this.maps.ip;
      if (!m.has(ip)) m.set(ip, `198.51.100.${m.size + 1}`);
      return m.get(ip);
    });

    // 6. Local ephemeral ports on meeting.example.test or 198.51.100.x
    out = out.replace(/(meeting\.example\.test):\d{2,5}/g, "$1");

    // 7. Data URIs carrying SDP (SfB UCWA) — scrub SDP inside base64 or plain data URI
    if (out.startsWith("data:application/sdp;")) {
      const idx = out.indexOf(",");
      if (idx > 0) {
        const prefix = out.slice(0, idx + 1);
        const rawPayload = out.slice(idx + 1);
        if (prefix.includes(";base64")) {
          try {
            const decoded = Buffer.from(rawPayload, "base64").toString("utf8");
            return `${prefix}[SDP_BASE64:${this.scrubSdp(decoded)}]`;
          } catch {
            return `${prefix}${this._tag("tok", rawPayload)}`;
          }
        }
        return `${prefix}${this.scrubSdp(decodeURIComponent(rawPayload))}`;
      }
    }

    return out;
  }

  scrubSdp(sdp) {
    if (typeof sdp !== "string") return sdp;
    return sdp
      .split(/\r?\n/)
      .map((line) => {
        if (line.startsWith("a=ice-ufrag:")) return "a=ice-ufrag:<UFRAG>";
        if (line.startsWith("a=ice-pwd:")) return "a=ice-pwd:<ICE_PWD>";
        if (line.startsWith("a=fingerprint:")) {
          const alg = line.slice("a=fingerprint:".length).split(/\s+/)[0] || "sha-256";
          return `a=fingerprint:${alg} <FINGERPRINT>`;
        }
        if (line.startsWith("a=crypto:")) {
          // Preserve suite & tag, scrub inline key material
          return line.replace(/inline:[^\s|;]+/gi, "inline:<SRTP_KEY>");
        }
        if (line.startsWith("a=candidate:")) {
          // Preserve candidate foundation/component/proto/priority/type, scrub IP & port
          return this.scrubString(line).replace(
            /(198\.51\.100\.\d+)\s+\d{2,5}/g,
            "$1 <PORT>"
          );
        }
        if (line.startsWith("o=")) {
          // Preserve session-id length/format shape (digits vs hex) while scrubbing exact value
          const parts = line.slice(2).split(" ");
          if (parts.length >= 6) {
            parts[1] = `<SESSID_${parts[1].length}d>`;
            parts[5] = this.scrubString(parts[5]);
            return `o=${parts.join(" ")}`;
          }
        }
        return this.scrubString(line);
      })
      .join("\n");
  }

  scrubUrlPath(rawUrl) {
    try {
      const u = new URL(rawUrl, "https://meeting.example.test");
      const params = [];
      for (const [k, v] of u.searchParams.entries()) {
        if (SENSITIVE_QUERY_KEYS.has(k.toLowerCase())) {
          params.push(`${k}=${this._tag("tok", v)}`);
        } else {
          params.push(`${k}=${this.scrubString(v)}`);
        }
      }
      // Redact numeric/token room segments in /meeting/<id> or /meet/<user>/<id>
      const cleanPath = this.scrubString(u.pathname)
        .replace(/(\/meeting\/)[^/]+/gi, (_, p) => `${p}<ROOM_ID>`)
        .replace(/(\/meet\/)([^/]+)\/([^/]+)/gi, (_, p, u1, id) => `${p}${this._tag("val", u1)}/${this._tag("val", id)}`);
      return params.length ? `${cleanPath}?${params.join("&")}` : cleanPath;
    } catch {
      return this.scrubString(rawUrl);
    }
  }

  scrubRawHeaders(rawHeaders) {
    // Preserve EXACT wire order and header name casing!
    const pairs = [];
    for (let i = 0; i < rawHeaders.length; i += 2) {
      const name = rawHeaders[i];
      const val = rawHeaders[i + 1] ?? "";
      const lower = name.toLowerCase();
      let cleanVal;
      if (lower === "authorization") {
        const sp = val.indexOf(" ");
        cleanVal = sp > 0 ? `${val.slice(0, sp)} ${this._tag("tok", val.slice(sp + 1))}` : this._tag("tok", val);
      } else if (lower === "cookie") {
        // Preserve cookie key names & order, scrub values
        cleanVal = val
          .split(";")
          .map((part) => {
            const eq = part.indexOf("=");
            if (eq < 0) return part.trim();
            const ck = part.slice(0, eq).trim();
            const cv = part.slice(eq + 1).trim();
            return `${ck}=${this._tag("cookie", cv)}`;
          })
          .join("; ");
      } else if (lower === "sec-websocket-key") {
        cleanVal = "<WS_KEY_16B_B64>";
      } else if (lower === "x-session-token") {
        cleanVal = this._tag("tok", val);
      } else if (lower === "host") {
        cleanVal = "meeting.example.test";
      } else if (lower === "origin") {
        cleanVal = val.replace(/^https?:\/\/[^/]+/i, "https://meeting.example.test");
      } else if (lower === "referer") {
        cleanVal = `https://meeting.example.test${this.scrubUrlPath(val)}`;
      } else {
        cleanVal = this.scrubString(val);
      }
      pairs.push([name, cleanVal]);
    }
    return pairs;
  }

  scrubJson(value, keyHint = "") {
    if (value === null || value === undefined) return value;
    if (typeof value === "string") {
      const kl = keyHint.toLowerCase();
      if (kl === "sdp" || value.startsWith("v=0\r\n") || value.startsWith("v=0\n")) {
        return this.scrubSdp(value);
      }
      if (kl === "candidate" && value.includes("typ ")) {
        return this.scrubString(value).replace(/(198\.51\.100\.\d+)\s+\d{2,5}/g, "$1 <PORT>");
      }
      if (SENSITIVE_JSON_KEYS.has(kl)) {
        return this._tag("val", value);
      }
      if (kl === "path" && value.startsWith("/")) {
        return this.scrubUrlPath(value);
      }
      return this.scrubString(value);
    }
    if (Array.isArray(value)) {
      return value.map((item) => this.scrubJson(item, keyHint));
    }
    if (typeof value === "object") {
      const out = {};
      for (const [k, v] of Object.entries(value)) {
        out[k] = this.scrubJson(v, k);
      }
      return out;
    }
    return value;
  }

  scrubBody(rawText, contentType = "") {
    if (!rawText) return null;
    const ct = contentType.toLowerCase();
    if (ct.includes("json") || rawText.trim().startsWith("{") || rawText.trim().startsWith("[")) {
      try {
        return this.scrubJson(JSON.parse(rawText));
      } catch {
        // fall through
      }
    }
    if (ct.includes("x-www-form-urlencoded")) {
      const params = new URLSearchParams(rawText);
      const out = {};
      for (const [k, v] of params.entries()) {
        out[k] = SENSITIVE_QUERY_KEYS.has(k.toLowerCase()) || k.toLowerCase() === "password"
          ? this._tag("tok", v)
          : this.scrubString(v);
      }
      return out;
    }
    if (ct.includes("sdp") || rawText.startsWith("v=0\r\n") || rawText.startsWith("v=0\n")) {
      return this.scrubSdp(rawText);
    }
    return this.scrubString(rawText.slice(0, 2000));
  }
}

/**
 * Minimal RFC 6455 WebSocket frame parser for passive wire-tapping on a raw duplex socket.
 */
class WsFrameTap {
  constructor(onFrame) {
    this.buf = Buffer.alloc(0);
    this.onFrame = onFrame;
  }

  push(chunk) {
    this.buf = Buffer.concat([this.buf, chunk]);
    while (this.buf.length >= 2) {
      const b0 = this.buf[0];
      const b1 = this.buf[1];
      const fin = Boolean(b0 & 0x80);
      const opcode = b0 & 0x0f;
      const masked = Boolean(b1 & 0x80);
      let len = b1 & 0x7f;
      let offset = 2;
      if (len === 126) {
        if (this.buf.length < 4) return;
        len = this.buf.readUInt16BE(2);
        offset = 4;
      } else if (len === 127) {
        if (this.buf.length < 10) return;
        len = Number(this.buf.readBigUInt64BE(2));
        offset = 10;
      }
      const maskBytes = masked ? 4 : 0;
      if (this.buf.length < offset + maskBytes + len) return;
      let payload = Buffer.from(this.buf.subarray(offset + maskBytes, offset + maskBytes + len));
      if (masked) {
        const mask = this.buf.subarray(offset, offset + 4);
        for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
      }
      this.buf = this.buf.subarray(offset + maskBytes + len);
      this.onFrame({ fin, opcode, masked, payload });
    }
  }
}

export async function startWiretapProxy({
  upstreamUrl,
  outPath,
  listenPort = 0,
  extraRedacts = [],
  tlsOptions = null,
}) {
  const upstream = new URL(upstreamUrl);
  const isUpstreamTls = upstream.protocol === "https:";
  const upstreamPort = Number(upstream.port) || (isUpstreamTls ? 443 : 80);
  const anon = new Anonymizer(upstream.hostname, extraRedacts);
  const startMs = Date.now();
  const outStream = fs.createWriteStream(outPath, { flags: "w" });

  const emit = (rec) => {
    const line = JSON.stringify({ t_ms: Date.now() - startMs, ...rec });
    outStream.write(line + "\n");
  };

  const handler = (req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const bodyBuf = Buffer.concat(chunks);
      const bodyStr = bodyBuf.toString("utf8");
      const contentType = String(req.headers["content-type"] || "");

      emit({
        type: "http_request",
        httpVersion: req.httpVersion,
        method: req.method,
        path: anon.scrubUrlPath(req.url || "/"),
        headers: anon.scrubRawHeaders(req.rawHeaders),
        bodyBytes: bodyBuf.length,
        body: anon.scrubBody(bodyStr, contentType),
      });

      // Forward transparently to upstream, rewriting Host/Origin/Referer.
      // Ask upstream for identity encoding only when rewriting text/HTML/JSON links so
      // embedded server URLs (e.g. SfB Join Launcher `sb-data-ucwaPublicUrl` / `WWW-Authenticate`)
      // stay routed through the wiretap proxy instead of jumping directly to the upstream port.
      const fwdHeaders = { ...req.headers, host: upstream.host };
      delete fwdHeaders["accept-encoding"];
      if (fwdHeaders.origin) {
        fwdHeaders.origin = `${upstream.protocol}//${upstream.host}`;
      }
      if (fwdHeaders.referer) {
        try {
          const ru = new URL(fwdHeaders.referer);
          fwdHeaders.referer = `${upstream.protocol}//${upstream.host}${ru.pathname}${ru.search}`;
        } catch {}
      }

      const proxyOrigin = `${tlsOptions ? "https" : "http"}://127.0.0.1:${server.address().port}`;
      const upOriginRe = new RegExp(
        `https?://${upstream.host.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`,
        "gi"
      );

      const clientMod = isUpstreamTls ? https : http;
      const upReq = clientMod.request(
        {
          hostname: upstream.hostname,
          port: upstreamPort,
          method: req.method,
          path: req.url,
          headers: fwdHeaders,
          rejectUnauthorized: false,
        },
        (upRes) => {
          const respHeaders = { ...upRes.headers };
          for (const hdr of ["location", "www-authenticate"]) {
            if (respHeaders[hdr]) {
              respHeaders[hdr] = Array.isArray(respHeaders[hdr])
                ? respHeaders[hdr].map((v) => String(v).replace(upOriginRe, proxyOrigin))
                : String(respHeaders[hdr]).replace(upOriginRe, proxyOrigin);
            }
          }
          emit({
            type: "http_response",
            method: req.method,
            path: anon.scrubUrlPath(req.url || "/"),
            status: upRes.statusCode,
          });
          const ct = String(respHeaders["content-type"] || "").toLowerCase();
          const isText =
            ct.includes("html") ||
            ct.includes("json") ||
            ct.includes("text/") ||
            ct.includes("xml");
          if (isText && !respHeaders["content-encoding"]) {
            const respChunks = [];
            upRes.on("data", (c) => respChunks.push(c));
            upRes.on("end", () => {
              const rewritten = Buffer.from(
                Buffer.concat(respChunks).toString("utf8").replace(upOriginRe, proxyOrigin),
                "utf8"
              );
              delete respHeaders["transfer-encoding"];
              respHeaders["content-length"] = String(rewritten.length);
              res.writeHead(upRes.statusCode || 502, respHeaders);
              res.end(rewritten);
            });
          } else {
            res.writeHead(upRes.statusCode || 502, respHeaders);
            upRes.pipe(res);
          }
        }
      );
      upReq.on("error", (err) => {
        emit({ type: "proxy_error", error: anon.scrubString(String(err)) });
        if (!res.headersSent) {
          res.writeHead(502);
          res.end("Bad Gateway");
        }
      });
      if (bodyBuf.length > 0) upReq.write(bodyBuf);
      upReq.end();
    });
  };

  const server = tlsOptions ? https.createServer(tlsOptions, handler) : http.createServer(handler);

  // Transparent WebSocket upgrade & frame wire-tapping
  server.on("upgrade", (req, clientSocket, head) => {
    const wsId = crypto.randomBytes(4).toString("hex");
    emit({
      type: "ws_upgrade_request",
      wsId,
      path: anon.scrubUrlPath(req.url || "/"),
      headers: anon.scrubRawHeaders(req.rawHeaders),
    });

    const connectOpts = { host: upstream.hostname, port: upstreamPort };
    const upSocket = isUpstreamTls
      ? tls.connect({ ...connectOpts, servername: upstream.hostname, rejectUnauthorized: false })
      : net.connect(connectOpts);

    let upHeaderBuf = Buffer.alloc(0);
    let handshakeDone = false;

    const c2sTap = new WsFrameTap(({ fin, opcode, masked, payload }) => {
      const rec = { type: "ws_c2s_frame", wsId, fin, opcode, masked, bytes: payload.length };
      if (opcode === 1) {
        rec.body = anon.scrubBody(payload.toString("utf8"), "application/json");
      } else if (opcode === 8 && payload.length >= 2) {
        rec.closeCode = payload.readUInt16BE(0);
      }
      emit(rec);
    });

    const s2cTap = new WsFrameTap(({ fin, opcode, masked, payload }) => {
      const rec = { type: "ws_s2c_frame", wsId, fin, opcode, masked, bytes: payload.length };
      if (opcode === 8 && payload.length >= 2) {
        rec.closeCode = payload.readUInt16BE(0);
      }
      emit(rec);
    });

    const onConnected = () => {
      // Rebuild raw HTTP/1.1 Upgrade request preserving client header order
      let reqLines = [`${req.method} ${req.url} HTTP/1.1`];
      for (let i = 0; i < req.rawHeaders.length; i += 2) {
        const k = req.rawHeaders[i];
        let v = req.rawHeaders[i + 1] ?? "";
        const kl = k.toLowerCase();
        if (kl === "host") v = upstream.host;
        else if (kl === "origin") v = `${upstream.protocol}//${upstream.host}`;
        reqLines.push(`${k}: ${v}`);
      }
      upSocket.write(reqLines.join("\r\n") + "\r\n\r\n");
      if (head && head.length > 0) {
        c2sTap.push(head);
        upSocket.write(head);
      }
    };

    if (isUpstreamTls) upSocket.on("secureConnect", onConnected);
    else upSocket.on("connect", onConnected);

    upSocket.on("data", (chunk) => {
      clientSocket.write(chunk);
      if (!handshakeDone) {
        upHeaderBuf = Buffer.concat([upHeaderBuf, chunk]);
        const idx = upHeaderBuf.indexOf("\r\n\r\n");
        if (idx >= 0) {
          handshakeDone = true;
          const statusLine = upHeaderBuf.subarray(0, upHeaderBuf.indexOf("\r\n")).toString("utf8");
          emit({ type: "ws_upgrade_response", wsId, statusLine });
          const rest = upHeaderBuf.subarray(idx + 4);
          if (rest.length > 0) s2cTap.push(rest);
          upHeaderBuf = Buffer.alloc(0);
        }
      } else {
        s2cTap.push(chunk);
      }
    });

    clientSocket.on("data", (chunk) => {
      c2sTap.push(chunk);
      upSocket.write(chunk);
    });

    const closeBoth = () => {
      try { clientSocket.destroy(); } catch {}
      try { upSocket.destroy(); } catch {}
    };
    clientSocket.on("error", closeBoth);
    upSocket.on("error", closeBoth);
    clientSocket.on("close", () => { try { upSocket.end(); } catch {} });
    upSocket.on("close", () => { try { clientSocket.end(); } catch {} });
  });

  await new Promise((resolve) => server.listen(listenPort, "127.0.0.1", resolve));
  const actualPort = server.address().port;
  const scheme = tlsOptions ? "https" : "http";

  return {
    port: actualPort,
    baseUrl: `${scheme}://127.0.0.1:${actualPort}`,
    close: () =>
      new Promise((resolve) => {
        server.close(() => {
          outStream.end(resolve);
        });
      }),
  };
}

function runSelfTest() {
  const secretJwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
  const anon = new Anonymizer("secret-corp.example.org", ["MyRealRoom999", "TopSecretPass", "AliceRealName"]);
  const scrubbedHeaders = anon.scrubRawHeaders([
    "Host", "secret-corp.example.org:8443",
    "Authorization", `Bearer ${secretJwt}`,
    "Cookie", "session=abcd1234; csrf=xyz987",
    "Origin", "https://secret-corp.example.org:8443",
    "User-Agent", "Mozilla/5.0 Chrome/136.0.0.0",
  ]);
  const scrubbedPath = anon.scrubUrlPath("/en-US/meeting/MyRealRoom999?passcode=TopSecretPass&secret=S3CR3T");
  const scrubbedJson = anon.scrubJson({
    jwt: secretJwt,
    displayName: "AliceRealName",
    sdp: "v=0\r\no=- 1234567890 2 IN IP4 203.0.113.42\r\na=ice-ufrag:myufrag\r\na=ice-pwd:supersecreticepwd\r\na=fingerprint:sha-256 AA:BB:CC\r\na=candidate:1 1 udp 2122260223 203.0.113.42 54321 typ host\r\n",
  });
  const dump = JSON.stringify({ scrubbedHeaders, scrubbedPath, scrubbedJson });
  for (const forbidden of [
    "secret-corp.example.org",
    "MyRealRoom999",
    "TopSecretPass",
    "S3CR3T",
    "AliceRealName",
    "abcd1234",
    "xyz987",
    "203.0.113.42",
    "myufrag",
    "supersecreticepwd",
    "AA:BB:CC",
    secretJwt,
  ]) {
    if (dump.includes(forbidden)) {
      console.error(`SELF-TEST FAILED: leaked '${forbidden}' in:\n${dump}`);
      process.exit(1);
    }
  }
  if (!dump.includes("meeting.example.test") || !dump.includes("session=cookie_01; csrf=cookie_02")) {
    console.error(`SELF-TEST FAILED: expected normalized structure in:\n${dump}`);
    process.exit(1);
  }
  console.log("WIRETAP_PROXY_SELF_TEST_OK");
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const args = process.argv.slice(2);
  if (args.includes("--self-test")) {
    runSelfTest();
    process.exit(0);
  }
  const getArg = (flag, fallback = null) => {
    const i = args.indexOf(flag);
    return i >= 0 && i + 1 < args.length ? args[i + 1] : fallback;
  };
  const upstreamUrl = getArg("--upstream");
  const outPath = getArg("--out");
  const listenPort = Number(getArg("--listen-port", "0"));
  if (!upstreamUrl || !outPath) {
    console.error("Usage: wiretap_proxy.mjs --upstream <url> --out <trace.jsonl> [--listen-port 0]");
    process.exit(2);
  }
  const proxy = await startWiretapProxy({ upstreamUrl, outPath, listenPort });
  console.log(`WIRETAP_READY ${proxy.baseUrl}`);
  const shutdown = async () => {
    await proxy.close();
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}
